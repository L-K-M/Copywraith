//! Linux / KDE Plasma integration.
//!
//! Targets Plasma 6 (Wayland by default), where synthetic key injection is
//! restricted. Paste works through `ydotool` (a uinput-based key injector) when
//! it is installed and its daemon is running; otherwise the entry is left on the
//! clipboard and the user is notified to press Ctrl+V themselves — the same
//! graceful degradation the Android app uses.
//!
//! This module is only compiled on Linux and is kept entirely separate from the
//! macOS paste path.

mod notifications;
mod popup;
pub mod shortcuts;
mod ydotool;

use std::ffi::OsString;
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use crate::autostart_entry::{autostart_entry, opens_the_popup_at_login, repaired_entry};

/// Show the popup and focus its webview through the native desktop adapter.
pub(super) fn show_popup(popup: &tauri::WebviewWindow) -> tauri::Result<()> {
    popup::show(popup)
}

/// Simulate Ctrl+V into whatever window regains focus after the popup hides.
///
/// On Wayland we cannot target a specific window, so we rely on the compositor
/// refocusing the previously-active window once our popup is hidden, then inject
/// the keystroke globally. `target_app` is unused on Linux (kept for a uniform
/// signature with the macOS path).
pub fn simulate_paste(app: tauri::AppHandle, target_app: Option<String>) {
    let _ = target_app;

    std::thread::spawn(move || {
        // Give the compositor time to hide our popup and refocus the previous
        // window before the keystroke is delivered.
        std::thread::sleep(Duration::from_millis(140));

        match ydotool::paste() {
            Ok(()) => log::debug!("Paste simulation via ydotool succeeded"),
            Err(e) => {
                log::warn!("Automatic paste unavailable ({e}); leaving content on the clipboard");
                notify_manual_paste(&app);
            }
        }
    });
}

/// Tell the user the content is on the clipboard and they should paste manually.
fn notify_manual_paste(app: &tauri::AppHandle) {
    // The popup is already hidden. Deliver native guidance without focusing it.
    let flatpak_id = flatpak_id();
    if let Err(error) = notifications::manual_paste(flatpak_id.as_deref()) {
        log::warn!("Native paste notification failed: {error}");
        if which("notify-send").is_some() {
            let _ = Command::new("notify-send")
                .args([
                    "--app-name=Copywraith",
                    "--icon=copywraith",
                    "Copied to clipboard",
                    notifications::guidance(flatpak_id.as_deref()),
                ])
                .spawn();
        }
    }

    // Also surface it in-app if the popup happens to be visible.
    use tauri::Emitter;
    let _ = app.emit(
        "paste-manual",
        "Copied to clipboard. Press Ctrl+V to paste.".to_string(),
    );
}

/// Resolve an executable on `PATH`, returning its full path.
fn which(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(program))
        .find(|candidate| candidate.is_file())
}

// ---------------------------------------------------------------------------
// Packaging
// ---------------------------------------------------------------------------

/// The app ID when running as a Flatpak.
fn flatpak_id() -> Option<String> {
    // Every Flatpak sandbox has this file. The variable alone could be inherited.
    if !Path::new("/.flatpak-info").exists() {
        return None;
    }
    std::env::var("FLATPAK_ID").ok().filter(|id| !id.is_empty())
}

/// The command, word by word, with which the desktop starts (or wakes) this
/// copy of Copywraith.
fn launch_words() -> std::io::Result<Vec<String>> {
    launch_words_for(
        flatpak_id(),
        std::env::var_os("APPIMAGE").filter(|path| !path.is_empty()),
        std::env::current_exe,
    )
}

fn launch_words_for(
    flatpak_id: Option<String>,
    appimage: Option<OsString>,
    current_exe: impl FnOnce() -> std::io::Result<PathBuf>,
) -> std::io::Result<Vec<String>> {
    if let Some(id) = flatpak_id {
        // Paths inside the sandbox mean nothing to the desktop.
        return Ok(vec!["flatpak".into(), "run".into(), id]);
    }
    // Inside an AppImage `current_exe` points into a temporary mount that
    // disappears on exit, so the AppImage path itself is the durable one.
    let program = match appimage {
        Some(path) => PathBuf::from(path),
        None => current_exe()?,
    };
    Ok(vec![program.to_string_lossy().into_owned()])
}

/// The runtime directory, or the part of it that is not private. Flatpak gives
/// every start its own runtime directory and shares only one folder of it with
/// the app's other starts and with the desktop.
fn shared_runtime_dir(runtime_dir: PathBuf, flatpak_id: Option<&str>) -> PathBuf {
    match flatpak_id {
        Some(id) => runtime_dir.join("app").join(id),
        None => runtime_dir,
    }
}

fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(std::env::temp_dir)
}

/// The folder for the tray icon's image when the default one will not do. The
/// desktop reads the image itself, so it cannot be in a Flatpak's private part.
pub fn tray_icon_dir() -> Option<PathBuf> {
    flatpak_id().map(|id| shared_runtime_dir(runtime_dir(), Some(&id)).join("tray-icon"))
}

// ---------------------------------------------------------------------------
// Single instance (Unix socket)
// ---------------------------------------------------------------------------
//
// A dependency-free single-instance guard. The first process owns a Unix socket
// and listens for forwarded command-line arguments; later invocations connect,
// send their argv, and exit. This is how KDE global shortcuts drive the running
// app: bind a shortcut to `copywraith --toggle` and the second launch forwards
// `--toggle` to the instance already in the tray.

fn single_instance_socket_path() -> PathBuf {
    socket_path(runtime_dir(), flatpak_id().as_deref(), current_uid())
}

fn socket_path(runtime_dir: PathBuf, flatpak_id: Option<&str>, uid: u32) -> PathBuf {
    // Scope by uid so multiple users on one machine don't collide in /tmp.
    shared_runtime_dir(runtime_dir, flatpak_id).join(format!("copywraith-{uid}.sock"))
}

// Avoid pulling in the `libc` crate just for getuid(); link it directly.
fn current_uid() -> u32 {
    extern "C" {
        fn getuid() -> u32;
    }
    unsafe { getuid() }
}

/// If another instance is already running, forward our argv to it and return
/// `true` (the caller should exit). Returns `false` if we are the first instance.
pub fn forward_to_running_instance() -> bool {
    let path = single_instance_socket_path();

    match UnixStream::connect(&path) {
        Ok(mut stream) => {
            // Send the full argv (including argv[0]); the receiver's dispatcher
            // skips the program name, matching the first-launch path.
            let argv: Vec<String> = std::env::args().collect();
            let payload = argv.join("\n");
            let _ = stream.write_all(payload.as_bytes());
            let _ = stream.flush();
            true
        }
        Err(_) => {
            // No listener (socket absent or stale). Remove any stale file so the
            // listener can bind cleanly later.
            let _ = std::fs::remove_file(&path);
            false
        }
    }
}

/// Start listening for forwarded commands from later invocations.
///
/// `on_command` receives the forwarded argv (without the program name) and is
/// invoked on the listener thread; callers should marshal back to the main
/// thread for any UI work.
pub fn start_single_instance_listener<F>(on_command: F)
where
    F: Fn(Vec<String>) + Send + 'static,
{
    let path = single_instance_socket_path();
    let _ = std::fs::remove_file(&path);

    let listener = match UnixListener::bind(&path) {
        Ok(listener) => listener,
        Err(e) => {
            log::warn!("Single-instance listener disabled (bind failed): {e}");
            return;
        }
    };

    std::thread::Builder::new()
        .name("single-instance".into())
        .spawn(move || {
            for stream in listener.incoming() {
                match stream {
                    Ok(mut stream) => {
                        let mut buf = String::new();
                        if stream.read_to_string(&mut buf).is_ok() {
                            let argv: Vec<String> = buf
                                .split('\n')
                                .filter(|s| !s.is_empty())
                                .map(|s| s.to_string())
                                .collect();
                            if !argv.is_empty() {
                                on_command(argv);
                            }
                        }
                    }
                    Err(e) => log::debug!("Single-instance accept error: {e}"),
                }
            }
        })
        .expect("failed to spawn single-instance listener thread");
}

// ---------------------------------------------------------------------------
// Autostart (XDG ~/.config/autostart/copywraith.desktop)
// ---------------------------------------------------------------------------

const AUTOSTART_FILE: &str = "copywraith.desktop";

/// In a Flatpak `XDG_CONFIG_HOME` is private to the app, except for this
/// directory: the manifest's `xdg-config/autostart` maps it to the desktop's.
fn autostart_dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
        .or_else(|| std::env::var_os("HOME").map(|home| Path::new(&home).join(".config")))?;
    Some(base.join("autostart"))
}

fn autostart_path() -> Option<PathBuf> {
    autostart_dir().map(|dir| dir.join(AUTOSTART_FILE))
}

/// Whether Copywraith is configured to start on login.
pub fn autostart_is_enabled() -> bool {
    autostart_path().map(|p| p.exists()).unwrap_or(false)
}

/// Enable or disable starting Copywraith on login.
pub fn autostart_set_enabled(enabled: bool) -> anyhow::Result<()> {
    let path = autostart_path()
        .ok_or_else(|| anyhow::anyhow!("could not resolve the XDG autostart directory"))?;

    if !enabled {
        if path.exists() {
            std::fs::remove_file(&path)?;
        }
        return Ok(());
    }

    let dir = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("invalid autostart path"))?;
    std::fs::create_dir_all(dir)?;

    let icon = flatpak_id().unwrap_or_else(|| "copywraith".to_string());
    std::fs::write(&path, autostart_entry(&launch_words()?, &icon))?;
    Ok(())
}

/// Bring the command of an existing autostart entry up to date: it gets the
/// background argument, and a program that no longer exists is replaced by
/// this copy. Every other line stays as it was. Nothing is written when there
/// is no entry or nothing to change; what cannot be written is logged and
/// left for the next start.
pub fn refresh_autostart_entry() {
    let Some(path) = autostart_path() else {
        return;
    };
    let Ok(words) = launch_words() else {
        log::debug!("Could not read this copy's path; the autostart entry is left as it is");
        return;
    };
    match rewrite_autostart_entry(&path, &words, flatpak_id().is_some()) {
        Ok(true) => log::info!("Brought the command of the autostart entry up to date"),
        Ok(false) => {}
        Err(error) => log::debug!("Could not update the autostart entry: {error}"),
    }
}

/// Write the entry with its command brought up to date, unless it already is.
/// Whether the file was changed; a file that does not exist is not created.
fn rewrite_autostart_entry(
    path: &Path,
    launch_words: &[String],
    inside_flatpak: bool,
) -> std::io::Result<bool> {
    let Ok(current) = std::fs::read_to_string(path) else {
        return Ok(false);
    };
    let Some(updated) = repaired_entry(&current, launch_words, inside_flatpak) else {
        return Ok(false);
    };
    std::fs::write(path, updated)?;
    Ok(true)
}

/// Whether a start without a command has to be taken as the login start, which
/// must not open the popup. The entry's command is brought up to date during
/// this start.
pub fn autostart_entry_opens_the_popup() -> bool {
    autostart_path()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .is_some_and(|entry| opens_the_popup_at_login(&entry))
}

#[cfg(test)]
mod tests {
    use super::*;

    const APP_ID: &str = "ch.lkmc.copywraith";

    fn words(flatpak_id: Option<&str>, appimage: Option<&str>) -> Vec<String> {
        launch_words_for(
            flatpak_id.map(str::to_string),
            appimage.map(OsString::from),
            || Ok(PathBuf::from("/tmp/.mount_CopyXY/usr/bin/copywraith")),
        )
        .unwrap()
    }

    #[test]
    fn a_flatpak_is_started_by_its_id_and_an_appimage_by_its_file() {
        assert_eq!(words(Some(APP_ID), None), ["flatpak", "run", APP_ID]);
        assert_eq!(
            words(None, Some("/home/me/My Apps/Copywraith.AppImage")),
            ["/home/me/My Apps/Copywraith.AppImage"]
        );
        assert_eq!(words(None, None), ["/tmp/.mount_CopyXY/usr/bin/copywraith"]);
    }

    #[test]
    fn every_start_of_a_flatpak_finds_the_same_socket() {
        let runtime = || PathBuf::from("/run/user/1000");
        assert_eq!(
            socket_path(runtime(), Some(APP_ID), 1000),
            Path::new("/run/user/1000/app/ch.lkmc.copywraith/copywraith-1000.sock")
        );
        assert_eq!(
            socket_path(runtime(), None, 1000),
            Path::new("/run/user/1000/copywraith-1000.sock")
        );
    }

    // How a command is repaired is tested with `autostart_entry`, on every
    // desktop. Here only the file.
    #[test]
    fn the_file_is_changed_once_and_never_created() {
        let dir = tempfile::tempdir().unwrap();
        let entry = dir.path().join(AUTOSTART_FILE);
        assert!(!rewrite_autostart_entry(&entry, &words(None, None), false).unwrap());
        assert!(!entry.exists());

        std::fs::write(
            &entry,
            "[Desktop Entry]\nName=Copywraith\nExec=copywraith\n",
        )
        .unwrap();
        assert!(rewrite_autostart_entry(&entry, &words(None, None), false).unwrap());
        assert_eq!(
            std::fs::read_to_string(&entry).unwrap(),
            "[Desktop Entry]\nName=Copywraith\nExec=copywraith --background\n"
        );
        assert!(!rewrite_autostart_entry(&entry, &words(None, None), false).unwrap());
    }
}
