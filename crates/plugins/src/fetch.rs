//! `http-fetch`: HTTPS GET of the hosts a plugin's manifest allows, never this computer or its
//! network. The URL's host must be a domain on the allowlist (no IP literals, no `localhost`);
//! every address it resolves to must be public, checked by the resolver at connect time (so DNS
//! rebinding gets nowhere) and again for each redirect hop. No proxies, 10 s and 2 MB per request.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use reqwest::Url;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};

use crate::runtime::agentsuite::plugin::http_fetch::Response;

/// Largest body one fetch returns.
pub const BODY_MAX: usize = 2 << 20;
/// Longest one request (connect, redirects each, body) may take.
pub const TIMEOUT: Duration = Duration::from_secs(10);
const REDIRECTS: usize = 5;

/// The shared HTTP client: no proxy, no automatic redirects, public addresses only.
pub(crate) struct Fetcher(reqwest::Client);

impl Fetcher {
    pub fn new() -> Result<Fetcher, String> {
        reqwest::Client::builder()
            .no_proxy()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .timeout(TIMEOUT)
            .connect_timeout(Duration::from_secs(5))
            .dns_resolver(Arc::new(PublicOnly))
            .user_agent(concat!("AgentSuite-plugin/", env!("CARGO_PKG_VERSION")))
            .build()
            .map(Fetcher)
            .map_err(|e| format!("cannot set up http-fetch: {e}"))
    }

    /// GET `url`, following up to 5 redirects that pass the same checks, done by `deadline` (the
    /// call's wall-clock limit). Any status comes back as a response; refusals, timeouts and
    /// oversized bodies are errors that say why.
    pub fn get(&self, url: &str, allow: &[String], deadline: Instant) -> Result<Response, String> {
        let mut url = check(url, allow)?;
        for _ in 0..=REDIRECTS {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(format!("GET {url}: the call's {} s wall-clock limit is up", crate::WALL.as_secs()));
            }
            // Built inside the runtime: send() arms its timeout timer at once.
            let resp = block_on(async { self.0.get(url.clone()).timeout(TIMEOUT.min(left)).send().await }).map_err(|e| describe(&url, e))?;
            if resp.status().is_redirection()
                && let Some(to) = resp.headers().get(reqwest::header::LOCATION)
            {
                let to = to.to_str().map_err(|_| format!("{url} redirected to a location that is not text"))?;
                let next = url.join(to).map_err(|e| format!("{url} redirected to '{to}': {e}"))?;
                url = check(next.as_str(), allow).map_err(|e| format!("{url} redirected: {e}"))?;
                continue;
            }
            let status = resp.status().as_u16();
            let content_type = resp.headers().get(reqwest::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
            let body = block_on(read_capped(resp)).map_err(|e| format!("{url}: {e}"))?;
            return Ok(Response { status, content_type, body });
        }
        Err(format!("{url}: more than {REDIRECTS} redirects"))
    }
}

async fn read_capped(mut resp: reqwest::Response) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| format!("reading the body failed: {e}"))? {
        if body.len() + chunk.len() > BODY_MAX {
            return Err(format!("the body is over {} MB, the most http-fetch returns", BODY_MAX >> 20));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// reqwest's error with its causes (the resolver's refusal is one of them).
fn describe(url: &Url, e: reqwest::Error) -> String {
    let mut msg = format!("GET {url} failed");
    let mut src: Option<&dyn std::error::Error> = Some(&e);
    while let Some(s) = src {
        msg.push_str(": ");
        msg.push_str(&s.to_string());
        src = s.source();
    }
    if e.is_timeout() {
        msg.push_str(&format!(" (each request has {} s)", TIMEOUT.as_secs()));
    }
    msg
}

/// Parses `url` and checks it may be fetched: https, no credentials, a domain (not an IP
/// literal, not localhost) that `allow` lists.
pub fn check(url: &str, allow: &[String]) -> Result<Url, String> {
    let u = Url::parse(url).map_err(|e| format!("'{url}' is not a URL: {e}"))?;
    if u.scheme() != "https" {
        return Err(format!("'{url}': http-fetch takes https URLs only"));
    }
    if !u.username().is_empty() || u.password().is_some() {
        return Err(format!("'{url}': no user:password@ in URLs"));
    }
    let host = match u.host() {
        Some(url::Host::Domain(d)) => d.trim_end_matches('.').to_ascii_lowercase(),
        Some(_) => return Err(format!("'{url}': IP addresses are refused; use a domain name the manifest's http_allow lists")),
        None => return Err(format!("'{url}' has no host")),
    };
    if host == "localhost" || host.ends_with(".localhost") {
        return Err(format!("'{url}': plugins may not reach this computer"));
    }
    if !allowed(&host, allow) {
        let list = if allow.is_empty() { "none".to_string() } else { allow.join(", ") };
        return Err(format!(
            "{host} is not in this plugin's http_allow ({list}); plugins_create a new version whose manifest lists it, which the human approves"
        ));
    }
    Ok(u)
}

/// Whether `host` matches an entry: `example.com` exactly, `*.example.com` any subdomain of it.
fn allowed(host: &str, allow: &[String]) -> bool {
    allow.iter().any(|a| match a.strip_prefix("*.") {
        Some(base) => host.strip_suffix(base).is_some_and(|sub| sub.len() > 1 && sub.ends_with('.')),
        None => host == a,
    })
}

/// Resolves with the system resolver and refuses names with any non-public address.
struct PublicOnly;

impl Resolve for PublicOnly {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0)).await?.collect();
            if let Some(bad) = addrs.iter().find(|a| !is_public(a.ip())) {
                return Err(format!("{host} resolves to {}, which is not a public address: plugins may not reach this computer or its network", bad.ip()).into());
            }
            if addrs.is_empty() {
                return Err(format!("{host} has no address").into());
            }
            Ok(Box::new(addrs.into_iter()) as Addrs)
        })
    }
}

/// Whether `ip` is a public internet address: not loopback, private, link-local, shared (CGN),
/// unspecified, broadcast, multicast, documentation, benchmarking or reserved, also when written
/// as an IPv4-mapped, IPv4-compatible or NAT64 IPv6 address.
pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => public_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return public_v4(v4);
            }
            let s = v6.segments();
            // ::a.b.c.d (deprecated compatible form) and 64:ff9b::/96 (NAT64) carry an IPv4.
            if (s[..6] == [0; 6] && !v6.is_loopback() && !v6.is_unspecified()) || s[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
                return public_v4(Ipv4Addr::new((s[6] >> 8) as u8, s[6] as u8, (s[7] >> 8) as u8, s[7] as u8));
            }
            !(v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (s[0] & 0xfe00) == 0xfc00 // unique local
                || (s[0] & 0xffc0) == 0xfe80 // link-local
                || (s[0] & 0xffc0) == 0xfec0 // site-local (deprecated)
                || (s[0] == 0x2001 && s[1] == 0x0db8) // documentation
                || (s[0] == 0x2001 && s[1] < 0x200) // IETF protocol assignments (Teredo, ORCHID…)
                || s[0] == 0x0100 && s[1..4] == [0, 0, 0]) // discard-only
        }
    }
}

fn public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_unspecified()
        || ip.is_multicast()
        || a == 0
        || (a == 100 && (b & 0xc0) == 64) // shared address space (CGN)
        || (a == 192 && b == 0 && c == 0) // IETF protocol assignments
        || (a == 198 && (b & 0xfe) == 18) // benchmarking
        || a >= 240) // reserved
}

/// Runs a future to completion from blocking code: on the caller's tokio runtime when there is
/// one (the daemon's calls run in `spawn_blocking`), else on a small runtime of our own.
fn block_on<F: Future>(f: F) -> F::Output {
    static RT: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
        tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("http-fetch runtime")
    });
    match tokio::runtime::Handle::try_current() {
        Ok(h) => h.block_on(f),
        Err(_) => RT.block_on(f),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_public_addresses() {
        for bad in [
            "127.0.0.1", "10.1.2.3", "172.16.0.1", "192.168.1.1", "169.254.169.254", "100.64.0.1", "0.0.0.0", "255.255.255.255",
            "224.0.0.1", "192.0.2.1", "198.18.0.1", "240.0.0.1", "::1", "::", "fe80::1", "fc00::1", "fd12::1", "::ffff:127.0.0.1",
            "::ffff:10.0.0.1", "64:ff9b::7f00:1", "::7f00:1", "2001:db8::1", "ff02::1",
        ] {
            assert!(!is_public(bad.parse().unwrap()), "{bad}");
        }
        for good in ["1.1.1.1", "93.184.216.34", "2606:4700:4700::1111", "::ffff:8.8.8.8"] {
            assert!(is_public(good.parse().unwrap()), "{good}");
        }
    }

    #[test]
    fn urls_need_https_and_the_allowlist() {
        let allow = vec!["example.com".to_string(), "*.feeds.org".to_string()];
        assert!(check("https://example.com/x", &allow).is_ok());
        assert!(check("https://EXAMPLE.com./x", &allow).is_ok());
        assert!(check("https://a.feeds.org/rss", &allow).is_ok());
        assert!(check("https://a.b.feeds.org/rss", &allow).is_ok());
        for (url, why) in [
            ("http://example.com/", "https"),
            ("https://feeds.org/", "not in"),
            ("https://evilfeeds.org/", "not in"),
            ("https://example.com.evil.net/", "not in"),
            ("https://other.com/", "not in"),
            ("https://127.0.0.1/", "IP addresses"),
            ("https://[::1]/", "IP addresses"),
            ("https://localhost:7878/mcp", "this computer"),
            ("https://u:p@example.com/", "user:password"),
            ("file:///etc/passwd", "https"),
        ] {
            let e = check(url, &allow).unwrap_err();
            assert!(e.contains(why), "{url}: {e}");
        }
    }

    #[test]
    fn names_that_resolve_to_this_computer_are_refused() {
        let f = Fetcher::new().unwrap();
        // localhost is refused by name; a name that resolves to loopback by the resolver.
        let e = f.get("https://localhost:7878/mcp", &["localhost".into()], Instant::now() + TIMEOUT).unwrap_err();
        assert!(e.contains("this computer"), "{e}");
        let e = block_on(PublicOnly.resolve("localhost.".parse().unwrap())).err().unwrap().to_string();
        assert!(e.contains("not a public address"), "{e}");
    }
}
