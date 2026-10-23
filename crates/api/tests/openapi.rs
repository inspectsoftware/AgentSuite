//! `docs/openapi.json` is the committed description of `/v1`. This test fails when the generated
//! spec differs from it. `UPDATE_OPENAPI=1 cargo test -p agentsuite-api --test openapi` rewrites
//! it, but only when CHANGELOG.md has an entry for the current version: no API change without a
//! version note.

use std::path::Path;

use serde_json::Value;

#[test]
fn committed_openapi_matches_the_routes() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let file = root.join("docs/openapi.json");
    let generated = serde_json::to_value(agentsuite_api::openapi()).unwrap();
    // Compared as JSON, so a checkout's line endings do not matter.
    let committed: Option<Value> = std::fs::read_to_string(&file).ok().and_then(|s| serde_json::from_str(&s).ok());
    if committed.as_ref() == Some(&generated) {
        return;
    }
    let version = env!("CARGO_PKG_VERSION");
    let update = "UPDATE_OPENAPI=1 cargo test -p agentsuite-api --test openapi";
    if std::env::var_os("UPDATE_OPENAPI").is_none() {
        panic!("docs/openapi.json differs from the /v1 routes. If the API change is meant: note it in CHANGELOG.md under ## {version}, then {update}");
    }
    let changelog = std::fs::read_to_string(root.join("CHANGELOG.md")).unwrap_or_default();
    let noted = changelog.lines().filter_map(|l| l.strip_prefix("## ")).any(|h| h.trim_start_matches('[').starts_with(version));
    assert!(noted, "CHANGELOG.md has no entry for {version}: add '## {version}' saying what changed in the API, then {update}");
    std::fs::write(&file, agentsuite_api::openapi().to_pretty_json().unwrap() + "\n").unwrap();
}
