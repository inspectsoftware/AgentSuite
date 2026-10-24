# word-count (Rust)

Counts the words, lines and characters of a text and lists its most frequent words. A pure
plugin: its manifest declares **no capabilities**, so it can reach nothing but its input — the
simplest kind of plugin, and a good Rust template.

```jsonc
plugin_word_count({"text":"the cat sat on the mat","top":3})
// {"words":6,"lines":1,"chars":22,"top":[["the",2],["cat",1],["mat",1]]}
```

- `text` (required): the text to count.
- `top` (default 5, max 50): how many frequent words to list, each as `[word, count]`.

## Build and install

`node plugins/examples/install.mjs word-count`, then approve it in the app (Approvals). It builds
with `cargo` + the `wasm32-wasip2` target (in a container when Docker/Podman is running, else
locally). The source is [`lib.rs`](lib.rs); the build prepends
`wit_bindgen::generate!({ world: "plugin", path: "wit" });`.

## Test

`cargo test -p agentsuite-plugins --test examples word_count_rust` creates it, approves it as the
human, calls it and checks the output in [`plugin.json`](plugin.json)'s `expect`.
