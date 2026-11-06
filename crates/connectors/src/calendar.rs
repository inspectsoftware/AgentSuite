//! `calendar`: events from ICS files and `https://` / `webcal://` feeds, recurring ones expanded.
//!
//! Parsing covers what calendar apps export: folded lines, escaped text, `DTSTART` as a date, UTC,
//! `TZID=` (IANA names) or floating local time, `DTEND` or `DURATION`, `RRULE` with `EXDATE`, and
//! `RECURRENCE-ID` overrides of single occurrences. Cancelled events are left out.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::str::FromStr;
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

use atoma_core::{Error, Result};
use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, TimeZone, Utc};
use serde_json::{Value, json};

/// Longest range one call may ask for.
pub const MAX_DAYS: i64 = 366;
/// Largest feed or file read.
const ICS_MAX: usize = 10 << 20;
/// How long a fetched feed is reused.
const FEED_TTL: Duration = Duration::from_secs(300);
/// Occurrences one recurring event may produce in a range (a daily event over a year fits).
const OCCURRENCES_MAX: u16 = 400;

/// One event as the tool returns it, before the brain wraps its text.
#[derive(Debug, Clone, PartialEq)]
pub struct Occurrence {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub all_day: bool,
    pub title: String,
    pub location: Option<String>,
    pub description: Option<String>,
    pub calendar: String,
    pub recurring: bool,
}

impl Occurrence {
    /// Local times with their offset (what the human's clock shows); all-day events as dates.
    pub fn to_json(&self) -> Value {
        let at = |t: DateTime<Utc>| {
            if self.all_day { t.with_timezone(&Local).format("%Y-%m-%d").to_string() } else { t.with_timezone(&Local).to_rfc3339_opts(chrono::SecondsFormat::Secs, false) }
        };
        let mut o = json!({"start": at(self.start), "end": at(self.end), "title": self.title, "calendar": self.calendar});
        if self.all_day {
            o["all_day"] = true.into();
            // DTEND of an all-day event is exclusive: show the last day it covers.
            o["end"] = (self.end - chrono::Duration::seconds(1)).with_timezone(&Local).format("%Y-%m-%d").to_string().into();
        }
        if let Some(l) = &self.location {
            o["location"] = l.clone().into();
        }
        if let Some(d) = &self.description {
            o["description"] = atoma_core::truncate(d, 200).into();
        }
        if self.recurring {
            o["recurring"] = true.into();
        }
        o
    }
}

/// When an event starts: a calendar date, or an instant with the zone it was written in.
#[derive(Debug, Clone, PartialEq)]
enum When {
    Date(NaiveDate),
    At(DateTime<rrule::Tz>),
}

impl When {
    fn utc(&self) -> DateTime<Utc> {
        match self {
            Self::Date(d) => local_midnight(*d),
            Self::At(t) => t.with_timezone(&Utc),
        }
    }

    fn rrule_start(&self) -> DateTime<rrule::Tz> {
        match self {
            Self::Date(d) => rrule::Tz::Local(Local).from_local_datetime(&d.and_hms_opt(0, 0, 0).unwrap_or_default()).earliest().unwrap_or_else(|| rrule::Tz::UTC.timestamp_opt(0, 0).unwrap()),
            Self::At(t) => *t,
        }
    }
}

fn local_midnight(d: NaiveDate) -> DateTime<Utc> {
    let naive = d.and_hms_opt(0, 0, 0).unwrap_or_default();
    Local.from_local_datetime(&naive).earliest().map_or_else(|| naive.and_utc(), |t| t.with_timezone(&Utc))
}

#[derive(Debug, Default)]
struct VEvent {
    uid: String,
    summary: String,
    location: Option<String>,
    description: Option<String>,
    start: Option<When>,
    end: Option<When>,
    duration: Option<chrono::Duration>,
    rrule: Option<String>,
    exdates: Vec<When>,
    recurrence_id: Option<When>,
    cancelled: bool,
}

/// One content line: `NAME;PARAM=V;...:VALUE`, name uppercased.
struct Line<'a> {
    name: String,
    params: Vec<(String, &'a str)>,
    value: &'a str,
}

impl Line<'_> {
    fn param(&self, key: &str) -> Option<&str> {
        self.params.iter().find(|(k, _)| k == key).map(|(_, v)| v.trim_matches('"'))
    }
}

fn split_line(l: &str) -> Option<Line<'_>> {
    // The value starts at the first ':' outside a quoted parameter value.
    let mut quoted = false;
    let colon = l.char_indices().find(|&(_, c)| {
        if c == '"' {
            quoted = !quoted;
        }
        c == ':' && !quoted
    })?;
    let (head, value) = (&l[..colon.0], &l[colon.0 + 1..]);
    let mut parts = head.split(';');
    let name = parts.next()?.trim().to_ascii_uppercase();
    let params = parts.filter_map(|p| p.split_once('=').map(|(k, v)| (k.trim().to_ascii_uppercase(), v))).collect();
    Some(Line { name, params, value })
}

/// RFC 5545 text unescaping: `\n`, `\,`, `\;`, `\\`.
fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('n' | 'N') => out.push('\n'),
            Some(o) => out.push(o),
            None => {}
        }
    }
    out.trim().to_string()
}

/// A `DTSTART`-like value with its `TZID` / `VALUE=DATE`.
fn parse_when(value: &str, tzid: Option<&str>, date_only: bool) -> Option<When> {
    let v = value.trim();
    if date_only || v.len() == 8 {
        return NaiveDate::parse_from_str(v, "%Y%m%d").ok().map(When::Date);
    }
    if let Some(utc) = v.strip_suffix('Z') {
        let t = NaiveDateTime::parse_from_str(utc, "%Y%m%dT%H%M%S").ok()?;
        return Some(When::At(t.and_utc().with_timezone(&rrule::Tz::UTC)));
    }
    let t = NaiveDateTime::parse_from_str(v, "%Y%m%dT%H%M%S").ok()?;
    // shortcut: a TZID chrono-tz does not know (Outlook's "W. Europe Standard Time") is read as this computer's zone; map Windows zone names if such feeds turn up wrong.
    let tz = tzid.and_then(|z| chrono_tz::Tz::from_str(z).ok()).map_or(rrule::Tz::Local(Local), rrule::Tz::Tz);
    tz.from_local_datetime(&t).earliest().map(When::At)
}

/// `DURATION` (`P1D`, `PT1H30M`, `P2W`); `None` when unreadable.
fn parse_duration(s: &str) -> Option<chrono::Duration> {
    let (neg, s) = match s.trim().strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, s.trim().trim_start_matches('+')),
    };
    let s = s.strip_prefix('P')?;
    let (mut secs, mut num, mut in_time) = (0i64, String::new(), false);
    for c in s.chars() {
        match c {
            'T' => in_time = true,
            '0'..='9' => num.push(c),
            _ => {
                let n: i64 = std::mem::take(&mut num).parse().ok()?;
                secs += n * match (c, in_time) {
                    ('W', false) => 7 * 86400,
                    ('D', false) => 86400,
                    ('H', true) => 3600,
                    ('M', true) => 60,
                    ('S', true) => 1,
                    _ => return None,
                };
            }
        }
    }
    Some(chrono::Duration::seconds(if neg { -secs } else { secs }))
}

/// The VEVENTs of an ICS text, and its `X-WR-CALNAME`.
fn parse(text: &str) -> (Vec<VEvent>, Option<String>) {
    // Unfold: a line starting with a space or tab continues the previous one.
    let mut lines: Vec<String> = Vec::new();
    for raw in text.split('\n') {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        match (raw.strip_prefix([' ', '\t']), lines.last_mut()) {
            (Some(rest), Some(last)) => last.push_str(rest),
            _ => lines.push(raw.to_string()),
        }
    }
    let (mut events, mut name, mut cur, mut depth) = (Vec::new(), None, None::<VEvent>, 0);
    for l in &lines {
        let Some(line) = split_line(l) else { continue };
        match (line.name.as_str(), line.value.trim().to_ascii_uppercase().as_str()) {
            ("BEGIN", "VEVENT") if cur.is_none() => cur = Some(VEvent::default()),
            // VALARMs and other components nested in an event.
            ("BEGIN", _) if cur.is_some() => depth += 1,
            ("END", "VEVENT") if depth == 0 => events.extend(cur.take()),
            ("END", _) if cur.is_some() => depth -= 1,
            _ => {}
        }
        if line.name == "X-WR-CALNAME" && cur.is_none() {
            name = Some(unescape(line.value)).filter(|n| !n.is_empty());
        }
        let Some(e) = cur.as_mut().filter(|_| depth == 0) else { continue };
        let date_only = line.param("VALUE").is_some_and(|v| v.eq_ignore_ascii_case("DATE"));
        let when = || parse_when(line.value, line.param("TZID"), date_only);
        match line.name.as_str() {
            "UID" => e.uid = line.value.trim().to_string(),
            "SUMMARY" => e.summary = unescape(line.value),
            "LOCATION" => e.location = Some(unescape(line.value)).filter(|l| !l.is_empty()),
            "DESCRIPTION" => e.description = Some(unescape(line.value)).filter(|d| !d.is_empty()),
            "DTSTART" => e.start = when(),
            "DTEND" => e.end = when(),
            "DURATION" => e.duration = parse_duration(line.value),
            "RRULE" => e.rrule = Some(line.value.trim().to_string()),
            "EXDATE" => e.exdates.extend(line.value.split(',').filter_map(|v| parse_when(v, line.param("TZID"), date_only))),
            "RECURRENCE-ID" => e.recurrence_id = when(),
            "STATUS" => e.cancelled = line.value.trim().eq_ignore_ascii_case("CANCELLED"),
            _ => {}
        }
    }
    (events, name)
}

/// The occurrences of `text`'s events that overlap `[from, to)`, labelled `calendar`.
pub fn occurrences(text: &str, calendar: &str, from: DateTime<Utc>, to: DateTime<Utc>) -> Vec<Occurrence> {
    let (events, _) = parse(text);
    // Occurrences an override replaces: (uid, original start).
    let replaced: HashSet<(String, DateTime<Utc>)> =
        events.iter().filter_map(|e| Some((e.uid.clone(), e.recurrence_id.as_ref()?.utc()))).collect();
    let mut out = Vec::new();
    for e in &events {
        let Some(start) = &e.start else { continue };
        if e.cancelled {
            continue;
        }
        let all_day = matches!(start, When::Date(_));
        let length = match (&e.end, e.duration) {
            (Some(end), _) => end.utc() - start.utc(),
            (None, Some(d)) => d,
            (None, None) if all_day => chrono::Duration::days(1),
            _ => chrono::Duration::zero(),
        }
        .max(chrono::Duration::zero());
        let mut push = |s: DateTime<Utc>, recurring: bool| {
            let end = s + length;
            // An instant event (no length) counts when it starts in the range.
            if s < to && (end > from || (length.is_zero() && s >= from)) {
                out.push(Occurrence {
                    start: s,
                    end,
                    all_day,
                    title: if e.summary.is_empty() { "(no title)".into() } else { e.summary.clone() },
                    location: e.location.clone(),
                    description: e.description.clone(),
                    calendar: calendar.to_string(),
                    recurring,
                });
            }
        };
        let starts = e.rrule.as_deref().filter(|_| e.recurrence_id.is_none()).and_then(|r| expand(r, start, &e.exdates, from - length, to));
        match starts {
            Some(list) => list.into_iter().filter(|s| !replaced.contains(&(e.uid.clone(), *s))).for_each(|s| push(s, true)),
            None => push(start.utc(), e.recurrence_id.is_some()),
        }
    }
    out
}

/// Starts of a recurring event between `from` and `to`; `None` when the rule does not parse (the
/// event then shows once, at its first start).
fn expand(rule: &str, start: &When, exdates: &[When], from: DateTime<Utc>, to: DateTime<Utc>) -> Option<Vec<DateTime<Utc>>> {
    let r = rrule::RRule::from_str(&format!("RRULE:{rule}")).or_else(|_| rrule::RRule::from_str(rule)).ok()?;
    let mut set = r.build(start.rrule_start()).ok()?;
    for x in exdates {
        set = set.exdate(match x {
            When::Date(_) => x.rrule_start(),
            When::At(t) => *t,
        });
    }
    let tz = rrule::Tz::UTC;
    let set = set.after(from.with_timezone(&tz)).before(to.with_timezone(&tz));
    Some(set.all(OCCURRENCES_MAX).dates.into_iter().map(|d| d.with_timezone(&Utc)).collect())
}

/// The calendar's display name: `X-WR-CALNAME`, else the file stem or the URL's host.
fn label(source: &str, text: &str) -> String {
    if let Some(n) = parse(text).1 {
        return n;
    }
    match reqwest::Url::parse(source) {
        Ok(u) if u.scheme() != "file" && u.host_str().is_some() => u.host_str().unwrap_or(source).to_string(),
        _ => Path::new(source).file_stem().map_or_else(|| source.to_string(), |s| s.to_string_lossy().into_owned()),
    }
}

static FEEDS: LazyLock<Mutex<HashMap<String, (Instant, String)>>> = LazyLock::new(Mutex::default);

/// The ICS text of `source`: a file, or a feed fetched over HTTPS (reused for 5 minutes).
fn load(source: &str) -> std::result::Result<String, String> {
    let url = source.strip_prefix("webcal://").map(|r| format!("https://{r}"));
    let url = url.as_deref().unwrap_or(source);
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        let meta = std::fs::metadata(source).map_err(|e| format!("cannot read {source}: {e}"))?;
        if meta.len() > ICS_MAX as u64 {
            return Err(format!("{source} is larger than {} MB", ICS_MAX >> 20));
        }
        return std::fs::read_to_string(source).map_err(|e| format!("cannot read {source}: {e}"));
    }
    if let Some((at, text)) = FEEDS.lock().unwrap_or_else(PoisonError::into_inner).get(url)
        && at.elapsed() < FEED_TTL
    {
        return Ok(text.clone());
    }
    let text = crate::block_on(async {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .user_agent(concat!("Atoma/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| e.to_string())?;
        let resp = client.get(url).send().await.map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Err(format!("HTTP {}", resp.status()));
        }
        let mut body = Vec::new();
        let mut resp = resp;
        while let Some(chunk) = resp.chunk().await.map_err(|e| e.to_string())? {
            body.extend_from_slice(&chunk);
            if body.len() > ICS_MAX {
                return Err(format!("larger than {} MB", ICS_MAX >> 20));
            }
        }
        Ok(String::from_utf8_lossy(&body).into_owned())
    })
    .map_err(|e| format!("cannot fetch {url}: {e}"))?;
    FEEDS.lock().unwrap_or_else(PoisonError::into_inner).insert(url.to_string(), (Instant::now(), text.clone()));
    Ok(text)
}

/// What `events` asked for.
pub struct Query<'a> {
    pub from: DateTime<Utc>,
    pub to: DateTime<Utc>,
    /// Words that must all appear in the title, location or description.
    pub query: Option<&'a str>,
    pub limit: usize,
}

/// `{"events": [...], "calendars": n, "more": n?, "errors": [...]?}`: the events of every
/// configured calendar in the range, soonest first.
pub fn events(sources: &[String], q: &Query) -> Result<Value> {
    if sources.is_empty() {
        return Err(Error::invalid("no calendars are set up on this computer")
            .fix("ask the human to add an ICS file or feed URL in the Atoma app (Settings > Connectors)"));
    }
    if q.to <= q.from || q.to - q.from > chrono::Duration::days(MAX_DAYS) {
        return Err(Error::invalid(format!("from must be before to, at most {MAX_DAYS} days apart")).fix(crate::CALENDAR_EXAMPLE));
    }
    let words: Vec<String> = q.query.unwrap_or_default().split_whitespace().map(str::to_lowercase).collect();
    let (mut all, mut errors) = (Vec::new(), Vec::new());
    for s in sources {
        match load(s) {
            Ok(text) => all.extend(occurrences(&text, &label(s, &text), q.from, q.to)),
            Err(e) => errors.push(json!({"calendar": s, "error": e})),
        }
    }
    all.retain(|o| {
        let hay = format!("{} {} {}", o.title, o.location.as_deref().unwrap_or(""), o.description.as_deref().unwrap_or("")).to_lowercase();
        words.iter().all(|w| hay.contains(w))
    });
    all.sort_by(|a, b| a.start.cmp(&b.start).then_with(|| a.title.cmp(&b.title)));
    let more = all.len().saturating_sub(q.limit);
    let mut out = json!({"events": all.iter().take(q.limit).map(Occurrence::to_json).collect::<Vec<_>>(), "calendars": sources.len()});
    if more > 0 {
        out["more"] = more.into();
    }
    if !errors.is_empty() {
        out["errors"] = errors.into();
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    const ICS: &str = "BEGIN:VCALENDAR\r\nX-WR-CALNAME:Work\r\nBEGIN:VEVENT\r\nUID:a\r\nSUMMARY:Standup\\, daily\r\nDTSTART:20261102T090000Z\r\nDTEND:20261102T091500Z\r\nRRULE:FREQ=DAILY;COUNT=5\r\nEXDATE:20261104T090000Z\r\nBEGIN:VALARM\r\nSUMMARY:not this\r\nEND:VALARM\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:a\r\nRECURRENCE-ID:20261105T090000Z\r\nSUMMARY:Standup (moved)\r\nDTSTART:20261105T100000Z\r\nDURATION:PT30M\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:b\r\nSUMMARY:Offsite\r\nDTSTART;VALUE=DATE:20261110\r\nDTEND;VALUE=DATE:20261112\r\nLOCATION:Berlin\r\nDESCRIPTION:Bring the\\nslides\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:c\r\nSUMMARY:Gone\r\nSTATUS:CANCELLED\r\nDTSTART:20261103T120000Z\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:d\r\nSUMMARY:Berlin call\r\nDTSTART;TZID=Europe/Berlin:20261103T150000\r\nDTEND;TZID=Europe/Berlin:20261103T16\r\n 0000\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

    #[test]
    fn expands_recurrences_with_exdates_overrides_and_zones() {
        let got = occurrences(ICS, "Work", utc("2026-11-01T00:00:00Z"), utc("2026-11-30T00:00:00Z"));
        let titles: Vec<(String, String)> = got.iter().map(|o| (o.start.to_rfc3339(), o.title.clone())).collect();
        let standups: Vec<&str> = titles.iter().filter(|(_, t)| t == "Standup, daily").map(|(s, _)| s.as_str()).collect();
        // 5 days, minus the EXDATE (4th) and the moved one (5th).
        assert_eq!(standups, ["2026-11-02T09:00:00+00:00", "2026-11-03T09:00:00+00:00", "2026-11-06T09:00:00+00:00"], "{titles:?}");
        let moved = got.iter().find(|o| o.title == "Standup (moved)").unwrap();
        assert_eq!((moved.start, moved.end), (utc("2026-11-05T10:00:00Z"), utc("2026-11-05T10:30:00Z")));
        // Berlin is UTC+1 in November; the DTEND was folded over two lines.
        let call = got.iter().find(|o| o.title == "Berlin call").unwrap();
        assert_eq!((call.start, call.end), (utc("2026-11-03T14:00:00Z"), utc("2026-11-03T15:00:00Z")));
        let offsite = got.iter().find(|o| o.title == "Offsite").unwrap();
        assert!(offsite.all_day);
        assert_eq!(offsite.description.as_deref(), Some("Bring the\nslides"));
        assert_eq!(offsite.to_json()["end"], "2026-11-11", "the last day it covers");
        assert!(!titles.iter().any(|(_, t)| t == "Gone" || t == "not this"), "{titles:?}");
        assert_eq!(parse(ICS).1.as_deref(), Some("Work"));
    }

    #[test]
    fn ranges_and_queries() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("work.ics");
        std::fs::write(&f, ICS).unwrap();
        let sources = vec![f.display().to_string(), dir.path().join("missing.ics").display().to_string()];
        let q = Query { from: utc("2026-11-03T00:00:00Z"), to: utc("2026-11-04T00:00:00Z"), query: None, limit: 1 };
        let v = events(&sources, &q).unwrap();
        assert_eq!(v["events"].as_array().unwrap().len(), 1);
        assert_eq!(v["more"], 1, "{v}");
        assert_eq!(v["events"][0]["calendar"], "Work");
        assert!(v["errors"][0]["error"].as_str().unwrap().contains("missing.ics"), "{v}");
        let q = Query { query: Some("BERLIN call"), limit: 10, ..q };
        assert_eq!(events(&sources, &q).unwrap()["events"][0]["title"], "Berlin call");
        let bad = Query { from: q.to, to: q.from, query: None, limit: 5 };
        assert!(events(&sources, &bad).unwrap_err().fix.is_some());
        assert!(events(&[], &q).unwrap_err().message.contains("no calendars"));
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration("PT1H30M"), Some(chrono::Duration::minutes(90)));
        assert_eq!(parse_duration("P1W2D"), Some(chrono::Duration::days(9)));
        assert_eq!(parse_duration("-PT15M"), Some(chrono::Duration::minutes(-15)));
        assert_eq!(parse_duration("1H"), None);
    }
}
