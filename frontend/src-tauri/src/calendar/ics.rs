//! Minimal iCalendar (RFC 5545) reader for meeting reminders.
//!
//! Supports what Google Calendar / Outlook secret ICS feeds actually emit:
//! line folding, TZID / UTC / floating date-times, RRULE + EXDATE + RDATE
//! (expanded via the `rrule` crate), RECURRENCE-ID overrides and cancelled
//! events. All-day events are skipped: nobody records an all-day "meeting".

use chrono::{DateTime, Duration, Local, NaiveDate, NaiveDateTime, TimeZone, Utc};
use serde::Serialize;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct CalendarEvent {
    pub uid: String,
    pub title: String,
    pub start: DateTime<Utc>,
    pub end: Option<DateTime<Utc>>,
    /// Video call link (Google Meet / Zoom / Teams), if found in the event
    pub meeting_url: Option<String>,
}

#[derive(Debug, Clone)]
struct Prop {
    name: String,
    params: HashMap<String, String>,
    value: String,
    /// The raw line, kept so RRULE/EXDATE/DTSTART can be passed to `rrule` verbatim
    raw: String,
}

#[derive(Debug, Default)]
struct RawEvent {
    props: Vec<Prop>,
}

impl RawEvent {
    fn get(&self, name: &str) -> Option<&Prop> {
        self.props.iter().find(|p| p.name == name)
    }
    fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Prop> + 'a {
        self.props.iter().filter(move |p| p.name == name)
    }
}

/// Undo RFC 5545 line folding (CRLF followed by a space or tab).
fn unfold(input: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for line in input.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if (line.starts_with(' ') || line.starts_with('\t')) && !lines.is_empty() {
            lines.last_mut().unwrap().push_str(&line[1..]);
        } else if !line.is_empty() {
            lines.push(line.to_string());
        }
    }
    lines
}

/// Split `NAME;P1=V1;P2="V;2":value` respecting quoted parameter values.
fn parse_prop(line: &str) -> Option<Prop> {
    let mut in_quotes = false;
    let mut colon = None;
    for (i, c) in line.char_indices() {
        match c {
            '"' => in_quotes = !in_quotes,
            ':' if !in_quotes => {
                colon = Some(i);
                break;
            }
            _ => {}
        }
    }
    let colon = colon?;
    let (head, value) = (&line[..colon], &line[colon + 1..]);

    let mut parts = Vec::new();
    let mut cur = String::new();
    in_quotes = false;
    for c in head.chars() {
        match c {
            '"' => in_quotes = !in_quotes,
            ';' if !in_quotes => parts.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    parts.push(cur);

    let name = parts.first()?.to_ascii_uppercase();
    let params = parts[1..]
        .iter()
        .filter_map(|p| {
            let (k, v) = p.split_once('=')?;
            Some((k.to_ascii_uppercase(), v.to_string()))
        })
        .collect();

    Some(Prop { name, params, value: value.to_string(), raw: line.to_string() })
}

fn unescape_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') | Some('N') => out.push('\n'),
                Some(other) => out.push(other),
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Parse a DATE-TIME value. Returns None for all-day (DATE) values.
fn parse_datetime(value: &str, tzid: Option<&str>) -> Option<DateTime<Utc>> {
    let value = value.trim();
    if value.len() == 8 {
        // VALUE=DATE (all-day)
        NaiveDate::parse_from_str(value, "%Y%m%d").ok()?;
        return None;
    }
    if let Some(v) = value.strip_suffix('Z') {
        let ndt = NaiveDateTime::parse_from_str(v, "%Y%m%dT%H%M%S").ok()?;
        return Some(Utc.from_utc_datetime(&ndt));
    }
    let ndt = NaiveDateTime::parse_from_str(value, "%Y%m%dT%H%M%S").ok()?;
    if let Some(tz) = tzid.and_then(|t| t.trim_matches('"').parse::<chrono_tz::Tz>().ok()) {
        return tz.from_local_datetime(&ndt).earliest().map(|d| d.with_timezone(&Utc));
    }
    // Floating time, or a TZID we don't know (e.g. Windows zone names): use local time
    Local.from_local_datetime(&ndt).earliest().map(|d| d.with_timezone(&Utc))
}

fn prop_datetime(p: &Prop) -> Option<DateTime<Utc>> {
    if p.params.get("VALUE").map(|v| v.eq_ignore_ascii_case("DATE")).unwrap_or(false) {
        return None;
    }
    parse_datetime(&p.value, p.params.get("TZID").map(|s| s.as_str()))
}

fn is_all_day(p: &Prop) -> bool {
    p.params.get("VALUE").map(|v| v.eq_ignore_ascii_case("DATE")).unwrap_or(false)
        || p.value.trim().len() == 8
}

/// Find a video-call link in the event text fields.
fn find_meeting_url(ev: &RawEvent) -> Option<String> {
    let fields = ["X-GOOGLE-CONFERENCE", "LOCATION", "DESCRIPTION", "URL"];
    fields
        .iter()
        .filter_map(|f| ev.get(f))
        .find_map(|p| find_meeting_url_in_text(&unescape_text(&p.value)))
}

/// First Google Meet / Zoom / Teams link in free text (also used by the macOS Calendar source).
pub fn find_meeting_url_in_text(text: &str) -> Option<String> {
    const HOSTS: [&str; 4] = ["meet.google.com/", "zoom.us/", "teams.microsoft.com/", "teams.live.com/"];
    text.split(|c: char| c.is_whitespace() || c == '<' || c == '>' || c == '"')
        .find(|t| t.starts_with("https://") && HOSTS.iter().any(|h| t.contains(h)))
        .map(|t| t.trim_end_matches(|c| c == ',' || c == ')' || c == '.').to_string())
}

fn read_events(ics: &str) -> Vec<RawEvent> {
    let mut events = Vec::new();
    let mut current: Option<RawEvent> = None;
    let mut nested_depth = 0usize; // VALARM etc. inside VEVENT
    for line in unfold(ics) {
        let Some(prop) = parse_prop(&line) else { continue };
        match (prop.name.as_str(), prop.value.trim().to_ascii_uppercase().as_str()) {
            ("BEGIN", "VEVENT") => {
                current = Some(RawEvent::default());
                nested_depth = 0;
            }
            ("END", "VEVENT") => {
                if let Some(ev) = current.take() {
                    events.push(ev);
                }
            }
            ("BEGIN", _) if current.is_some() => nested_depth += 1,
            ("END", _) if current.is_some() => nested_depth = nested_depth.saturating_sub(1),
            _ => {
                if nested_depth == 0 {
                    if let Some(ev) = current.as_mut() {
                        ev.props.push(prop);
                    }
                }
            }
        }
    }
    events
}

/// Expand the start times of a (possibly recurring) event inside [from, to].
fn occurrences(ev: &RawEvent, from: DateTime<Utc>, to: DateTime<Utc>) -> Vec<DateTime<Utc>> {
    let Some(dtstart) = ev.get("DTSTART") else { return vec![] };
    let Some(first) = prop_datetime(dtstart) else { return vec![] };

    if ev.get("RRULE").is_none() && ev.get("RDATE").is_none() {
        return if first >= from && first <= to { vec![first] } else { vec![] };
    }

    // Hand DTSTART/RRULE/EXDATE/RDATE to the rrule crate verbatim.
    let mut spec = String::new();
    spec.push_str(&dtstart.raw);
    for name in ["RRULE", "EXDATE", "RDATE"] {
        for p in ev.all(name) {
            spec.push('\n');
            spec.push_str(&p.raw);
        }
    }
    match spec.parse::<rrule::RRuleSet>() {
        Ok(set) => set
            .after(from.with_timezone(&rrule::Tz::UTC))
            .before(to.with_timezone(&rrule::Tz::UTC))
            .all(500)
            .dates
            .into_iter()
            .map(|d| d.with_timezone(&Utc))
            .collect(),
        Err(e) => {
            log::warn!("calendar: could not expand recurrence ({}), using first occurrence only", e);
            if first >= from && first <= to { vec![first] } else { vec![] }
        }
    }
}

/// Owner email from a Google feed URL: `.../calendar/ical/<email>/private-.../basic.ics`
pub fn owner_from_url(url: &str) -> Option<String> {
    let id = url.split_once("/calendar/ical/")?.1.split('/').next()?;
    let email = id.replace("%40", "@").to_ascii_lowercase();
    email.contains('@').then_some(email)
}

fn declined_by(ev: &RawEvent, owner: &str) -> bool {
    ev.all("ATTENDEE").any(|p| {
        let address = p.value.trim().to_ascii_lowercase();
        address.strip_prefix("mailto:").unwrap_or(&address) == owner
            && p.params.get("PARTSTAT").is_some_and(|v| v.eq_ignore_ascii_case("DECLINED"))
    })
}

/// Parse an ICS feed and return timed events starting inside [from, to], sorted by start.
///
/// `owner` is the calendar owner's email; meetings they declined are skipped.
pub fn parse_events(
    ics: &str,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    owner: Option<&str>,
) -> Vec<CalendarEvent> {
    let raw = read_events(ics);

    // Overrides of single occurrences (RECURRENCE-ID): (uid, original start)
    let mut overridden: HashSet<(String, DateTime<Utc>)> = HashSet::new();
    for ev in &raw {
        if let (Some(uid), Some(rid)) = (ev.get("UID"), ev.get("RECURRENCE-ID")) {
            if let Some(t) = prop_datetime(rid) {
                overridden.insert((uid.value.clone(), t));
            }
        }
    }

    let mut out = Vec::new();
    for ev in &raw {
        let Some(dtstart) = ev.get("DTSTART") else { continue };
        if is_all_day(dtstart) {
            continue;
        }
        if ev.get("STATUS").map(|s| s.value.eq_ignore_ascii_case("CANCELLED")).unwrap_or(false) {
            continue;
        }
        if owner.is_some_and(|o| declined_by(ev, o)) {
            continue;
        }
        let uid = ev.get("UID").map(|p| p.value.clone()).unwrap_or_default();
        let title = ev
            .get("SUMMARY")
            .map(|p| unescape_text(&p.value))
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "Meeting".to_string());
        let duration = match (prop_datetime(dtstart), ev.get("DTEND").and_then(prop_datetime)) {
            (Some(s), Some(e)) if e > s => Some(e - s),
            _ => None,
        };
        let meeting_url = find_meeting_url(ev);
        let is_override = ev.get("RECURRENCE-ID").is_some();

        for start in occurrences(ev, from, to) {
            if !is_override && overridden.contains(&(uid.clone(), start)) {
                continue; // replaced (or cancelled) by a RECURRENCE-ID instance
            }
            out.push(CalendarEvent {
                uid: uid.clone(),
                title: title.clone(),
                start,
                end: duration.map(|d| start + d),
                meeting_url: meeting_url.clone(),
            });
        }
    }
    out.sort_by_key(|e| e.start);
    out.dedup_by(|a, b| a.uid == b.uid && a.start == b.start);
    out
}

/// Default lookahead window used by the scheduler.
pub fn default_window(now: DateTime<Utc>) -> (DateTime<Utc>, DateTime<Utc>) {
    (now - Duration::hours(2), now + Duration::hours(36))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    const FEED: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\n\
BEGIN:VEVENT\r\nDTSTART:20261123T120000Z\r\nDTEND:20261123T123000Z\r\nUID:single@google.com\r\n\
SUMMARY:Sync with\\, Anton\r\nLOCATION:https://meet.google.com/abc-defg-hij\r\n\
BEGIN:VALARM\r\nACTION:DISPLAY\r\nSUMMARY:alarm-should-not-leak\r\nEND:VALARM\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nDTSTART;TZID=Europe/Warsaw:20261116T100000\r\nDTEND;TZID=Europe/Warsaw:20261116T101500\r\n\
RRULE:FREQ=WEEKLY;BYDAY=MO,WE\r\nEXDATE;TZID=Europe/Warsaw:20261125T100000\r\nUID:daily@google.com\r\n\
SUMMARY:Stand \r\n up\r\nDESCRIPTION:Join: https://zoom.us/j/123456?pwd=x\\nThanks\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nDTSTART;TZID=Europe/Warsaw:20261130T113000\r\nDTEND;TZID=Europe/Warsaw:20261130T114500\r\n\
RECURRENCE-ID;TZID=Europe/Warsaw:20261130T100000\r\nUID:daily@google.com\r\nSUMMARY:Stand up (moved)\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nDTSTART;VALUE=DATE:20261124\r\nDTEND;VALUE=DATE:20261125\r\nUID:allday@google.com\r\nSUMMARY:Holiday\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nDTSTART:20261124T090000Z\r\nUID:cancelled@google.com\r\nSTATUS:CANCELLED\r\nSUMMARY:Gone\r\nEND:VEVENT\r\n\
END:VCALENDAR\r\n";

    #[test]
    fn parses_single_recurring_overrides_and_skips() {
        let evs = parse_events(FEED, utc("2026-11-23T00:00:00Z"), utc("2026-12-01T00:00:00Z"), None);
        let got: Vec<(String, String)> = evs.iter().map(|e| (e.title.clone(), e.start.to_rfc3339())).collect();
        assert_eq!(
            got,
            vec![
                ("Stand up".to_string(), "2026-11-23T09:00:00+00:00".to_string()),
                ("Sync with, Anton".to_string(), "2026-11-23T12:00:00+00:00".to_string()),
                // 25 Nov excluded by EXDATE, 30 Nov moved to 11:30 Warsaw = 10:30 UTC
                ("Stand up (moved)".to_string(), "2026-11-30T10:30:00+00:00".to_string()),
            ]
        );
        assert_eq!(evs[1].meeting_url.as_deref(), Some("https://meet.google.com/abc-defg-hij"));
        assert_eq!(evs[0].meeting_url.as_deref(), Some("https://zoom.us/j/123456?pwd=x"));
        assert_eq!(evs[0].end, Some(utc("2026-11-23T09:15:00Z")));
    }

    #[test]
    fn skips_meetings_declined_by_owner() {
        let feed = "BEGIN:VCALENDAR\nBEGIN:VEVENT\nDTSTART:20261123T120000Z\nUID:a\nSUMMARY:Declined\n\
ATTENDEE;PARTSTAT=DECLINED;CN=Me:mailto:me@example.com\nEND:VEVENT\n\
BEGIN:VEVENT\nDTSTART:20261123T130000Z\nUID:b\nSUMMARY:Someone else declined\n\
ATTENDEE;PARTSTAT=ACCEPTED:mailto:me@example.com\n\
ATTENDEE;PARTSTAT=DECLINED:mailto:other@example.com\nEND:VEVENT\nEND:VCALENDAR\n";
        let owner = owner_from_url("https://calendar.google.com/calendar/ical/Me%40example.com/private-x/basic.ics");
        assert_eq!(owner.as_deref(), Some("me@example.com"));
        let evs = parse_events(feed, utc("2026-11-23T00:00:00Z"), utc("2026-11-24T00:00:00Z"), owner.as_deref());
        let titles: Vec<_> = evs.iter().map(|e| e.title.as_str()).collect();
        assert_eq!(titles, vec!["Someone else declined"]);
        assert_eq!(owner_from_url("https://example.com/feed.ics"), None);
    }

    #[test]
    fn handles_dst_and_until() {
        // Weekly 10:00 Warsaw across the end of DST (25 Oct 2026)
        let feed = "BEGIN:VCALENDAR\nBEGIN:VEVENT\nDTSTART;TZID=Europe/Warsaw:20261019T100000\n\
RRULE:FREQ=WEEKLY;UNTIL=20261102T090000Z\nUID:x\nSUMMARY:W\nEND:VEVENT\nEND:VCALENDAR\n";
        let evs = parse_events(feed, utc("2026-10-01T00:00:00Z"), utc("2026-12-01T00:00:00Z"), None);
        let starts: Vec<String> = evs.iter().map(|e| e.start.to_rfc3339()).collect();
        assert_eq!(
            starts,
            vec!["2026-10-19T08:00:00+00:00", "2026-10-26T09:00:00+00:00", "2026-11-02T09:00:00+00:00"]
        );
    }
}
