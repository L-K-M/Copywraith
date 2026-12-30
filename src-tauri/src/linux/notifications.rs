//! Native desktop guidance, independent of popup visibility and focus.
use dbus::blocking::Connection;
use std::collections::HashMap;
use std::time::Duration;

const SERVICE: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";
const TIMEOUT: Duration = Duration::from_secs(2);
const SERVER_DEFAULT_EXPIRY: i32 = -1;
const NEW_NOTIFICATION: u32 = 0;

use super::ydotool::PasteFailure;

/// What to do now, naming the actual reason automatic paste did not run. A
/// Flatpak cannot use ydotool, so there it is no advice.
pub(super) fn guidance(failure: &PasteFailure, flatpak_id: Option<&str>) -> String {
    if flatpak_id.is_some() {
        return "Press Ctrl+V to paste.".to_string();
    }
    match failure {
        PasteFailure::Missing => {
            "Press Ctrl+V to paste. Install ydotool for automatic paste.".to_string()
        }
        PasteFailure::Daemon => {
            "Press Ctrl+V to paste. Start the ydotoold service for automatic paste.".to_string()
        }
        PasteFailure::Permission => {
            "Press Ctrl+V to paste. Allow access to /dev/uinput (usually the input group) \
             for automatic paste."
                .to_string()
        }
        PasteFailure::Unsupported(_) => {
            "Press Ctrl+V to paste. This version of ydotool is not supported.".to_string()
        }
        PasteFailure::Failed(diagnostic) => match first_nonempty_line(diagnostic) {
            Some(line) => format!(
                "Press Ctrl+V to paste. Automatic paste failed: {}",
                truncate_chars(line, 80)
            ),
            None => "Press Ctrl+V to paste. Automatic paste failed.".to_string(),
        },
    }
}

fn first_nonempty_line(text: &str) -> Option<&str> {
    text.lines().map(str::trim).find(|line| !line.is_empty())
}

/// Cut a diagnostic line to at most `max_chars` characters, including "...".
fn truncate_chars(line: &str, max_chars: usize) -> String {
    if line.chars().count() <= max_chars {
        return line.to_string();
    }
    let keep = max_chars.saturating_sub(3);
    let mut shortened: String = line.chars().take(keep).collect();
    shortened.push_str("...");
    shortened
}

pub(super) fn manual_paste(failure: &PasteFailure, flatpak_id: Option<&str>) -> Result<(), String> {
    let connection = Connection::new_session().map_err(|e| e.to_string())?;
    let proxy = connection.with_proxy(SERVICE, PATH, TIMEOUT);
    // A Flatpak's icon is installed under its app ID.
    let icon = flatpak_id.unwrap_or("copywraith");
    // Empty actions cannot activate our window; the target keeps keyboard focus.
    let hints: HashMap<String, dbus::arg::Variant<Box<dyn dbus::arg::RefArg>>> = HashMap::new();
    let advice = guidance(failure, flatpak_id);
    let (_id,): (u32,) = proxy
        .method_call(
            SERVICE,
            "Notify",
            (
                "Copywraith",
                NEW_NOTIFICATION,
                icon,
                "Copied to clipboard",
                advice.as_str(),
                Vec::<String>::new(),
                hints,
                SERVER_DEFAULT_EXPIRY,
            ),
        )
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbus::channel::{MatchingReceiver, Sender};
    use dbus::message::MatchRule;
    use std::sync::mpsc;

    #[test]
    fn guidance_names_what_to_fix_and_suggests_ydotool_only_where_it_can_run() {
        assert_eq!(
            guidance(&PasteFailure::Missing, None),
            "Press Ctrl+V to paste. Install ydotool for automatic paste."
        );
        assert_eq!(
            guidance(&PasteFailure::Daemon, None),
            "Press Ctrl+V to paste. Start the ydotoold service for automatic paste."
        );
        assert_eq!(
            guidance(&PasteFailure::Permission, None),
            "Press Ctrl+V to paste. Allow access to /dev/uinput (usually the input group) for automatic paste."
        );
        assert_eq!(
            guidance(
                &PasteFailure::Unsupported(
                    "unrecognized ydotool help; refusing to inject keys".into()
                ),
                None
            ),
            "Press Ctrl+V to paste. This version of ydotool is not supported."
        );
        assert_eq!(
            guidance(&PasteFailure::Failed("device busy".into()), None),
            "Press Ctrl+V to paste. Automatic paste failed: device busy"
        );
        assert_eq!(
            guidance(&PasteFailure::Failed("  \n".into()), None),
            "Press Ctrl+V to paste. Automatic paste failed."
        );
        assert_eq!(
            guidance(&PasteFailure::Missing, Some("ch.lkmc.copywraith")),
            "Press Ctrl+V to paste."
        );
    }

    #[test]
    fn failed_output_uses_only_the_first_line_cut_to_80_characters() {
        let full = "failed to connect\nsecond line\nthird line".to_string();
        let advice = guidance(&PasteFailure::Failed(full.clone()), None);
        assert_eq!(
            advice,
            "Press Ctrl+V to paste. Automatic paste failed: failed to connect"
        );
        assert!(!advice.contains('\n'));

        let long_line = "x".repeat(120);
        let full = format!("\n   {long_line}\nsecond ignored");
        let advice = guidance(&PasteFailure::Failed(full.clone()), None);
        let expected_line = format!("{}...", "x".repeat(77));
        assert_eq!(
            advice,
            format!("Press Ctrl+V to paste. Automatic paste failed: {expected_line}")
        );
        assert_eq!(expected_line.chars().count(), 80);
        // The whole raw output is still kept for the log via Display.
        assert_eq!(
            format!("{}", PasteFailure::Failed(full)),
            format!("\n   {long_line}\nsecond ignored")
        );
    }

    #[test]
    fn unsupported_help_reason_stays_in_the_log_not_the_notification() {
        let failure =
            PasteFailure::Unsupported("unrecognized ydotool help; refusing to inject keys".into());
        assert_eq!(
            format!("{failure}"),
            "unrecognized ydotool help; refusing to inject keys"
        );
        assert!(!guidance(&failure, None).contains("refusing"));
    }

    #[test]
    #[ignore = "requires isolated dbus-run-session"]
    fn guidance_uses_native_notification_without_focus_actions() {
        let (ready_tx, ready_rx) = mpsc::channel();
        let (called_tx, called_rx) = mpsc::channel();
        let daemon = std::thread::spawn(move || {
            let connection = Connection::new_session().unwrap();
            connection
                .request_name(SERVICE, false, true, false)
                .unwrap();
            connection.start_receive(
                MatchRule::new_method_call(),
                Box::new(move |message, conn| {
                    assert_eq!(message.member().unwrap().to_string(), "Notify");
                    let mut args = message.iter_init();
                    assert_eq!(args.read::<String>().unwrap(), "Copywraith");
                    assert_eq!(args.read::<u32>().unwrap(), NEW_NOTIFICATION);
                    assert_eq!(args.read::<String>().unwrap(), "copywraith");
                    assert_eq!(args.read::<String>().unwrap(), "Copied to clipboard");
                    assert!(args.read::<String>().unwrap().contains("Ctrl+V"));
                    assert!(args.read::<Vec<String>>().unwrap().is_empty());
                    let _: dbus::arg::PropMap = args.read().unwrap();
                    assert_eq!(args.read::<i32>().unwrap(), SERVER_DEFAULT_EXPIRY);
                    conn.send(message.method_return().append1(1_u32)).unwrap();
                    called_tx.send(()).unwrap();
                    true
                }),
            );
            ready_tx.send(()).unwrap();
            let deadline = std::time::Instant::now() + Duration::from_secs(3);
            while std::time::Instant::now() < deadline {
                connection.process(Duration::from_millis(10)).unwrap();
            }
        });
        ready_rx.recv().unwrap();
        manual_paste(&PasteFailure::Missing, None).unwrap();
        let received = called_rx.recv_timeout(Duration::from_secs(4));
        daemon.join().unwrap();
        received.expect("guidance must reach the native notification daemon");
    }
}

#[cfg(test)]
#[path = "notifications_runtime_tests.rs"]
mod runtime_tests;
