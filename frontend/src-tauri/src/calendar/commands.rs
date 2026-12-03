use super::ics::CalendarEvent;
use super::scheduler::{self, CalendarStateHandle};
use super::settings::{self, CalendarSettings};
use chrono::{DateTime, Utc};
use serde::Serialize;
use tauri::State;

#[derive(Debug, Clone, Serialize)]
pub struct CalendarStatus {
    pub enabled: bool,
    pub feeds: usize,
    pub last_sync: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    /// Upcoming meetings (next ~36h), soonest first
    pub upcoming: Vec<CalendarEvent>,
}

#[tauri::command]
pub async fn calendar_get_settings(state: State<'_, CalendarStateHandle>) -> Result<CalendarSettings, String> {
    Ok(state.settings.read().await.clone())
}

#[tauri::command]
pub async fn calendar_set_settings(
    settings: CalendarSettings,
    state: State<'_, CalendarStateHandle>,
) -> Result<CalendarSettings, String> {
    let settings = settings.normalized();
    settings::save(&settings).map_err(|e| format!("Failed to save calendar settings: {}", e))?;
    *state.settings.write().await = settings.clone();
    if !settings.enabled || settings.source_count() == 0 {
        state.events.write().await.clear();
        *state.last_error.write().await = None;
    }
    state.request_sync();
    Ok(settings)
}

/// Download feeds now and return the resulting status (used by "Test" button).
#[tauri::command]
pub async fn calendar_sync_now(state: State<'_, CalendarStateHandle>) -> Result<CalendarStatus, String> {
    let s = state.settings.read().await.clone();
    if s.source_count() == 0 {
        return Err("Add a calendar link or turn on macOS Calendar first".to_string());
    }
    scheduler::sync(&state, &s).await?;
    calendar_get_status(state).await
}

/// Ask macOS for Calendar access (system prompt on first use). Returns true when granted.
#[tauri::command]
pub async fn calendar_request_macos_access() -> Result<bool, String> {
    tauri::async_runtime::spawn_blocking(super::macos::request_access)
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn calendar_get_status(state: State<'_, CalendarStateHandle>) -> Result<CalendarStatus, String> {
    let s = state.settings.read().await.clone();
    let now = Utc::now();
    let upcoming = state
        .events
        .read()
        .await
        .iter()
        .filter(|e| e.end.unwrap_or(e.start) >= now)
        .take(10)
        .cloned()
        .collect();
    Ok(CalendarStatus {
        enabled: s.enabled,
        feeds: s.source_count(),
        last_sync: *state.last_sync.read().await,
        last_error: state.last_error.read().await.clone(),
        upcoming,
    })
}
