//! Calendar-based meeting reminders.
//!
//! Polls one or more ICS feeds (e.g. Google Calendar "Secret address in iCal
//! format") and/or the macOS Calendar (EventKit), and shortly before each
//! meeting shows a system notification reminding the user to start recording. At meeting start it brings the
//! Meetily window to the front and asks the frontend to show a
//! "Start recording" prompt pre-filled with the meeting title.

pub mod auto_stop;
pub mod commands;
pub mod ics;
pub mod macos;
pub mod scheduler;
pub mod settings;

pub use auto_stop::spawn_auto_stop;
pub use scheduler::{spawn_scheduler, CalendarState, CalendarStateHandle};
