#[cfg(desktop)]
use crate::native_clipboard::{ClipboardSensitivity, NativeClipboard};
use copywraith_core::models::ClipboardFlavors;
use tauri::Manager;

#[cfg(target_os = "macos")]
use tauri::Emitter;

#[cfg(target_os = "macos")]
pub fn remember_frontmost_app(app: &tauri::AppHandle) {
    if let Some(name) = detect_frontmost_app_name() {
        let state = app.state::<crate::AppState>();
        let lock_result = state.last_focused_app.lock();
        if let Ok(mut slot) = lock_result {
            *slot = Some(name);
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub fn remember_frontmost_app(_app: &tauri::AppHandle) {}

#[cfg(target_os = "macos")]
pub fn start_frontmost_app_cache(app: &tauri::AppHandle) {
    let app_handle = app.clone();
    std::thread::Builder::new()
        .name("frontmost-app-cache".into())
        .spawn(move || {
            loop {
                // Only the native workspace lookup runs here. It returns None
                // when Copywraith itself is frontmost or the lookup fails, so
                // the cache retains the last real app without spawning
                // osascript once per second while the popup is focused.
                if let Some(name) = frontmost_name_for_cache(native_frontmost()) {
                    let state = app_handle.state::<crate::AppState>();
                    let lock_result = state.last_focused_app.lock();
                    if let Ok(mut slot) = lock_result {
                        *slot = Some(name);
                    }
                }
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
        })
        .expect("failed to spawn frontmost-app-cache thread");
}

#[cfg(not(target_os = "macos"))]
pub fn start_frontmost_app_cache(_app: &tauri::AppHandle) {}

#[cfg(desktop)]
pub fn restore_previous_focus(app: &tauri::AppHandle) {
    let target_app = {
        let state = app.state::<crate::AppState>();
        let lock_result = state.last_focused_app.lock();
        match lock_result {
            Ok(slot) => slot.clone(),
            Err(_) => None,
        }
    };

    #[cfg(target_os = "macos")]
    if let Some(name) = target_app {
        std::thread::spawn(move || {
            let escaped = name.replace('\\', "\\\\").replace('"', "\\\"");
            let _ = std::process::Command::new("osascript")
                .arg("-e")
                .arg("try")
                .arg("-e")
                .arg(format!("tell application \"{}\" to activate", escaped))
                .arg("-e")
                .arg("end try")
                .output();
        });
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = target_app;
    }
}

/// Paste the most recent clipboard entry as plaintext
pub fn paste_most_recent_plaintext(app: &tauri::AppHandle) {
    let state = app.state::<crate::AppState>();
    if let Ok(Some(entry)) = state.storage.get_most_recent_entry() {
        if let Some(text) = entry.plain_text_for_paste() {
            // Write plaintext to clipboard and simulate paste
            if let Err(error) = write_and_paste_text(app, &text, entry.sensitive.into()) {
                log::error!("Failed to paste most recent entry: {error}");
            }
        }
    }
}

/// Write multiple text flavors (plain/html/rtf) in one transaction and paste.
pub(crate) fn write_and_paste_flavors(
    app: &tauri::AppHandle,
    flavors: &ClipboardFlavors,
    sensitivity: ClipboardSensitivity,
) -> Result<(), String> {
    let target_app = preferred_paste_target(app);
    let clipboard = app.state::<NativeClipboard>();
    clipboard.write_flavors(flavors, sensitivity)?;
    crate::hide_popup_window_for_paste(app);
    simulate_paste(app.clone(), target_app);
    Ok(())
}

/// Write file-list clipboard content and simulate paste.
pub(crate) fn write_and_paste_files(
    app: &tauri::AppHandle,
    files: &[String],
    sensitivity: ClipboardSensitivity,
) -> Result<(), String> {
    let target_app = preferred_paste_target(app);
    let clipboard = app.state::<NativeClipboard>();
    clipboard.write_files(files, sensitivity)?;
    crate::hide_popup_window_for_paste(app);
    simulate_paste(app.clone(), target_app);
    Ok(())
}

/// Write text to clipboard and simulate Cmd+V / Ctrl+V
pub(crate) fn write_and_paste_text(
    app: &tauri::AppHandle,
    text: &str,
    sensitivity: ClipboardSensitivity,
) -> Result<(), String> {
    let target_app = preferred_paste_target(app);
    let clipboard = app.state::<NativeClipboard>();
    clipboard.write_text(text, sensitivity)?;
    crate::hide_popup_window_for_paste(app);
    simulate_paste(app.clone(), target_app);
    Ok(())
}

/// Write image data to clipboard and simulate paste
pub(crate) fn write_and_paste_image(
    app: &tauri::AppHandle,
    image_data: &[u8],
    sensitivity: ClipboardSensitivity,
) -> Result<(), String> {
    let target_app = preferred_paste_target(app);
    let clipboard = app.state::<NativeClipboard>();
    clipboard.write_image(image_data, sensitivity)?;
    crate::hide_popup_window_for_paste(app);
    simulate_paste(app.clone(), target_app);
    Ok(())
}

#[cfg(any(target_os = "macos", test))]
const MODIFIER_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(25);
#[cfg(target_os = "macos")]
const MODIFIER_RELEASE_WAIT_STEPS: usize = 20;

/// Poll until no paste modifier is held, up to `max_waits` sleeps. Returns
/// whether the modifiers were released; callers proceed after the bound so a
/// stuck key cannot swallow the paste.
#[cfg(any(target_os = "macos", test))]
fn wait_for_modifiers_released(
    mut modifiers_held: impl FnMut() -> bool,
    mut sleep: impl FnMut(std::time::Duration),
    max_waits: usize,
) -> bool {
    for _ in 0..max_waits {
        if !modifiers_held() {
            return true;
        }
        sleep(MODIFIER_POLL_INTERVAL);
    }
    !modifiers_held()
}

// NSEventModifierFlagShift (0x20000), Control (0x40000) and Option (0x80000).
// Command is deliberately absent: it is part of Cmd+V itself and a held
// Command (for example after Cmd+2) does not change the paste. Caps Lock
// (0x10000) and Fn (0x800000) are outside the mask for the same reason.
#[cfg(any(target_os = "macos", test))]
const MODIFIERS_THAT_CHANGE_PASTE: usize = 0x000E_0000;

#[cfg(any(target_os = "macos", test))]
fn modifiers_that_change_paste(flags: usize) -> bool {
    flags & MODIFIERS_THAT_CHANGE_PASTE != 0
}

#[cfg(target_os = "macos")]
fn modifiers_held() -> bool {
    use tauri_nspanel::objc::{class, msg_send, sel, sel_impl};

    let flags: usize = unsafe { msg_send![class!(NSEvent), modifierFlags] };
    modifiers_that_change_paste(flags)
}

/// Simulate a paste keystroke.
///
/// On macOS we use AppleScript/System Events because it is more reliable than
/// synthetic key events for the popup flow.
/// Other platforms currently only write to clipboard and log a warning.
fn simulate_paste(app: tauri::AppHandle, target_app: Option<String>) {
    #[cfg(target_os = "macos")]
    std::thread::spawn(move || {
        // The global shortcut fires on release, but its modifiers can still be
        // down for a moment. Wait briefly so Cmd+V is not read as Paste and
        // Match Style or ignored by the target app.
        if !wait_for_modifiers_released(
            modifiers_held,
            std::thread::sleep,
            MODIFIER_RELEASE_WAIT_STEPS,
        ) {
            log::debug!("Modifiers stayed held; pasting after the bounded wait");
        }

        let accessibility_trusted = is_accessibility_trusted();

        // Warn early if Accessibility permission is missing.  We do NOT bail
        // out — the osascript must still run so the `activate` line restores
        // focus to the target app.  Only the `keystroke` line requires
        // Accessibility; it will fail and the stderr-capture below will
        // surface the error to the user.
        if !accessibility_trusted {
            log::warn!(
                "Accessibility permission not granted — the paste keystroke \
                 will likely fail.  Grant access in System Settings > Privacy \
                 & Security > Accessibility."
            );
        }

        // Give macOS time to complete the popup hide and begin refocusing the
        // previous app.  100 ms is sufficient for the window-server
        // round-trip on modern hardware.
        std::thread::sleep(std::time::Duration::from_millis(100));

        // Primary path: keystroke "v" with command modifier.
        let primary_result = run_macos_paste_script(target_app.as_deref(), false);

        match primary_result {
            Ok(output) if output.status.success() => {
                log::debug!("Paste simulation succeeded");
            }
            Ok(output) => {
                let stderr = stderr_text(&output);
                log::error!(
                    "osascript paste simulation failed (status {}): {}",
                    output.status,
                    stderr
                );

                // Secondary fallback: key-code based paste can succeed in apps
                // where literal keystroke simulation is flaky.
                if accessibility_trusted {
                    match run_macos_paste_script(target_app.as_deref(), true) {
                        Ok(fallback_output) if fallback_output.status.success() => {
                            log::warn!(
                                "Primary paste simulation failed, but key-code fallback succeeded"
                            );
                            return;
                        }
                        Ok(fallback_output) => {
                            let fallback_stderr = stderr_text(&fallback_output);
                            log::error!(
                                "osascript key-code fallback failed (status {}): {}",
                                fallback_output.status,
                                fallback_stderr
                            );
                        }
                        Err(e) => {
                            log::error!("Failed to run osascript fallback: {}", e);
                        }
                    }
                }

                let msg = classify_macos_paste_error(&stderr);
                emit_paste_failed(&app, &msg);
            }
            Err(e) => {
                log::error!("Failed to run osascript: {}", e);
                emit_paste_failed(&app, &format!("Failed to run paste simulation: {}", e));
            }
        }
    });

    #[cfg(target_os = "linux")]
    {
        crate::linux::simulate_paste(app, target_app);
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = target_app;
        let _ = app;
        log::warn!("Simulated paste is not implemented on this platform");
    }
}

#[cfg(target_os = "macos")]
fn run_macos_paste_script(
    target_app: Option<&str>,
    use_key_code: bool,
) -> std::io::Result<std::process::Output> {
    let mut command = std::process::Command::new("osascript");

    if let Some(target_app_name) = target_app {
        let escaped_name = target_app_name.replace('\\', "\\\\").replace('"', "\\\"");

        // Keep activation in a `try` block so name-resolution failures do not
        // abort the script before we even attempt Cmd+V.
        command
            .arg("-e")
            .arg("try")
            .arg("-e")
            .arg(format!("tell application \"{}\" to activate", escaped_name))
            .arg("-e")
            .arg("end try")
            .arg("-e")
            .arg("delay 0.14");
    }

    let paste_line = if use_key_code {
        "tell application \"System Events\" to key code 9 using {command down}"
    } else {
        "tell application \"System Events\" to keystroke \"v\" using {command down}"
    };

    command.arg("-e").arg(paste_line).output()
}

#[cfg(target_os = "macos")]
fn stderr_text(output: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if stderr.is_empty() {
        "<no stderr>".to_string()
    } else {
        stderr
    }
}

#[cfg(target_os = "macos")]
fn classify_macos_paste_error(stderr: &str) -> String {
    let lower = stderr.to_ascii_lowercase();

    if lower.contains("assistive")
        || lower.contains("-1719")
        || lower.contains("1002")
        || lower.contains("not allowed")
    {
        return "Accessibility permission required. Open System Settings -> Privacy & Security -> Accessibility and enable Copywraith.".to_string();
    }

    if lower.contains("can't get application") || lower.contains("can't get process") {
        return "Could not target the previously focused app for paste. Refocus the destination field and try again.".to_string();
    }

    if stderr == "<no stderr>" {
        return "Paste simulation failed for an unknown reason.".to_string();
    }

    format!("Paste simulation failed: {}", stderr)
}

#[cfg(target_os = "macos")]
fn emit_paste_failed(app: &tauri::AppHandle, message: &str) {
    if let Some(popup) = app.get_webview_window("popup") {
        crate::show_popup_and_panel_on_main_thread(app, &popup);
    }

    let _ = app.emit("paste-failed", message.to_string());
}

/// Check whether this process has Accessibility (assistive access) permission.
///
/// Uses the `AXIsProcessTrusted()` function from the ApplicationServices
/// framework.  Returns `true` when the app is listed and enabled in
/// System Settings > Privacy & Security > Accessibility.
#[cfg(target_os = "macos")]
fn is_accessibility_trusted() -> bool {
    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn AXIsProcessTrusted() -> u8;
    }
    unsafe { AXIsProcessTrusted() != 0 }
}

#[cfg(target_os = "macos")]
fn preferred_paste_target(app: &tauri::AppHandle) -> Option<String> {
    let remembered = {
        let state = app.state::<crate::AppState>();
        let lock_result = state.last_focused_app.lock();
        match lock_result {
            Ok(slot) => slot.clone(),
            Err(_) => None,
        }
    };

    // Keep this path fast: avoid synchronous osascript fallback while handling
    // a user paste action.
    remembered.or_else(detect_frontmost_app_name_native)
}

#[cfg(not(target_os = "macos"))]
fn preferred_paste_target(_app: &tauri::AppHandle) -> Option<String> {
    None
}

#[cfg(any(target_os = "macos", test))]
#[derive(Debug, Clone, PartialEq, Eq)]
enum NativeFrontmost {
    Name(String),
    /// Copywraith's own popup (or a helper of it) is frontmost.
    SelfApp,
    /// NSWorkspace could not name the frontmost application.
    Unavailable,
}

#[cfg(target_os = "macos")]
fn detect_frontmost_app_name() -> Option<String> {
    resolve_frontmost_name(native_frontmost(), detect_frontmost_app_name_via_osascript)
}

#[cfg(target_os = "macos")]
fn detect_frontmost_app_name_native() -> Option<String> {
    match native_frontmost() {
        NativeFrontmost::Name(name) => Some(name),
        NativeFrontmost::SelfApp | NativeFrontmost::Unavailable => None,
    }
}

#[cfg(any(target_os = "macos", test))]
fn classify_native_frontmost(name: &str) -> NativeFrontmost {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return NativeFrontmost::Unavailable;
    }
    if is_copywraith_app_name(trimmed) {
        NativeFrontmost::SelfApp
    } else {
        NativeFrontmost::Name(trimmed.to_string())
    }
}

#[cfg(any(target_os = "macos", test))]
fn is_copywraith_app_name(name: &str) -> bool {
    name.to_ascii_lowercase().contains("copywraith")
}

/// What the one-second source-app cache should store. Copywraith being
/// frontmost is not a lookup failure, so it must not trigger a fallback.
#[cfg(any(target_os = "macos", test))]
fn frontmost_name_for_cache(lookup: NativeFrontmost) -> Option<String> {
    match lookup {
        NativeFrontmost::Name(name) => Some(name),
        NativeFrontmost::SelfApp | NativeFrontmost::Unavailable => None,
    }
}

/// Use the AppleScript fallback only when NSWorkspace could not answer. On a
/// shortcut while the popup is already frontmost, NSWorkspace names Copywraith
/// and the fallback must not run.
#[cfg(any(target_os = "macos", test))]
fn resolve_frontmost_name(
    lookup: NativeFrontmost,
    fallback: impl FnOnce() -> Option<String>,
) -> Option<String> {
    match lookup {
        NativeFrontmost::Name(name) => Some(name),
        NativeFrontmost::SelfApp => None,
        NativeFrontmost::Unavailable => fallback(),
    }
}

#[cfg(target_os = "macos")]
fn native_frontmost() -> NativeFrontmost {
    use tauri_nspanel::objc::rc::autoreleasepool;
    use tauri_nspanel::objc::runtime::Object;
    use tauri_nspanel::objc::{class, msg_send, sel, sel_impl};
    use tauri_nspanel::objc_foundation::{INSString, NSString};

    autoreleasepool(|| unsafe {
        let workspace: *mut Object = msg_send![class!(NSWorkspace), sharedWorkspace];
        if workspace.is_null() {
            return NativeFrontmost::Unavailable;
        }

        let frontmost_application: *mut Object = msg_send![workspace, frontmostApplication];
        if frontmost_application.is_null() {
            return NativeFrontmost::Unavailable;
        }

        let localized_name: *mut Object = msg_send![frontmost_application, localizedName];
        if localized_name.is_null() {
            return NativeFrontmost::Unavailable;
        }

        let app_name = (&*(localized_name as *mut NSString)).as_str();
        classify_native_frontmost(app_name)
    })
}

#[cfg(target_os = "macos")]
fn detect_frontmost_app_name_via_osascript() -> Option<String> {
    let output = std::process::Command::new("osascript")
        .arg("-e")
        .arg("tell application \"System Events\" to get name of first process whose frontmost is true")
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }

    let app_name = String::from_utf8_lossy(&output.stdout).trim().to_string();
    sanitize_target_app_name(app_name)
}

#[cfg(target_os = "macos")]
fn sanitize_target_app_name(app_name: String) -> Option<String> {
    match classify_native_frontmost(&app_name) {
        NativeFrontmost::Name(name) => Some(name),
        NativeFrontmost::SelfApp | NativeFrontmost::Unavailable => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn self_frontmost_never_runs_the_apple_script_fallback() {
        let mut fallback_calls = 0;
        let result = resolve_frontmost_name(NativeFrontmost::SelfApp, || {
            fallback_calls += 1;
            Some("Copywraith".to_string())
        });
        assert_eq!(result, None);
        assert_eq!(fallback_calls, 0);

        let result = resolve_frontmost_name(NativeFrontmost::Name("Notes".into()), || {
            fallback_calls += 1;
            Some("Terminal".to_string())
        });
        assert_eq!(result.as_deref(), Some("Notes"));
        assert_eq!(fallback_calls, 0);

        let result = resolve_frontmost_name(NativeFrontmost::Unavailable, || {
            fallback_calls += 1;
            Some("Terminal".to_string())
        });
        assert_eq!(result.as_deref(), Some("Terminal"));
        assert_eq!(fallback_calls, 1);
    }

    #[test]
    fn native_lookup_classifies_self_other_and_unavailable() {
        assert_eq!(
            classify_native_frontmost("  Notes \n"),
            NativeFrontmost::Name("Notes".into())
        );
        assert_eq!(
            classify_native_frontmost("   "),
            NativeFrontmost::Unavailable
        );
        for own in ["Copywraith", "copywraith", "Copywraith Dev"] {
            assert_eq!(
                classify_native_frontmost(own),
                NativeFrontmost::SelfApp,
                "{own}"
            );
        }
    }

    #[test]
    fn cache_retains_previous_app_for_self_and_unavailable_lookups() {
        assert_eq!(
            frontmost_name_for_cache(NativeFrontmost::Name("Notes".into())).as_deref(),
            Some("Notes")
        );
        assert_eq!(frontmost_name_for_cache(NativeFrontmost::SelfApp), None);
        assert_eq!(frontmost_name_for_cache(NativeFrontmost::Unavailable), None);
    }
}

#[cfg(test)]
mod modifier_wait_tests {
    use super::*;

    #[test]
    fn only_shift_control_and_option_change_the_paste() {
        const CAPS_LOCK: usize = 1 << 16;
        const SHIFT: usize = 1 << 17;
        const CONTROL: usize = 1 << 18;
        const OPTION: usize = 1 << 19;
        const COMMAND: usize = 1 << 20;
        const FUNCTION: usize = 1 << 23;

        assert!(!modifiers_that_change_paste(0));
        assert!(!modifiers_that_change_paste(COMMAND));
        assert!(!modifiers_that_change_paste(CAPS_LOCK));
        assert!(!modifiers_that_change_paste(FUNCTION));
        assert!(!modifiers_that_change_paste(CAPS_LOCK | COMMAND | FUNCTION));
        assert!(modifiers_that_change_paste(COMMAND | SHIFT));
        assert!(modifiers_that_change_paste(COMMAND | CONTROL));
        assert!(modifiers_that_change_paste(COMMAND | OPTION));
        assert!(modifiers_that_change_paste(SHIFT));
        assert!(modifiers_that_change_paste(CONTROL));
        assert!(modifiers_that_change_paste(OPTION));
    }

    #[test]
    fn modifiers_already_up_do_not_sleep() {
        let mut sleeps = 0;
        assert!(wait_for_modifiers_released(|| false, |_| sleeps += 1, 20));
        assert_eq!(sleeps, 0);
    }

    #[test]
    fn releases_are_observed_within_the_bound() {
        let states = [true, true, false];
        let mut index = 0;
        let mut sleeps = 0;
        assert!(wait_for_modifiers_released(
            || {
                let state = states[index];
                index += 1;
                state
            },
            |duration| {
                assert_eq!(duration, MODIFIER_POLL_INTERVAL);
                sleeps += 1;
            },
            20
        ));
        assert_eq!(sleeps, 2);
    }

    #[test]
    fn stuck_modifiers_do_not_wait_forever() {
        let mut sleeps = 0;
        assert!(!wait_for_modifiers_released(|| true, |_| sleeps += 1, 3));
        assert_eq!(sleeps, 3);
    }
}
