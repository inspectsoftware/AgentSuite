# Phase 5 contract: connectors and polish

Spec: ATOMA.md "Connectors (phase 5)", "Remote mode", "Security and permissions", Phase 5 and
"Definition of done". Every connector is its own scope the human grants per agent; nothing a
connector returns is trusted.

## Connectors (`crates/connectors`, tool `connector`)

One tool, so the MCP surface stays small: `connector({name, action, ...})`. Without `name` it
lists the connectors, whether this agent holds each scope, and whether each is ready here.
REST: `GET /v1/connectors` (the list) and `POST /v1/connectors/{connector}` (an action).

| Connector | Scope | Actions | Source |
| --- | --- | --- | --- |
| `calendar` | `connector:calendar` | `events` (from, to, query, limit) | ICS files and `https://`/`webcal://` URLs in `[connectors] calendars`; recurring events expanded (RRULE, EXDATE) |
| `browser` | `connector:browser` | `bookmarks` (query), `history` (query, since) | Chrome, Edge, Brave, Chromium and Firefox profiles found on this computer (or `[connectors] browser_profiles`); read-only copies, never the live files |
| `clipboard` | `connector:clipboard` | `read`, `write` (text) | the OS clipboard, text only |
| `terminal` | `connector:terminal` | `run` (cmd, cwd, timeout_secs) | PowerShell on Windows, `sh -c` elsewhere; **every command needs the human's approval** (kind `terminal`, single use) |
| `git` | `connector:git` | `repos`, `status`, `log`, `diff`, `show` | the repos in `[connectors] git_repos`; read-only, no hooks, pagers, external diffs or textconv |

- A missing scope files a `scope` approval, as for every scope.
- `terminal`: the first call of a command files a `terminal` approval showing the command, its
  folder and the agent; the human approves it in the app; the agent's retry of the same call runs
  it once (`used_at` set). Output: exit code, the first 1 KB and last 3 KB, total bytes.
- Every text from outside (event titles, page titles, URLs, clipboard, command output, commit
  messages, diffs) comes back wrapped as untrusted data. Replies stay small (defaults: 10-20
  items, diffs cut at 6,000 chars with `truncated`).
- The app's Settings > Connectors: calendars and git repos (add, remove), browsers found, which
  agents hold each connector scope.

## Remote mode (`[remote]`)

Off by default. When the human turns it on (Settings > Remote access, or `config.toml`):

- A second listener at an explicit `bind` (e.g. `0.0.0.0:7879`), TLS only: the human's
  `cert`/`key` (PEM), or a self-signed certificate generated once into `<home>/tls/` for
  `hostnames` (default: this computer's name, `localhost`, its IP addresses). Its SHA-256
  fingerprint is shown in the app so clients can pin it.
- It serves `/mcp`, `/v1`, `/health` and the API docs only, to agent tokens and API keys only:
  `daemon.token` and the app's `/api` never leave loopback. Origin headers are refused as on
  loopback; Host must be one of the certificate's names.
- The loopback listener is unchanged.

## Installers and autostart

- Windows: the Inno Setup installer (Phase 1-4), unchanged.
- macOS: `.dmg` with `Atoma.app` (daemon and shim beside the app binary, the CLI in
  `Resources/cli/`); Linux: `.deb` and `.AppImage`. Built by `scripts/build-installer.sh` and
  the `release` workflow on each OS.
- Start at sign-in from Settings on every OS: Windows HKCU Run key, macOS a LaunchAgent
  (`~/Library/LaunchAgents/com.inspectsoftware.atoma.plist`), Linux an XDG autostart entry
  (`~/.config/autostart/atoma.desktop`).

## Done checks

- An agent reads calendar events, bookmarks and history, the clipboard and git logs once the
  human grants each scope; a terminal command runs only after its own approval, once.
- An agent token connects over TLS to the remote listener; `daemon.token` and `/api` are
  refused there; the loopback listener behaves as before.
- Autostart round trip on each OS (temp dirs in tests); installers built by CI.
- Definition of done: `cargo test`, `pnpm test`, benchmarks in CI on three OSes; TOOLS.md,
  ARCHITECTURE.md and DECISIONS.md current; `docs/AGENT_FEEDBACK.md` written from a real task
  and its top three items fixed.

## As built (2026-11-06)

Everything above exists; where the code chose or differs (reasons in DECISIONS.md, "Phase 5"):

- `connector` replies put what was read in `data` as one line per item (not JSON objects), and
  meta outside it. `git status` lists 20 files by default (`limit`); `diff` and `show` page
  their patch by `offset` (`next_offset`, and a `note` with the exact call that reads on).
- The terminal's first command needs one approval, not two: without `connector:terminal` the
  command's approval carries `details.grants` and approving it grants the scope. Every other
  connector goes through the usual scope gate; the approval's reason names the connector and
  action (`connector git status needs it`).
- `connector` is a read for the write limit and the nudge. Calendar feeds are cached 5 minutes;
  TZIDs chrono-tz does not know read as local time. Safari is not read.
- Remote mode: `bind` may be loopback (SSH tunnels, a local reverse proxy, tests), never the
  local listener's own port. Its `/health` answers service and version only. The CLI takes
  `--ca FILE` (`ATOMA_CA`) to trust the self-signed certificate.
- `POST /api/approvals/{id}/approve|deny` take an empty body with any Content-Type (PowerShell).
- Installers: `scripts/build-installer.sh` and the Installers workflow (every push to `main`,
  every pull request, every tag; each installer installed and smoke-tested) build `.dmg`, `.deb` and
  `.AppImage` with the Tauri bundler (overlay `tauri.bundle.conf.json`); none was built on the
  Windows machine this was written on (no macOS or Linux, no Inno Setup there), so the first
  Installers run is their first build. The desktop CI job now runs on all three OSes.

Done checks (Windows 10, debug builds, temp homes):

| Check | Result |
| --- | --- |
| Each connector behind its scope; wrapped data; terminal approved once per command | `crates/brain/tests/connectors.rs` 3 tests: scope requests filed on first use, typos never file one, a calendar title cannot close the untrusted block, one approval for the first terminal command (and the scope with it), a spent approval and another folder ask again, a denial holds. `crates/connectors` 7 tests: RRULE with EXDATE and an override, Berlin time, folded lines, all-day ranges; Chrome and Firefox (WAL left open) bookmarks and history from copies with literal `%`/`_`; a real git repo (status, log with grep, diff paging through a 1,000-line patch, show, options refused as revisions); PowerShell exit code, output and a timeout killing the tree |
| Remote over TLS for agent credentials only; loopback unchanged | `crates/daemon/tests/remote.rs`: self-signed certificate made, an API key writes and searches over `/v1` and initializes `/mcp` over TLS; `daemon.token` 403; `/api/*` and `/shutdown` absent; wrong Host and any Origin 403; minimal `/health`; plain HTTP to the TLS port gets nothing; an untrusting client refuses the certificate; the loopback `/health` still answers |
| Autostart round trip | `apps/desktop/src-tauri` tests on Windows (HKCU test key); the LaunchAgent and XDG entry contents (quoting) on every OS; the file round trip in `ATOMA_AUTOSTART_DIR` on macOS and Linux CI |
| Agent feedback | `docs/AGENT_FEEDBACK.md`: one real session over MCP; the top three items and two smaller ones fixed, with tests |
