//! Choice of the Linux window system.
//!
//! winit's Wayland backend neither delivers dropped files nor can set a window
//! icon, while its X11 backend does both (through XWayland on a Wayland desktop).

use eframe::EventLoopBuilderHook;

/// Makes the event loop use X11 where that is available; `None` leaves the
/// choice to winit.
#[cfg(target_os = "linux")]
pub fn event_loop_hook() -> Option<EventLoopBuilderHook> {
    use winit::platform::x11::EventLoopBuilderExtX11 as _;

    const X11_DISPLAY_VAR: &str = "DISPLAY";

    if !is_display_set(std::env::var_os(X11_DISPLAY_VAR).as_deref()) {
        return None;
    }
    Some(Box::new(|builder| {
        builder.with_x11();
    }))
}

#[cfg(not(target_os = "linux"))]
pub fn event_loop_hook() -> Option<EventLoopBuilderHook> {
    None
}

/// Whether the value of `DISPLAY` names an X server.
#[cfg(target_os = "linux")]
fn is_display_set(display: Option<&std::ffi::OsStr>) -> bool {
    display.is_some_and(|d| !d.is_empty())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn x11_is_preferred_only_where_a_display_is_set() {
        assert!(is_display_set(Some(OsStr::new(":0"))));
        assert!(!is_display_set(Some(OsStr::new(""))), "empty means no X server");
        assert!(!is_display_set(None), "a pure Wayland session keeps the Wayland backend");
    }
}
