//! Calendar-based meeting reminders.
//!
//! Polls one or more ICS feeds (e.g. Google Calendar "Secret address in iCal
//! format") and/or the macOS Calendar (EventKit), and shortly before each
//! meeting reminds the user to start recording: a sound, a system notification
//! and an always-on-top panel with a "Start recording" button that stays until
//! it is answered. The recording gets the meeting title.

pub mod auto_stop;
pub mod commands;
pub mod ics;
pub mod macos;
pub mod panel;
pub mod prompt;
pub mod scheduler;
pub mod settings;

pub use auto_stop::spawn_auto_stop;
pub use scheduler::{spawn_scheduler, CalendarState, CalendarStateHandle};
