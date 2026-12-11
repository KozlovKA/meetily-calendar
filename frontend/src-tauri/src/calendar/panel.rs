//! Shows the meeting prompt on top of full-screen apps.
//!
//! macOS puts only a non-activating `NSPanel` on another app's full-screen Space. A plain
//! window stays on the desktop Space at any level, so a user who works in a full-screen app
//! never sees it. The prompt window is therefore turned into a panel while it is open.

#[cfg(target_os = "macos")]
pub use native::{to_panel, to_window};

#[cfg(not(target_os = "macos"))]
pub fn to_panel(_window: &tauri::WebviewWindow<tauri::Wry>) {}

#[cfg(not(target_os = "macos"))]
pub fn to_window(_window: &tauri::WebviewWindow<tauri::Wry>) {}

#[cfg(target_os = "macos")]
mod native {
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2::{class, ffi, msg_send};
    use std::sync::atomic::{AtomicPtr, Ordering};
    use tauri::{WebviewWindow, Wry};

    /// `NSWindowStyleMaskNonactivatingPanel`
    const NONACTIVATING_PANEL: usize = 1 << 7;
    /// `NSWindowCollectionBehaviorFullScreenAuxiliary`
    const FULL_SCREEN_AUXILIARY: usize = 1 << 8;

    /// Class of the prompt window before it became a panel, null while it is a window.
    ///
    /// WebKit observes the window through KVO, and that registration lives in this class.
    /// A window destroyed as a panel fails to remove the observer: the exception aborts the app
    static WINDOW_CLASS: AtomicPtr<AnyClass> = AtomicPtr::new(std::ptr::null_mut());

    fn ns_window(window: &WebviewWindow<Wry>) -> Option<*mut AnyObject> {
        match window.ns_window() {
            Ok(ns_window) => Some(ns_window.cast()),
            Err(e) => {
                log::warn!("calendar: no native window for the meeting prompt: {}", e);
                None
            }
        }
    }

    /// Turn the window into a panel that joins the Space of a full-screen app. Main thread only.
    pub fn to_panel(window: &WebviewWindow<Wry>) {
        let Some(ns_window) = ns_window(window) else { return };
        // SAFETY: on the main thread, with a live NSWindow. NSPanel adds no instance
        // variables to NSWindow, so the object layout fits the new class
        unsafe {
            let window_class = ffi::object_setClass(ns_window, class!(NSPanel));
            WINDOW_CLASS.store(window_class.cast_mut(), Ordering::SeqCst);
            let style: usize = msg_send![ns_window, styleMask];
            let _: () = msg_send![ns_window, setStyleMask: style | NONACTIVATING_PANEL];
            let behavior: usize = msg_send![ns_window, collectionBehavior];
            let _: () = msg_send![ns_window, setCollectionBehavior: behavior | FULL_SCREEN_AUXILIARY];
            // The window was ordered in as a plain window, on the desktop Space
            let _: () = msg_send![ns_window, orderFrontRegardless];
        }
    }

    /// Give the window its own class back. Must run before the window is destroyed. Main thread only.
    pub fn to_window(window: &WebviewWindow<Wry>) {
        let Some(ns_window) = ns_window(window) else { return };
        let window_class = WINDOW_CLASS.swap(std::ptr::null_mut(), Ordering::SeqCst);
        if window_class.is_null() {
            return;
        }
        // SAFETY: on the main thread, with a live NSWindow that had this class before `to_panel`
        unsafe {
            let style: usize = msg_send![ns_window, styleMask];
            let _: () = msg_send![ns_window, setStyleMask: style & !NONACTIVATING_PANEL];
            ffi::object_setClass(ns_window, window_class);
        }
    }
}
