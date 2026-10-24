// word-count: counts words, lines and characters, and lists the most frequent words.
// A pure plugin: it declares no capabilities, so it can reach nothing but its input.
// The build puts `wit_bindgen::generate!({ world: "plugin", path: "wit" });` before this file.

use std::collections::HashMap;

struct WordCount;

impl Guest for WordCount {
    fn describe() -> ToolSpec {
        ToolSpec {
            name: "word-count".into(),
            description: concat!(
                "Counts words, lines and characters of a text and lists its most frequent words (top, default 5, max 50). ",
                r#"Example: plugin_word_count({"text":"the cat and the hat","top":2})"#
            )
            .into(),
            input_schema: r#"{"type":"object","properties":{"text":{"type":"string","description":"The text to count"},"top":{"type":"integer","minimum":0,"maximum":50,"description":"How many frequent words to list (default 5)"}},"required":["text"],"additionalProperties":false}"#.into(),
            capabilities: vec![],
        }
    }

    fn call(input: String) -> Result<String, String> {
        let v: serde_json::Value = serde_json::from_str(&input).map_err(|e| format!("input is not JSON: {e}"))?;
        let text = v["text"].as_str().ok_or("text is required")?;
        let top = v["top"].as_u64().unwrap_or(5).min(50) as usize;
        let mut freq: HashMap<String, usize> = HashMap::new();
        let mut words = 0;
        for w in text.split(|c: char| !c.is_alphanumeric() && c != '\'').filter(|w| !w.is_empty()) {
            words += 1;
            *freq.entry(w.to_lowercase()).or_default() += 1;
        }
        let mut common: Vec<(String, usize)> = freq.into_iter().collect();
        common.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        common.truncate(top);
        Ok(serde_json::json!({
            "words": words,
            "lines": text.lines().count(),
            "chars": text.chars().count(),
            "top": common,
        })
        .to_string())
    }
}

export!(WordCount);
