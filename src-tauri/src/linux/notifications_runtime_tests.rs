use super::*;
use std::process::{Child, Command};

const WAIT_TIMEOUT: Duration = Duration::from_secs(10);

struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
#[ignore = "requires isolated Xvfb, dunst and xterm"]
fn plasma_runtime_native_guidance_keeps_target_focus() {
    assert_eq!(
        std::env::var("COPYWRAITH_KDE_TEST_ISOLATED").as_deref(),
        Ok("1")
    );
    let _notifications = Process(Command::new("dunst").spawn().unwrap());
    // Ubuntu's interactive bash prompt emits OSC 0 and replaces -title.
    // Run cat directly so the target title cannot depend on shell startup files.
    let mut target_process = Process(
        Command::new("xterm")
            .args(["-title", "Copywraith paste target", "-e", "cat"])
            .spawn()
            .unwrap(),
    );
    let deadline = std::time::Instant::now() + WAIT_TIMEOUT;
    let target = loop {
        assert!(
            target_process.0.try_wait().unwrap().is_none(),
            "paste target exited before mapping"
        );
        let output = Command::new("xdotool")
            .args([
                "search",
                "--onlyvisible",
                "--name",
                "Copywraith paste target",
            ])
            .output()
            .unwrap();
        if output.status.success() {
            break String::from_utf8(output.stdout).unwrap().trim().to_string();
        }
        assert!(
            std::time::Instant::now() < deadline,
            "paste target did not map"
        );
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(Command::new("xdotool")
        .args(["windowfocus", "--sync", &target])
        .status()
        .unwrap()
        .success());
    let deadline = std::time::Instant::now() + WAIT_TIMEOUT;
    loop {
        if manual_paste(&PasteFailure::Missing, None).is_ok() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "notification daemon did not start"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    let deadline = std::time::Instant::now() + WAIT_TIMEOUT;
    loop {
        if Command::new("xdotool")
            .args(["search", "--onlyvisible", "--class", "Dunst"])
            .output()
            .unwrap()
            .status
            .success()
        {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "native guidance was not visible"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(
        target_process.0.try_wait().unwrap().is_none(),
        "paste target exited while showing guidance"
    );
    let focus = Command::new("xdotool")
        .arg("getwindowfocus")
        .output()
        .unwrap();
    assert_eq!(String::from_utf8(focus.stdout).unwrap().trim(), target);
}
