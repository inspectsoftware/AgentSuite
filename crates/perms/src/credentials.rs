//! Agent tokens (`as_agt_…`, act as one agent with that agent's scopes) and API keys
//! (`as_key_…`, act as agent `key-<name>` whose scopes are the key's). The human creates them;
//! the secret is shown once and only its sha256 is stored.

use agentsuite_core::{DEFAULT_SCOPES, Error, ErrorCode, HUMAN, Result, fmt_ts, now, parse_ts, slug, truncate};
use agentsuite_store::{db_err, rusqlite};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

/// Requests per minute an API key gets when the human gives none.
pub const DEFAULT_KEY_RATE: u32 = 120;
const MAX_RATE: u32 = 10_000;
/// `last_used_at` is written at most this often per credential.
const USED_EVERY_SECS: i64 = 60;
const EXAMPLE: &str = r#"POST /api/credentials {"kind":"api_key","name":"ci","scopes":["brain:read"]} or {"kind":"agent","agent":"codex"}"#;

/// What a credential is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// `as_agt_…`: acts as one agent, with that agent's scopes.
    Agent,
    /// `as_key_…`: acts as agent `key-<name>`, whose scopes are the key's.
    ApiKey,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::ApiKey => "api_key",
        }
    }

    /// What every secret of this kind starts with.
    pub fn marker(self) -> &'static str {
        match self {
            Self::Agent => "as_agt_",
            Self::ApiKey => "as_key_",
        }
    }
}

/// Who a bearer token belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Principal {
    /// `daemon.token`: the human's own programs (the app, the CLI, the stdio shim). On `/mcp` and
    /// `/v1` it acts as whatever agent its session names.
    Owner,
    /// An agent token or API key: acts only as `agent`.
    Credential { id: i64, kind: Kind, agent: String, rate_limit_per_min: Option<u32> },
}

impl Principal {
    /// The only agent this principal may act as; `None` for the owner.
    pub fn bound_agent(&self) -> Option<&str> {
        match self {
            Self::Owner => None,
            Self::Credential { agent, .. } => Some(agent),
        }
    }

    /// `(credential id, requests per minute)` when requests are rate limited.
    pub fn rate_limit(&self) -> Option<(i64, u32)> {
        match self {
            Self::Credential { id, rate_limit_per_min: Some(n), .. } => Some((*id, *n)),
            _ => None,
        }
    }
}

/// Body of `POST /api/credentials`.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewCredential {
    pub kind: Kind,
    /// Agent tokens: the agent it acts as (registered with brain:read and brain:write if new).
    pub agent: Option<String>,
    /// API keys (required): becomes agent `key-<name>`. Agent tokens: a label, default the agent.
    pub name: Option<String>,
    /// API keys (required): what the key may do, e.g. `["brain:read"]`.
    pub scopes: Option<Vec<String>>,
    /// RFC 3339 or YYYY-MM-DD; none = never.
    pub expires_at: Option<String>,
    /// Requests per minute (429 beyond); API keys default to 120, agent tokens to no limit.
    pub rate_limit_per_min: Option<u32>,
}

/// sha256 of `secret`, lowercase hex: what `credentials.secret_hash` holds.
pub fn hash(secret: &str) -> String {
    hex(&Sha256::digest(secret.as_bytes()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Creates a credential: its row as in [`list`] plus `secret`, the only time it is shown.
pub fn create(c: &Connection, n: &NewCredential) -> Result<Value> {
    let (agent, name) = match n.kind {
        Kind::Agent => {
            let agent = slug(n.agent.as_deref().unwrap_or_default());
            if agent.is_empty() || agent == HUMAN {
                return Err(Error::invalid("an agent token needs `agent`: the name of the agent it acts as (not 'human')").fix(EXAMPLE));
            }
            if n.scopes.is_some() {
                return Err(Error::invalid("an agent token has its agent's scopes; leave out `scopes`")
                    .fix("send the request without scopes; scopes are granted per agent (approvals, Settings > Agents)"));
            }
            let label = n.name.as_deref().map(|s| truncate(s.trim(), 100)).filter(|s| !s.is_empty());
            (agent.clone(), label.unwrap_or(agent))
        }
        Kind::ApiKey => {
            if n.agent.is_some() {
                return Err(Error::invalid("an API key acts as its own agent key-<name>; leave out `agent`").fix(EXAMPLE));
            }
            let name = slug(n.name.as_deref().unwrap_or_default());
            if name.is_empty() {
                return Err(Error::invalid("an API key needs a `name` with letters or digits").fix(EXAMPLE));
            }
            (format!("key-{name}"), name)
        }
    };
    let mut scopes: Vec<&str> = Vec::new();
    if n.kind == Kind::ApiKey {
        for s in n.scopes.iter().flatten().map(|s| s.trim()) {
            crate::check_scope(s)?;
            if !scopes.contains(&s) {
                scopes.push(s);
            }
        }
        if scopes.is_empty() {
            return Err(Error::invalid("an API key needs `scopes`, e.g. [\"brain:read\"]").fix(format!("{EXAMPLE}; scopes: {}", crate::SCOPES)));
        }
    }
    let ts = now();
    let expires = match n.expires_at.as_deref() {
        None => None,
        Some(s) => {
            let t = parse_ts(s.trim()).map(fmt_ts).filter(|t| *t > ts);
            Some(t.ok_or_else(|| Error::invalid(format!("expires_at '{s}' is not a future date")).fix("send YYYY-MM-DD or RFC 3339 after today, or leave it out for no expiry"))?)
        }
    };
    let rate = n.rate_limit_per_min.or((n.kind == Kind::ApiKey).then_some(DEFAULT_KEY_RATE));
    if rate.is_some_and(|r| !(1..=MAX_RATE).contains(&r)) {
        return Err(Error::invalid(format!("rate_limit_per_min must be 1-{MAX_RATE}")).fix("send e.g. 120, or leave it out"));
    }
    let live: Option<i64> = c
        .query_row("SELECT id FROM credentials WHERE kind = ?1 AND name = ?2 AND revoked_at IS NULL", params![n.kind.as_str(), name], |r| r.get(0))
        .optional()
        .map_err(db_err)?;
    if let Some(id) = live {
        return Err(Error::new(ErrorCode::Conflict, format!("credential {id} already uses the name '{name}'"))
            .fix(format!("pick another name, or POST /api/credentials/{id}/revoke first")));
    }
    let added = c
        .execute("INSERT OR IGNORE INTO agents(id, name, model, created_at, last_seen_at) VALUES (?1, ?1, NULL, ?2, ?2)", params![agent, ts])
        .map_err(db_err)?;
    let grant = |scope: &str, by: &str| {
        c.execute("INSERT OR IGNORE INTO permissions(agent_id, scope, granted_by, granted_at) VALUES (?1, ?2, ?3, ?4)", params![agent, scope, by, ts])
            .map_err(db_err)
    };
    match n.kind {
        Kind::Agent if added == 1 => DEFAULT_SCOPES.iter().try_for_each(|s| grant(s, "system").map(drop))?,
        Kind::Agent => {}
        Kind::ApiKey => {
            // The key's scopes are its agent's, also when a revoked key of that name had others.
            c.execute("DELETE FROM permissions WHERE agent_id = ?1", [&agent]).map_err(db_err)?;
            scopes.iter().try_for_each(|s| grant(s, HUMAN).map(drop))?;
        }
    }
    let mut random = [0u8; 32];
    rand::fill(&mut random);
    let secret = format!("{}{}", n.kind.marker(), hex(&random));
    // The marker is the same for every secret; the 8 chars after it tell keys apart.
    let prefix = &secret[..n.kind.marker().len() + 8];
    c.execute(
        "INSERT INTO credentials(kind, name, agent_id, secret_hash, prefix, rate_limit_per_min, created_at, expires_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![n.kind.as_str(), name, agent, hash(&secret), prefix, rate, ts, expires],
    )
    .map_err(db_err)?;
    let mut row = rows(c, Some(c.last_insert_rowid()))?.pop().ok_or_else(|| Error::internal("credential vanished"))?;
    row["secret"] = secret.into();
    row["note"] = "shown once: store it now; AgentSuite keeps only its sha256".into();
    Ok(row)
}

/// `{"credentials":[{id, kind, name, agent, prefix, scopes, rate_limit_per_min, created_at,
/// expires_at, last_used_at, revoked_at, status}]}`, newest first; `status` is `active`,
/// `expired` or `revoked`, `scopes` the agent's current grants. Never a secret or its hash.
pub fn list(c: &Connection) -> Result<Value> {
    Ok(json!({ "credentials": rows(c, None)? }))
}

fn rows(c: &Connection, id: Option<i64>) -> Result<Vec<Value>> {
    let mut st = c
        .prepare_cached(
            "SELECT id, kind, name, agent_id, prefix, rate_limit_per_min, created_at, expires_at, last_used_at, revoked_at,
                    CASE WHEN revoked_at IS NOT NULL THEN 'revoked' WHEN expires_at <= ?2 THEN 'expired' ELSE 'active' END,
                    (SELECT json_group_array(scope) FROM (SELECT scope FROM permissions WHERE agent_id = credentials.agent_id ORDER BY scope))
             FROM credentials WHERE ?1 IS NULL OR id = ?1 ORDER BY id DESC",
        )
        .map_err(db_err)?;
    let rows = st
        .query_map(params![id, now()], |r| {
            let scopes: String = r.get(11)?;
            Ok(json!({
                "id": r.get::<_, i64>(0)?,
                "kind": r.get::<_, String>(1)?,
                "name": r.get::<_, String>(2)?,
                "agent": r.get::<_, String>(3)?,
                "prefix": r.get::<_, String>(4)?,
                "scopes": serde_json::from_str::<Value>(&scopes).unwrap_or_default(),
                "rate_limit_per_min": r.get::<_, Option<i64>>(5)?,
                "created_at": r.get::<_, String>(6)?,
                "expires_at": r.get::<_, Option<String>>(7)?,
                "last_used_at": r.get::<_, Option<String>>(8)?,
                "revoked_at": r.get::<_, Option<String>>(9)?,
                "status": r.get::<_, String>(10)?,
            }))
        })
        .map_err(db_err)?;
    rows.collect::<rusqlite::Result<_>>().map_err(db_err)
}

/// Revokes credential `id` (`"3"`) at once: its row as in [`list`].
pub fn revoke(c: &Connection, id: &str) -> Result<Value> {
    let n: i64 = id.trim().parse().map_err(|_| Error::invalid(format!("'{id}' is not a credential id")).fix("GET /api/credentials lists their numeric ids"))?;
    let revoked: Option<Option<String>> =
        c.query_row("SELECT revoked_at FROM credentials WHERE id = ?1", [n], |r| r.get(0)).optional().map_err(db_err)?;
    match revoked {
        None => return Err(Error::not_found(format!("credential {n} not found")).fix("GET /api/credentials lists them")),
        Some(Some(at)) => return Err(Error::new(ErrorCode::Conflict, format!("credential {n} was already revoked at {at}")).fix("nothing to do")),
        Some(None) => {}
    }
    c.execute("UPDATE credentials SET revoked_at = ?2 WHERE id = ?1", params![n, now()]).map_err(db_err)?;
    rows(c, Some(n))?.pop().ok_or_else(|| Error::internal("credential vanished"))
}

/// The principal behind `secret` and whether its `last_used_at` is due (see [`touch`]), or `None`
/// when it is unknown, revoked or expired; callers answer all three alike. The lookup is by the
/// secret's sha256, so its timing depends only on that hash, never on how much of a real secret
/// a guess matches.
pub fn authenticate(c: &Connection, secret: &str) -> Result<Option<(Principal, bool)>> {
    if ![Kind::Agent, Kind::ApiKey].iter().any(|k| secret.starts_with(k.marker())) {
        return Ok(None);
    }
    let sent = hash(secret);
    let row: Option<(Principal, String, Option<String>, Option<String>)> = c
        .prepare_cached(
            "SELECT id, kind, agent_id, rate_limit_per_min, secret_hash, expires_at, last_used_at
             FROM credentials WHERE secret_hash = ?1 AND revoked_at IS NULL",
        )
        .and_then(|mut st| {
            st.query_row([&sent], |r| {
                let kind = if r.get::<_, String>(1)? == "api_key" { Kind::ApiKey } else { Kind::Agent };
                let p = Principal::Credential { id: r.get(0)?, kind, agent: r.get(2)?, rate_limit_per_min: r.get(3)? };
                Ok((p, r.get(4)?, r.get(5)?, r.get(6)?))
            })
            .optional()
        })
        .map_err(db_err)?;
    let Some((p, stored, expires, used)) = row else { return Ok(None) };
    if !bool::from(stored.as_bytes().ct_eq(sent.as_bytes())) || expires.is_some_and(|e| e <= now()) {
        return Ok(None);
    }
    let due = fmt_ts(chrono::Utc::now() - chrono::Duration::seconds(USED_EVERY_SECS));
    Ok(Some((p, used.is_none_or(|u| u <= due))))
}

/// Records that credential `id` was just used.
pub fn touch(c: &Connection, id: i64) -> Result<()> {
    c.execute("UPDATE credentials SET last_used_at = ?2 WHERE id = ?1", params![id, now()]).map(drop).map_err(db_err)
}

#[cfg(test)]
mod tests {
    use agentsuite_store::Store;

    use super::*;

    fn store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(&dir.path().join("brain.db")).unwrap();
        (dir, s)
    }

    fn new(kind: Kind) -> NewCredential {
        NewCredential { kind, agent: None, name: None, scopes: None, expires_at: None, rate_limit_per_min: None }
    }

    fn auth(s: &Store, secret: &str) -> Option<(Principal, bool)> {
        s.read(|c| authenticate(c, secret)).unwrap()
    }

    #[test]
    fn api_key_round_trip_and_revoke() {
        let (_d, s) = store();
        let n = NewCredential { name: Some("CI bot".into()), scopes: Some(vec!["brain:read".into(), "brain:read".into()]), ..new(Kind::ApiKey) };
        let row = s.write(|c| create(c, &n)).unwrap();
        let secret = row["secret"].as_str().unwrap().to_string();
        assert!(secret.starts_with("as_key_") && secret.len() == 7 + 64, "{secret}");
        assert_eq!(row["prefix"], &secret[..15]);
        assert_eq!(row["agent"], "key-ci-bot");
        assert_eq!(row["scopes"], json!(["brain:read"]));
        assert_eq!(row["rate_limit_per_min"], DEFAULT_KEY_RATE);
        assert_eq!(row["status"], "active");

        let (p, due) = auth(&s, &secret).unwrap();
        assert!(due, "never used yet");
        assert_eq!(p.bound_agent(), Some("key-ci-bot"));
        assert_eq!(p.rate_limit().map(|r| r.1), Some(DEFAULT_KEY_RATE));
        s.write(|c| touch(c, row["id"].as_i64().unwrap())).unwrap();
        assert!(!auth(&s, &secret).unwrap().1, "last_used_at is written at most once a minute");

        let listed = s.read(list).unwrap().to_string();
        assert!(!listed.contains(&secret) && !listed.contains(&hash(&secret)), "{listed}");

        let dup = s.write(|c| create(c, &n)).unwrap_err();
        assert_eq!(dup.code, ErrorCode::Conflict);
        let id = row["id"].to_string();
        assert_eq!(s.write(|c| revoke(c, &id)).unwrap()["status"], "revoked");
        assert!(auth(&s, &secret).is_none());
        assert_eq!(s.write(|c| revoke(c, &id)).unwrap_err().code, ErrorCode::Conflict);
        // A new key of that name may now be made, with other scopes.
        let n2 = NewCredential { scopes: Some(vec!["brain:write".into()]), ..n };
        assert_eq!(s.write(|c| create(c, &n2)).unwrap()["scopes"], json!(["brain:write"]));
    }

    #[test]
    fn agent_tokens_register_their_agent() {
        let (_d, s) = store();
        let n = NewCredential { agent: Some("Codex".into()), ..new(Kind::Agent) };
        let row = s.write(|c| create(c, &n)).unwrap();
        assert!(row["secret"].as_str().unwrap().starts_with("as_agt_"));
        assert_eq!((row["agent"].as_str(), row["name"].as_str()), (Some("codex"), Some("codex")));
        assert_eq!(row["scopes"], json!(["brain:read", "brain:write"]));
        assert!(row["rate_limit_per_min"].is_null());
        let (p, _) = auth(&s, row["secret"].as_str().unwrap()).unwrap();
        assert_eq!(p.rate_limit(), None);
        // A second token for the agent needs its own label.
        assert_eq!(s.write(|c| create(c, &n)).unwrap_err().code, ErrorCode::Conflict);
        s.write(|c| create(c, &NewCredential { name: Some("laptop".into()), ..n })).unwrap();
    }

    #[test]
    fn bad_requests_teach() {
        let (_d, s) = store();
        let cases = [
            new(Kind::Agent),
            NewCredential { agent: Some("human".into()), ..new(Kind::Agent) },
            NewCredential { agent: Some("a".into()), scopes: Some(vec![]), ..new(Kind::Agent) },
            NewCredential { name: Some("x".into()), ..new(Kind::ApiKey) },
            NewCredential { name: Some("x".into()), scopes: Some(vec!["brain:all".into()]), ..new(Kind::ApiKey) },
            NewCredential { name: Some("x".into()), agent: Some("a".into()), scopes: Some(vec!["brain:read".into()]), ..new(Kind::ApiKey) },
            NewCredential { name: Some("x".into()), scopes: Some(vec!["brain:read".into()]), expires_at: Some("2020-01-01".into()), ..new(Kind::ApiKey) },
            NewCredential { name: Some("x".into()), scopes: Some(vec!["brain:read".into()]), rate_limit_per_min: Some(0), ..new(Kind::ApiKey) },
        ];
        for n in cases {
            let e = s.write(|c| create(c, &n)).unwrap_err();
            assert_eq!(e.code, ErrorCode::InvalidInput, "{n:?}");
            assert!(e.fix.is_some(), "{n:?}");
        }
        assert_eq!(s.read(list).unwrap()["credentials"], json!([]), "nothing half-made");
    }

    #[test]
    fn unknown_and_expired_secrets_resolve_to_nothing() {
        let (_d, s) = store();
        let n = NewCredential { name: Some("x".into()), scopes: Some(vec!["brain:read".into()]), expires_at: Some("2999-01-01".into()), ..new(Kind::ApiKey) };
        let row = s.write(|c| create(c, &n)).unwrap();
        let secret = row["secret"].as_str().unwrap();
        assert!(auth(&s, secret).is_some());
        let near_miss = format!("{}{}", &secret[..secret.len() - 1], if secret.ends_with('0') { '1' } else { '0' });
        for bad in ["", "as_key_", "as_agt_00", "Bearer x", &near_miss, &secret.to_uppercase()] {
            assert!(auth(&s, bad).is_none(), "{bad}");
        }
        s.write(|c| c.execute("UPDATE credentials SET expires_at = '2020-01-01T00:00:00.000Z'", []).map(drop).map_err(db_err)).unwrap();
        assert!(auth(&s, secret).is_none());
        assert_eq!(s.read(list).unwrap()["credentials"][0]["status"], "expired");
    }
}
