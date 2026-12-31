#!/usr/bin/env python3
"""Exercise the installed client in a disposable X11 desktop, not a user's session."""

import argparse
from contextlib import contextmanager
import os
from pathlib import Path
import signal
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time

WAIT_SECONDS = 30
POLL_SECONDS = 0.2
COMMAND_SECONDS = 5
UI_SETTLE_SECONDS = 1
PASTE_SETTLE_SECONDS = 1
DRAG_HOLD_SECONDS = 1  # Exceed the popup's auto-hide grace period.
TITLE_BAR_DRAG_POINT = (120, 16)
DRAG_OFFSET_PIXELS = (40, 20)
PRIMARY_MOUSE_BUTTON = "1"
SESSION_SECONDS = 300
SMOKE_REPETITIONS = 3
DOCUMENT_PORTAL_DIRECTORY = "doc"
APP_ID = "ch.lkmc.copywraith"
# The autostart entry as versions before the background argument wrote it.
LEGACY_AUTOSTART_ENTRY = """[Desktop Entry]
Type=Application
Name=Copywraith
Comment=Local-first clipboard manager
Exec={binary}
Icon=copywraith
Terminal=false
Categories=Utility;
X-GNOME-Autostart-enabled=true
"""
FIRST_TEXT = "Copywraith Ubuntu smoke first entry"
SECOND_TEXT = "Copywraith Ubuntu smoke second entry"


def autostart_entry_path():
    return Path(os.environ["XDG_CONFIG_HOME"]) / "autostart" / "copywraith.desktop"


def autostart_entry_starts_in_background():
    try:
        content = autostart_entry_path().read_text()
    except FileNotFoundError:
        return False
    return any(line.startswith("Exec=") and line.endswith(" --background")
               for line in content.splitlines())


def run(*args, **kwargs):
    return subprocess.run(
        args, check=True, text=True, timeout=COMMAND_SECONDS, **kwargs
    )


@contextmanager
def process(*args, log):
    child = subprocess.Popen(args, stdout=log, stderr=log)
    try:
        yield child
    finally:
        if child.poll() is None:
            child.terminate()
        try:
            child.wait(timeout=COMMAND_SECONDS)
        except subprocess.TimeoutExpired:
            child.kill()
            child.wait()


def wait_for(description, condition, client):
    deadline = time.monotonic() + WAIT_SECONDS
    while time.monotonic() < deadline:
        assert client.poll() is None, f"Client exited: {client.returncode}"
        if condition():
            # Respect toggle debounce and reject disappearance caused by exit.
            time.sleep(POLL_SECONDS)
            assert client.poll() is None, f"Client exited: {client.returncode}"
            print(f"PASS: {description}", flush=True)
            return
        time.sleep(POLL_SECONDS)
    raise AssertionError(f"Timed out: {description}")


def popup_window_id(client):
    result = subprocess.run(
        ["xdotool", "search", "--onlyvisible", "--pid", str(client.pid),
         "--name", "^Copywraith$"],
        text=True, capture_output=True, timeout=COMMAND_SECONDS,
    )
    assert result.returncode in (0, 1), result.stderr
    windows = result.stdout.split()
    return windows[0] if windows else None


def popup_visible(client):
    return popup_window_id(client) is not None


def window_position(window_id):
    geometry = run("xdotool", "getwindowgeometry", "--shell", window_id,
                   capture_output=True).stdout
    values = dict(line.split("=", 1) for line in geometry.splitlines())
    return int(values["X"]), int(values["Y"])


def drag_popup(client):
    # Hold a real native move grab long enough to expose blur-triggered hiding.
    time.sleep(UI_SETTLE_SECONDS)
    window_id = popup_window_id(client)
    assert window_id is not None, "Popup must be visible before dragging"
    before = window_position(window_id)
    run("xdotool", "mousemove", "--sync", "--window", window_id,
        *map(str, TITLE_BAR_DRAG_POINT))
    run("xdotool", "mousedown", PRIMARY_MOUSE_BUTTON)
    try:
        time.sleep(POLL_SECONDS)  # Let the webview request the native move.
        run("xdotool", "mousemove_relative", "--sync", "--", *map(str, DRAG_OFFSET_PIXELS))
        time.sleep(DRAG_HOLD_SECONDS)
        assert popup_visible(client), "Popup auto-hid during a native drag"
    finally:
        run("xdotool", "mouseup", PRIMARY_MOUSE_BUTTON)
    assert window_position(window_id) != before, "Title-bar drag did not move the popup"
    print("PASS: native title-bar drag moves without auto-hiding", flush=True)


def history_texts():
    database = Path(os.environ["XDG_DATA_HOME"]) / APP_ID / "copywraith.db"
    if not database.exists():
        return []
    with sqlite3.connect(f"{database.as_uri()}?mode=ro", uri=True) as connection:
        return [row[0] for row in connection.execute(
            "SELECT text_plain FROM entries ORDER BY updated_at DESC"
        )]


def copy_text(text):
    run("xclip", "-selection", "clipboard", input=text,
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def clipboard_text():
    # Ownership transfers can temporarily leave no readable selection.
    result = subprocess.run(
        ["xclip", "-selection", "clipboard", "-o"],
        text=True, capture_output=True, timeout=COMMAND_SECONDS,
    )
    return result.stdout if result.returncode == 0 else None


def press(key):
    run("xdotool", "key", "--clearmodifiers", key)


def exercise(binary, client, log_path):
    wait_for("clipboard monitor starts",
             lambda: "Clipboard monitor started" in log_path.read_text(), client)
    assert not popup_visible(client), "Tray app should start hidden"
    # Started without arguments while an old autostart entry exists: that is the
    # login start, which must not open the popup, and it brings the entry up to date.
    wait_for("an old autostart entry is brought up to date",
             autostart_entry_starts_in_background, client)

    # Capture real clipboard changes; no seeded database or mock clipboard.
    for text in (FIRST_TEXT, SECOND_TEXT):
        copy_text(text)
        wait_for(f"capture {text}", lambda: text in history_texts(), client)

    # A second launch must dispatch to the existing process and exit promptly.
    run(binary, "--toggle")
    wait_for("forwarded toggle opens popup", lambda: popup_visible(client), client)

    # Escape is handled in Svelte, proving the packaged webview loaded too.
    def escape_hides_popup():
        press("Escape")
        return not popup_visible(client)

    wait_for("frontend Escape hides popup", escape_hides_popup, client)
    press("ctrl+shift+v")
    wait_for("X11 global shortcut opens popup", lambda: popup_visible(client), client)
    drag_popup(client)
    wait_for("frontend closes popup again", escape_hides_popup, client)

    run(binary, "--starred")
    wait_for("forwarded starred command opens popup",
             lambda: popup_visible(client), client)
    wait_for("close starred popup", escape_hides_popup, client)

    # The application menu, an AppImage and the Flatpak run Copywraith without
    # arguments: that start opens the popup.
    run(binary)
    wait_for("a start without arguments opens the popup",
             lambda: popup_visible(client), client)
    wait_for("close the plainly started popup", escape_hides_popup, client)

    # Search and paste an older entry through the UI, not a backend test hook.
    run(binary, "--toggle")
    wait_for("open history for search", lambda: popup_visible(client), client)
    time.sleep(UI_SETTLE_SECONDS)  # The popup-show handler focuses search.
    run("xdotool", "type", "--clearmodifiers", FIRST_TEXT)

    def selection_pasted():
        press("Return")
        return not popup_visible(client) and clipboard_text() == FIRST_TEXT

    wait_for("search result pastes and closes popup", selection_pasted, client)

    # Empty clipboard content is ignored by history; CLI paste restores history.
    time.sleep(PASTE_SETTLE_SECONDS)  # Let self-write suppression expire.
    expected = history_texts()[0]
    copy_text("")
    wait_for("clipboard is empty before restoring history",
             lambda: clipboard_text() == "", client)
    run(binary, "--paste-plaintext")
    wait_for("forwarded plaintext paste restores clipboard",
             lambda: clipboard_text() == expected, client)
    assert len(history_texts()) == 2, "Pasting duplicated clipboard history"


def diagnose(*args):
    # A broken display or missing diagnostic tool must not hide the test error.
    try:
        subprocess.run(args, timeout=COMMAND_SECONDS)
    except (OSError, subprocess.SubprocessError) as error:
        print(f"Diagnostic failed: {error}", file=sys.stderr)


def session(binary):
    log_path = Path(os.environ["HOME"]) / "client.log"
    entry = autostart_entry_path()
    entry.parent.mkdir(parents=True)
    entry.write_text(LEGACY_AUTOSTART_ENTRY.format(binary=binary))
    with log_path.open("w") as log:
        with process("openbox", log=log), process(binary, log=log) as client:
            try:
                exercise(binary, client, log_path)
            except Exception:
                diagnose("xdotool", "getwindowfocus", "getwindowname")
                artifacts = os.environ.get("COPYWRAITH_SMOKE_ARTIFACTS")
                if artifacts:
                    diagnose("scrot", str(Path(artifacts) / "desktop.png"))
                raise


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", nargs="?", default="/usr/bin/copywraith")
    parser.add_argument("--session", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args()
    binary = str(Path(args.binary).resolve())
    if args.session:
        session(binary)
        return

    for attempt in range(SMOKE_REPETITIONS):
        print(f"Smoke run {attempt + 1}/{SMOKE_REPETITIONS}", flush=True)
        isolated_session(binary)


def unmount_document_portal(runtime_directory):
    # Killing the private portal can leave a disconnected FUSE mount. Detach
    # only this session's mount before TemporaryDirectory traverses it.
    runtime = Path(runtime_directory)
    if not any(path.name == DOCUMENT_PORTAL_DIRECTORY for path in runtime.iterdir()):
        return
    unmounter = shutil.which("fusermount3") or shutil.which("fusermount")
    if unmounter:
        diagnose(unmounter, "-uz", str(runtime / DOCUMENT_PORTAL_DIRECTORY))


def isolated_session(binary):
    # Isolate history, shortcuts, the instance socket, D-Bus, and display.
    with tempfile.TemporaryDirectory(prefix="copywraith-smoke-") as directory:
        env = os.environ.copy()
        artifacts = env.get("COPYWRAITH_SMOKE_ARTIFACTS")
        if artifacts:
            artifacts = Path(artifacts).resolve()
            artifacts.mkdir(parents=True, exist_ok=True)
            env["COPYWRAITH_SMOKE_ARTIFACTS"] = str(artifacts)
        for key in ("APPIMAGE", "APPDIR", "WAYLAND_DISPLAY", "DBUS_SESSION_BUS_ADDRESS"):
            env.pop(key, None)
        for key, subdir in {
            "HOME": "home", "XDG_DATA_HOME": "data", "XDG_CONFIG_HOME": "config",
            "XDG_CACHE_HOME": "cache", "XDG_RUNTIME_DIR": "runtime",
        }.items():
            path = Path(directory) / subdir
            path.mkdir(mode=0o700)
            env[key] = str(path)
        env.update(GDK_BACKEND="x11", XDG_SESSION_TYPE="x11",
                   XDG_CURRENT_DESKTOP="Openbox",
                   RUST_LOG="info,copywraith_tauri_lib=debug", G_MESSAGES_DEBUG="all",
                   LIBGL_ALWAYS_SOFTWARE="1")
        child = subprocess.Popen(
            ["xvfb-run", "--auto-servernum", "--error-file=/dev/stderr",
             "dbus-run-session", "--",
             sys.executable, str(Path(__file__).resolve()), binary, "--session"],
            env=env, start_new_session=True,
        )
        try:
            returncode = child.wait(timeout=SESSION_SECONDS)
            if returncode:
                raise subprocess.CalledProcessError(returncode, child.args)
        finally:
            # Also clean up desktop grandchildren on timeout or interruption.
            try:
                os.killpg(child.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            child.wait()
            unmount_document_portal(env["XDG_RUNTIME_DIR"])
            log_path = Path(env["HOME"]) / "client.log"
            if log_path.exists():
                print(log_path.read_text(), flush=True)
                if artifacts:
                    shutil.copyfile(log_path, artifacts / "client.log")


if __name__ == "__main__":
    main()
