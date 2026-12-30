fn main() {
    const COMMANDS: &[&str] = &[
        "collectPendingShare",
        "shizukuStatus",
        "startShizukuClipboardListener",
        "stopShizukuClipboardListener",
        "readShizukuClipboard",
        "readClipboardText",
    ];

    tauri_plugin::Builder::new(COMMANDS)
        .android_path("android")
        .try_build()
        .unwrap();
}
