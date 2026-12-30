#[cfg(desktop)]
use crate::native_clipboard::{ClipboardSensitivity, NativeClipboard};
use copywraith_core::models::ClipboardFlavors;
use tauri::Manager;

#[cfg(any(target_os = "macos", target_os = "windows"))]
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

#[cfg(target_os = "windows")]
pub fn remember_frontmost_app(app: &tauri::AppHandle) {
    let state = app.state::<crate::AppState>();
    // A shortcut while the popup is the active window (to close it or run a
    // plaintext paste) must keep the target remembered from when it opened.
    if state.popup_open.load(std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    if let Some(window) = windows_foreign_foreground_window() {
        state
            .last_foreground_window
            .store(window, std::sync::atomic::Ordering::SeqCst);
    }
}

#[cfg(target_os = "windows")]
pub fn clear_remembered_foreground(app: &tauri::AppHandle) {
    let state = app.state::<crate::AppState>();
    state
        .last_foreground_window
        .store(0, std::sync::atomic::Ordering::SeqCst);
}

/// Forget the target for a paste that did not come from a shortcut of the
/// target app (tray menu, command-line plaintext paste, non-shortcut open).
#[cfg(desktop)]
pub fn forget_paste_target(app: &tauri::AppHandle) {
    #[cfg(target_os = "macos")]
    {
        if let Ok(mut slot) = app.state::<crate::AppState>().last_focused_app.lock() {
            *slot = None;
        }
    }
    #[cfg(target_os = "windows")]
    {
        clear_remembered_foreground(app);
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = app;
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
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

    #[cfg(target_os = "windows")]
    {
        let _ = target_app;
        let window = {
            let state = app.state::<crate::AppState>();
            state
                .last_foreground_window
                .load(std::sync::atomic::Ordering::SeqCst)
        };
        if window != 0 {
            focus_window(window);
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = target_app;
        let _ = app;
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

    #[cfg(target_os = "windows")]
    {
        let _ = target_app;
        let remembered = {
            let state = app.state::<crate::AppState>();
            state
                .last_foreground_window
                .load(std::sync::atomic::Ordering::SeqCst)
        };
        let target = (remembered != 0).then_some(remembered);
        std::thread::spawn(move || {
            // Let the popup finish hiding before focusing the target and
            // sending Ctrl+V there.
            std::thread::sleep(std::time::Duration::from_millis(80));
            if let Some(target) = target {
                focus_window(target);
            }
            let foreground = match target {
                Some(target) => wait_for_foreground(target),
                None => foreground_window_handle(),
            };
            let events = plan_windows_paste(target, foreground, read_held_paste_keys());
            let sent = match events {
                Some(events) => match send_windows_input(&events) {
                    Ok(()) => true,
                    Err(error) => {
                        log::warn!("Windows paste input failed: {error}");
                        false
                    }
                },
                None => {
                    log::warn!(
                        "Not sending Ctrl+V on Windows: the remembered window is missing or not in front"
                    );
                    false
                }
            };
            if !sent {
                let _ = app.emit(
                    "paste-manual",
                    "Copied to clipboard. Press Ctrl+V to paste.".to_string(),
                );
            }
        });
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = target_app;
        let _ = app;
        log::warn!("Simulated paste is not implemented on this platform");
    }
}

/// Modifier keys physically held when Copywraith is about to send Ctrl+V.
#[cfg(any(target_os = "windows", test))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct HeldPasteKeys {
    left_shift: bool,
    right_shift: bool,
    left_alt: bool,
    right_alt: bool,
    left_ctrl: bool,
    right_ctrl: bool,
    left_windows: bool,
    right_windows: bool,
}

#[cfg(any(target_os = "windows", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PasteKey {
    LeftControl,
    LeftShift,
    RightShift,
    LeftAlt,
    RightAlt,
    LeftWindows,
    RightWindows,
    V,
}

#[cfg(target_os = "windows")]
impl PasteKey {
    fn virtual_key(self) -> u8 {
        match self {
            Self::LeftControl => 0xA2,
            Self::LeftShift => 0xA0,
            Self::RightShift => 0xA1,
            Self::LeftAlt => 0xA4,
            Self::RightAlt => 0xA5,
            Self::LeftWindows => 0x5B,
            Self::RightWindows => 0x5C,
            Self::V => 0x56,
        }
    }

    fn is_extended(self) -> bool {
        matches!(
            self,
            Self::RightAlt | Self::LeftWindows | Self::RightWindows
        )
    }
}

/// Decide the key events for a Windows paste, or refuse to send any.
///
/// Nothing is sent unless the remembered window is still the window in front.
/// Ctrl is pressed before held Shift/Alt/Windows keys are released so a lone
/// Alt or Windows release cannot open a menu; if Ctrl is physically held, it
/// is neither pressed nor released. AltGr is recognisable because Windows
/// reports Left Ctrl as down with Right Alt and lifts it when Right Alt is
/// released; only that pair is AltGr (Right Alt alone is an ordinary Alt), so
/// for AltGr Right Alt is released first and Left Ctrl is pressed unless a
/// real Right Ctrl is also held. A lone Right Alt has Ctrl pressed first, then
/// Right Alt released, like other held modifiers.
#[cfg(any(target_os = "windows", test))]
fn plan_windows_paste(
    remembered: Option<isize>,
    foreground: Option<isize>,
    held: HeldPasteKeys,
) -> Option<Vec<(PasteKey, bool)>> {
    let target = remembered.filter(|window| *window != 0)?;
    if foreground != Some(target) {
        return None;
    }
    let alt_gr = held.right_alt && held.left_ctrl;
    let ctrl_held = held.right_ctrl || (held.left_ctrl && !alt_gr);
    let press_ctrl = !ctrl_held;
    let mut events = Vec::new();
    if alt_gr {
        events.push((PasteKey::RightAlt, false));
    }
    if press_ctrl {
        events.push((PasteKey::LeftControl, true));
    }
    for (was_held, key) in [
        (held.left_shift, PasteKey::LeftShift),
        (held.right_shift, PasteKey::RightShift),
        (held.left_alt, PasteKey::LeftAlt),
        (held.right_alt && !alt_gr, PasteKey::RightAlt),
        (held.left_windows, PasteKey::LeftWindows),
        (held.right_windows, PasteKey::RightWindows),
    ] {
        if was_held {
            events.push((key, false));
        }
    }
    events.push((PasteKey::V, true));
    events.push((PasteKey::V, false));
    if press_ctrl {
        events.push((PasteKey::LeftControl, false));
    }
    Some(events)
}

#[cfg(target_os = "windows")]
fn read_held_paste_keys() -> HeldPasteKeys {
    fn is_down(virtual_key: u8) -> bool {
        unsafe { GetAsyncKeyState(i32::from(virtual_key)) < 0 }
    }
    HeldPasteKeys {
        left_shift: is_down(0xA0),
        right_shift: is_down(0xA1),
        left_alt: is_down(0xA4),
        right_alt: is_down(0xA5),
        left_ctrl: is_down(0xA2),
        right_ctrl: is_down(0xA3),
        left_windows: is_down(0x5B),
        right_windows: is_down(0x5C),
    }
}

#[cfg(target_os = "windows")]
const INPUT_KEYBOARD: u32 = 1;
#[cfg(target_os = "windows")]
const KEYEVENTF_EXTENDEDKEY: u32 = 0x0001;
#[cfg(target_os = "windows")]
const KEYEVENTF_KEYUP: u32 = 0x0002;
#[cfg(target_os = "windows")]
const MAPVK_VK_TO_VSC: u32 = 0;

#[cfg(target_os = "windows")]
#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
struct KeyboardInput {
    virtual_key: u16,
    scan_code: u16,
    flags: u32,
    time: u32,
    extra_info: usize,
}

#[cfg(target_os = "windows")]
#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
struct MouseInput {
    dx: i32,
    dy: i32,
    mouse_data: u32,
    flags: u32,
    time: u32,
    extra_info: usize,
}

#[cfg(target_os = "windows")]
#[repr(C)]
#[allow(dead_code)]
union InputUnion {
    mouse: MouseInput,
    keyboard: KeyboardInput,
}

#[cfg(target_os = "windows")]
#[repr(C)]
#[allow(dead_code)]
struct Input {
    kind: u32,
    union: InputUnion,
}

#[cfg(target_os = "windows")]
fn windows_input(key: PasteKey, down: bool) -> Input {
    let virtual_key = key.virtual_key();
    let scan_code = unsafe { MapVirtualKeyW(u32::from(virtual_key), MAPVK_VK_TO_VSC) } as u16;
    let mut flags = 0u32;
    if !down {
        flags |= KEYEVENTF_KEYUP;
    }
    if key.is_extended() {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    Input {
        kind: INPUT_KEYBOARD,
        union: InputUnion {
            keyboard: KeyboardInput {
                virtual_key: u16::from(virtual_key),
                scan_code,
                flags,
                time: 0,
                extra_info: 0,
            },
        },
    }
}

#[cfg(target_os = "windows")]
fn send_windows_input(events: &[(PasteKey, bool)]) -> Result<(), String> {
    let inputs: Vec<Input> = events
        .iter()
        .map(|&(key, down)| windows_input(key, down))
        .collect();
    let sent = unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            std::mem::size_of::<Input>() as i32,
        )
    };
    if sent as usize == inputs.len() {
        return Ok(());
    }
    Err(format!(
        "SendInput sent {sent} of {} events: {}",
        inputs.len(),
        std::io::Error::last_os_error()
    ))
}

#[cfg(target_os = "windows")]
fn foreground_window() -> *mut std::ffi::c_void {
    unsafe { GetForegroundWindow() }
}

#[cfg(target_os = "windows")]
fn foreground_window_handle() -> Option<isize> {
    let window = foreground_window();
    if window.is_null() {
        None
    } else {
        Some(window as isize)
    }
}

#[cfg(target_os = "windows")]
fn wait_for_foreground(target: isize) -> Option<isize> {
    const POLL: std::time::Duration = std::time::Duration::from_millis(10);
    const LIMIT: std::time::Duration = std::time::Duration::from_millis(200);
    let deadline = std::time::Instant::now() + LIMIT;
    loop {
        let current = foreground_window_handle();
        if current == Some(target) || std::time::Instant::now() >= deadline {
            return current;
        }
        std::thread::sleep(POLL);
    }
}

#[cfg(target_os = "windows")]
fn windows_foreign_foreground_window() -> Option<isize> {
    let window = foreground_window();
    if window.is_null() {
        return None;
    }
    let mut process_id = 0u32;
    unsafe {
        GetWindowThreadProcessId(window, &mut process_id);
    }
    if process_id == 0 || process_id == std::process::id() {
        None
    } else {
        Some(window as isize)
    }
}

#[cfg(target_os = "windows")]
fn focus_window(window: isize) -> bool {
    unsafe { SetForegroundWindow(window as *mut std::ffi::c_void) != 0 }
}

#[cfg(target_os = "windows")]
#[link(name = "user32")]
extern "system" {
    fn GetForegroundWindow() -> *mut std::ffi::c_void;
    fn SetForegroundWindow(window: *mut std::ffi::c_void) -> i32;
    fn GetWindowThreadProcessId(window: *mut std::ffi::c_void, process_id: *mut u32) -> u32;
    fn GetAsyncKeyState(virtual_key: i32) -> i16;
    fn MapVirtualKeyW(code: u32, map_type: u32) -> u32;
    fn SendInput(count: u32, inputs: *const Input, size: i32) -> u32;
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

#[cfg(test)]
mod windows_paste_tests {
    use super::{plan_windows_paste, HeldPasteKeys, PasteKey};

    #[test]
    fn nothing_held_sends_ctrl_v_in_one_sequence() {
        assert_eq!(
            plan_windows_paste(Some(10), Some(10), HeldPasteKeys::default()),
            Some(vec![
                (PasteKey::LeftControl, true),
                (PasteKey::V, true),
                (PasteKey::V, false),
                (PasteKey::LeftControl, false),
            ])
        );
    }

    #[test]
    fn held_shift_and_alt_are_released_after_ctrl_down_and_before_v() {
        let held = HeldPasteKeys {
            left_shift: true,
            right_shift: true,
            left_alt: true,
            right_alt: true,
            ..Default::default()
        };
        assert_eq!(
            plan_windows_paste(Some(10), Some(10), held),
            Some(vec![
                (PasteKey::LeftControl, true),
                (PasteKey::LeftShift, false),
                (PasteKey::RightShift, false),
                (PasteKey::LeftAlt, false),
                (PasteKey::RightAlt, false),
                (PasteKey::V, true),
                (PasteKey::V, false),
                (PasteKey::LeftControl, false),
            ])
        );
    }

    #[test]
    fn held_windows_keys_are_released_after_ctrl_down() {
        let held = HeldPasteKeys {
            left_windows: true,
            right_windows: true,
            ..Default::default()
        };
        assert_eq!(
            plan_windows_paste(Some(10), Some(10), held),
            Some(vec![
                (PasteKey::LeftControl, true),
                (PasteKey::LeftWindows, false),
                (PasteKey::RightWindows, false),
                (PasteKey::V, true),
                (PasteKey::V, false),
                (PasteKey::LeftControl, false),
            ])
        );
    }

    #[test]
    fn altgr_left_ctrl_and_shift_releases_right_alt_then_presses_ctrl() {
        let held = HeldPasteKeys {
            left_ctrl: true,
            right_alt: true,
            left_shift: true,
            ..Default::default()
        };
        assert_eq!(
            plan_windows_paste(Some(10), Some(10), held),
            Some(vec![
                (PasteKey::RightAlt, false),
                (PasteKey::LeftControl, true),
                (PasteKey::LeftShift, false),
                (PasteKey::V, true),
                (PasteKey::V, false),
                (PasteKey::LeftControl, false),
            ])
        );
    }

    #[test]
    fn altgr_with_a_real_right_ctrl_keeps_ctrl_held() {
        let held = HeldPasteKeys {
            left_ctrl: true,
            right_alt: true,
            right_ctrl: true,
            ..Default::default()
        };
        assert_eq!(
            plan_windows_paste(Some(10), Some(10), held),
            Some(vec![
                (PasteKey::RightAlt, false),
                (PasteKey::V, true),
                (PasteKey::V, false),
            ])
        );
    }

    #[test]
    fn held_ctrl_is_neither_pressed_nor_released() {
        for held in [
            HeldPasteKeys {
                left_ctrl: true,
                ..Default::default()
            },
            HeldPasteKeys {
                right_ctrl: true,
                ..Default::default()
            },
        ] {
            assert_eq!(
                plan_windows_paste(Some(10), Some(10), held),
                Some(vec![(PasteKey::V, true), (PasteKey::V, false)])
            );
        }
    }

    #[test]
    fn no_remembered_window_sends_nothing() {
        assert_eq!(
            plan_windows_paste(None, Some(10), HeldPasteKeys::default()),
            None
        );
        assert_eq!(
            plan_windows_paste(Some(0), Some(0), HeldPasteKeys::default()),
            None
        );
    }

    #[test]
    fn another_window_in_front_sends_nothing() {
        assert_eq!(
            plan_windows_paste(Some(10), Some(11), HeldPasteKeys::default()),
            None
        );
        assert_eq!(
            plan_windows_paste(Some(10), None, HeldPasteKeys::default()),
            None
        );
    }
}
