//! macOS Calendar (EventKit) as an event source.
//!
//! Reads meetings from every calendar configured in macOS (System Settings →
//! Internet Accounts), e.g. a Google Workspace account whose admin disabled the
//! "secret iCal address". No network access and no Google sign-in here: macOS
//! syncs the account, Meetily only reads the local Calendar database.

use super::ics::{find_meeting_url_in_text, CalendarEvent};
use chrono::{DateTime, Utc};

/// Plain event data pulled out of EventKit, so the filtering is testable.
#[derive(Debug, Clone, Default)]
pub struct RawEkEvent {
    pub uid: String,
    pub title: String,
    pub start_ts: f64,
    pub end_ts: f64,
    pub all_day: bool,
    pub canceled: bool,
    /// The current user declined the invitation
    pub declined: bool,
    /// URL, location and notes, searched for a video-call link
    pub text_fields: Vec<String>,
}

fn ts(secs: f64) -> Option<DateTime<Utc>> {
    DateTime::from_timestamp(secs.floor() as i64, 0)
}

/// Same rules as the ICS source: no all-day, cancelled or declined meetings.
pub fn to_calendar_event(raw: RawEkEvent) -> Option<CalendarEvent> {
    if raw.all_day || raw.canceled || raw.declined {
        return None;
    }
    let start = ts(raw.start_ts)?;
    let end = ts(raw.end_ts).filter(|e| *e > start);
    let meeting_url = raw.text_fields.iter().find_map(|t| find_meeting_url_in_text(t));
    let title = if raw.title.trim().is_empty() { "Meeting".to_string() } else { raw.title.trim().to_string() };
    Some(CalendarEvent { uid: raw.uid, title, start, end, meeting_url })
}

#[cfg(target_os = "macos")]
mod imp {
    use super::*;
    use block2::RcBlock;
    use objc2::runtime::Bool;
    use objc2_event_kit::{
        EKAuthorizationStatus, EKEntityType, EKEventStatus, EKEventStore, EKParticipantStatus,
    };
    use objc2_foundation::{NSDate, NSError};
    use std::sync::mpsc;
    use std::time::Duration;

    pub fn has_access() -> bool {
        let status = unsafe { EKEventStore::authorizationStatusForEntityType(EKEntityType::Event) };
        status == EKAuthorizationStatus::FullAccess
    }

    /// Ask macOS for Calendar access. Shows the system prompt if the user has not
    /// decided yet; otherwise macOS answers right away. Blocking: call from `spawn_blocking`.
    pub fn request_access() -> Result<bool, String> {
        if has_access() {
            return Ok(true);
        }
        let store = unsafe { EKEventStore::new() };
        let (tx, rx) = mpsc::channel::<bool>();
        let block = RcBlock::new(move |granted: Bool, _err: *mut NSError| {
            let _ = tx.send(granted.as_bool());
        });
        unsafe { store.requestFullAccessToEventsWithCompletion(RcBlock::as_ptr(&block)) };
        // The user may leave the prompt open; give up waiting, the next sync re-checks
        rx.recv_timeout(Duration::from_secs(120))
            .map_err(|_| "no answer to the Calendar access prompt".to_string())
    }

    /// Meetings between `from` and `to` from all macOS calendars. Blocking.
    pub fn fetch_events(from: DateTime<Utc>, to: DateTime<Utc>) -> Result<Vec<CalendarEvent>, String> {
        if !has_access() {
            return Err(
                "no access to Calendar: allow Meetily in System Settings → Privacy & Security → Calendars"
                    .to_string(),
            );
        }
        // A fresh store each sync picks up calendars/accounts added since the last one
        let store = unsafe { EKEventStore::new() };
        let start = NSDate::dateWithTimeIntervalSince1970(from.timestamp() as f64);
        let end = NSDate::dateWithTimeIntervalSince1970(to.timestamp() as f64);
        let predicate =
            unsafe { store.predicateForEventsWithStartDate_endDate_calendars(&start, &end, None) };
        let events = unsafe { store.eventsMatchingPredicate(&predicate) };

        let mut out = Vec::new();
        for ev in events.iter() {
            let raw = unsafe {
                let declined = ev
                    .attendees()
                    .map(|list| {
                        list.iter().any(|p| {
                            p.isCurrentUser() && p.participantStatus() == EKParticipantStatus::Declined
                        })
                    })
                    .unwrap_or(false);
                let mut text_fields = Vec::new();
                if let Some(u) = ev.URL().and_then(|u| u.absoluteString()) {
                    text_fields.push(u.to_string());
                }
                if let Some(l) = ev.location() {
                    text_fields.push(l.to_string());
                }
                if let Some(n) = ev.notes() {
                    text_fields.push(n.to_string());
                }
                let uid = ev
                    .calendarItemExternalIdentifier()
                    .or_else(|| ev.eventIdentifier())
                    .map(|s| s.to_string())
                    .unwrap_or_default();
                RawEkEvent {
                    uid,
                    title: ev.title().to_string(),
                    start_ts: ev.startDate().timeIntervalSince1970(),
                    end_ts: ev.endDate().timeIntervalSince1970(),
                    all_day: ev.isAllDay(),
                    canceled: ev.status() == EKEventStatus::Canceled,
                    declined,
                    text_fields,
                }
            };
            if let Some(e) = to_calendar_event(raw) {
                out.push(e);
            }
        }
        Ok(out)
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use super::*;
    pub fn has_access() -> bool {
        false
    }
    pub fn request_access() -> Result<bool, String> {
        Err("macOS Calendar is only available on macOS".to_string())
    }
    pub fn fetch_events(_: DateTime<Utc>, _: DateTime<Utc>) -> Result<Vec<CalendarEvent>, String> {
        Err("macOS Calendar is only available on macOS".to_string())
    }
}

pub use imp::{fetch_events, has_access, request_access};

#[cfg(test)]
mod tests {
    use super::*;

    fn raw() -> RawEkEvent {
        RawEkEvent {
            uid: "abc@google.com".into(),
            title: " Sync ".into(),
            start_ts: 1_795_428_000.0,
            end_ts: 1_795_429_800.0,
            text_fields: vec!["Room 5".into(), "Join: https://meet.google.com/abc-defg-hij.".into()],
            ..Default::default()
        }
    }

    #[test]
    fn converts_meeting() {
        let e = to_calendar_event(raw()).unwrap();
        assert_eq!(e.title, "Sync");
        assert_eq!(e.start.timestamp(), 1_795_428_000);
        assert_eq!(e.end.unwrap().timestamp(), 1_795_429_800);
        assert_eq!(e.meeting_url.as_deref(), Some("https://meet.google.com/abc-defg-hij"));
    }

    #[test]
    fn skips_all_day_cancelled_declined() {
        assert!(to_calendar_event(RawEkEvent { all_day: true, ..raw() }).is_none());
        assert!(to_calendar_event(RawEkEvent { canceled: true, ..raw() }).is_none());
        assert!(to_calendar_event(RawEkEvent { declined: true, ..raw() }).is_none());
    }

    #[test]
    fn empty_title_and_bad_end() {
        let e = to_calendar_event(RawEkEvent { title: "".into(), end_ts: 0.0, ..raw() }).unwrap();
        assert_eq!(e.title, "Meeting");
        assert!(e.end.is_none());
    }
}
