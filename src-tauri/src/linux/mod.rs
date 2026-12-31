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
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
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
            Err(failure) => {
                log::warn!(
                    "Automatic paste unavailable ({failure}); leaving content on the clipboard"
                );
                notify_manual_paste(&app, &failure);
            }
        }
    });
}

/// Tell the user the content is on the clipboard and they should paste manually.
fn notify_manual_paste(app: &tauri::AppHandle, failure: &ydotool::PasteFailure) {
    // The popup is already hidden. Deliver native guidance without focusing it.
    let flatpak_id = flatpak_id();
    let advice = notifications::guidance(failure, flatpak_id.as_deref());
    if let Err(error) = notifications::manual_paste(failure, flatpak_id.as_deref()) {
        log::warn!("Native paste notification failed: {error}");
        if which("notify-send").is_some() {
            // Wait in a short-lived thread so the child is reaped instead of
            // staying as a zombie for the life of the app.
            let advice = advice.clone();
            let _ = std::thread::Builder::new()
                .name("notify-send".into())
                .spawn(move || {
                    let _ = Command::new("notify-send")
                        .args([
                            "--app-name=Copywraith",
                            "--icon=copywraith",
                            "Copied to clipboard",
                        ])
                        .arg(advice)
                        .status();
                });
        }
    }

    // Also surface it in-app if the popup happens to be visible.
    use tauri::Emitter;
    let _ = app.emit("paste-manual", format!("Copied to clipboard. {advice}"));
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

fn single_instance_socket_path() -> std::io::Result<PathBuf> {
    let uid = current_uid();
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty());

    match runtime {
        Some(dir) => Ok(socket_path(dir, flatpak_id().as_deref(), uid)),
        None => private_socket_dir(&std::env::temp_dir(), uid)
            .map(|dir| dir.join(format!("copywraith-{uid}.sock"))),
    }
}

fn socket_path(runtime_dir: PathBuf, flatpak_id: Option<&str>, uid: u32) -> PathBuf {
    // Scope by uid so multiple users on one machine don't collide in /tmp.
    shared_runtime_dir(runtime_dir, flatpak_id).join(format!("copywraith-{uid}.sock"))
}

/// Create or verify a private directory for the fallback socket when
/// `XDG_RUNTIME_DIR` is unavailable. Refuse a path that is not a directory, is
/// owned by someone else, or cannot be kept private.
fn private_socket_dir(base: &Path, uid: u32) -> std::io::Result<PathBuf> {
    let dir = base.join(format!("copywraith-{uid}"));
    match std::fs::symlink_metadata(&dir) {
        Ok(_) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {
            let mut builder = std::fs::DirBuilder::new();
            builder.mode(0o700);
            match builder.create(&dir) {
                Ok(()) => {}
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        Err(error) => return Err(error),
    }

    let metadata = std::fs::symlink_metadata(&dir)?;
    if !metadata.file_type().is_dir() {
        return Err(std::io::Error::new(
            ErrorKind::PermissionDenied,
            "fallback socket path is not a directory",
        ));
    }
    if metadata.uid() != uid {
        return Err(std::io::Error::new(
            ErrorKind::PermissionDenied,
            "fallback socket directory is owned by another user",
        ));
    }
    if metadata.permissions().mode() & 0o077 != 0 {
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(dir)
}

fn owned_socket(path: &Path, uid: u32) -> bool {
    std::fs::symlink_metadata(path)
        .is_ok_and(|metadata| metadata.file_type().is_socket() && metadata.uid() == uid)
}

/// Remove only a stale socket owned by this user. Never follows a symlink or
/// deletes a regular file or another user's socket.
fn remove_stale_socket(path: &Path, uid: u32) -> bool {
    if !owned_socket(path, uid) {
        return false;
    }
    std::fs::remove_file(path).is_ok()
}

fn set_private_socket_mode(path: &Path) -> std::io::Result<()> {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
}

// Avoid pulling in the `libc` crate just for getuid(); link it directly.
fn current_uid() -> u32 {
    extern "C" {
        fn getuid() -> u32;
    }
    unsafe { getuid() }
}

/// A bound single-instance socket owned by this process until shutdown.
pub struct SingleInstanceListener {
    listener: UnixListener,
    path: PathBuf,
    /// Held for the life of the process; the kernel releases it however the
    /// process ends, so a crash never leaves a lock behind.
    _lock: std::fs::File,
}

/// Outcome of trying to become (or reach) the running instance.
pub enum SingleInstance {
    Owner(SingleInstanceListener),
    /// Another instance accepted our argv; this process should exit.
    Forwarded,
    /// Another process holds the lock but did not accept a connection within
    /// the wait; do not start a second full app over it.
    Unresponsive(String),
}

const SINGLE_INSTANCE_LOCK_ATTEMPTS: usize = 200;

const SINGLE_INSTANCE_LOCK_WAIT: Duration = Duration::from_millis(5);

/// Bind the single-instance socket before the app starts, or forward argv to
/// the instance that owns it.
///
/// A lock file next to the socket decides which process owns the instance. The
/// kernel releases the lock when its process dies, however it dies. The owner
/// removes any leftover socket file only while holding the lock, so a second
/// launch can never delete a fresh socket that was just bound; it either
/// forwards to it or waits for the owner to finish binding.
pub fn acquire_single_instance() -> Result<SingleInstance, String> {
    let path = single_instance_socket_path()
        .map_err(|error| format!("no private folder for the socket: {error}"))?;
    let argv: Vec<String> = std::env::args().collect();
    claim_instance_at(&path, &argv)
}

fn claim_instance_at(path: &Path, argv: &[String]) -> Result<SingleInstance, String> {
    let lock_path = path.with_extension("lock");
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|error| format!("could not open single-instance lock: {error}"))?;

    for _ in 0..SINGLE_INSTANCE_LOCK_ATTEMPTS {
        if lock.try_lock().is_ok() {
            // Nobody else can own the instance now, so a socket of ours is stale.
            // Anything else at this path stays, and then the bind fails.
            remove_stale_socket(path, current_uid());
            let listener = UnixListener::bind(path).map_err(|error| error.to_string())?;
            if let Err(error) = set_private_socket_mode(path) {
                let _ = std::fs::remove_file(path);
                return Err(format!("could not make the socket private: {error}"));
            }
            return Ok(SingleInstance::Owner(SingleInstanceListener {
                listener,
                path: path.to_path_buf(),
                _lock: lock,
            }));
        }
        if forward_argv(path, argv) {
            return Ok(SingleInstance::Forwarded);
        }
        std::thread::sleep(SINGLE_INSTANCE_LOCK_WAIT);
    }

    Ok(SingleInstance::Unresponsive(
        "Another Copywraith instance holds the single-instance lock but did not accept \
         the forwarded command; exiting instead of starting a second copy."
            .to_string(),
    ))
}

fn forward_argv(path: &Path, argv: &[String]) -> bool {
    if !owned_socket(path, current_uid()) {
        return false;
    }
    let Ok(mut stream) = UnixStream::connect(path) else {
        return false;
    };
    // Send the full argv (including argv[0]); the receiver's dispatcher skips
    // the program name, matching the first-launch path.
    let payload = argv.join("\n");
    let _ = stream.write_all(payload.as_bytes());
    let _ = stream.flush();
    true
}

/// Start listening for forwarded commands from later invocations.
///
/// `on_command` receives the forwarded argv (without the program name) and is
/// invoked on the listener thread; callers should marshal back to the main
/// thread for any UI work.
pub fn start_single_instance_listener<F>(instance: SingleInstanceListener, on_command: F)
where
    F: Fn(Vec<String>) + Send + 'static,
{
    let SingleInstanceListener {
        listener,
        path,
        _lock: lock,
    } = instance;
    std::thread::Builder::new()
        .name("single-instance".into())
        .spawn(move || {
            // Keep the lock file open for as long as this listener lives.
            let _lock = lock;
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
            let _ = std::fs::remove_file(path);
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

    #[test]
    fn fallback_socket_directory_is_private_and_verified() {
        let base = std::env::temp_dir().join(format!(
            "copywraith-socket-test-{}-{}",
            std::process::id(),
            ulid::Ulid::generate()
        ));
        std::fs::create_dir_all(&base).unwrap();
        let uid = current_uid();
        let dir = private_socket_dir(&base, uid).unwrap();
        let metadata = std::fs::symlink_metadata(&dir).unwrap();
        assert!(metadata.file_type().is_dir());
        assert_eq!(metadata.uid(), uid);
        assert_eq!(metadata.permissions().mode() & 0o077, 0);

        // A symlink or regular file in the fallback location is refused.
        let link_base = base.join("link-base");
        std::fs::create_dir_all(&link_base).unwrap();
        let target = base.join("target");
        std::fs::create_dir_all(&target).unwrap();
        let link = link_base.join(format!("copywraith-{uid}"));
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(private_socket_dir(&link_base, uid).is_err());

        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn stale_socket_cleanup_only_touches_our_own_socket() {
        let base = std::env::temp_dir().join(format!(
            "copywraith-socket-clean-test-{}-{}",
            std::process::id(),
            ulid::Ulid::generate()
        ));
        std::fs::create_dir_all(&base).unwrap();
        let uid = current_uid();
        let socket_file = base.join("own.sock");
        let listener = UnixListener::bind(&socket_file).unwrap();
        assert!(owned_socket(&socket_file, uid));
        assert!(!owned_socket(&socket_file, uid.wrapping_add(1)));
        assert!(!remove_stale_socket(&socket_file, uid.wrapping_add(1)));
        assert!(socket_file.exists());
        assert!(remove_stale_socket(&socket_file, uid));
        assert!(!socket_file.exists());
        drop(listener);

        let regular = base.join("regular");
        std::fs::write(&regular, b"not a socket").unwrap();
        assert!(!remove_stale_socket(&regular, uid));
        assert!(regular.exists());
        std::fs::remove_dir_all(&base).unwrap();
    }

    fn argv(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_string()).collect()
    }

    #[test]
    fn first_bind_owns_the_socket_and_later_launches_forward_to_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("copywraith.sock");
        let owner = claim_instance_at(&path, &argv(&["copywraith"])).unwrap();
        let SingleInstance::Owner(listener) = owner else {
            panic!("first claim must own the socket");
        };
        let accepting = std::thread::spawn(move || {
            let (mut stream, _) = listener.listener.accept().unwrap();
            let mut payload = String::new();
            stream.read_to_string(&mut payload).unwrap();
            payload
        });

        let second = claim_instance_at(&path, &argv(&["copywraith", "--toggle"])).unwrap();
        assert!(matches!(second, SingleInstance::Forwarded));
        assert_eq!(accepting.join().unwrap(), "copywraith\n--toggle");
    }

    #[test]
    fn stale_socket_file_is_replaced_by_the_next_instance() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("copywraith.sock");
        drop(UnixListener::bind(&path).unwrap());
        assert!(path.exists());

        let claim = claim_instance_at(&path, &argv(&["copywraith"])).unwrap();
        assert!(matches!(claim, SingleInstance::Owner(_)));
    }

    #[test]
    fn simultaneous_cold_starts_over_a_stale_socket_produce_one_owner() {
        use std::sync::{Arc, Barrier};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("copywraith.sock");
        // A crash leaves the socket file behind without holding the lock.
        drop(UnixListener::bind(&path).unwrap());

        for iteration in 0..200 {
            let barrier = Arc::new(Barrier::new(6));
            let mut handles = Vec::new();
            for _ in 0..6 {
                let path = path.clone();
                let barrier = barrier.clone();
                handles.push(std::thread::spawn(move || {
                    barrier.wait();
                    claim_instance_at(&path, &argv(&["copywraith", "--toggle"])).unwrap()
                }));
            }
            let claims: Vec<SingleInstance> = handles
                .into_iter()
                .map(|handle| handle.join().unwrap())
                .collect();
            let owners = claims
                .iter()
                .filter(|claim| matches!(claim, SingleInstance::Owner(_)))
                .count();
            let forwarded = claims
                .iter()
                .filter(|claim| matches!(claim, SingleInstance::Forwarded))
                .count();
            assert_eq!(
                owners, 1,
                "iteration {iteration}: exactly one cold start must own the socket"
            );
            assert_eq!(
                forwarded, 5,
                "iteration {iteration}: the others must forward and exit"
            );
            // Drop the owner after counting so the next iteration starts with
            // a leftover socket file again.
            drop(claims);
        }
    }

    #[test]
    fn a_second_process_that_cannot_reach_the_locked_owner_does_not_become_an_owner() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("copywraith.sock");
        let lock_path = path.with_extension("lock");
        let held = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .unwrap();
        held.try_lock().unwrap();
        let claim = claim_instance_at(&path, &argv(&["copywraith", "--toggle"])).unwrap();
        assert!(matches!(claim, SingleInstance::Unresponsive(_)));
        assert!(!path.exists(), "an unresponsive owner must not be replaced");
    }
}
