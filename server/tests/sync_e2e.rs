//! End-to-end sync tests: the real sync client and local storage from the
//! desktop backend against a real server process on a private port and data
//! directory.
//!
//! The modules are included by path the same way `desktop_storage.rs` tests
//! the local store without pulling in Tauri or a display server.

#[allow(dead_code)]
#[path = "../../src-tauri/src/models.rs"]
mod models;
#[allow(dead_code)]
#[path = "../../src-tauri/src/storage.rs"]
mod storage;
#[allow(dead_code)]
#[path = "../../src-tauri/src/sync.rs"]
mod sync;

use std::net::TcpListener;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use copywraith_core::models::{ClipboardEntry, ClipboardFlavors, ContentType};
use reqwest::StatusCode;
use serde_json::json;
use storage::LocalStorage;
use sync::{PullSyncResult, SyncClient};

use models::Settings;

const PASSWORD: &str = "invented test password";

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

struct ServerProcess {
    child: Child,
    url: String,
}

impl ServerProcess {
    async fn launch(data_dir: &Path, port: u16) -> Self {
        std::fs::create_dir_all(data_dir).unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_copywraith-server"))
            .env("COPYWRAITH_DATA_DIR", data_dir)
            .env("PORT", port.to_string())
            .env("COPYWRAITH_HOST", "127.0.0.1")
            .env("COPYWRAITH_UI_DIR", data_dir.join("no-ui"))
            .env("RUST_LOG", "error")
            .current_dir(data_dir)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("the server binary starts");
        let url = format!("http://127.0.0.1:{port}");

        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(1))
            .build()
            .unwrap();
        let mut ready = false;
        for _ in 0..200 {
            if let Ok(response) = client.get(format!("{url}/api/health")).send().await {
                if response.status().is_success() {
                    ready = true;
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        if !ready {
            let _ = child.kill();
            let _ = child.wait();
            panic!("server did not answer on {url}");
        }
        Self { child, url }
    }

    async fn start(data_dir: &Path) -> Self {
        let port = free_port();
        let server = Self::launch(data_dir, port).await;
        server.setup_password().await;
        server
    }

    async fn setup_password(&self) {
        let response = reqwest::Client::new()
            .post(format!("{}/api/auth/setup", self.url))
            .json(&json!({ "password": PASSWORD }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }
}

impl Drop for ServerProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Device {
    dir: tempfile::TempDir,
    storage: LocalStorage,
    client: SyncClient,
}

impl Device {
    fn new(server: &ServerProcess) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let storage = LocalStorage::new(dir.path()).unwrap();
        save_server_settings(&storage, &server.url);
        let client = SyncClient::new(&storage);
        Self {
            dir,
            storage,
            client,
        }
    }

    fn restart(&mut self) {
        let old = std::mem::replace(
            &mut self.storage,
            LocalStorage::new(self.dir.path()).unwrap(),
        );
        drop(old);
        self.client = SyncClient::new(&self.storage);
    }

    fn capture_text(&self, text: &str) -> ClipboardEntry {
        let flavors = ClipboardFlavors {
            text_plain: Some(text.to_string()),
            ..ClipboardFlavors::default()
        };
        let hash = flavors.payload_hash(ContentType::Text, None);
        self.storage
            .insert_entry(ContentType::Text, &flavors, None, &hash, Some("Notes"))
            .unwrap()
            .expect("a new text entry")
    }

    fn capture_image(&self, bytes: &[u8]) -> ClipboardEntry {
        let hash = copywraith_core::content::hash_bytes(bytes);
        self.storage
            .insert_entry(
                ContentType::Image,
                &ClipboardFlavors::default(),
                Some(bytes),
                &hash,
                Some("Preview"),
            )
            .unwrap()
            .expect("a new image entry")
    }

    async fn sync(&self) -> PullSyncResult {
        self.client.sync_unsynced_entries(&self.storage).await;
        self.client.pull_new_entries(&self.storage).await.unwrap()
    }

    fn entries(&self) -> Vec<ClipboardEntry> {
        self.storage.get_entries(10_000, 0, false, None).unwrap()
    }
}

fn save_server_settings(storage: &LocalStorage, url: &str) {
    storage
        .save_settings(&Settings {
            server_url_primary: url.to_string(),
            api_key: PASSWORD.to_string(),
            ..Settings::default()
        })
        .unwrap();
}

fn content_hash(entry: &ClipboardEntry) -> String {
    entry
        .resolved_flavors()
        .payload_hash(entry.content_type, entry.blob_hash.as_deref())
}

#[tokio::test(flavor = "multi_thread")]
async fn text_and_image_entries_arrive_once_on_another_device() {
    let server_dir = tempfile::tempdir().unwrap();
    let server = ServerProcess::start(server_dir.path()).await;
    let a = Device::new(&server);
    let b = Device::new(&server);

    let text = a.capture_text("Meet at the boat house at 18:30");
    let image_bytes = b"\x89PNG\r\n\x1a\ninvented image payload";
    let image = a.capture_image(image_bytes);

    assert_eq!(a.sync().await.pulled, 0);
    // Pushing again must not duplicate anything on the server or locally.
    a.sync().await;

    let first_b = b.sync().await;
    assert_eq!(first_b.pulled, 2, "both entries arrive");

    let entries = b.entries();
    assert_eq!(entries.len(), 2);
    let received_text = entries
        .iter()
        .find(|entry| content_hash(entry) == content_hash(&text))
        .expect("text entry arrives");
    assert_eq!(
        received_text.resolved_flavors().text_plain.as_deref(),
        Some("Meet at the boat house at 18:30")
    );
    let received_image = entries
        .iter()
        .find(|entry| content_hash(entry) == content_hash(&image))
        .expect("image entry arrives");
    assert_eq!(
        b.storage
            .get_blob(received_image.blob_hash.as_deref().unwrap())
            .unwrap()
            .as_deref(),
        Some(image_bytes.as_slice())
    );

    assert_eq!(b.sync().await.pulled, 0, "a second pull adds nothing");
    assert_eq!(b.entries().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn legacy_and_typed_devices_keep_markup_and_plain_text_separate() {
    let dir = tempfile::tempdir().unwrap();
    let server = ServerProcess::start(dir.path()).await;
    let a = Device::new(&server);
    let mut b = Device::new(&server);
    let source = "<b>two clips</b>";
    let rich = ClipboardFlavors::from_legacy(ContentType::Html, Some(source));
    let typed = rich.payload_hash(ContentType::Html, None);
    let legacy = copywraith_core::content::hash_text(source);
    assert_ne!(typed, legacy);
    let client = reqwest::Client::new();
    for (hash, status) in [(&legacy, StatusCode::CREATED), (&typed, StatusCode::OK)] {
        let response = client.post(format!("{}/api/entries", server.url))
            .bearer_auth(PASSWORD)
            .json(&json!({"content_type":"html", "text_content":source, "content_hash":hash, "starred":true}))
            .send().await.unwrap();
        assert_eq!(response.status(), status);
    }
    a.capture_text(source);
    a.sync().await;
    b.sync().await;
    b.restart();
    b.sync().await;
    for device in [&a, &b] {
        let rows = device.entries();
        assert_eq!(rows.len(), 2);
        assert!(rows
            .iter()
            .any(|row| row.content_type == ContentType::Html && row.starred));
        assert!(rows
            .iter()
            .any(|row| row.content_type == ContentType::Text && !row.starred));
    }
}

#[tokio::test]
async fn copying_a_starred_clip_during_pull_preserves_the_star() {
    let server_dir = tempfile::tempdir().unwrap();
    let server = ServerProcess::start(server_dir.path()).await;
    let a = Device::new(&server);
    let b = Device::new(&server);
    let entry = a.capture_text("A reminder copied twice");
    assert!(a.storage.toggle_star(&entry.id).unwrap());
    a.sync().await;
    b.capture_text("A reminder copied twice");
    let (_, pull) = tokio::join!(
        b.client.sync_unsynced_entries(&b.storage),
        b.client.pull_new_entries(&b.storage)
    );
    pull.unwrap();
    assert!(b.entries()[0].starred);
    a.sync().await;
    assert!(a.entries()[0].starred);
}

#[tokio::test]
async fn a_star_set_on_one_device_reaches_the_other() {
    let server_dir = tempfile::tempdir().unwrap();
    let server = ServerProcess::start(server_dir.path()).await;
    let a = Device::new(&server);
    let b = Device::new(&server);

    let captured = a.capture_text("Star this reminder");
    let hash = content_hash(&captured);
    a.sync().await;
    b.sync().await;

    let on_b = b
        .entries()
        .into_iter()
        .find(|entry| content_hash(entry) == hash)
        .expect("the entry reached B");
    assert!(!on_b.starred);
    let starred = b.storage.toggle_star(&on_b.id).unwrap();
    assert!(starred);
    b.sync().await;

    a.sync().await;
    let on_a = a
        .entries()
        .into_iter()
        .find(|entry| content_hash(entry) == hash)
        .expect("the entry is still on A");
    assert!(on_a.starred, "the star reaches A");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restart_keeps_the_pull_cursor_and_adds_nothing_twice() {
    let server_dir = tempfile::tempdir().unwrap();
    let server = ServerProcess::start(server_dir.path()).await;
    let mut a = Device::new(&server);
    let mut b = Device::new(&server);

    a.capture_text("before the restart");
    a.sync().await;
    b.sync().await;
    assert_eq!(b.entries().len(), 1);

    a.restart();
    b.restart();
    a.capture_text("after the restart");
    a.sync().await;

    assert_eq!(b.sync().await.pulled, 1, "only the new entry is pulled");
    assert_eq!(b.entries().len(), 2);

    assert_eq!(b.sync().await.pulled, 0);
    assert_eq!(b.entries().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn seeded_copy_star_restart_rounds_converge_on_all_devices() {
    let server_dir = tempfile::tempdir().unwrap();
    let server = ServerProcess::start(server_dir.path()).await;
    let mut devices = vec![Device::new(&server), Device::new(&server)];
    let mut texts: Vec<String> = Vec::new();
    let mut stars: Vec<bool> = Vec::new();
    let mut seed: u64 = 0x5eed_2026_0c1b;

    for round in 0..24usize {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let pick = |seed: &mut u64, bound: usize| -> usize {
            *seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((*seed >> 33) as usize) % bound
        };
        let device = pick(&mut seed, devices.len());

        if texts.is_empty() || pick(&mut seed, 3) != 0 {
            let text = format!("invented clip {round}");
            devices[device].capture_text(&text);
            texts.push(text);
            stars.push(false);
        } else if pick(&mut seed, 4) == 0 {
            // Copying an existing clip again must not duplicate it.
            let index = pick(&mut seed, texts.len());
            assert!(devices[device]
                .storage
                .insert_entry(
                    ContentType::Text,
                    &ClipboardFlavors {
                        text_plain: Some(texts[index].clone()),
                        ..ClipboardFlavors::default()
                    },
                    None,
                    &copywraith_core::content::hash_text(&texts[index]),
                    Some("Notes"),
                )
                .unwrap()
                .is_none());
        } else {
            // Star or unstar one clip that every device has.
            let index = pick(&mut seed, texts.len());
            let device_entry = devices[device]
                .entries()
                .into_iter()
                .find(|entry| {
                    content_hash(entry) == copywraith_core::content::hash_text(&texts[index])
                })
                .expect("every device has synced the clip");
            let after = devices[device]
                .storage
                .toggle_star(&device_entry.id)
                .unwrap();
            stars[index] = after;
        }

        if round % 6 == 5 {
            let restarting = pick(&mut seed, devices.len());
            devices[restarting].restart();
        }

        let first = pick(&mut seed, devices.len());
        devices[first].sync().await;
        let second = (first + 1) % devices.len();
        devices[second].sync().await;
        devices[first].sync().await;

        for device in &devices {
            let entries = device.entries();
            assert_eq!(entries.len(), texts.len(), "round {round}");
            for (text, starred) in texts.iter().zip(&stars) {
                let hash = copywraith_core::content::hash_text(text);
                let entry = entries
                    .iter()
                    .find(|entry| content_hash(entry) == hash)
                    .unwrap_or_else(|| panic!("round {round}: missing {text}"));
                assert_eq!(entry.starred, *starred, "round {round}: star of {text}");
                assert_eq!(
                    entry.resolved_flavors().text_plain.as_deref(),
                    Some(text.as_str()),
                    "round {round}: text of {text}"
                );
            }
        }
    }
}
