//! Always-on-top "start recording?" panel for calendar meetings.
//!
//! A system notification is gone in seconds and may not be delivered at all, so
//! the reminder is drawn by the app itself and stays until the user answers.

use super::panel;
use super::scheduler::{CalendarState, CalendarStateHandle};
use chrono::{DateTime, Duration, Utc};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State, WebviewUrl, WebviewWindowBuilder, Wry};

const WINDOW_LABEL: &str = "meeting-prompt";
const WIDTH: f64 = 520.0;
const HEIGHT: f64 = 220.0;
/// Share of the free height left above the panel. A corner is where it got overlooked,
/// the exact middle is where the user works
const TOP_SHARE: f64 = 0.25;
/// A meeting without an end time keeps its prompt this long after the start
const DEFAULT_MEETING_MINUTES: i64 = 60;

/// The panel is gone: the main window drops its own "start recording" toast
const CLOSED_EVENT: &str = "calendar-prompt-closed";
/// The user pressed "Start recording" on the panel
const START_EVENT: &str = "calendar-start-recording";

#[derive(Debug, Clone, PartialEq)]
pub struct MeetingPrompt {
    pub title: String,
    pub start: DateTime<Utc>,
    pub end: Option<DateTime<Utc>>,
    /// "Not now" only hides the panel: it comes back when the meeting starts
    pub returns_at_start: bool,
}

/// What the panel page renders
#[derive(Debug, Clone, Serialize)]
pub struct PromptView {
    pub title: String,
    pub when: String,
    pub returns_at_start: bool,
}

#[derive(Debug, Clone, Serialize)]
struct StartRecordingPayload {
    title: String,
}

/// Nothing left to ask: a recording is running or the meeting is over.
pub fn is_stale(prompt: &MeetingPrompt, now: DateTime<Utc>, recording: bool) -> bool {
    let end = prompt
        .end
        .filter(|end| *end > prompt.start)
        .unwrap_or(prompt.start + Duration::minutes(DEFAULT_MEETING_MINUTES));
    recording || now >= end
}

/// "Starts in 2 minutes" / "Starting now" / "Started 1 minute ago"
pub fn when_text(start: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let seconds = (start - now).num_seconds();
    let minutes = (seconds.abs() + 30) / 60;
    let unit = if minutes == 1 { "minute" } else { "minutes" };
    match (minutes, seconds > 0) {
        (0, _) => "Starting now".to_string(),
        (_, true) => format!("Starts in {} {}", minutes, unit),
        (_, false) => format!("Started {} {} ago", minutes, unit),
    }
}

/// Top left corner of the panel inside a work area: centered, above the middle.
fn panel_origin(area_x: f64, area_y: f64, area_width: f64, area_height: f64) -> (f64, f64) {
    (
        area_x + (area_width - WIDTH) / 2.0,
        area_y + (area_height - HEIGHT) * TOP_SHARE,
    )
}

/// Logical position of the panel on the screen the cursor is on.
fn panel_position(app: &AppHandle<Wry>) -> Option<(f64, f64)> {
    let monitor = app
        .cursor_position()
        .ok()
        .and_then(|p| app.monitor_from_point(p.x, p.y).ok().flatten())
        .or_else(|| app.primary_monitor().ok().flatten())?;
    let scale = monitor.scale_factor();
    let area = monitor.work_area();
    Some(panel_origin(
        area.position.x as f64 / scale,
        area.position.y as f64 / scale,
        area.size.width as f64 / scale,
        area.size.height as f64 / scale,
    ))
}

/// Put the prompt on screen. An open panel picks the new prompt up on its next poll.
pub async fn show(app: &AppHandle<Wry>, state: &CalendarState, prompt: MeetingPrompt) -> tauri::Result<()> {
    *state.prompt.write().await = Some(prompt);
    if app.get_webview_window(WINDOW_LABEL).is_some() {
        return Ok(());
    }
    // A static page, not a Next route: the app shell would mount its providers
    // and event listeners a second time in this webview
    let mut builder = WebviewWindowBuilder::new(app, WINDOW_LABEL, WebviewUrl::App("meeting-prompt.html".into()))
        .title("Meeting reminder")
        .inner_size(WIDTH, HEIGHT)
        .decorations(false)
        .transparent(true)
        .shadow(false)
        .resizable(false)
        .always_on_top(true)
        .visible_on_all_workspaces(true)
        .skip_taskbar(true)
        // The user is in another app: do not take the keyboard, but let the first click hit a button
        .focused(false)
        .accept_first_mouse(true);
    if let Some((x, y)) = panel_position(app) {
        builder = builder.position(x, y);
    }
    match builder.build() {
        Ok(window) => {
            let native = window.clone();
            if let Err(e) = window.run_on_main_thread(move || panel::to_panel(&native)) {
                log::warn!("calendar: meeting prompt will not show over full-screen apps: {}", e);
            }
            log::info!("calendar: meeting prompt shown");
            Ok(())
        }
        Err(e) => {
            *state.prompt.write().await = None;
            Err(e)
        }
    }
}

fn close_window(app: &AppHandle<Wry>) {
    let Some(window) = app.get_webview_window(WINDOW_LABEL) else { return };
    // Queued ahead of the destroy below: a window destroyed while it is a panel aborts the app
    let native = window.clone();
    if let Err(e) = window.run_on_main_thread(move || panel::to_window(&native)) {
        log::warn!("calendar: meeting prompt left open, the main thread is unreachable: {}", e);
        return;
    }
    // destroy(), not close(): nothing to confirm, and the label must be free for the next prompt
    if let Err(e) = window.destroy() {
        log::warn!("calendar: failed to close meeting prompt: {}", e);
    }
}

/// Drop the prompt once it is stale, close the panel when nothing is left to show.
pub async fn refresh(app: &AppHandle<Wry>, state: &CalendarState) -> Option<MeetingPrompt> {
    let recording = crate::audio::recording_commands::is_recording().await;
    let mut slot = state.prompt.write().await;
    if slot.as_ref().is_some_and(|p| is_stale(p, Utc::now(), recording)) {
        *slot = None;
        log::info!("calendar: meeting prompt expired, recording={}", recording);
        let _ = app.emit(CLOSED_EVENT, ());
    }
    if slot.is_none() {
        close_window(app);
    }
    slot.clone()
}

/// Played by the app itself: the sound of a notification banner is not reliable.
#[cfg(target_os = "macos")]
pub fn chime() {
    std::thread::spawn(|| {
        if let Err(e) = std::process::Command::new("/usr/bin/afplay")
            .arg("/System/Library/Sounds/Glass.aiff")
            .status()
        {
            log::warn!("calendar: failed to play reminder sound: {}", e);
        }
    });
}

#[cfg(not(target_os = "macos"))]
pub fn chime() {}

#[tauri::command]
pub async fn calendar_prompt_current(
    app: AppHandle<Wry>,
    state: State<'_, CalendarStateHandle>,
) -> Result<Option<PromptView>, String> {
    let now = Utc::now();
    Ok(refresh(&app, &state).await.map(|p| PromptView {
        when: when_text(p.start, now),
        title: p.title,
        returns_at_start: p.returns_at_start,
    }))
}

/// Close the panel. With `start_recording` the main window is asked to start recording the meeting.
#[tauri::command]
pub async fn calendar_prompt_answer(
    start_recording: bool,
    app: AppHandle<Wry>,
    state: State<'_, CalendarStateHandle>,
) -> Result<(), String> {
    let prompt = state.prompt.write().await.take();
    if prompt.is_some() {
        log::info!("calendar: meeting prompt answered, start_recording={}", start_recording);
    }
    close_window(&app);
    let _ = app.emit(CLOSED_EVENT, ());

    let Some(prompt) = prompt.filter(|_| start_recording) else { return Ok(()) };
    if crate::audio::recording_commands::is_recording().await {
        return Ok(());
    }
    // Recording is started by the frontend: it owns device and model checks
    crate::tray::focus_main_window(&app);
    app.emit(START_EVENT, StartRecordingPayload { title: prompt.title })
        .map_err(|e| format!("Failed to ask the main window to start recording: {}", e))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    fn prompt(end: Option<&str>) -> MeetingPrompt {
        MeetingPrompt {
            title: "Daily".into(),
            start: at("2026-12-09T12:00:00Z"),
            end: end.map(at),
            returns_at_start: false,
        }
    }

    #[test]
    fn prompt_stays_until_the_meeting_ends() {
        let p = prompt(Some("2026-12-09T12:30:00Z"));

        assert!(!is_stale(&p, at("2026-12-09T11:59:00Z"), false));
        assert!(!is_stale(&p, at("2026-12-09T12:29:59Z"), false));
        assert!(is_stale(&p, at("2026-12-09T12:30:00Z"), false));
    }

    #[test]
    fn prompt_goes_away_once_recording_runs() {
        let p = prompt(Some("2026-12-09T12:30:00Z"));

        assert!(is_stale(&p, at("2026-12-09T12:01:00Z"), true));
    }

    #[test]
    fn meeting_without_a_usable_end_gets_a_default_length() {
        for end in [None, Some("2026-12-09T12:00:00Z")] {
            let p = prompt(end);

            assert!(!is_stale(&p, at("2026-12-09T12:59:59Z"), false));
            assert!(is_stale(&p, at("2026-12-09T13:00:00Z"), false));
        }
    }

    #[test]
    fn panel_sits_centered_above_the_middle_of_the_work_area() {
        let below_the_menu_bar = panel_origin(0.0, 30.0, 1680.0, 1020.0);
        let second_screen = panel_origin(1680.0, 0.0, 1920.0, 1080.0);

        assert_eq!(below_the_menu_bar, (580.0, 230.0));
        assert_eq!(second_screen, (2380.0, 215.0));
    }

    #[test]
    fn when_text_counts_whole_minutes_around_the_start() {
        let start = at("2026-12-09T12:00:00Z");

        assert_eq!(when_text(start, at("2026-12-09T11:50:00Z")), "Starts in 10 minutes");
        assert_eq!(when_text(start, at("2026-12-09T11:59:15Z")), "Starts in 1 minute");
        assert_eq!(when_text(start, at("2026-12-09T11:59:45Z")), "Starting now");
        assert_eq!(when_text(start, at("2026-12-09T12:00:20Z")), "Starting now");
        assert_eq!(when_text(start, at("2026-12-09T12:01:00Z")), "Started 1 minute ago");
        assert_eq!(when_text(start, at("2026-12-09T12:07:10Z")), "Started 7 minutes ago");
    }
}
