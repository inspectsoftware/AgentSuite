//! Phase 1 performance targets (AGENTSUITE.md, Mission §9) at 100k memories:
//! cold start < 200 ms, brain_search p50 < 50 ms, idle RAM < 80 MB (hash embedder, right after
//! start and once the Markdown mirror holds all 100k notes; and after the bge model unloads,
//! when it is available). Informational: search p95, filtered search,
//! brain_remember, and hybrid search with the real bge model when it is cached or downloads
//! within 60 s.
//!
//! `cargo bench -p agentsuite-tests` prints a table and exits non-zero when a target is missed.
//! The 100k brain is built once by bulk SQL and cached in `<target>/agentsuite-bench/`; it is
//! rebuilt when the schema version or this generator changes.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use agentsuite_brain::{Brain, Config, Ctx, Reply, entity_embed_text, hash_embed, memory_embed_text};
use agentsuite_core::{fmt_ts, paths};
use agentsuite_store::{Store, db_err, rusqlite, vec_blob};
use agentsuite_tests::{bins, copy_dir, health, rss, spawn_daemon, wait_for_addr, write_config};
use rusqlite::params;
use serde_json::{Value, json};

const N: usize = 100_000;
/// Bump when the generated data changes, so the cached brain is rebuilt.
const DATA_VERSION: u32 = 2;

const WORDS: &str = "build deploy release cache index query latency throughput error retry timeout queue worker \
    schema migration rollback backup restore snapshot replica primary shard partition lock mutex thread async runtime \
    request response header token session cookie login logout password secret key certificate proxy gateway router \
    endpoint route handler middleware service client server daemon socket port host network packet stream buffer \
    file folder path config setting flag option default override environment variable container image volume mount \
    cluster node pod job cron schedule trigger event webhook payload signature checksum hash digest compress archive \
    upload download sync merge branch commit tag review approve reject comment issue ticket bug fix patch hotfix \
    feature test suite fixture mock stub benchmark profile trace log metric alert dashboard incident outage pager \
    oncall runbook postmortem customer invoice payment refund plan subscription trial upgrade downgrade quota limit \
    usage billing pricing discount coupon tax report export import csv json yaml toml parser lexer compiler linker \
    binary library crate package module plugin extension theme layout component widget button form input modal \
    table chart graph map search filter sort page cursor offset scroll render paint frame animation font color \
    accessibility keyboard shortcut mobile desktop browser tablet android ios windows linux macos kernel driver \
    memory disk cpu gpu battery power sleep wake boot startup shutdown crash panic leak race deadlock contention \
    slow fast stable flaky broken green red yellow blue staging production preview canary nightly weekly monthly \
    monday tuesday wednesday thursday friday morning evening team owner reviewer manager designer engineer analyst \
    vendor partner contract deadline milestone roadmap sprint backlog estimate priority risk blocker dependency";
const PROJECTS: [&str; 20] = [
    "webapp", "billing-service", "mobile-app", "data-pipeline", "docs-site", "infra", "search-api", "auth-service",
    "analytics", "admin-portal", "notifications", "payments-gateway", "design-system", "cli-tools", "ml-ranking",
    "support-desk", "marketing-site", "edge-cache", "inventory", "reporting",
];
const TOOLS: [&str; 20] = [
    "postgres", "redis", "kafka", "grafana", "prometheus", "terraform", "kubernetes", "docker", "nextest", "playwright",
    "sentry", "fly.io", "cloudflare", "github-actions", "pnpm", "cargo", "vite", "sqlite", "nginx", "stripe",
];
const PEOPLE: [&str; 20] = [
    "Dana Kim", "Ravi Patel", "Mia Novak", "Tom Berg", "Lena Ortiz", "Sam Okafor", "Ines Duarte", "Kai Tanaka",
    "Nora Lind", "Omar Haddad", "Priya Shah", "Leo Rossi", "Ada Byrne", "Jonas Weber", "Yuki Mori", "Eva Horvat",
    "Max Muller", "Zoe Chen", "Ali Demir", "Ruth Cohen",
];
const AGENTS: [&str; 6] = ["claude-code", "claude-desktop", "llama-local", "codex", "cursor", "human"];
const KINDS: [(&str, u32); 8] =
    [("fact", 40), ("decision", 15), ("lesson", 10), ("howto", 15), ("digest", 14), ("preference", 3), ("profile", 1), ("focus", 2)];

/// xorshift64*: deterministic data without a rand dependency.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    /// Uniform in [0, 1).
    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }

    /// Skewed towards the front of the list (popular entities, low importance).
    fn skewed(&mut self, n: usize) -> usize {
        let r = self.unit();
        ((r * r * n as f64) as usize).min(n - 1)
    }

    fn pick<'a>(&mut self, list: &[&'a str]) -> &'a str {
        list[self.below(list.len())]
    }

    /// One word of note text: 70% domain words, mildly skewed (the most common lands in ~15%
    /// of notes, like "deploy" in a devops brain); 30% long-tail tokens (names, identifiers,
    /// jargon) from ~30k syllable compounds, since real notes are full of rare words.
    fn word(&mut self, vocab: &[&str]) -> String {
        const SYL: [&str; 32] = [
            "ka", "lo", "mi", "ne", "ru", "ta", "vo", "shi", "dra", "pel", "quo", "sen", "tor", "val", "zen", "bri", "cor",
            "dex", "fin", "gal", "hux", "jor", "lum", "mar", "nox", "pra", "rin", "sol", "tem", "ul", "vex", "wyn",
        ];
        let r = self.unit();
        if self.below(10) < 7 {
            return vocab[((r.powf(1.3) * vocab.len() as f64) as usize).min(vocab.len() - 1)].to_string();
        }
        let i = (r * r * 30_000.0) as usize;
        format!("{}{}{}", SYL[i % 32], SYL[i / 32 % 32], if i >= 1024 { SYL[i / 1024 % 32] } else { "" })
    }

    fn words(&mut self, vocab: &[&str], n: usize) -> String {
        (0..n).map(|_| self.word(vocab)).collect::<Vec<_>>().join(" ")
    }
}

struct Memory {
    kind: &'static str,
    title: String,
    text: String,
    tags: Vec<String>,
}

fn memory(r: &mut Rng, vocab: &[&str], topics: &[&str]) -> Memory {
    let mut roll = r.below(100) as u32;
    let mut kind = "fact";
    for (k, w) in KINDS {
        if roll < w {
            kind = k;
            break;
        }
        roll -= w;
    }
    let (p, t) = (r.pick(&PROJECTS), r.pick(&TOOLS));
    let (n1, n2) = (8 + r.below(14), 6 + r.below(20));
    let (s1, s2) = (r.words(vocab, n1), r.words(vocab, n2));
    let text = match kind {
        "decision" => format!("We decided to move {p} to {t} because {s1}. Revisit if {s2}."),
        "lesson" => format!("Lesson from {p}: {s1}. Next time check {t} first: {s2}."),
        "howto" => format!("To {} {p}: run `{} {}` then {s1}. If it fails, {s2}.", r.pick(&["deploy", "test", "release", "debug", "migrate"]), t, r.pick(vocab)),
        "digest" => format!("Session digest: {} worked on {p}. Searches: {s1}. Changes: remembered notes about {t} and {s2}.", r.pick(&AGENTS)),
        "preference" | "profile" | "focus" => format!("The user {} {s1} when working on {p}.", r.pick(&["prefers", "wants", "is focused on", "usually asks for"])),
        _ => format!("{p} uses {t} for {}: {s1}. {s2}.", r.pick(topics)),
    };
    let first = text.split(". ").next().unwrap_or(&text);
    let title: String = first.chars().take(80).collect();
    let tags = (0..r.below(4)).map(|_| r.pick(topics).to_string()).collect();
    Memory { kind, title, text, tags }
}

/// Builds the 100k brain in `home` with bulk inserts in one transaction: 200 entities and their
/// links, 2,000 ended sessions, 100k memories over two years with vectors and timeline events.
fn build(home: &Path) {
    let t = Instant::now();
    let (vocab, topics) = vocab();
    let brain = Brain::open(home, Config { embedding_model: "hash".into(), ..Config::default() }).unwrap();
    let start = chrono::Utc::now() - chrono::Duration::days(730);
    let ts = |i: usize| fmt_ts(start + chrono::Duration::seconds((i as i64) * 730 * 86_400 / N as i64));
    let mut r = Rng(0x5EED_0001);
    brain
        .store()
        .write(|tx| {
            let t0 = ts(0);
            for a in AGENTS.iter().filter(|a| **a != "human") {
                tx.execute("INSERT INTO agents(id, name, model, created_at, last_seen_at) VALUES (?1, ?1, 'bench', ?2, ?2)", params![a, t0]).map_err(db_err)?;
                for scope in ["brain:read", "brain:write"] {
                    tx.execute("INSERT INTO permissions VALUES (?1, ?2, 'system', ?3)", params![a, scope, t0]).map_err(db_err)?;
                }
            }
            let mut ent = tx.prepare("INSERT INTO entities(kind, name, summary, status, importance, created_by, created_at, updated_by, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, 'claude-code', ?6, 'claude-code', ?6)").map_err(db_err)?;
            let mut evec = tx.prepare("INSERT INTO entity_vec(rowid, embedding) VALUES (?1, ?2)").map_err(db_err)?;
            let mut topic_names: Vec<String> = Vec::new();
            while topic_names.len() < 140 {
                let name = format!("{} {}", r.pick(&topics), r.pick(&vocab));
                if !topic_names.contains(&name) {
                    topic_names.push(name);
                }
            }
            let groups: [(&str, Vec<String>); 4] = [
                ("project", PROJECTS.iter().map(|s| s.to_string()).collect()),
                ("tool", TOOLS.iter().map(|s| s.to_string()).collect()),
                ("person", PEOPLE.iter().map(|s| s.to_string()).collect()),
                ("topic", topic_names),
            ];
            let mut entity_ids = Vec::new();
            for (kind, names) in &groups {
                for name in names {
                    let n = 10 + r.below(20);
                    let summary = format!("{name}: {}", r.words(&vocab, n));
                    let status = (*kind == "project").then(|| r.words(&vocab, 4));
                    ent.execute(params![kind, name, summary, status, 1 + r.below(5) as i64, t0]).map_err(db_err)?;
                    let id = tx.last_insert_rowid();
                    evec.execute(params![id, vec_blob(&hash_embed(&entity_embed_text(name, &summary)))]).map_err(db_err)?;
                    entity_ids.push(id);
                }
            }
            for _ in 0..400 {
                let (a, b) = (entity_ids[r.below(entity_ids.len())], entity_ids[r.below(entity_ids.len())]);
                if a == b {
                    continue;
                }
                let rel = r.pick(&["relates_to", "depends_on", "part_of", "authored_by"]);
                tx.execute("INSERT OR IGNORE INTO links(src, dst, rel, created_by, created_at, updated_at) VALUES (?1, ?2, ?3, 'claude-code', ?4, ?4)", params![format!("e{a}"), format!("e{b}"), rel, t0]).map_err(db_err)?;
            }
            let mut sess = tx.prepare("INSERT INTO sessions(agent_id, model, purpose, started_at, last_seen_at, ended_at, end_kind, summary, next) VALUES (?1, 'bench', ?2, ?3, ?4, ?4, 'explicit', ?5, ?6)").map_err(db_err)?;
            let mut mem = tx.prepare("INSERT INTO memories(kind, title, text, tags, importance, entity_id, created_by, session_id, created_at, updated_by, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?7, ?10)").map_err(db_err)?;
            let mut mvec = tx.prepare("INSERT INTO memory_vec(rowid, embedding) VALUES (?1, ?2)").map_err(db_err)?;
            let mut ev = tx.prepare("INSERT INTO events(ts, type, agent_id, session_id, item_id, entity_id, summary) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)").map_err(db_err)?;
            let per_session = N / 2000;
            let (mut sid, mut agent) = (0i64, "claude-code");
            for i in 0..N {
                if i % per_session == 0 {
                    agent = AGENTS[r.below(AGENTS.len() - 1)];
                    let (begin, end) = (ts(i), ts((i + per_session - 1).min(N - 1)));
                    let next = json!([format!("Follow up on {}", r.words(&vocab, 5))]).to_string();
                    sess.execute(params![agent, r.words(&vocab, 5), begin, end, r.words(&vocab, 12), next]).map_err(db_err)?;
                    sid = tx.last_insert_rowid();
                    ev.execute(params![begin, "session.started", agent, sid, format!("s{sid}"), None::<i64>, format!("started s{sid}")]).map_err(db_err)?;
                }
                let m = memory(&mut r, &vocab, &topics);
                let entity = (r.below(10) < 7).then(|| entity_ids[r.skewed(entity_ids.len())]);
                let (created, updated) = (ts(i), ts((i + r.below(3000)).min(N - 1)));
                let tags = Value::from(m.tags.clone()).to_string();
                mem.execute(params![m.kind, m.title, m.text, tags, 1 + r.skewed(5) as i64, entity, agent, sid, created, updated]).map_err(db_err)?;
                let id = tx.last_insert_rowid();
                mvec.execute(params![id, vec_blob(&hash_embed(&memory_embed_text(&m.title, &m.text, &m.tags)))]).map_err(db_err)?;
                let (ty, verb) = if m.kind == "decision" { ("decision.made", "decided") } else { ("memory.created", "remembered") };
                let title: String = m.title.chars().take(60).collect();
                ev.execute(params![created, ty, agent, sid, format!("m{id}"), entity, format!("{verb} m{id} \"{title}\" ({})", m.kind)]).map_err(db_err)?;
                if i % per_session == per_session - 1 {
                    ev.execute(params![created, "session.ended", agent, sid, format!("s{sid}"), None::<i64>, format!("ended s{sid}")]).map_err(db_err)?;
                }
            }
            Ok(())
        })
        .unwrap();
    drop(brain);
    write_config(home, "hash");
    eprintln!("built the {N}-memory brain in {:.1} s", t.elapsed().as_secs_f64());
}

/// The bench vocabulary and the subset used as topics and tags.
fn vocab() -> (Vec<&'static str>, Vec<&'static str>) {
    let vocab: Vec<&str> = WORDS.split_whitespace().collect();
    let topics = vocab.iter().step_by(7).copied().collect();
    (vocab, topics)
}

fn schema_version(db: &Path) -> i64 {
    let c = rusqlite::Connection::open(db).unwrap();
    c.pragma_query_value(None, "user_version", |r| r.get(0)).unwrap()
}

/// The cached 100k home, rebuilt when the schema or the generator changed.
fn cached_brain(dir: &Path) -> PathBuf {
    let fresh = tempfile::tempdir().unwrap();
    drop(Store::open(&fresh.path().join("brain.db")).unwrap());
    let stamp = format!("schema={} data={DATA_VERSION} n={N}", schema_version(&fresh.path().join("brain.db")));
    let home = dir.join("brain-100k");
    if std::fs::read_to_string(dir.join("stamp")).ok().as_deref() != Some(stamp.as_str()) {
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        build(&home);
        std::fs::write(dir.join("stamp"), &stamp).unwrap();
    }
    home
}

/// A copy of the cached home in steady state: today's snapshot and the last week's digests are
/// already done, as for a daemon that has been running (a first start of the day also writes a
/// `VACUUM INTO` snapshot in the background).
fn copy_home(src: &Path, dst: &Path) {
    let _ = std::fs::remove_dir_all(dst);
    std::fs::create_dir_all(paths::snapshots(dst)).unwrap();
    for f in ["brain.db", "config.toml"] {
        std::fs::copy(src.join(f), dst.join(f)).unwrap();
    }
    let today = chrono::Utc::now().date_naive();
    std::fs::write(paths::snapshots(dst).join(format!("brain-{today}.db")), b"").unwrap();
    let c = rusqlite::Connection::open(paths::db(dst)).unwrap();
    for back in 1..=7 {
        c.execute("INSERT OR REPLACE INTO meta(key, value) VALUES (?1, 'bench')", [format!("digest:{}", today - chrono::Duration::days(back))]).unwrap();
    }
}

fn pct(sorted: &[Duration], p: usize) -> Duration {
    sorted[(sorted.len() * p / 100).min(sorted.len() - 1)]
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// 200 varied queries: questions, keyword pairs, names, tools and topics.
fn queries(n: usize) -> Vec<String> {
    let (vocab, _) = vocab();
    let mut r = Rng(0xC0FFEE);
    (0..n)
        .map(|i| match i % 5 {
            0 => format!("how do we {} {}", r.pick(&["deploy", "test", "release", "debug", "migrate"]), r.pick(&PROJECTS)),
            1 => format!("{} {}", r.pick(&TOOLS), r.words(&vocab, 2)),
            2 => format!("why did we choose {} for {}", r.pick(&TOOLS), r.pick(&PROJECTS)),
            3 => format!("{} {}", r.pick(&PEOPLE), r.words(&vocab, 1)),
            _ => {
                let n = 2 + r.below(4);
                r.words(&vocab, n)
            }
        })
        .collect()
}

/// Runs each query through `Brain::call` and returns the sorted latencies.
fn time_searches(b: &Brain, ctx: &mut Ctx, qs: &[String], extra: Value, mode: &str) -> Vec<Duration> {
    let mut times: Vec<Duration> = qs
        .iter()
        .map(|q| {
            let mut args = json!({"query": q});
            args.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            let t = Instant::now();
            let r = b.call(ctx, "brain_search", args).unwrap_or_else(|e| panic!("search {q:?}: {e}"));
            let took = t.elapsed();
            let Reply::Json(v) = r else { panic!("search reply is not JSON") };
            assert_eq!(v["mode"], mode, "{v}");
            took
        })
        .collect();
    times.sort();
    times
}

struct Row {
    what: String,
    value: String,
    limit: Option<String>,
    pass: Option<bool>,
}

fn row(what: &str, value: String) -> Row {
    Row { what: what.into(), value, limit: None, pass: None }
}

fn target(what: &str, got_ms: f64, unit: &str, limit: f64) -> Row {
    Row { what: what.into(), value: format!("{got_ms:.1} {unit}"), limit: Some(format!("< {limit} {unit}")), pass: Some(got_ms < limit) }
}

fn main() -> ExitCode {
    if let Some(models) = std::env::var_os(EMBED_ONLY) {
        embed_only(Path::new(&models));
        return ExitCode::SUCCESS;
    }
    let release = bins(true);
    let exe = std::env::current_exe().unwrap();
    let dir = exe.ancestors().nth(3).unwrap().join("agentsuite-bench");
    std::fs::create_dir_all(&dir).unwrap();
    let base = cached_brain(&dir);
    let mut rows = Vec::new();

    // (a) cold start and (c) idle RAM: the release daemon on a copy of the 100k home.
    let home = dir.join("daemon-home");
    copy_home(&base, &home);
    let mut starts = Vec::new();
    let mut ready = Vec::new();
    for _ in 0..5 {
        let _ = std::fs::remove_file(home.join("daemon.addr"));
        let t = Instant::now();
        let mut child = spawn_daemon(&release.daemon, &home);
        let addr = wait_for_addr(&home, Duration::from_secs(30), || assert!(child.try_wait().unwrap().is_none(), "agentsuited exited"));
        while health(&addr).is_none() {
            std::thread::sleep(Duration::from_millis(1));
        }
        starts.push(t.elapsed());
        let _ = child.kill();
        let _ = child.wait();
        let log = std::fs::read_to_string(home.join("daemon.log")).unwrap_or_default();
        if let Some(v) = log.split("startup: ready in ").nth(1).and_then(|s| s.split(" ms").next()).and_then(|s| s.parse::<f64>().ok()) {
            ready.push(v);
        }
    }
    starts.sort();
    rows.push(target("cold start: spawn -> /health (median of 5)", ms(starts[2]), "ms", 200.0));
    ready.sort_by(f64::total_cmp);
    if let Some(r) = ready.get(ready.len() / 2) {
        rows.push(row("  in-process 'startup: ready in' (median)", format!("{r:.1} ms")));
    }

    let _ = std::fs::remove_file(home.join("daemon.addr"));
    let mut child = spawn_daemon(&release.daemon, &home);
    let addr = wait_for_addr(&home, Duration::from_secs(30), || {});
    assert!(health(&addr).is_some(), "/health answers");
    std::thread::sleep(Duration::from_secs(3));
    let idle = rss(child.id()) as f64 / 1_048_576.0;
    let _ = child.kill();
    let _ = child.wait();
    rows.push(target("idle RAM: RSS after start + 3 s (hash embedder)", idle, "MB", 80.0));
    let (built, idle) = mirrored(&home, &release.daemon);
    rows.push(row("first start: the mirror writes 100k notes", format!("{built:.0} s")));
    rows.push(target("idle RAM: restart with 100k notes mirrored, settled (hash)", idle, "MB", 80.0));

    // (b) brain_search and (d) brain_remember through Brain::call, hash embedder.
    let home = dir.join("search-home");
    copy_home(&base, &home);
    let b = Brain::open(&home, Config { embedding_model: "hash".into(), writes_per_minute: u32::MAX, ..Config::default() }).unwrap();
    let mut ctx = Ctx::new(Some("bench/1".into()));
    b.call(&mut ctx, "session_start", json!({"agent_name": "bench", "model": "bench"})).unwrap();
    let t = Instant::now();
    b.call(&mut ctx, "brain_search", json!({"query": "warm up the vector index"})).unwrap();
    rows.push(row("first search (builds the in-RAM vector index)", format!("{:.0} ms", ms(t.elapsed()))));
    let qs = queries(200);
    let plain = time_searches(&b, &mut ctx, &qs, json!({}), "hybrid");
    rows.push(target("brain_search p50 (200 queries, hash, hybrid)", ms(pct(&plain, 50)), "ms", 50.0));
    rows.push(row("brain_search p95", format!("{:.1} ms", ms(pct(&plain, 95)))));
    let kinds = time_searches(&b, &mut ctx, &qs[..100], json!({"kinds": ["decision", "howto"]}), "hybrid");
    rows.push(row("brain_search p50 with kinds filter", format!("{:.1} ms", ms(pct(&kinds, 50)))));
    let tagged = time_searches(&b, &mut ctx, &qs[..100], json!({"tags": [vocab().1[0]]}), "hybrid");
    rows.push(row("brain_search p50 with a tag filter (~3% of rows)", format!("{:.1} ms", ms(pct(&tagged, 50)))));
    let notes = queries(300);
    let mut writes: Vec<Duration> = (0..100)
        .map(|i| {
            let text = format!("Bench note {i}: {}", notes[200 + i]);
            let t = Instant::now();
            b.call(&mut ctx, "brain_remember", json!({"text": text, "tags": ["bench"]})).unwrap();
            t.elapsed()
        })
        .collect();
    writes.sort();
    rows.push(row("brain_remember p50 (dedupe check, vector, events, audit)", format!("{:.1} ms", ms(pct(&writes, 50)))));
    drop(b);

    rows.extend(bge(&base, &dir, &qs));
    rows.extend(bge_idle_ram(&dir.join("daemon-home"), &dir, &release.daemon));

    println!("\nAgentSuite perf at {N} memories (release)\n");
    println!("{:<58} {:>12} {:>10}  ok", "measure", "result", "target");
    let mut failed = false;
    for r in &rows {
        let ok = match r.pass {
            Some(true) => "yes",
            Some(false) => {
                failed = true;
                "NO"
            }
            None => "",
        };
        println!("{:<58} {:>12} {:>10}  {ok}", r.what, r.value, r.limit.as_deref().unwrap_or(""));
    }
    if failed {
        eprintln!("\nperformance target missed");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

/// Informational: hybrid search with the real bge-small model. Its query embeddings run against
/// the bench's hash vectors (same dimensions, so latency is real; relevance is not measured).
/// Uses a model cached in `AGENTSUITE_BENCH_MODELS`, `<target>/agentsuite-bench/models` or the
/// user's AgentSuite home, else tries to download it within 60 s.
fn bge(base: &Path, dir: &Path, qs: &[String]) -> Vec<Row> {
    let cache = dir.join("models");
    let home = dir.join("bge-home");
    copy_home(base, &home);
    let found = [std::env::var_os("AGENTSUITE_BENCH_MODELS").map(PathBuf::from), Some(cache.clone()), Some(paths::models(&paths::home()))]
        .into_iter()
        .flatten()
        .find(|d| std::fs::read_dir(d).is_ok_and(|mut e| e.next().is_some()));
    if let Some(src) = &found {
        copy_dir(src, &paths::models(&home));
    }
    rusqlite::Connection::open(paths::db(&home))
        .unwrap()
        .execute("UPDATE meta SET value = 'bge-small-en-v1.5:384' WHERE key = 'embed_model'", [])
        .unwrap();
    let b = Brain::open(&home, Config { embedding_model: "bge-small-en-v1.5".into(), ..Config::default() }).unwrap();
    b.start_background();
    let until = Instant::now() + Duration::from_secs(60);
    while b.status()["embedder"] == "loading" && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(100));
    }
    let state = b.status()["embedder"].as_str().unwrap_or_default().to_string();
    if state != "ready" {
        return vec![row("hybrid search with bge-small (informational)", format!("skipped: {}", state.chars().take(40).collect::<String>()))];
    }
    // bge_idle_ram reads the model from the cache only.
    if found.as_ref() != Some(&cache) {
        copy_dir(&paths::models(&home), &cache);
    }
    let mut ctx = Ctx::new(None);
    b.call(&mut ctx, "session_start", json!({"agent_name": "bench", "model": "bench"})).unwrap();
    b.call(&mut ctx, "brain_search", json!({"query": "warm up"})).unwrap();
    let hybrid = time_searches(&b, &mut ctx, qs, json!({}), "hybrid");
    drop(b);
    // ONNX Runtime allows one environment per process and the brain holds it, so the bare
    // embedding is timed in a child run of this bench.
    let out = std::process::Command::new(std::env::current_exe().unwrap()).env(EMBED_ONLY, paths::models(&home)).output().unwrap();
    let embed = String::from_utf8_lossy(&out.stdout).trim().to_string();
    vec![
        row("hybrid search p50 with bge-small (informational)", format!("{:.1} ms", ms(pct(&hybrid, 50)))),
        row("hybrid search p95 with bge-small", format!("{:.1} ms", ms(pct(&hybrid, 95)))),
        row("bge-small query embedding p50", if out.status.success() { format!("{embed} ms") } else { "failed".into() }),
    ]
}

/// Idle RSS (MB) of the daemon on `home` once its Markdown mirror holds every note: a first
/// start writes them all (seconds until its marker appears are returned too), and a restart
/// reads them back and keeps what was written for the daemon's life. Taken once settled.
fn mirrored(home: &Path, daemon: &Path) -> (f64, f64) {
    let marker = paths::notes(home).join(".agentsuite-mirror.json");
    let _ = std::fs::remove_file(home.join("daemon.addr"));
    let t = Instant::now();
    let mut child = spawn_daemon(daemon, home);
    wait_for_addr(home, Duration::from_secs(30), || {});
    while !marker.exists() {
        assert!(t.elapsed() < Duration::from_secs(900), "the mirror wrote no marker in 15 min");
        std::thread::sleep(Duration::from_millis(500));
    }
    let built = t.elapsed().as_secs_f64();
    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_file(home.join("daemon.addr"));
    let mut child = spawn_daemon(daemon, home);
    wait_for_addr(home, Duration::from_secs(30), || {});
    let idle = settled_rss(child.id());
    let _ = child.kill();
    let _ = child.wait();
    (built, idle)
}

/// RSS (MB) of `pid` once it has stayed within 1 MB for 30 s (at most 5 min): the mirror's
/// read-back at start runs for tens of seconds at 100k notes and pauses on plateaus of 10 s or
/// more before it frees its caches, which a shorter window took for idle.
fn settled_rss(pid: u32) -> f64 {
    let until = Instant::now() + Duration::from_secs(300);
    let mut seen: Vec<f64> = Vec::new();
    loop {
        std::thread::sleep(Duration::from_secs(2));
        seen.push(rss(pid) as f64 / 1_048_576.0);
        let last = seen[seen.len() - 1];
        if seen.len() >= 16 && seen[seen.len() - 16..].iter().all(|v| (v - last).abs() < 1.0) || Instant::now() > until {
            return last;
        }
    }
}

/// The idle-RAM target with the default embedder, on `home` with its mirror built (see
/// [`mirrored`]): the release daemon loads bge-small (and the vector index) while the mirror
/// reads its notes back, unloads both after `idle_unload_secs = 1` (checked every 30 s), and its
/// RSS is taken once settled. Needs the model cached by [`bge`].
fn bge_idle_ram(home: &Path, dir: &Path, daemon: &Path) -> Vec<Row> {
    let cache = dir.join("models");
    if !cache.is_dir() {
        return vec![row("idle RAM after bge-small unload", "skipped: no model".into())];
    }
    copy_dir(&cache, &paths::models(home));
    rusqlite::Connection::open(paths::db(home))
        .unwrap()
        .execute("UPDATE meta SET value = 'bge-small-en-v1.5:384' WHERE key = 'embed_model'", [])
        .unwrap();
    let cfg = "[server]\nbind = \"127.0.0.1:0\"\n[embedding]\nmodel = \"bge-small-en-v1.5\"\nidle_unload_secs = 1\n";
    std::fs::write(paths::config(home), cfg).unwrap();
    let _ = std::fs::remove_file(home.join("daemon.addr"));
    let mut child = spawn_daemon(daemon, home);
    let addr = wait_for_addr(home, Duration::from_secs(30), || {});
    let (mut loaded, mut state) = (0.0f64, String::new());
    let until = Instant::now() + Duration::from_secs(90);
    while state != "unloaded" && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(250));
        state = health(&addr).and_then(|h| h["embedder"].as_str().map(String::from)).unwrap_or_default();
        if state == "ready" {
            loaded = loaded.max(rss(child.id()) as f64 / 1_048_576.0);
        }
    }
    let idle = settled_rss(child.id());
    let _ = child.kill();
    let _ = child.wait();
    if state != "unloaded" {
        return vec![row("idle RAM after bge-small unload", format!("skipped: {}", state.chars().take(40).collect::<String>()))];
    }
    vec![
        row("RSS with bge-small and the vector index loaded", format!("{loaded:.1} MB")),
        target("idle RAM: bge-small unloaded, 100k notes mirrored, settled", idle, "MB", 80.0),
    ]
}

/// Set (to a models dir) in the child that times bare bge-small query embeddings.
const EMBED_ONLY: &str = "AGENTSUITE_BENCH_EMBED_ONLY";

/// Prints the p50 in ms of embedding the bench queries one by one.
fn embed_only(models: &Path) {
    let opts = fastembed::TextInitOptions::new(fastembed::EmbeddingModel::BGESmallENV15Q).with_cache_dir(models.to_path_buf());
    let mut m = fastembed::TextEmbedding::try_new(opts).unwrap();
    let mut times: Vec<Duration> = queries(200)
        .iter()
        .map(|q| {
            let t = Instant::now();
            m.embed(std::slice::from_ref(q), None).unwrap();
            t.elapsed()
        })
        .collect();
    times.sort();
    println!("{:.1}", ms(pct(&times, 50)));
}
