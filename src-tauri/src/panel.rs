//! macOS NSPanel Definition
//!
//! NSPanel is required because NSWindow cannot appear above fullscreen apps.
//! Uses tauri-nspanel crate for the implementation.

#![allow(dead_code)]
#![allow(unused_doc_comments)]

#[cfg(target_os = "macos")]
use tauri::Manager;
#[cfg(target_os = "macos")]
use tauri_nspanel::tauri_panel;

/// Define OrbPanel as an NSPanel
/// - can_become_key_window: true allows the panel to receive keyboard input
/// - is_floating_panel: true makes it float above other windows
#[cfg(target_os = "macos")]
tauri_panel! {
    panel!(OrbPanel {
        config: {
            can_become_key_window: true,
            is_floating_panel: true
        }
    })
}

/// Transparent click-through fullscreen overlay panel for screen annotations.
/// - can_become_key_window: false ensures drawings never steal keyboard focus
/// - is_floating_panel: true allows drawings to appear above fullscreen apps
#[cfg(target_os = "macos")]
mod overlay_panel {
    use tauri::Manager;
    use tauri_nspanel::tauri_panel;

    tauri_panel! {
        panel!(OverlayPanel {
            config: {
                can_become_key_window: false,
                is_floating_panel: true
            }
        })
    }
}

#[cfg(target_os = "macos")]
pub use overlay_panel::OverlayPanel;
