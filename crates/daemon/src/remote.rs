//! Remote mode: a second listener, TLS only, for agent tokens and API keys on other computers.
//! Its certificate is the human's (`[remote] cert`/`key`) or a self-signed one made once in
//! `<home>/tls/` for this computer's names, made again when the names change. The loopback
//! listener is not touched by any of this.

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use atoma_core::paths;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;

use crate::config::Remote;

/// What remote mode serves with: TLS settings, the names it answers to, the certificate's
/// SHA-256 fingerprint (`AB:CD:…`, what clients pin) and the PEM file clients may trust.
pub(crate) struct Tls {
    pub acceptor: TlsAcceptor,
    pub names: Vec<String>,
    pub fingerprint: String,
    pub cert_file: String,
    pub self_signed: bool,
}

/// This computer's name, `localhost` and its non-loopback IP addresses.
pub(crate) fn default_names() -> Vec<String> {
    let mut names = Vec::new();
    if let Some(h) = sysinfo::System::host_name().filter(|h| !h.is_empty()) {
        names.push(h.to_lowercase());
    }
    names.push("localhost".into());
    let nets = sysinfo::Networks::new_with_refreshed_list();
    let mut ips: Vec<String> = nets
        .values()
        .flat_map(|n| n.ip_networks().iter().map(|i| i.addr))
        .filter(|ip| !ip.is_loopback() && !ip.is_unspecified() && !matches!(ip, std::net::IpAddr::V6(v6) if (v6.segments()[0] & 0xffc0) == 0xfe80))
        .map(|ip| ip.to_string())
        .collect();
    ips.sort();
    ips.dedup();
    names.extend(ips);
    names.push("127.0.0.1".into());
    names
}

fn fingerprint(der: &[u8]) -> String {
    Sha256::digest(der).iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":")
}

/// Reads the human's certificate and key, or the self-signed pair (made now when missing or made
/// for other names).
pub(crate) fn load(home: &Path, r: &Remote) -> Result<Tls, String> {
    let names = if r.hostnames.is_empty() { default_names() } else { r.hostnames.iter().map(|h| h.trim().to_lowercase()).filter(|h| !h.is_empty()).collect() };
    let (cert_path, key_path, self_signed) = if r.cert.is_empty() {
        let dir = paths::tls(home);
        let (cert, key, made_for) = (dir.join("cert.pem"), dir.join("key.pem"), dir.join("names.txt"));
        let wanted = names.join("\n");
        let current = std::fs::read_to_string(&made_for).unwrap_or_default();
        if !cert.is_file() || !key.is_file() || current != wanted {
            std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
            let made = rcgen::generate_simple_self_signed(names.clone()).map_err(|e| format!("cannot make a certificate for {names:?}: {e}"))?;
            write_private(&key, made.signing_key.serialize_pem().as_bytes())?;
            std::fs::write(&cert, made.cert.pem()).map_err(|e| format!("cannot write {}: {e}", cert.display()))?;
            std::fs::write(&made_for, &wanted).map_err(|e| format!("cannot write {}: {e}", made_for.display()))?;
            tracing::info!("remote: made a self-signed certificate for {}", names.join(", "));
        }
        (cert, key, true)
    } else {
        (r.cert.clone().into(), r.key.clone().into(), false)
    };
    let fix = "fix: point [remote] cert and key at PEM files, or set both to \"\" for a self-signed pair";
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(&cert_path)
        .and_then(|it| it.collect::<Result<_, _>>())
        .map_err(|e| format!("cannot read the certificate {}: {e}\n{fix}", cert_path.display()))?;
    let first = certs.first().ok_or_else(|| format!("{} holds no certificate\n{fix}", cert_path.display()))?;
    let fp = fingerprint(first.as_ref());
    let key = PrivateKeyDer::from_pem_file(&key_path).map_err(|e| format!("cannot read the key {}: {e}\n{fix}", key_path.display()))?;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| format!("the certificate and key do not fit together: {e}\n{fix}"))?;
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Tls { acceptor: TlsAcceptor::from(Arc::new(cfg)), names, fingerprint: fp, cert_file: cert_path.display().to_string(), self_signed })
}

/// Writes the private key readable by this user only (0600 on Unix).
fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    opts.open(path).and_then(|mut f| f.write_all(bytes)).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// TLS connections, handshaken off the accept loop so one slow client holds up nobody.
pub(crate) struct TlsListener {
    rx: mpsc::Receiver<(TlsStream<TcpStream>, SocketAddr)>,
    local: SocketAddr,
}

impl TlsListener {
    pub(crate) fn new(tcp: TcpListener, acceptor: TlsAcceptor) -> std::io::Result<Self> {
        let local = tcp.local_addr()?;
        let (tx, rx) = mpsc::channel(64);
        tokio::spawn(async move {
            loop {
                let (sock, peer) = match tcp.accept().await {
                    Ok(c) => c,
                    Err(e) => {
                        // Out of file handles and the like: wait, do not spin.
                        tracing::warn!("remote: accept failed: {e}");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    }
                };
                let (acc, ready) = (acceptor.clone(), tx.clone());
                tokio::spawn(async move {
                    match tokio::time::timeout(Duration::from_secs(10), acc.accept(sock)).await {
                        Ok(Ok(tls)) => {
                            let _ = ready.send((tls, peer)).await;
                        }
                        Ok(Err(e)) => tracing::debug!("remote: TLS handshake with {peer} failed: {e}"),
                        Err(_) => tracing::debug!("remote: TLS handshake with {peer} timed out"),
                    }
                });
                if tx.is_closed() {
                    return;
                }
            }
        });
        Ok(Self { rx, local })
    }
}

impl axum::serve::Listener for TlsListener {
    type Io = TlsStream<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match self.rx.recv().await {
            Some(c) => c,
            // The accept loop ended: serve nothing more, shutdown ends this.
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        Ok(self.local)
    }
}

/// What `/api/status` says of remote mode.
pub(crate) fn status(r: &Remote, started: &Result<(SocketAddr, &Tls), String>) -> Value {
    if !r.enabled {
        return json!({"enabled": false});
    }
    match started {
        Ok((addr, t)) => json!({
            "enabled": true,
            "addr": addr.to_string(),
            "names": t.names,
            "fingerprint": t.fingerprint,
            "cert_file": t.cert_file,
            "self_signed": t.self_signed,
            "urls": t.names.iter().map(|n| format!("https://{}:{}/mcp", if n.contains(':') { format!("[{n}]") } else { n.clone() }, addr.port())).collect::<Vec<_>>(),
        }),
        Err(e) => json!({"enabled": true, "error": e}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn makes_a_certificate_once_and_again_for_new_names() {
        let dir = tempfile::tempdir().unwrap();
        let r = Remote { enabled: true, hostnames: vec!["brain.local".into(), "10.0.0.5".into()], ..Remote::default() };
        let a = load(dir.path(), &r).unwrap();
        assert!(a.self_signed && a.fingerprint.len() == 95, "{}", a.fingerprint);
        assert_eq!(load(dir.path(), &r).unwrap().fingerprint, a.fingerprint, "kept");
        let r2 = Remote { hostnames: vec!["other.local".into()], ..r };
        assert_ne!(load(dir.path(), &r2).unwrap().fingerprint, a.fingerprint, "new names, new certificate");
        let bad = Remote { cert: dir.path().join("none.pem").display().to_string(), key: "x".into(), ..Remote::default() };
        assert!(load(dir.path(), &bad).err().unwrap().contains("fix:"));
        assert!(default_names().contains(&"localhost".to_string()));
    }
}
