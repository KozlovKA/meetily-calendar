use super::ics::{self, CalendarEvent};
use super::prompt::{self, MeetingPrompt};
use super::settings::{self, CalendarSettings};
use crate::notifications::commands::NotificationManagerState;
use crate::notifications::{Notification, NotificationPriority, NotificationTimeout, NotificationType};
use chrono::{DateTime, Duration, Utc};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tauri::{AppHandle, Emitter, Manager, Wry};
use tokio::sync::{Notify, RwLock};

const TICK_SECONDS: u64 = 20;
/// Wait this long before retrying when every calendar source failed
const RETRY_MINUTES: i64 = 1;
/// Tell the user once a calendar source has been failing for this long
const FAILURE_ALERT_MINUTES: i64 = 15;
/// A reminder still fires if we are at most this late (sleep, long tick)
const REMINDER_GRACE_MINUTES: i64 = 3;
/// The "start recording" prompt still fires this long after the meeting began
const START_GRACE_MINUTES: i64 = 5;

pub struct CalendarState {
    pub settings: RwLock<CalendarSettings>,
    pub events: RwLock<Vec<CalendarEvent>>,
    pub last_sync: RwLock<Option<DateTime<Utc>>>,
    /// When the last sync started, successful or not
    last_attempt: RwLock<Option<DateTime<Utc>>>,
    pub last_error: RwLock<Option<String>>,
    /// Meeting the always-on-top panel is asking about
    pub prompt: RwLock<Option<MeetingPrompt>>,
    force_sync: AtomicBool,
    wake: Notify,
}

pub type CalendarStateHandle = Arc<CalendarState>;

impl CalendarState {
    pub fn new() -> CalendarStateHandle {
        Arc::new(Self {
            settings: RwLock::new(settings::load()),
            events: RwLock::new(Vec::new()),
            last_sync: RwLock::new(None),
            last_attempt: RwLock::new(None),
            last_error: RwLock::new(None),
            prompt: RwLock::new(None),
            force_sync: AtomicBool::new(true),
            wake: Notify::new(),
        })
    }

    /// Ask the background loop to re-download feeds right away.
    pub fn request_sync(&self) {
        self.force_sync.store(true, Ordering::SeqCst);
        self.wake.notify_one();
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct MeetingStartingPayload {
    pub title: String,
    pub start: DateTime<Utc>,
    pub meeting_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Remind { key: String, event: CalendarEvent, minutes: u64 },
    Start { key: String, event: CalendarEvent },
}

/// Pure decision function: which reminders are due right now.
pub fn due_actions(
    events: &[CalendarEvent],
    now: DateTime<Utc>,
    s: &CalendarSettings,
    fired: &HashMap<String, DateTime<Utc>>,
) -> Vec<Action> {
    let mut out = Vec::new();
    for ev in events {
        // Remind only once per meeting tick: if several lead times are due at
        // once (e.g. app just launched), keep the closest one.
        let mut best: Option<u64> = None;
        for &m in &s.minutes_before {
            let fire_at = ev.start - Duration::minutes(m as i64);
            let key = format!("{}|{}|{}", ev.uid, ev.start.timestamp(), m);
            if now >= fire_at
                && now < fire_at + Duration::minutes(REMINDER_GRACE_MINUTES)
                && now < ev.start
                && !fired.contains_key(&key)
            {
                best = Some(best.map_or(m, |b| b.min(m)));
            }
        }
        if let Some(m) = best {
            out.push(Action::Remind {
                key: format!("{}|{}|{}", ev.uid, ev.start.timestamp(), m),
                event: ev.clone(),
                minutes: m,
            });
        }
        if s.prompt_at_start {
            let key = format!("{}|{}|start", ev.uid, ev.start.timestamp());
            if now >= ev.start
                && now < ev.start + Duration::minutes(START_GRACE_MINUTES)
                && !fired.contains_key(&key)
            {
                out.push(Action::Start { key, event: ev.clone() });
            }
        }
    }
    out
}

/// Pure decision: is it time to sync again? Failed syncs are retried sooner.
fn sync_due(
    now: DateTime<Utc>,
    last_attempt: Option<DateTime<Utc>>,
    last_sync: Option<DateTime<Utc>>,
    refresh_minutes: u64,
) -> bool {
    let Some(attempt) = last_attempt else { return true };
    let succeeded = last_sync.is_some_and(|t| t >= attempt);
    let wait = if succeeded { refresh_minutes as i64 } else { RETRY_MINUTES };
    now - attempt >= Duration::minutes(wait)
}

/// Tracks how long calendar sources have been failing, to warn once per outage.
#[derive(Default)]
struct FailureAlert {
    since: Option<DateTime<Utc>>,
    sent: bool,
}

impl FailureAlert {
    /// Feed the current state; returns true when the user should be warned now.
    fn update(&mut self, now: DateTime<Utc>, failing: bool) -> bool {
        if !failing {
            *self = Self::default();
            return false;
        }
        let since = *self.since.get_or_insert(now);
        if self.sent || now - since < Duration::minutes(FAILURE_ALERT_MINUTES) {
            return false;
        }
        self.sent = true;
        true
    }
}

/// Download and parse all feeds (and read macOS Calendar if enabled). Keeps previous events if every feed fails.
pub async fn sync(state: &CalendarState, s: &CalendarSettings) -> Result<usize, String> {
    *state.last_attempt.write().await = Some(Utc::now());
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .map_err(|e| e.to_string())?;
    let (from, to) = ics::default_window(Utc::now());

    let mut all = Vec::new();
    let mut errors = Vec::new();
    let mut ok_feeds = 0;
    for (i, url) in s.ics_urls.iter().enumerate() {
        let res = async {
            let resp = client.get(url).send().await.map_err(|e| e.without_url().to_string())?;
            if !resp.status().is_success() {
                return Err(format!("HTTP {}", resp.status()));
            }
            let body = resp.text().await.map_err(|e| e.without_url().to_string())?;
            if !body.contains("BEGIN:VCALENDAR") {
                return Err("response is not an iCalendar feed".to_string());
            }
            Ok(ics::parse_events(&body, from, to, ics::owner_from_url(url).as_deref()))
        }
        .await;
        match res {
            Ok(evs) => {
                ok_feeds += 1;
                all.extend(evs);
            }
            // Never log the URL itself: it contains the secret token
            Err(e) => errors.push(format!("calendar #{}: {}", i + 1, e)),
        }
    }
    if s.use_macos_calendar {
        match tauri::async_runtime::spawn_blocking(move || super::macos::fetch_events(from, to)).await {
            Ok(Ok(evs)) => {
                ok_feeds += 1;
                all.extend(evs);
            }
            Ok(Err(e)) => errors.push(format!("macOS Calendar: {}", e)),
            Err(e) => errors.push(format!("macOS Calendar: {}", e)),
        }
    }
    // The same meeting can come from an ICS feed and macOS Calendar
    all.sort_by(|a, b| a.start.cmp(&b.start).then_with(|| a.uid.cmp(&b.uid)));
    all.dedup_by(|a, b| a.uid == b.uid && a.start == b.start);

    let count = all.len();
    if ok_feeds > 0 || s.source_count() == 0 {
        *state.events.write().await = all;
        *state.last_sync.write().await = Some(Utc::now());
    }
    let err = if errors.is_empty() { None } else { Some(errors.join("; ")) };
    if let Some(e) = &err {
        log::warn!("calendar: sync problem: {}", e);
    }
    *state.last_error.write().await = err.clone();
    log::info!("calendar: synced {} feeds ok, {} events in window, errors: {}", ok_feeds, count, errors.len());

    match err {
        Some(e) if ok_feeds == 0 => Err(e),
        _ => Ok(count),
    }
}

async fn notify(app: &AppHandle<Wry>, title: String, body: String, minutes: u64) {
    let notif_state = app.state::<NotificationManagerState<Wry>>();
    let lock = notif_state.read().await;
    let notification = Notification::new(title, body, NotificationType::MeetingReminder(minutes))
        .with_priority(NotificationPriority::High)
        .with_timeout(NotificationTimeout::Seconds(15))
        // On macOS the app plays the sound itself, see prompt::chime
        .with_sound(!cfg!(target_os = "macos"));
    match lock.as_ref() {
        Some(manager) => {
            let settings = manager.get_settings().await;
            if settings.notification_sound && !settings.manual_dnd_mode {
                prompt::chime();
            }
            if let Err(e) = manager.show_notification(notification).await {
                log::error!("calendar: failed to show reminder: {}", e);
            }
        }
        None => log::warn!("calendar: notification manager not ready, reminder skipped"),
    }
}

/// Bounce the Dock icon until the user switches to Meetily (macOS "critical" attention).
fn request_attention(app: &AppHandle<Wry>) {
    if let Some(window) = app.get_webview_window("main") {
        if let Err(e) = window.request_user_attention(Some(tauri::UserAttentionType::Critical)) {
            log::warn!("calendar: failed to request user attention: {}", e);
        }
    }
}

async fn notify_broken(app: &AppHandle<Wry>, body: &str) {
    notify(app, "Calendar reminders are not working".to_string(), body.to_string(), 0).await;
}

/// Without access reminders would silently stop, so ask for it (once per launch)
/// and say so if the answer is no. Does not block the scheduler while the prompt is open.
fn ask_for_macos_access(app: AppHandle<Wry>, state: CalendarStateHandle) {
    tauri::async_runtime::spawn(async move {
        match tauri::async_runtime::spawn_blocking(super::macos::request_access).await {
            Ok(Ok(true)) => {
                log::info!("calendar: macOS Calendar access granted");
                state.request_sync();
            }
            other => {
                log::warn!("calendar: no macOS Calendar access: {:?}", other);
                notify_broken(
                    &app,
                    "Allow Meetily in System Settings → Privacy & Security → Calendars.",
                )
                .await;
            }
        }
    });
}

/// Show the always-on-top panel for this meeting. False when it could not be shown.
async fn show_prompt(
    app: &AppHandle<Wry>,
    state: &CalendarState,
    event: &CalendarEvent,
    returns_at_start: bool,
) -> bool {
    let prompt = MeetingPrompt {
        title: event.title.clone(),
        start: event.start,
        end: event.end,
        returns_at_start,
    };
    match prompt::show(app, state, prompt).await {
        Ok(()) => true,
        Err(e) => {
            log::error!("calendar: failed to show meeting prompt: {}", e);
            false
        }
    }
}

async fn run_action(app: &AppHandle<Wry>, state: &CalendarState, s: &CalendarSettings, action: &Action) {
    match action {
        Action::Remind { event, minutes, .. } => {
            let body = if *minutes == 1 {
                "Starts in 1 minute. Don't forget to start recording in Meetily.".to_string()
            } else {
                format!("Starts in {} minutes. Don't forget to start recording in Meetily.", minutes)
            };
            notify(app, event.title.clone(), body, *minutes).await;
            request_attention(app);
            show_prompt(app, state, event, s.prompt_at_start).await;
        }
        Action::Start { event, .. } => {
            notify(app, event.title.clone(), "Meeting is starting. Start recording?".to_string(), 0).await;
            // The panel sits above the meeting app, so the main window stays where it is
            if !show_prompt(app, state, event, false).await {
                crate::tray::focus_main_window(app);
            }
            let payload = MeetingStartingPayload {
                title: event.title.clone(),
                start: event.start,
                meeting_url: event.meeting_url.clone(),
            };
            if let Err(e) = app.emit("calendar-meeting-starting", payload) {
                log::error!("calendar: failed to emit meeting-starting event: {}", e);
            }
        }
    }
}

/// Start the background loop. Call once from app setup.
pub fn spawn_scheduler(app: AppHandle<Wry>, state: CalendarStateHandle) {
    tauri::async_runtime::spawn(async move {
        let mut fired: HashMap<String, DateTime<Utc>> = HashMap::new();
        let mut asked_for_access = false;
        let mut failure_alert = FailureAlert::default();
        log::info!("calendar: scheduler started");
        loop {
            let s = state.settings.read().await.clone();
            // The panel page polls too; this covers a page that failed to load
            prompt::refresh(&app, &state).await;
            if s.enabled && s.source_count() > 0 {
                if s.use_macos_calendar && !asked_for_access && !super::macos::has_access() {
                    asked_for_access = true;
                    ask_for_macos_access(app.clone(), state.clone());
                }

                let last_attempt = *state.last_attempt.read().await;
                let last_sync = *state.last_sync.read().await;
                let stale = sync_due(Utc::now(), last_attempt, last_sync, s.refresh_minutes);
                if state.force_sync.swap(false, Ordering::SeqCst) || stale {
                    let _ = sync(&state, &s).await;
                }
                let failing = state.last_error.read().await.is_some();
                if failure_alert.update(Utc::now(), failing) {
                    notify_broken(&app, "Open Meetily → Settings → General to see the error.").await;
                }

                let now = Utc::now();
                let actions = {
                    let events = state.events.read().await;
                    due_actions(&events, now, &s, &fired)
                };
                if !actions.is_empty() {
                    let recording = crate::audio::recording_commands::is_recording().await;
                    for action in &actions {
                        let (key, start) = match action {
                            Action::Remind { key, event, .. } | Action::Start { key, event } => (key, event.start),
                        };
                        if recording {
                            // Keep the start prompt pending: the previous meeting's recording
                            // may stop within the grace period of this one
                            if matches!(action, Action::Remind { .. }) {
                                fired.insert(key.clone(), start);
                            }
                            log::debug!("calendar: already recording, reminder suppressed");
                            continue;
                        }
                        fired.insert(key.clone(), start);
                        run_action(&app, &state, &s, action).await;
                    }
                }
                fired.retain(|_, start| *start > now - Duration::days(1));
            }

            tokio::select! {
                _ = tokio::time::sleep(std::time::Duration::from_secs(TICK_SECONDS)) => {}
                _ = state.wake.notified() => {}
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(start: &str) -> CalendarEvent {
        CalendarEvent {
            uid: "u".into(),
            title: "Daily".into(),
            start: DateTime::parse_from_rfc3339(start).unwrap().with_timezone(&Utc),
            end: None,
            meeting_url: None,
        }
    }
    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    #[test]
    fn reminder_and_start_windows() {
        let s = CalendarSettings { enabled: true, minutes_before: vec![2, 10], ..Default::default() };
        let events = vec![ev("2026-11-23T10:00:00Z")];
        let fired = HashMap::new();

        assert!(due_actions(&events, at("2026-11-23T09:49:00Z"), &s, &fired).is_empty());
        let a = due_actions(&events, at("2026-11-23T09:50:10Z"), &s, &fired);
        assert!(matches!(a.as_slice(), [Action::Remind { minutes: 10, .. }]));
        let a = due_actions(&events, at("2026-11-23T09:58:30Z"), &s, &fired);
        assert!(matches!(a.as_slice(), [Action::Remind { minutes: 2, .. }]));
        let a = due_actions(&events, at("2026-11-23T10:00:05Z"), &s, &fired);
        assert!(matches!(a.as_slice(), [Action::Start { .. }]));
        // Too late: nothing (e.g. laptop woke up an hour later)
        assert!(due_actions(&events, at("2026-11-23T10:30:00Z"), &s, &fired).is_empty());
    }

    #[test]
    fn warns_once_per_outage() {
        let t = at("2026-11-23T10:00:00Z");
        let after = |m| t + Duration::minutes(m);
        let mut a = FailureAlert::default();
        assert!(!a.update(t, true));
        assert!(!a.update(after(14), true)); // short outage: stay quiet
        assert!(a.update(after(15), true));
        assert!(!a.update(after(60), true)); // already told
        assert!(!a.update(after(61), false)); // recovered
        assert!(!a.update(after(62), true)); // a new outage starts its own clock
        assert!(a.update(after(77), true));
    }

    #[test]
    fn sync_pacing() {
        let t = at("2026-11-23T10:00:00Z");
        let after = |secs| t + Duration::seconds(secs);
        assert!(sync_due(t, None, None, 5));
        // success: next sync after refresh_minutes
        assert!(!sync_due(after(299), Some(t), Some(after(2)), 5));
        assert!(sync_due(after(300), Some(t), Some(after(2)), 5));
        // failure (never synced, or synced before this attempt): not on every tick
        assert!(!sync_due(after(20), Some(t), None, 5));
        assert!(sync_due(after(60), Some(t), None, 5));
        assert!(!sync_due(after(20), Some(t), Some(after(-300)), 5));
        assert!(sync_due(after(60), Some(t), Some(after(-300)), 5));
    }

    #[test]
    fn fires_once() {
        let s = CalendarSettings { enabled: true, minutes_before: vec![2], ..Default::default() };
        let events = vec![ev("2026-11-23T10:00:00Z")];
        let mut fired = HashMap::new();
        let now = at("2026-11-23T09:58:10Z");
        for a in due_actions(&events, now, &s, &fired) {
            if let Action::Remind { key, event, .. } = a {
                fired.insert(key, event.start);
            }
        }
        assert!(due_actions(&events, at("2026-11-23T09:58:30Z"), &s, &fired).is_empty());
    }
}
