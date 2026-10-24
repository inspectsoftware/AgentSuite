//! Delivers the brain's events to webhooks. A listener queues every timeline event for the
//! hooks that asked for it (rows in `webhook_deliveries`, so retries survive a restart); a sender
//! POSTs what is due, signed `X-AgentSuite-Signature: sha256=<hex HMAC-SHA256 of the body>` with
//! the hook's secret, and retries failures after 1, 3, 9, 27, 81 and 243 minutes and 6 hours
//! (8 tries), then gives up. Never to the daemon itself, never following redirects.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use agentsuite_brain::{Brain, Delivery, LiveEvent, Outcome, is_daemon};
use agentsuite_core::{fmt_ts, parse_ts};
use reqwest::header::CONTENT_TYPE;
use sha2::{Digest, Sha256};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{Notify, Semaphore, watch};

/// The waits before the 2nd … 8th try.
pub const RETRY_DELAYS: [Duration; 7] = [
    Duration::from_secs(60),
    Duration::from_secs(3 * 60),
    Duration::from_secs(9 * 60),
    Duration::from_secs(27 * 60),
    Duration::from_secs(81 * 60),
    Duration::from_secs(243 * 60),
    Duration::from_secs(6 * 3600),
];

/// Deliveries in flight at once (each waits at most `timeout`).
const BATCH: usize = 32;

/// How the dispatcher runs.
#[derive(Debug, Clone)]
pub struct Options {
    /// The daemon's own listening address: never a delivery target.
    pub daemon: SocketAddr,
    /// Waits between tries; one more try than delays.
    pub delays: Vec<Duration>,
    /// How long a receiver has to answer.
    pub timeout: Duration,
}

impl Options {
    /// The production schedule ([`RETRY_DELAYS`], 10 s per try) for the daemon at `daemon`.
    pub fn new(daemon: SocketAddr) -> Self {
        Self { daemon, delays: RETRY_DELAYS.to_vec(), timeout: Duration::from_secs(10) }
    }
}

/// Starts the listener and the sender on the current runtime; both stop when `stopping` turns
/// true. Events from now on are queued (the subscription is taken before this returns).
/// Notifying the returned handle makes the sender look for due deliveries now (the human
/// retried one).
pub fn start(brain: Brain, opts: Options, stopping: watch::Receiver<bool>) -> Arc<Notify> {
    let wake = Arc::new(Notify::new());
    let mut rx = brain.subscribe();
    {
        let (brain, wake, mut stopping) = (brain.clone(), wake.clone(), stopping.clone());
        tokio::spawn(async move {
            loop {
                let ev = tokio::select! {
                    _ = stopping.wait_for(|s| *s) => return,
                    ev = rx.recv() => ev,
                };
                match ev {
                    Ok(ev @ LiveEvent::Event { .. }) => {
                        let b = brain.clone();
                        match tokio::task::spawn_blocking(move || b.webhook_enqueue(&ev)).await {
                            Ok(Ok(n)) if n > 0 => wake.notify_one(),
                            Ok(Err(e)) => tracing::warn!("webhooks: queueing an event failed: {e}"),
                            _ => {}
                        }
                    }
                    Ok(_) => {}
                    Err(RecvError::Lagged(n)) => tracing::warn!("webhooks: fell behind and missed {n} events"),
                    Err(RecvError::Closed) => return,
                }
            }
        });
    }
    tokio::spawn(send_loop(brain, opts, wake.clone(), stopping));
    wake
}

async fn send_loop(brain: Brain, opts: Options, wake: Arc<Notify>, mut stopping: watch::Receiver<bool>) {
    let opts = Arc::new(opts);
    // One permit per delivery in flight. Each is its own task, so a receiver that takes its whole
    // timeout holds up no other hook.
    let slots = Arc::new(Semaphore::new(BATCH));
    // Built at the first delivery: a daemon without webhooks never loads TLS roots.
    let mut client: Option<reqwest::Client> = None;
    let mut pruned: Option<tokio::time::Instant> = None;
    loop {
        // Claim only what can be sent now: a claimed delivery is leased, not queued here.
        while slots.available_permits() > 0 {
            let (b, free) = (brain.clone(), slots.available_permits());
            let due = match tokio::task::spawn_blocking(move || b.webhook_due(free)).await {
                Ok(Ok(due)) => due,
                Ok(Err(e)) => {
                    tracing::warn!("webhooks: reading the queue failed: {e}");
                    break;
                }
                Err(_) => break,
            };
            let n = due.len();
            if n == 0 {
                break;
            }
            let http = match &client {
                Some(c) => c.clone(),
                None => match reqwest::Client::builder()
                    .redirect(reqwest::redirect::Policy::none())
                    .timeout(opts.timeout)
                    .user_agent(concat!("AgentSuite-Webhooks/", env!("CARGO_PKG_VERSION")))
                    .build()
                {
                    Ok(c) => client.insert(c).clone(),
                    Err(e) => {
                        tracing::error!("webhooks: no HTTP client, nothing is delivered: {e}");
                        break;
                    }
                },
            };
            for d in due {
                let Ok(slot) = slots.clone().try_acquire_owned() else { break };
                let (http, opts, brain, wake) = (http.clone(), opts.clone(), brain.clone(), wake.clone());
                tokio::spawn(async move {
                    let outcome = deliver(&http, &opts, &d).await;
                    if let Ok(Err(e)) = tokio::task::spawn_blocking(move || brain.webhook_record(d.id, &outcome)).await {
                        tracing::warn!("webhooks: recording a delivery failed: {e}");
                    }
                    drop(slot);
                    wake.notify_one();
                });
            }
            if n < free {
                break;
            }
        }
        if pruned.is_none_or(|t| t.elapsed() >= Duration::from_secs(3600)) {
            let b = brain.clone();
            if let Ok(Err(e)) = tokio::task::spawn_blocking(move || b.webhook_prune()).await {
                tracing::warn!("webhooks: pruning old deliveries failed: {e}");
            }
            pruned = Some(tokio::time::Instant::now());
        }
        let b = brain.clone();
        let next = tokio::task::spawn_blocking(move || b.webhook_next_due()).await.ok().and_then(Result::ok).flatten();
        let wait = next
            .and_then(|t| parse_ts(&t))
            .map(|t| (t - chrono::Utc::now()).to_std().unwrap_or_default())
            .unwrap_or(Duration::from_secs(60))
            .clamp(Duration::from_millis(5), Duration::from_secs(60));
        tokio::select! {
            _ = stopping.wait_for(|s| *s) => return,
            _ = wake.notified() => {}
            _ = tokio::time::sleep(wait) => {}
        }
    }
}

/// One try of `d`.
async fn deliver(client: &reqwest::Client, opts: &Options, d: &Delivery) -> Outcome {
    let again = |status: Option<u16>, error: String| match opts.delays.get(d.attempts as usize) {
        Some(wait) => Outcome::Retry { status, error, at: fmt_ts(chrono::Utc::now() + chrono::Duration::from_std(*wait).unwrap_or_default()) },
        None => Outcome::Failed { status, error: format!("{error} (gave up after {} tries)", d.attempts + 1) },
    };
    let url = match reqwest::Url::parse(&d.url) {
        Ok(u) => u,
        Err(e) => return Outcome::Failed { status: None, error: format!("bad URL: {e}") },
    };
    if let Some(addr) = daemon_target(&url, opts.daemon).await {
        return Outcome::Failed { status: None, error: format!("not sent: {addr} is AgentSuite's own daemon") };
    }
    let res = client
        .post(url)
        .header(CONTENT_TYPE, "application/json")
        .header("X-AgentSuite-Signature", format!("sha256={}", sign(d.secret.as_bytes(), d.payload.as_bytes())))
        .header("X-AgentSuite-Event", &d.event_type)
        .header("X-AgentSuite-Delivery", format!("d{}", d.id))
        .header("X-AgentSuite-Hook", &d.hook)
        .body(d.payload.clone())
        .send()
        .await;
    match res {
        Ok(r) if r.status().is_success() => Outcome::Delivered { status: r.status().as_u16() },
        Ok(r) if r.status().is_redirection() => again(Some(r.status().as_u16()), format!("HTTP {} (redirects are not followed)", r.status())),
        Ok(r) => again(Some(r.status().as_u16()), format!("HTTP {}", r.status())),
        Err(e) if e.is_timeout() => again(None, format!("no answer within {} s", opts.timeout.as_secs_f32())),
        Err(e) if e.is_connect() => again(None, format!("cannot connect: {}", source(&e))),
        Err(e) => again(None, e.without_url().to_string()),
    }
}

/// The innermost cause of `e` (reqwest's own text only says "error sending request"), short:
/// the common socket errors in plain words, the OS's own text without its error number.
fn source(e: &(dyn std::error::Error + 'static)) -> String {
    let mut cause = e;
    while let Some(next) = cause.source() {
        cause = next;
    }
    match cause.downcast_ref::<std::io::Error>().map(std::io::Error::kind) {
        Some(std::io::ErrorKind::ConnectionRefused) => "connection refused".into(),
        Some(std::io::ErrorKind::ConnectionReset) => "connection reset".into(),
        Some(std::io::ErrorKind::TimedOut) => "timed out".into(),
        _ => {
            let text = cause.to_string();
            text.split(" (os error ").next().unwrap_or(&text).trim_end_matches('.').to_string()
        }
    }
}

/// The daemon's address when `url` leads to it (an IP or a name that resolves to one).
async fn daemon_target(url: &reqwest::Url, daemon: SocketAddr) -> Option<SocketAddr> {
    let port = url.port_or_known_default()?;
    let addrs: Vec<IpAddr> = match url.host()? {
        url::Host::Ipv4(a) => vec![a.into()],
        url::Host::Ipv6(a) => vec![a.into()],
        url::Host::Domain(d) => tokio::net::lookup_host((d, port)).await.map(|it| it.map(|a| a.ip()).collect()).unwrap_or_default(),
    };
    addrs.into_iter().find(|ip| is_daemon(*ip, port, daemon)).map(|ip| SocketAddr::new(ip, port))
}

/// Lowercase hex HMAC-SHA256 (RFC 2104) of `body` keyed with `key`: what
/// `X-AgentSuite-Signature: sha256=…` carries.
pub fn sign(key: &[u8], body: &[u8]) -> String {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        k[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let pad = |b: u8| k.map(|x| x ^ b);
    let inner = Sha256::new().chain_update(pad(0x36)).chain_update(body).finalize();
    let outer = Sha256::new().chain_update(pad(0x5c)).chain_update(inner).finalize();
    outer.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hmac_matches_rfc_4231() {
        // Test cases 1, 2 and 6 (a key longer than the block).
        assert_eq!(sign(&[0x0b; 20], b"Hi There"), "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7");
        assert_eq!(sign(b"Jefe", b"what do ya want for nothing?"), "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843");
        assert_eq!(
            sign(&[0xaa; 131], b"Test Using Larger Than Block-Size Key - Hash Key First"),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }

    #[test]
    fn eight_tries_over_about_twelve_hours() {
        assert_eq!(RETRY_DELAYS.len() + 1, 8);
        assert_eq!(RETRY_DELAYS[0], Duration::from_secs(60));
        assert_eq!(RETRY_DELAYS[6], Duration::from_secs(6 * 3600));
        let total: u64 = RETRY_DELAYS.iter().map(Duration::as_secs).sum();
        assert_eq!(total / 60, 724);
    }
}
