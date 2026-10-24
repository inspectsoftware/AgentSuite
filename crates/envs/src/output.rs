//! What a job printed, made fit to show: secrets redacted as they stream, and the head and tail
//! a reply carries when the whole is too long.

/// Bytes of the start of the output a [`Capture`] keeps.
const HEAD: usize = 1024;
/// Bytes of the end of the output a [`Capture`] keeps.
const TAIL: usize = 3072;

/// The first 1 KB and the last 3 KB of a stream, and its length: a 4 KB view of any output.
#[derive(Debug, Default, Clone)]
pub struct Capture {
    head: Vec<u8>,
    tail: Vec<u8>,
    bytes: u64,
}

impl Capture {
    pub fn push(&mut self, mut data: &[u8]) {
        self.bytes += data.len() as u64;
        let room = HEAD - self.head.len();
        let take = room.min(data.len());
        self.head.extend_from_slice(&data[..take]);
        data = &data[take..];
        self.tail.extend_from_slice(data);
        if self.tail.len() > 2 * TAIL {
            self.tail.drain(..self.tail.len() - TAIL);
        }
    }

    /// Every byte seen.
    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// Whether [`Capture::text`] leaves bytes out.
    pub fn cut(&self) -> bool {
        self.bytes > (HEAD + TAIL) as u64
    }

    /// The whole output when it fits in 4 KB, else its head, a line saying how much was left
    /// out, and its tail. Invalid UTF-8 is replaced.
    pub fn text(&self) -> String {
        let tail = &self.tail[self.tail.len().saturating_sub(TAIL)..];
        if !self.cut() {
            let mut all = self.head.clone();
            all.extend_from_slice(tail);
            return String::from_utf8_lossy(&all).into_owned();
        }
        let left_out = self.bytes - (HEAD + TAIL) as u64;
        // Cut on char boundaries: a split UTF-8 sequence would show as replacement chars.
        let head = String::from_utf8_lossy(&self.head[..utf8_end(&self.head)]);
        let tail = String::from_utf8_lossy(&tail[utf8_start(tail)..]);
        format!("{head}\n[… {left_out} bytes left out: the full log has them …]\n{tail}")
    }
}

/// Length of `b` without a UTF-8 sequence cut off at its end.
fn utf8_end(b: &[u8]) -> usize {
    let mut n = b.len();
    for back in 1..=3.min(b.len()) {
        let c = b[b.len() - back];
        if c & 0xC0 == 0xC0 {
            let need = if c >= 0xF0 { 4 } else if c >= 0xE0 { 3 } else { 2 };
            if need > back {
                n = b.len() - back;
            }
            break;
        }
        if c & 0x80 == 0 {
            break;
        }
    }
    n
}

/// Offset of the first byte of `b` that starts a UTF-8 char.
fn utf8_start(b: &[u8]) -> usize {
    b.iter().take(3).position(|c| c & 0xC0 != 0x80).unwrap_or(0)
}

/// Replaces secret values in a stream with `[secret NAME]`, also when a value is split across
/// chunks: the last few bytes that could start one are held back until the next chunk (or
/// [`Redactor::finish`]).
#[derive(Debug, Default)]
pub struct Redactor {
    /// `(value, name)`, longest first.
    secrets: Vec<(Vec<u8>, String)>,
    held: Vec<u8>,
}

impl Redactor {
    /// `secrets` are `(name, value)`; empty values are ignored.
    pub fn new(secrets: &[(String, String)]) -> Self {
        let mut s: Vec<(Vec<u8>, String)> =
            secrets.iter().filter(|(_, v)| !v.is_empty()).map(|(n, v)| (v.as_bytes().to_vec(), format!("[secret {n}]"))).collect();
        s.sort_by_key(|(v, _)| std::cmp::Reverse(v.len()));
        Self { secrets: s, held: Vec::new() }
    }

    /// The part of the stream so far that is safe to show.
    pub fn push(&mut self, data: &[u8]) -> Vec<u8> {
        if self.secrets.is_empty() {
            return data.to_vec();
        }
        self.held.extend_from_slice(data);
        let all = std::mem::take(&mut self.held);
        let (mut out, rest) = self.replace(&all);
        // Hold back a tail that could be the start of a secret.
        let longest = self.secrets[0].0.len();
        let keep = (1..longest.min(rest.len() + 1))
            .rev()
            .find(|&k| self.secrets.iter().any(|(v, _)| v.starts_with(&rest[rest.len() - k..])))
            .unwrap_or(0);
        out.extend_from_slice(&rest[..rest.len() - keep]);
        self.held = rest[rest.len() - keep..].to_vec();
        out
    }

    /// The rest, at the end of the stream.
    pub fn finish(&mut self) -> Vec<u8> {
        let all = std::mem::take(&mut self.held);
        let (mut out, rest) = self.replace(&all);
        out.extend_from_slice(rest);
        out
    }

    /// `data` with every whole secret replaced, split into what was rewritten and the rest after
    /// the last replacement (which may still begin a secret at its end).
    fn replace<'a>(&self, data: &'a [u8]) -> (Vec<u8>, &'a [u8]) {
        let mut out = Vec::with_capacity(data.len());
        let mut i = 0;
        let mut done = 0;
        while i < data.len() {
            if let Some((v, label)) = self.secrets.iter().find(|(v, _)| data[i..].starts_with(v)) {
                out.extend_from_slice(&data[done..i]);
                out.extend_from_slice(label.as_bytes());
                i += v.len();
                done = i;
            } else {
                i += 1;
            }
        }
        (out, &data[done..])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_keeps_head_and_tail() {
        let mut c = Capture::default();
        c.push(b"hello ");
        c.push(b"world");
        assert_eq!((c.text().as_str(), c.cut(), c.bytes()), ("hello world", false, 11));

        let mut c = Capture::default();
        for i in 0..10_000 {
            c.push(format!("line {i}\n").as_bytes());
        }
        let t = c.text();
        assert!(c.cut() && t.starts_with("line 0\nline 1\n") && t.ends_with("line 9999\n"), "{t}");
        assert!(t.contains("bytes left out") && t.len() < 4200, "{}", t.len());

        // Exactly 4 KB is whole; multibyte chars are never split at the cuts.
        let mut c = Capture::default();
        c.push(&[b'a'; 4096]);
        assert!(!c.cut() && c.text().len() == 4096);
        let mut c = Capture::default();
        c.push("é".repeat(5000).as_bytes());
        assert!(!c.text().contains('\u{FFFD}'), "{}", c.text());
    }

    #[test]
    fn redactor_catches_secrets_split_across_chunks() {
        let mut r = Redactor::new(&[("TOKEN".into(), "s3cr3t-value".into()), ("EMPTY".into(), String::new())]);
        let mut out = r.push(b"start s3cr");
        out.extend(r.push(b"3t-va"));
        out.extend(r.push(b"lue end s3cr3t-value"));
        out.extend(r.push(b" and s3c"));
        out.extend(r.finish());
        assert_eq!(String::from_utf8(out).unwrap(), "start [secret TOKEN] end [secret TOKEN] and s3c");

        let mut none = Redactor::new(&[]);
        assert_eq!(none.push(b"as is"), b"as is");
        assert!(none.finish().is_empty());
    }
}
