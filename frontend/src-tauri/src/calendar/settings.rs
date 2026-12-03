use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct CalendarSettings {
    /// Master switch for calendar reminders
    pub enabled: bool,
    /// ICS feed URLs (https:// or webcal://). Kept only on this machine.
    pub ics_urls: Vec<String>,
    /// Also read meetings from macOS Calendar (accounts in System Settings → Internet Accounts)
    pub use_macos_calendar: bool,
    /// Minutes before the meeting start to show a reminder notification
    pub minutes_before: Vec<u64>,
    /// At meeting start: bring Meetily to the front and offer to start recording
    pub prompt_at_start: bool,
    /// How often to re-download the feeds, in minutes
    pub refresh_minutes: u64,
    /// Stop recording after this many minutes without speech (0 = off)
    pub auto_stop_silence_minutes: u64,
    /// Stop recording shortly after the calendar meeting ends, once it goes quiet
    pub auto_stop_after_meeting_end: bool,
}

impl Default for CalendarSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            ics_urls: Vec::new(),
            use_macos_calendar: false,
            minutes_before: vec![2],
            prompt_at_start: true,
            refresh_minutes: 5,
            auto_stop_silence_minutes: 5,
            auto_stop_after_meeting_end: true,
        }
    }
}

impl CalendarSettings {
    /// Number of configured event sources (ICS feeds + macOS Calendar)
    pub fn source_count(&self) -> usize {
        self.ics_urls.len() + usize::from(self.use_macos_calendar)
    }

    pub fn normalized(mut self) -> Self {
        self.ics_urls = self
            .ics_urls
            .into_iter()
            .map(|u| u.trim().to_string())
            .filter(|u| !u.is_empty())
            .map(|u| match u.strip_prefix("webcal://") {
                Some(rest) => format!("https://{}", rest),
                None => u,
            })
            .collect();
        self.minutes_before.retain(|m| *m > 0 && *m <= 120);
        self.minutes_before.sort_unstable();
        self.minutes_before.dedup();
        self.refresh_minutes = self.refresh_minutes.clamp(1, 60);
        self.auto_stop_silence_minutes = self.auto_stop_silence_minutes.min(120);
        self
    }
}

fn settings_path() -> Result<PathBuf> {
    let mut path = dirs::config_dir().ok_or_else(|| anyhow!("Could not find config directory"))?;
    path.push("meetily");
    std::fs::create_dir_all(&path)?;
    path.push("calendar.json");
    Ok(path)
}

pub fn load() -> CalendarSettings {
    let Ok(path) = settings_path() else { return CalendarSettings::default() };
    match std::fs::read_to_string(&path) {
        Ok(s) => serde_json::from_str::<CalendarSettings>(&s)
            .map(|s| s.normalized())
            .unwrap_or_else(|e| {
                log::warn!("calendar: invalid settings file, using defaults: {}", e);
                CalendarSettings::default()
            }),
        Err(_) => CalendarSettings::default(),
    }
}

pub fn save(settings: &CalendarSettings) -> Result<()> {
    let path = settings_path()?;
    std::fs::write(&path, serde_json::to_string_pretty(settings)?)?;
    #[cfg(unix)]
    {
        // The ICS URL is a secret: keep the file readable by the user only
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}
