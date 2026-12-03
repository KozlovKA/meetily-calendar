//! Auto-stop recording when nobody has spoken for a while, or when the
//! calendar meeting is over and the room went quiet.
//!
//! Before stopping, Meetily shows a notification and an in-app toast with a
//! "Keep recording" button; the recording stops after a short countdown unless
//! someone speaks or the user clicks the button.

use super::ics::CalendarEvent;
use super::scheduler::CalendarStateHandle;
use super::settings::CalendarSettings;
use crate::audio::transcription::worker::{mark_speech_activity, speech_clock};
use crate::notifications::commands::NotificationManagerState;
use crate::notifications::{Notification, NotificationPriority, NotificationTimeout, NotificationType};
use chrono::Utc;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, Wry};

const TICK_SECONDS: u64 = 10;
/// Countdown between the warning and the actual stop
pub const COUNTDOWN_SECONDS: i64 = 60;
/// After the calendar meeting end, stop once there was no speech for this long
const AFTER_END_SILENCE_SECONDS: i64 = 60;
/// A recording "belongs" to a meeting if it started up to this long before it
const MEETING_MATCH_LEAD_SECONDS: i64 = 15 * 60;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StopReason {
    Silence { minutes: u64 },
    MeetingEnded { title: String },
}

impl StopReason {
    /// For logs: no meeting title
    fn log_label(&self) -> &'static str {
        match self {
            StopReason::Silence { .. } => "silence",
            StopReason::MeetingEnded { .. } => "meeting_ended",
        }
    }

    fn message(&self) -> String {
        match self {
            StopReason::Silence { minutes } => format!("No speech for {} minutes.", minutes),
            StopReason::MeetingEnded { title } => format!("\"{}\" has ended.", title),
        }
    }
}

/// The calendar meeting this recording was started for, if any: (title, end).
///
/// With back-to-back or overlapping meetings several can match, so take the one
/// that starts closest to the recording start; on a tie, the one ending last.
fn meeting_for_recording(events: &[CalendarEvent], started: i64) -> Option<(&str, i64)> {
    events
        .iter()
        .filter_map(|e| Some((e, e.start.timestamp(), e.end?.timestamp())))
        .filter(|(_, start, end)| started >= start - MEETING_MATCH_LEAD_SECONDS && started < *end)
        .min_by_key(|(_, start, end)| ((started - start).abs(), -end))
        .map(|(e, _, end)| (e.title.as_str(), end))
}

/// Pure decision: should a stop countdown begin now?
pub fn stop_reason(
    now: i64,
    started: i64,
    last_speech: i64,
    s: &CalendarSettings,
    events: &[CalendarEvent],
) -> Option<StopReason> {
    if started <= 0 {
        return None;
    }
    let silent_for = now - last_speech.max(started);

    if s.auto_stop_after_meeting_end && s.enabled {
        if let Some((title, end)) = meeting_for_recording(events, started) {
            if now >= end && silent_for >= AFTER_END_SILENCE_SECONDS {
                return Some(StopReason::MeetingEnded { title: title.to_string() });
            }
        }
    }
    if s.auto_stop_silence_minutes > 0 && silent_for >= s.auto_stop_silence_minutes as i64 * 60 {
        return Some(StopReason::Silence { minutes: s.auto_stop_silence_minutes });
    }
    None
}

#[derive(Debug, Clone, Serialize)]
struct PendingPayload {
    reason: StopReason,
    message: String,
    seconds: i64,
}

async fn notify(app: &AppHandle<Wry>, body: String) {
    let state = app.state::<NotificationManagerState<Wry>>();
    let lock = state.read().await;
    if let Some(manager) = lock.as_ref() {
        let n = Notification::new("Meetily", body, NotificationType::MeetingReminder(0))
            .with_priority(NotificationPriority::High)
            .with_timeout(NotificationTimeout::Seconds(15));
        if let Err(e) = manager.show_notification(n).await {
            log::error!("auto-stop: failed to show notification: {}", e);
        }
    }
}

struct Pending {
    since: i64,
    deadline: i64,
}

pub fn spawn_auto_stop(app: AppHandle<Wry>, state: CalendarStateHandle) {
    tauri::async_runtime::spawn(async move {
        let mut pending: Option<Pending> = None;
        log::info!("auto-stop: watcher started");
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(TICK_SECONDS)).await;

            let recording = crate::audio::recording_commands::is_recording().await;
            let paused = recording && crate::audio::recording_commands::is_recording_paused().await;
            if paused {
                // Time on pause is not silence: start counting again after resume
                mark_speech_activity();
            }
            if !recording || paused {
                if pending.take().is_some() {
                    let _ = app.emit("auto-stop-cancelled", ());
                }
                continue;
            }

            let now = Utc::now().timestamp();
            let (started, last_speech) = speech_clock();

            if let Some(p) = &pending {
                if last_speech > p.since {
                    log::info!("auto-stop: speech resumed, countdown cancelled");
                    pending = None;
                    let _ = app.emit("auto-stop-cancelled", ());
                } else if now >= p.deadline {
                    log::info!("auto-stop: stopping recording");
                    pending = None;
                    let _ = app.emit("auto-stop-cancelled", ());
                    crate::tray::stop_recording_handler(&app);
                }
                continue;
            }

            let s = state.settings.read().await.clone();
            let reason = {
                let events = state.events.read().await;
                stop_reason(now, started, last_speech, &s, &events)
            };
            if let Some(reason) = reason {
                let message = reason.message();
                log::info!("auto-stop: countdown started, reason={}", reason.log_label());
                pending = Some(Pending { since: now, deadline: now + COUNTDOWN_SECONDS });
                notify(&app, format!("{} Recording stops in {} seconds.", message, COUNTDOWN_SECONDS)).await;
                let _ = app.emit(
                    "auto-stop-pending",
                    PendingPayload { reason, message, seconds: COUNTDOWN_SECONDS },
                );
            }
        }
    });
}

/// "Keep recording" button: counts as activity, cancels the countdown.
#[tauri::command]
pub async fn auto_stop_snooze() -> Result<(), String> {
    mark_speech_activity();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::DateTime;

    fn ev(start: i64, end: i64) -> CalendarEvent {
        CalendarEvent {
            uid: "u".into(),
            title: "Daily".into(),
            start: DateTime::from_timestamp(start, 0).unwrap(),
            end: Some(DateTime::from_timestamp(end, 0).unwrap()),
            meeting_url: None,
        }
    }

    #[test]
    fn silence_threshold() {
        let s = CalendarSettings { auto_stop_silence_minutes: 5, ..Default::default() };
        assert_eq!(stop_reason(1000 + 299, 1000, 1000, &s, &[]), None);
        assert_eq!(stop_reason(1000 + 300, 1000, 1000, &s, &[]), Some(StopReason::Silence { minutes: 5 }));
        // recent speech resets the clock
        assert_eq!(stop_reason(1000 + 400, 1000, 1200, &s, &[]), None);
        let off = CalendarSettings { auto_stop_silence_minutes: 0, ..Default::default() };
        assert_eq!(stop_reason(100_000, 1000, 1000, &off, &[]), None);
    }

    #[test]
    fn back_to_back_meetings() {
        let s = CalendarSettings { enabled: true, auto_stop_silence_minutes: 0, ..Default::default() };
        let mut first = ev(10_000, 11_800);
        first.title = "First".into();
        let mut second = ev(11_800, 13_600);
        second.title = "Second".into();
        let events = vec![first, second];
        // Recording started 2 min before the second meeting, while the first was still on
        let started = 11_680;
        // First meeting is over and it is quiet: keep recording the second one
        assert_eq!(stop_reason(11_900, started, started, &s, &events), None);
        assert_eq!(
            stop_reason(13_700, started, 13_600, &s, &events),
            Some(StopReason::MeetingEnded { title: "Second".into() })
        );
        // Recording of the first meeting still ends with the first one
        assert_eq!(
            stop_reason(11_900, 10_010, 11_800, &s, &events),
            Some(StopReason::MeetingEnded { title: "First".into() })
        );
    }

    #[test]
    fn same_start_uses_the_longer_meeting() {
        let events = vec![ev(10_000, 13_600), ev(10_000, 10_900)];
        assert_eq!(meeting_for_recording(&events, 10_000), Some(("Daily", 13_600)));
    }

    #[test]
    fn meeting_end() {
        let s = CalendarSettings { enabled: true, auto_stop_silence_minutes: 0, ..Default::default() };
        let events = vec![ev(10_000, 11_800)]; // 30 min meeting
        // started 2 min before the meeting, still talking after end: keep going
        assert_eq!(stop_reason(11_900, 9_880, 11_890, &s, &events), None);
        // after end and quiet for a minute: stop
        assert_eq!(
            stop_reason(11_960, 9_880, 11_890, &s, &events),
            Some(StopReason::MeetingEnded { title: "Daily".into() })
        );
        // recording not related to the meeting (started an hour earlier)
        assert_eq!(stop_reason(11_960, 6_000, 11_890, &s, &events), None);
    }
}
