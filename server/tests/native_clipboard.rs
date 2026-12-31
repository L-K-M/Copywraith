#![cfg(not(target_os = "android"))]

#[path = "../../src-tauri/src/native_clipboard.rs"]
mod native_clipboard;

use std::sync::{mpsc, Arc};
use std::time::Duration;

use clipboard_rs::{
    common::RustImage, Clipboard, ClipboardContent, ClipboardContext, ContentFormat, RustImageData,
};
use copywraith_core::models::ClipboardFlavors;
use native_clipboard::{ClipboardPayload, ClipboardSensitivity, MonitorStatus, NativeClipboard};

use native_clipboard::NATIVE_CLIPBOARD_TEST_LOCK;

const EVENT_TIMEOUT: Duration = Duration::from_secs(5);
// Upstream exposes no subscription-ready notification, so `first_event` copies
// again after this pause until the watcher reports something.
const WATCHER_STARTUP: Duration = Duration::from_millis(300);
const PNG: &[u8] = include_bytes!("../../src-tauri/icons/32x32.png");

/// An application that has not copied anything yet. After losing an X11
/// clipboard, a context can process the delayed SelectionClear after it copies
/// again and erase that new copy. Reusing it cannot model a new application.
fn fresh_peer() -> ClipboardContext {
    ClipboardContext::new().unwrap()
}

#[test]
#[ignore = "requires an isolated native clipboard (Xvfb on Linux)"]
fn native_clipboard_roundtrip_events_and_cleanup() {
    let _clipboard_guard = NATIVE_CLIPBOARD_TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let adapter = Arc::new(NativeClipboard::new().unwrap());
    let peer = ClipboardContext::new().unwrap();
    peer.set_text("seed pasteboard change count".into())
        .unwrap();
    let (sender, receiver) = mpsc::channel();
    let weak = Arc::downgrade(&adapter);
    adapter
        .start_monitor(
            move || {
                // Reading inside the callback verifies that no context lock is held.
                if let Some(adapter) = weak.upgrade() {
                    let _ = sender.send(adapter.read());
                }
            },
            |error| panic!("{error}"),
        )
        .unwrap();
    assert_eq!(adapter.monitor_status(), MonitorStatus::Watching);
    assert!(adapter.start_monitor(|| {}, |_| {}).is_err());
    first_event(&peer, &receiver).unwrap();

    peer.set_text("external plain".into()).unwrap();
    expect_flavors(&receiver, "external plain", None, None);
    adapter
        .write_text("app plain", ClipboardSensitivity::Ordinary)
        .unwrap();
    assert!(matches!(
        adapter.read().unwrap(),
        ClipboardPayload::OwnWrite
    ));
    expect_own_write(&receiver);
    assert_eq!(peer.get_text().unwrap(), "app plain");

    // Windows CF_HTML adds context around fragments; a full document roundtrips
    // unchanged on every backend without discarding that valid native context.
    let html = "<html><body><b>rich text</b></body></html>";
    let rtf = "{\\rtf1 rich text}";
    let peer = fresh_peer();
    peer.set(vec![
        ClipboardContent::Text("rich text".into()),
        ClipboardContent::Html(html.into()),
        ClipboardContent::Rtf(rtf.into()),
    ])
    .unwrap();
    expect_flavors(&receiver, "rich text", Some(html), Some(rtf));
    adapter
        .write_flavors(
            &ClipboardFlavors {
                text_plain: Some("app rich".into()),
                text_html: Some(html.into()),
                text_rtf: Some(rtf.into()),
                file_list: None,
            },
            ClipboardSensitivity::Ordinary,
        )
        .unwrap();
    assert!(matches!(
        adapter.read().unwrap(),
        ClipboardPayload::OwnWrite
    ));
    expect_own_write(&receiver);
    assert_eq!(peer.get_html().unwrap(), html);
    assert_eq!(peer.get_rich_text().unwrap(), rtf);
    assert_eq!(peer.get_text().unwrap(), "app rich");

    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("clipboard file.txt");
    std::fs::write(&file, "file payload").unwrap();
    let path = file.to_string_lossy().into_owned();
    adapter
        .write_files(std::slice::from_ref(&path), ClipboardSensitivity::Ordinary)
        .unwrap();
    assert!(matches!(
        adapter.read().unwrap(),
        ClipboardPayload::OwnWrite
    ));
    expect_own_write(&receiver);
    let native_files = peer.get_files().unwrap();
    let peer = fresh_peer();
    peer.set_files(native_files).unwrap();
    expect_files(&receiver, &path);

    adapter
        .write_image(PNG, ClipboardSensitivity::Ordinary)
        .unwrap();
    assert!(matches!(
        adapter.read().unwrap(),
        ClipboardPayload::OwnWrite
    ));
    expect_own_write(&receiver);
    let image = peer.get_image().unwrap();
    assert_pixels(&image);
    let peer = fresh_peer();
    peer.set_image(RustImageData::from_bytes(PNG).unwrap())
        .unwrap();
    expect_image(&receiver);
    assert!(adapter
        .write_image(b"not an image", ClipboardSensitivity::Ordinary)
        .is_err());
    assert!(adapter
        .write_flavors(&ClipboardFlavors::default(), ClipboardSensitivity::Ordinary)
        .is_err());
    assert!(adapter
        .write_files(&[], ClipboardSensitivity::Ordinary)
        .is_err());

    adapter.stop_monitor().unwrap();
    assert_eq!(adapter.monitor_status(), MonitorStatus::Stopped);
    adapter.stop_monitor().unwrap();
    while receiver.try_recv().is_ok() {}
    peer.set_text("after stop".into()).unwrap();
    assert!(matches!(
        receiver.recv_timeout(EVENT_TIMEOUT),
        Err(mpsc::RecvTimeoutError::Disconnected)
    ));

    let (sender, receiver) = mpsc::channel();
    adapter
        .start_monitor(
            move || {
                let _ = sender.send(());
            },
            |error| panic!("{error}"),
        )
        .unwrap();
    first_event(&peer, &receiver);
    drop(adapter);
    while receiver.try_recv().is_ok() {}
    assert!(matches!(
        receiver.recv_timeout(EVENT_TIMEOUT),
        Err(mpsc::RecvTimeoutError::Disconnected)
    ));
    // A failing callback must expose failure and still permit deterministic stop.
    let adapter = NativeClipboard::new().unwrap();
    let (sender, receiver) = mpsc::channel();
    adapter
        .start_monitor(
            || panic!("injected callback failure"),
            move |error| {
                let _ = sender.send(error);
            },
        )
        .unwrap();
    assert!(first_event(&peer, &receiver).contains("panicked"));
    assert!(matches!(adapter.monitor_status(), MonitorStatus::Failed(_)));
    adapter.stop_monitor().unwrap();
}

/// What a monitor that was just started reports first. Nothing tells when its
/// watcher is ready, and on a busy machine that takes longer than a fixed wait.
fn first_event<T>(peer: &ClipboardContext, receiver: &mpsc::Receiver<T>) -> T {
    let deadline = std::time::Instant::now() + EVENT_TIMEOUT;
    loop {
        if let Ok(event) = receiver.recv_timeout(WATCHER_STARTUP) {
            return event;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the monitor did not report any copy"
        );
        peer.set_text("is anybody watching?".into()).unwrap();
    }
}

// Native backends may queue multiple notifications for one write (including
// synthesized Windows formats). Wait for the requested state, not one event.
fn expect_payload(
    receiver: &mpsc::Receiver<Result<ClipboardPayload, String>>,
    expected: impl Fn(&ClipboardPayload) -> bool,
) {
    let deadline = std::time::Instant::now() + EVENT_TIMEOUT;
    loop {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        let payload = receiver
            .recv_timeout(remaining)
            .expect("expected clipboard state was not observed")
            .unwrap();
        if expected(&payload) {
            return;
        }
    }
}

fn expect_flavors(
    receiver: &mpsc::Receiver<Result<ClipboardPayload, String>>,
    plain: &str,
    html: Option<&str>,
    rtf: Option<&str>,
) {
    expect_payload(receiver, |payload| {
        matches!(payload, ClipboardPayload::Flavors(flavors)
        if flavors.text_plain.as_deref() == Some(plain)
            && flavors.text_html.as_deref() == html
            && flavors.text_rtf.as_deref() == rtf)
    });
}

fn expect_files(receiver: &mpsc::Receiver<Result<ClipboardPayload, String>>, path: &str) {
    expect_payload(
        receiver,
        |payload| matches!(payload, ClipboardPayload::Files(files) if files == &[path]),
    );
}

fn expect_image(receiver: &mpsc::Receiver<Result<ClipboardPayload, String>>) {
    expect_payload(receiver, |payload| {
        let ClipboardPayload::Image(bytes) = payload else {
            return false;
        };
        RustImageData::from_bytes(bytes)
            .unwrap()
            .to_rgba8()
            .unwrap()
            == RustImageData::from_bytes(PNG).unwrap().to_rgba8().unwrap()
    });
}

fn assert_pixels(image: &RustImageData) {
    assert_eq!(
        image.to_rgba8().unwrap(),
        RustImageData::from_bytes(PNG).unwrap().to_rgba8().unwrap()
    );
}

#[test]
fn stored_gif_remains_decodable() {
    use base64::Engine;
    // A one-pixel GIF; the removed plugin previously enabled this image codec.
    let bytes = base64::engine::general_purpose::STANDARD
        .decode("R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7")
        .unwrap();
    assert_eq!(
        RustImageData::from_bytes(&bytes).unwrap().get_size(),
        (1, 1)
    );
}

/// Write a PNG picture together with other representations.
///
/// On Windows clipboard-rs's image write reopens and clears the clipboard,
/// dropping any text after it; the raw registered PNG format goes through
/// `set_without_clear` like the other formats, and is close to what office
/// apps publish.
#[cfg(target_os = "windows")]
fn set_clipboard_with_picture(peer: &ClipboardContext, mut contents: Vec<ClipboardContent>) {
    contents.push(ClipboardContent::Other("PNG".into(), PNG.to_vec()));
    peer.set(contents).unwrap();
}

#[cfg(not(target_os = "windows"))]
fn set_clipboard_with_picture(peer: &ClipboardContext, mut contents: Vec<ClipboardContent>) {
    contents.insert(
        0,
        ClipboardContent::Image(RustImageData::from_bytes(PNG).unwrap()),
    );
    peer.set(contents).unwrap();
}

#[test]
#[ignore = "requires an isolated native clipboard"]
fn text_beside_a_rendering_is_captured_as_text() {
    let _clipboard_guard = NATIVE_CLIPBOARD_TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let adapter = NativeClipboard::new().unwrap();
    let peer = ClipboardContext::new().unwrap();
    const PLAIN: &str = "Region\tSales";
    const HTML: &str = "<table><tr><td>Region</td><td>Sales</td></tr></table>";

    // Spreadsheets and office apps publish a rendering beside the text.
    set_clipboard_with_picture(
        &peer,
        vec![
            ClipboardContent::Text(PLAIN.into()),
            ClipboardContent::Html(HTML.into()),
        ],
    );
    assert!(peer.has(ContentFormat::Image), "picture must be published");
    assert!(peer.has(ContentFormat::Text), "text must be published");
    assert!(peer.has(ContentFormat::Html), "HTML must be published");
    let ClipboardPayload::Flavors(flavors) = adapter.read().unwrap() else {
        panic!("text published with a rendering must be captured as text");
    };
    assert_eq!(flavors.text_plain.as_deref(), Some(PLAIN));
    assert!(flavors
        .text_html
        .as_deref()
        .is_some_and(|html| html.contains("Region") && html.contains("Sales")));

    // An image copy with only an <img> wrapper stays an image.
    set_clipboard_with_picture(
        &peer,
        vec![ClipboardContent::Html(
            "<img src=\"https://example.test/cat.png\">".into(),
        )],
    );
    assert!(peer.has(ContentFormat::Image), "picture must be published");
    assert!(
        peer.has(ContentFormat::Html),
        "img wrapper must be published"
    );
    assert!(
        !peer.has(ContentFormat::Text),
        "this half must not publish plain text"
    );
    assert!(matches!(
        adapter.read().unwrap(),
        ClipboardPayload::Image(_)
    ));
}

/// The marker each platform's password managers actually publish.
#[cfg(target_os = "macos")]
const PASSWORD_MANAGER_MARKER: (&str, &[u8]) = ("org.nspasteboard.ConcealedType", b"secret");
#[cfg(target_os = "windows")]
const PASSWORD_MANAGER_MARKER: (&str, &[u8]) = (
    "ExcludeClipboardContentFromMonitorProcessing",
    &[0, 0, 0, 0],
);
// Mirrors the adapter: every other desktop target uses the X11/Wayland marker.
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
const PASSWORD_MANAGER_MARKER: (&str, &[u8]) = ("x-kde-passwordManagerHint", b"secret");

#[test]
#[ignore = "requires an isolated native clipboard (Xvfb on Linux)"]
fn content_marked_private_by_its_source_is_not_read() {
    let _clipboard_guard = NATIVE_CLIPBOARD_TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let adapter = NativeClipboard::new().unwrap();
    let peer = ClipboardContext::new().unwrap();
    const SECRET: &str = "correct-horse-battery-staple";
    let (marker, marker_value) = PASSWORD_MANAGER_MARKER;

    peer.set(vec![
        ClipboardContent::Text(SECRET.into()),
        ClipboardContent::Other(marker.into(), marker_value.to_vec()),
    ])
    .unwrap();
    assert!(matches!(adapter.read().unwrap(), ClipboardPayload::Private));

    // The same text without the marker is ordinary content.
    peer.set_text(SECRET.into()).unwrap();
    let ClipboardPayload::Flavors(flavors) = adapter.read().unwrap() else {
        panic!("unmarked text must still be captured")
    };
    assert_eq!(flavors.text_plain.as_deref(), Some(SECRET));
}

/// Not a test of its own: holds a marked secret in a process that the test below
/// can stop, as a password manager that is busy or swapped out.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "started by a_private_source_that_answers_late_is_not_read"]
fn private_source_process() {
    if std::env::var_os("COPYWRAITH_TEST_PRIVATE_SOURCE").is_none() {
        return;
    }
    let source = ClipboardContext::new().unwrap();
    source
        .set(vec![
            ClipboardContent::Text("invented-secret".into()),
            ClipboardContent::Other(
                PASSWORD_MANAGER_MARKER.0.into(),
                PASSWORD_MANAGER_MARKER.1.to_vec(),
            ),
        ])
        .unwrap();
    println!("the secret is on the clipboard");
    std::io::stdin().read_line(&mut String::new()).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires an isolated X11 clipboard (Xvfb)"]
fn a_private_source_that_answers_late_is_not_read() {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};

    let _clipboard_guard = NATIVE_CLIPBOARD_TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let adapter = NativeClipboard::new().unwrap();
    let mut source = Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "--nocapture",
            "private_source_process",
        ])
        .env("COPYWRAITH_TEST_PRIVATE_SOURCE", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut said = BufReader::new(source.stdout.take().unwrap()).lines();
    while !said.next().unwrap().unwrap().contains("on the clipboard") {}

    let process = source.id().to_string();
    let signal = |name: &str| {
        let sent = Command::new("kill").args([name, &process]).status();
        assert!(sent.unwrap().success());
    };
    signal("-STOP");
    let payload = std::thread::scope(|scope| {
        scope.spawn(|| {
            // Longer than the clipboard waits for one answer.
            std::thread::sleep(Duration::from_millis(700));
            signal("-CONT");
        });
        adapter.read()
    });
    source.kill().unwrap();
    source.wait().unwrap();
    assert!(matches!(payload.unwrap(), ClipboardPayload::Private));
}

#[cfg(target_os = "windows")]
#[test]
#[ignore = "requires an isolated native clipboard"]
fn windows_clipboard_history_opt_out_is_honoured() {
    let _clipboard_guard = NATIVE_CLIPBOARD_TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let adapter = NativeClipboard::new().unwrap();
    let peer = ClipboardContext::new().unwrap();
    const HISTORY_FORMAT: &str = "CanIncludeInClipboardHistory";

    for (value, private) in [(0u32, true), (1u32, false)] {
        peer.set(vec![
            ClipboardContent::Text("history opt-out".into()),
            ClipboardContent::Other(HISTORY_FORMAT.into(), value.to_le_bytes().to_vec()),
        ])
        .unwrap();
        assert_eq!(
            matches!(adapter.read().unwrap(), ClipboardPayload::Private),
            private,
            "CanIncludeInClipboardHistory = {value}"
        );
    }
}

#[cfg(target_os = "windows")]
#[test]
#[ignore = "requires an isolated native clipboard"]
fn windows_cloud_upload_opt_out_is_local_only() {
    let _clipboard_guard = NATIVE_CLIPBOARD_TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let adapter = NativeClipboard::new().unwrap();
    let peer = ClipboardContext::new().unwrap();
    const CLOUD_FORMAT: &str = "CanUploadToCloudClipboard";

    for (value, expected_local_only) in [(0u32, true), (1u32, false)] {
        peer.set(vec![
            ClipboardContent::Text("local-only note".into()),
            ClipboardContent::Other(CLOUD_FORMAT.into(), value.to_le_bytes().to_vec()),
        ])
        .unwrap();
        let Ok((ClipboardPayload::Flavors(flavors), local_only)) = adapter.read_with_local_only()
        else {
            panic!("unmarked text must still be captured")
        };
        assert_eq!(flavors.text_plain.as_deref(), Some("local-only note"));
        assert_eq!(
            local_only, expected_local_only,
            "CanUploadToCloudClipboard = {value}"
        );
    }
}

#[cfg(target_os = "windows")]
#[test]
#[ignore = "requires an isolated native clipboard"]
fn sensitive_writes_publish_owner_and_concealment_for_every_payload() {
    let _clipboard_guard = NATIVE_CLIPBOARD_TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let adapter = NativeClipboard::new().unwrap();
    let peer = ClipboardContext::new().unwrap();
    const OWNER_FORMAT: &str = "ch.lkmc.copywraith.clipboard-owner";
    const CONCEALED_FORMAT: &str = "ExcludeClipboardContentFromMonitorProcessing";
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("first file.txt");
    let second = dir.path().join("second file.txt");
    std::fs::write(&first, "dummy").unwrap();
    std::fs::write(&second, "dummy").unwrap();
    let files = vec![
        first.to_string_lossy().into_owned(),
        second.to_string_lossy().into_owned(),
    ];

    for sensitivity in [
        ClipboardSensitivity::Sensitive,
        ClipboardSensitivity::Ordinary,
    ] {
        let concealed = sensitivity == ClipboardSensitivity::Sensitive;
        adapter.write_text("dummy secret", sensitivity).unwrap();
        assert_owner_and_marker(&peer, OWNER_FORMAT, CONCEALED_FORMAT, concealed);
        assert_not_captured(&adapter, concealed);

        adapter
            .write_flavors(
                &ClipboardFlavors {
                    text_plain: Some("dummy secret".into()),
                    text_html: Some("<b>dummy secret</b>".into()),
                    text_rtf: Some("{\\rtf1 dummy secret}".into()),
                    file_list: None,
                },
                sensitivity,
            )
            .unwrap();
        assert_owner_and_marker(&peer, OWNER_FORMAT, CONCEALED_FORMAT, concealed);
        assert_not_captured(&adapter, concealed);

        adapter.write_image(PNG, sensitivity).unwrap();
        assert_owner_and_marker(&peer, OWNER_FORMAT, CONCEALED_FORMAT, concealed);
        assert_not_captured(&adapter, concealed);
        assert_pixels(&peer.get_image().unwrap());

        adapter.write_files(&files, sensitivity).unwrap();
        assert_owner_and_marker(&peer, OWNER_FORMAT, CONCEALED_FORMAT, concealed);
        assert_not_captured(&adapter, concealed);
    }
}

/// Sensitive writes carry the concealment marker, so the adapter treats its
/// own paste as private; ordinary writes are recognized by ownership alone.
#[cfg(target_os = "windows")]
fn assert_not_captured(adapter: &NativeClipboard, concealed: bool) {
    if concealed {
        assert!(matches!(adapter.read().unwrap(), ClipboardPayload::Private));
    } else {
        assert!(matches!(
            adapter.read().unwrap(),
            ClipboardPayload::OwnWrite
        ));
    }
}

#[cfg(target_os = "windows")]
fn assert_owner_and_marker(
    peer: &ClipboardContext,
    owner_format: &str,
    concealed_format: &str,
    concealed: bool,
) {
    assert!(
        peer.get_buffer(owner_format)
            .is_ok_and(|owner| !owner.is_empty()),
        "ownership token was not published"
    );
    let marker = peer.get_buffer(concealed_format);
    assert_eq!(
        marker.is_ok(),
        concealed,
        "confidentiality marker mismatch: {marker:?}"
    );
    if concealed {
        assert_eq!(marker.unwrap(), b"secret");
    }
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires an isolated X11 clipboard (Xvfb)"]
fn unreadable_native_format_preserves_usable_payloads() {
    let _clipboard_guard = NATIVE_CLIPBOARD_TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let adapter = NativeClipboard::new().unwrap();
    let peer = ClipboardContext::new().unwrap();
    const PNG_MIME: &str = "image/png";
    const INVALID_PNG: &[u8] = b"invalid PNG";
    const PLAIN: &str = "usable fallback";
    const HTML: &str = "<b>usable fallback</b>";
    const RTF: &str = "{\\rtf1 usable fallback}";

    // Real selection targets can advertise data that their decoder cannot read.
    peer.set(vec![
        ClipboardContent::Other(PNG_MIME.into(), INVALID_PNG.to_vec()),
        ClipboardContent::Text(PLAIN.into()),
        ClipboardContent::Html(HTML.into()),
        ClipboardContent::Rtf(RTF.into()),
    ])
    .unwrap();
    assert!(peer.has(clipboard_rs::ContentFormat::Image));
    assert!(peer.get_image().is_err());
    assert_eq!(peer.get_text().unwrap(), PLAIN);
    let ClipboardPayload::Flavors(flavors) = adapter.read().unwrap() else {
        panic!("expected usable text flavors")
    };
    assert_eq!(flavors.text_plain.as_deref(), Some(PLAIN));
    assert_eq!(flavors.text_html.as_deref(), Some(HTML));
    assert_eq!(flavors.text_rtf.as_deref(), Some(RTF));

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fallback.txt");
    std::fs::write(&path, PLAIN).unwrap();
    let uri = format!("file://{}", path.display());
    peer.set(vec![
        ClipboardContent::Other(PNG_MIME.into(), INVALID_PNG.to_vec()),
        ClipboardContent::Files(vec![uri.clone()]),
        ClipboardContent::Text(PLAIN.into()),
    ])
    .unwrap();
    let ClipboardPayload::Files(files) = adapter.read().unwrap() else {
        panic!("expected file priority over text")
    };
    assert_eq!(files, [path.to_string_lossy()]);

    // X11 reports malformed file lists/empty HTML as empty, not errors.
    peer.set(vec![
        ClipboardContent::Other("text/uri-list".into(), b"not a file URI".to_vec()),
        ClipboardContent::Html(String::new()),
        ClipboardContent::Rtf(RTF.into()),
    ])
    .unwrap();
    let ClipboardPayload::Flavors(flavors) = adapter.read().unwrap() else {
        panic!("expected surviving RTF")
    };
    assert_eq!(flavors.text_html, None);
    assert_eq!(flavors.text_rtf.as_deref(), Some(RTF));

    peer.set(vec![
        ClipboardContent::Image(RustImageData::from_bytes(PNG).unwrap()),
        ClipboardContent::Files(vec![uri]),
        ClipboardContent::Text(PLAIN.into()),
    ])
    .unwrap();
    assert!(matches!(
        adapter.read().unwrap(),
        ClipboardPayload::Image(_)
    ));

    peer.set_buffer(PNG_MIME, INVALID_PNG.to_vec()).unwrap();
    assert!(
        adapter.read().is_err(),
        "all unreadable must retain an error"
    );
    peer.set_text(" ".into()).unwrap();
    assert!(matches!(adapter.read().unwrap(), ClipboardPayload::Empty));
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires an isolated X11 clipboard (Xvfb)"]
fn file_manager_uris_are_decoded_and_written_back_encoded() {
    let _clipboard_guard = NATIVE_CLIPBOARD_TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let adapter = NativeClipboard::new().unwrap();
    let peer = ClipboardContext::new().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("My Screenshot #1.png");
    std::fs::write(&file, PNG).unwrap();
    let path = file.to_string_lossy().into_owned();
    let encoded = path.replace(' ', "%20").replace('#', "%23");

    // File managers publish percent-encoded text/uri-list entries.
    peer.set_files(vec![format!("file://{encoded}")]).unwrap();
    let ClipboardPayload::Files(files) = adapter.read().unwrap() else {
        panic!("expected files")
    };
    assert_eq!(files, std::slice::from_ref(&path));

    // Pasting writes a valid URI again, for new decoded rows and for rows
    // stored encoded before decoding existed.
    for stored in [&path, &encoded] {
        let peer = fresh_peer();
        adapter
            .write_files(std::slice::from_ref(stored), ClipboardSensitivity::Ordinary)
            .unwrap();
        let native = peer.get_files().unwrap();
        assert_eq!(native.len(), 1);
        assert!(!native[0].contains(' '), "{native:?}");
        assert!(matches!(
            adapter.read().unwrap(),
            ClipboardPayload::OwnWrite
        ));
        peer.set_files(native).unwrap();
        let ClipboardPayload::Files(files) = adapter.read().unwrap() else {
            panic!("expected files")
        };
        assert_eq!(files, std::slice::from_ref(&path), "stored as {stored:?}");
    }
}

#[test]
#[ignore = "requires an isolated native clipboard (Xvfb on Linux)"]
fn own_writes_are_ignored_without_losing_external_copies() {
    let _clipboard_guard = NATIVE_CLIPBOARD_TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let adapter = NativeClipboard::new().unwrap();
    let peer = ClipboardContext::new().unwrap();
    adapter
        .write_text("restored history", ClipboardSensitivity::Ordinary)
        .unwrap();
    // Read well after the old 500 ms suppression deadline.
    std::thread::sleep(Duration::from_millis(600));
    assert!(matches!(
        adapter.read().unwrap(),
        ClipboardPayload::OwnWrite
    ));
    // A user can immediately copy even exactly the same text again.
    peer.set_text("restored history".into()).unwrap();
    assert!(matches!(
        adapter.read().unwrap(),
        ClipboardPayload::Flavors(_)
    ));
    // There is also no grace period that hides an immediate external copy.
    // Repeat the transition so the X11 ownership race is exercised reliably.
    for iteration in 0..8 {
        let peer = fresh_peer();
        let text = format!("rapid copy {iteration}");
        adapter
            .write_text(&text, ClipboardSensitivity::Ordinary)
            .unwrap();
        peer.set_text(text.clone()).unwrap();
        let ClipboardPayload::Flavors(flavors) = adapter.read().unwrap() else {
            panic!("an immediate external copy must be captured: {text}")
        };
        assert_eq!(flavors.text_plain.as_deref(), Some(text.as_str()));
    }
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires an isolated native clipboard"]
fn sensitive_history_writes_publish_concealed_and_source_together() {
    let _clipboard_guard = NATIVE_CLIPBOARD_TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let adapter = NativeClipboard::new().unwrap();
    let peer = ClipboardContext::new().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("first file.txt");
    let second = dir.path().join("second file.txt");
    std::fs::write(&first, "dummy").unwrap();
    std::fs::write(&second, "dummy").unwrap();
    let files = vec![
        first.to_string_lossy().into_owned(),
        second.to_string_lossy().into_owned(),
    ];
    for sensitivity in [
        ClipboardSensitivity::Sensitive,
        ClipboardSensitivity::Ordinary,
    ] {
        let concealed = sensitivity == ClipboardSensitivity::Sensitive;
        adapter.write_text("dummy secret", sensitivity).unwrap();
        assert_eq!(peer.get_text().unwrap(), "dummy secret");
        assert_macos_metadata(concealed, 1);
        adapter
            .write_flavors(
                &ClipboardFlavors {
                    text_plain: Some("dummy secret".into()),
                    text_html: Some("<b>dummy secret</b>".into()),
                    text_rtf: Some("{\\rtf1 dummy secret}".into()),
                    file_list: None,
                },
                sensitivity,
            )
            .unwrap();
        assert_eq!(peer.get_html().unwrap(), "<b>dummy secret</b>");
        assert_macos_metadata(concealed, 1);
        adapter.write_image(PNG, sensitivity).unwrap();
        assert_pixels(&peer.get_image().unwrap());
        assert_macos_metadata(concealed, 1);
        adapter.write_files(&files, sensitivity).unwrap();
        assert_eq!(peer.get_files().unwrap(), files);
        assert_macos_metadata(concealed, 2);
    }
}

fn expect_own_write(receiver: &mpsc::Receiver<Result<ClipboardPayload, String>>) {
    expect_payload(receiver, |payload| {
        matches!(payload, ClipboardPayload::OwnWrite)
    });
}

#[cfg(target_os = "macos")]
fn assert_macos_metadata(concealed: bool, item_count: usize) {
    use objc2_app_kit::NSPasteboard;
    use objc2_foundation::NSString;
    let board = NSPasteboard::generalPasteboard();
    let items = board.pasteboardItems().unwrap();
    assert_eq!(items.len(), item_count);
    for item in items {
        let types = item.types();
        assert_eq!(
            types
                .iter()
                .any(|format| format.to_string() == "org.nspasteboard.ConcealedType"),
            concealed
        );
        assert!(!types
            .iter()
            .any(|format| format.to_string() == "org.nspasteboard.TransientType"));
        assert_eq!(
            item.stringForType(&NSString::from_str("org.nspasteboard.source"))
                .unwrap()
                .to_string(),
            ""
        );
        assert!(item
            .dataForType(&NSString::from_str("ch.lkmc.copywraith.clipboard-owner"))
            .is_some());
    }
}
