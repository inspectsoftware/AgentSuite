//! Remote mode as a real process: the TLS listener serves agent credentials only, never
//! daemon.token or `/api`; the loopback listener stays as it was.

use std::fs;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

struct Proc(Child);

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test]
async fn remote_mode_serves_agent_credentials_over_tls_only() {
    let home = tempfile::tempdir().unwrap();
    // Loopback with port 0 keeps the test off the network (and off firewall prompts).
    let cfg = "[server]\nbind = \"127.0.0.1:0\"\n[embedding]\nmodel = \"hash\"\n[remote]\nenabled = true\nbind = \"127.0.0.1:0\"\nhostnames = [\"localhost\", \"127.0.0.1\"]\n";
    fs::write(home.path().join("config.toml"), cfg).unwrap();
    let log = fs::File::create(home.path().join("daemon.log")).unwrap();
    let mut child = Proc(
        Command::new(env!("CARGO_BIN_EXE_atomad"))
            .env("ATOMA_HOME", home.path())
            .env_remove("ATOMA_LOG")
            .stdin(Stdio::null())
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .unwrap(),
    );
    let until = Instant::now() + Duration::from_secs(30);
    let addr = loop {
        if let Ok(Some(s)) = child.0.try_wait() {
            panic!("atomad exited ({s}): {}", fs::read_to_string(home.path().join("daemon.log")).unwrap());
        }
        if let Ok(a) = fs::read_to_string(home.path().join("daemon.addr")).map(|a| a.trim().to_string())
            && !a.is_empty()
        {
            break a;
        }
        assert!(Instant::now() < until, "daemon did not start");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let token = fs::read_to_string(home.path().join("daemon.token")).unwrap();
    let local = reqwest::Client::new();
    let status: Value = local.get(format!("http://{addr}/api/status")).bearer_auth(&token).send().await.unwrap().json().await.unwrap();
    let remote = &status["remote"];
    assert_eq!(remote["enabled"], true, "{status}");
    assert!(remote["self_signed"].as_bool().unwrap() && remote["fingerprint"].as_str().unwrap().len() == 95, "{remote}");
    let port = remote["addr"].as_str().unwrap().rsplit(':').next().unwrap().to_string();
    let key: Value = local
        .post(format!("http://{addr}/api/credentials"))
        .bearer_auth(&token)
        .json(&json!({"kind": "api_key", "name": "laptop", "scopes": ["brain:read", "brain:write"]}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let secret = key["secret"].as_str().unwrap().to_string();

    let pem = fs::read(remote["cert_file"].as_str().unwrap()).unwrap();
    let tls = reqwest::Client::builder().add_root_certificate(reqwest::Certificate::from_pem(&pem).unwrap()).build().unwrap();
    let base = format!("https://localhost:{port}");

    // An API key works on /v1 over TLS.
    let r = tls.post(format!("{base}/v1/memories")).bearer_auth(&secret).json(&json!({"text": "Remote mode works over TLS"})).send().await.unwrap();
    assert!(r.status().is_success(), "{}: {}", r.status(), r.text().await.unwrap());
    let r = tls.get(format!("{base}/v1/brain/search?query=remote%20TLS")).bearer_auth(&secret).send().await.unwrap();
    assert!(r.text().await.unwrap().contains("Remote mode works"));

    // MCP too: rmcp's own Host check takes the certificate's names.
    let init = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "remote-test", "version": "1"}}});
    let r = tls.post(format!("{base}/mcp")).bearer_auth(&secret).header("accept", "application/json, text/event-stream").json(&init).send().await.unwrap();
    assert!(r.status().is_success(), "{}", r.status());
    assert!(r.text().await.unwrap().contains("Atoma"), "the server's instructions came back");

    // daemon.token never travels; /api and /shutdown are not served there.
    let r = tls.get(format!("{base}/v1/tasks")).bearer_auth(&token).send().await.unwrap();
    assert_eq!(r.status(), 403);
    assert!(r.text().await.unwrap().contains("never works over remote access"));
    for path in ["/api/status", "/shutdown", "/api/credentials"] {
        let r = tls.get(format!("{base}{path}")).bearer_auth(&secret).send().await.unwrap();
        assert!(r.status() == 404 || r.status() == 405, "{path}: {}", r.status());
    }
    // A Host the certificate does not name, and any Origin, are refused.
    let r = tls.get(format!("{base}/v1/tasks")).bearer_auth(&secret).header("host", "evil.example").send().await.unwrap();
    assert_eq!(r.status(), 403);
    let r = tls.get(format!("{base}/v1/tasks")).bearer_auth(&secret).header("origin", "https://localhost").send().await.unwrap();
    assert_eq!(r.status(), 403);
    // The health check says only what answers.
    let h: Value = tls.get(format!("{base}/health")).send().await.unwrap().json().await.unwrap();
    assert_eq!(h, json!({"service": "atomad", "version": env!("CARGO_PKG_VERSION"), "remote": true}));
    // Plain HTTP to the remote port gets no answer; the loopback listener is unchanged.
    assert!(local.get(format!("http://127.0.0.1:{port}/health")).timeout(Duration::from_secs(5)).send().await.is_err());
    assert!(local.get(format!("http://{addr}/health")).send().await.unwrap().status().is_success());
    // An untrusted client refuses the self-signed certificate.
    assert!(reqwest::Client::new().get(format!("{base}/health")).send().await.is_err());
}
