//! Keep ydotool's command-line protocol out of the desktop paste flow.

use std::path::Path;
use std::process::{Command, Output};

/// Linux input event keycodes (`linux/input-event-codes.h`).
const KEY_LEFTCTRL: &str = "29";
const KEY_V: &str = "47";
const LEGACY_PASTE_KEYS: &str = "ctrl+v";
const LEGACY_HELP_EXIT_CODE: i32 = 1;
const SOCKET_OVERRIDE_ENV: &str = "YDOTOOL_SOCKET";

#[derive(Clone, Copy)]
enum KeySyntax {
    Symbolic,
    Evdev,
}

/// Why automatic paste could not run. The message names the actual problem so
/// the notification does not always suggest installing ydotool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PasteFailure {
    Missing,
    Daemon,
    Permission,
    Unsupported(String),
    Failed(String),
}

impl std::fmt::Display for PasteFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PasteFailure::Missing => formatter.write_str("ydotool is not installed"),
            PasteFailure::Daemon => formatter.write_str("the ydotoold service is not running"),
            PasteFailure::Permission => formatter.write_str("no permission to use /dev/uinput"),
            PasteFailure::Unsupported(reason) => formatter.write_str(reason),
            PasteFailure::Failed(diagnostic) => formatter.write_str(diagnostic),
        }
    }
}

pub(super) fn paste() -> Result<(), PasteFailure> {
    paste_with(Path::new("ydotool"))
}

fn paste_with(program: &Path) -> Result<(), PasteFailure> {
    let keys = match key_syntax(program)? {
        KeySyntax::Symbolic => vec![LEGACY_PASTE_KEYS.to_string()],
        KeySyntax::Evdev => vec![
            format!("{KEY_LEFTCTRL}:1"),
            format!("{KEY_V}:1"),
            format!("{KEY_V}:0"),
            format!("{KEY_LEFTCTRL}:0"),
        ],
    };
    let output = Command::new(program)
        .arg("key")
        .args(keys)
        .output()
        .map_err(|error| classify_io_error("run ydotool", error))?;

    if output.status.success() {
        return Ok(());
    }

    Err(classify_failed_output(&output))
}

fn classify_io_error(action: &str, error: std::io::Error) -> PasteFailure {
    if error.kind() == std::io::ErrorKind::NotFound {
        PasteFailure::Missing
    } else {
        PasteFailure::Failed(format!("could not {action}: {error}"))
    }
}

fn classify_failed_output(output: &Output) -> PasteFailure {
    let diagnostic = output_text(output);
    let lower = diagnostic.to_ascii_lowercase();
    let uinput_blocked = lower.contains("/dev/uinput")
        && (lower.contains("permission denied") || lower.contains("operation not permitted"));
    if uinput_blocked {
        return PasteFailure::Permission;
    }
    if lower.contains("ydotoold") || lower.contains("socket") {
        return PasteFailure::Daemon;
    }
    if diagnostic.is_empty() {
        return PasteFailure::Failed(format!(
            "ydotool exited with {} and no output",
            output.status
        ));
    }
    PasteFailure::Failed(diagnostic)
}

fn key_syntax(program: &Path) -> Result<KeySyntax, PasteFailure> {
    // Top-level help needs neither a daemon nor /dev/uinput. 0.1.8 treats
    // numeric arguments as digit keys, so never try both syntaxes as fallback.
    let output = Command::new(program)
        .arg("help")
        .output()
        .map_err(|error| classify_io_error("inspect ydotool", error))?;
    let help = output_text(&output);
    let has_key_command = help.lines().any(|line| line.trim() == "key");
    if !help.contains("Usage: ydotool <cmd> <args>") || !has_key_command {
        return Err(PasteFailure::Unsupported(
            "unrecognized ydotool help; refusing to inject keys".to_string(),
        ));
    }

    // The 1.x rewrite advertises its configurable socket; 0.1.8 has a fixed
    // socket and returns exit 1 for help. See upstream Client/ydotool{.cpp,.c}.
    if output.status.success() && help.contains(SOCKET_OVERRIDE_ENV) {
        return Ok(KeySyntax::Evdev);
    }
    if output.status.code() == Some(LEGACY_HELP_EXIT_CODE) && !help.contains(SOCKET_OVERRIDE_ENV) {
        return Ok(KeySyntax::Symbolic);
    }
    Err(PasteFailure::Unsupported(
        "unsupported ydotool help; refusing to inject keys".to_string(),
    ))
}

fn output_text(output: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
    .trim()
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Mutex, MutexGuard};

    struct FakeYdotool {
        path: PathBuf,
        _lock: MutexGuard<'static, ()>,
    }

    impl FakeYdotool {
        fn new(script: &str) -> Self {
            static NEXT_ID: AtomicUsize = AtomicUsize::new(0);
            static EXECUTABLE_LOCK: Mutex<()> = Mutex::new(());
            // A concurrent fork can inherit a writable fixture fd until exec,
            // causing ETXTBSY. Keep fixture creation and execution together.
            let lock = EXECUTABLE_LOCK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let directory = std::env::temp_dir().join(format!(
                "copywraith-ydotool-{}-{}",
                std::process::id(),
                NEXT_ID.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&directory).unwrap();
            let path = directory.join("ydotool");
            std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
            Self { path, _lock: lock }
        }
    }

    impl Drop for FakeYdotool {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(self.path.parent().unwrap());
        }
    }

    #[test]
    fn fixture_recovers_after_a_test_panics() {
        let result = std::panic::catch_unwind(|| {
            let _program = FakeYdotool::new("exit 0");
            panic!("simulate a failed assertion while holding the fixture lock");
        });
        assert!(result.is_err());

        let _program = FakeYdotool::new("exit 0");
    }

    #[test]
    fn ubuntu_legacy_ydotool_uses_symbolic_keys() {
        // 0.1.8 prints top-level help on stderr and exits 1; key uses names.
        let program = FakeYdotool::new(
            r#"
case "$*" in
    help) printf 'Usage: ydotool <cmd> <args>\nAvailable commands:\n  key\n  type\n' >&2; exit 1 ;;
    'key ctrl+v') exit 0 ;;
    *) echo "unexpected arguments: $*" >&2; exit 2 ;;
esac
"#,
        );
        assert_eq!(paste_with(&program.path), Ok(()));
    }

    #[test]
    fn unknown_help_never_injects_keys() {
        let program = FakeYdotool::new(
            r#"
case "$*" in
    help) echo 'unknown implementation'; exit 0 ;;
    *) exit 0 ;;
esac
"#,
        );
        assert!(paste_with(&program.path)
            .unwrap_err()
            .to_string()
            .contains("refusing to inject keys"));
    }

    #[test]
    fn modern_daemon_errors_on_stdout_are_reported() {
        let program = FakeYdotool::new(
            r#"
case "$*" in
    help) printf 'Usage: ydotool <cmd> <args>\n  key\nYDOTOOL_SOCKET\n' ;;
    *) echo 'failed to connect socket'; exit 2 ;;
esac
"#,
        );
        assert_eq!(paste_with(&program.path), Err(PasteFailure::Daemon));
    }

    #[test]
    fn uinput_permission_errors_are_not_reported_as_a_missing_program() {
        let program = FakeYdotool::new(
            r#"
case "$*" in
    help) printf 'Usage: ydotool <cmd> <args>\n  key\nYDOTOOL_SOCKET\n' ;;
    *) echo 'Failed to open /dev/uinput: Permission denied' >&2; exit 1 ;;
esac
"#,
        );
        assert_eq!(paste_with(&program.path), Err(PasteFailure::Permission));
    }

    #[test]
    fn an_absent_ydotool_program_is_missing() {
        assert_eq!(
            paste_with(Path::new("/nonexistent/copywraith-ydotool")),
            Err(PasteFailure::Missing)
        );
    }

    #[test]
    fn other_ydotool_failures_keep_their_diagnostic() {
        let program = FakeYdotool::new(
            r#"
case "$*" in
    help) printf 'Usage: ydotool <cmd> <args>\n  key\nYDOTOOL_SOCKET\n' ;;
    *) echo 'device is busy' >&2; exit 2 ;;
esac
"#,
        );
        assert_eq!(
            paste_with(&program.path),
            Err(PasteFailure::Failed("device is busy".into()))
        );
    }

    #[test]
    fn a_missing_uinput_device_is_not_reported_as_a_permission_problem() {
        let program = FakeYdotool::new(
            r#"
case "$*" in
    help) printf 'Usage: ydotool <cmd> <args>\n  key\nYDOTOOL_SOCKET\n' ;;
    *) echo 'Failed to open /dev/uinput: No such file or directory' >&2; exit 1 ;;
esac
"#,
        );
        assert_eq!(
            paste_with(&program.path),
            Err(PasteFailure::Failed(
                "Failed to open /dev/uinput: No such file or directory".into()
            ))
        );
    }

    #[test]
    fn empty_failure_output_is_a_neutral_unknown_failure() {
        let program = FakeYdotool::new(
            r#"
case "$*" in
    help) printf 'Usage: ydotool <cmd> <args>\n  key\nYDOTOOL_SOCKET\n' ;;
    *) exit 3 ;;
esac
"#,
        );
        let failure = paste_with(&program.path).unwrap_err();
        assert!(
            matches!(&failure, PasteFailure::Failed(message) if message.contains("no output") && !message.contains('?')),
            "{failure:?}"
        );
    }

    #[test]
    fn io_errors_do_not_repeat_the_word_failed() {
        let failure = classify_io_error(
            "run ydotool",
            std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied"),
        );
        assert_eq!(
            failure,
            PasteFailure::Failed("could not run ydotool: denied".into())
        );
        assert!(!failure.to_string().contains("failed to run"));
    }

    #[test]
    fn modern_ydotool_uses_evdev_keys() {
        let program = FakeYdotool::new(
            r#"
case "$*" in
    help) printf 'Usage: ydotool <cmd> <args>\nAvailable commands:\n  key\n  type\nUse environment variable YDOTOOL_SOCKET to specify daemon socket.\n' ;;
    'key 29:1 47:1 47:0 29:0') exit 0 ;;
    *) echo "unexpected arguments: $*" >&2; exit 2 ;;
esac
"#,
        );
        assert_eq!(paste_with(&program.path), Ok(()));
    }
}
