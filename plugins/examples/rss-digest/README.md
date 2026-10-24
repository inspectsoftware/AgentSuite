# rss-digest (JavaScript)

Fetches an RSS or Atom feed and digests its newest items (title, link, date), and can save the
digest to the brain. It declares **`http-fetch`** (its manifest's `http_allow` lists the domains
it may reach — the human sees and approves them) and **`brain-remember`**. Pass `xml` instead of
`url` to digest a feed you already have, with no fetch at all.

```jsonc
plugin_rss_digest({"url":"https://hnrss.org/frontpage","limit":5,"remember":true})
// {"feed":"Hacker News: Front Page","count":5,"items":[{"title":"...","link":"...","date":"..."}],"memory":"m42"}
```

- `url`: the feed (https), or
- `xml`: the feed's text directly.
- `limit` (default 10, max 50): items to keep.
- `remember` (default false): save the digest as a memory (stored untrusted, tagged `rss`).

`http_allow` in [`plugin.json`](plugin.json) lists `hnrss.org`, `feeds.bbci.co.uk` and
`github.com`; edit it (and re-install) to add your own feeds — `http-fetch` never reaches a host
off the list, and never this computer or a private network whatever the list says.

## Build and install

`node plugins/examples/install.mjs rss-digest`, then approve it in the app. It builds with `jco`
(`componentize-js`), in a container when Docker/Podman is running, else from the local toolchain
or PATH. The source is [`plugin.js`](plugin.js).

## Test

`cargo test -p agentsuite-plugins --test examples rss_digest_js` installs it, digests the sample
feed in [`plugin.json`](plugin.json), checks a saved memory is stored untrusted as the agent, and
checks a host off the allowlist is refused. A second test fetches a real feed when the network is
reachable (and skips, saying so, when it is not).
