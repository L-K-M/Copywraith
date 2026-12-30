fn main() {
    const COMMANDS: &[&str] = &[
        "collectPendingShare",
        "shizukuStatus",
        "startShizukuClipboardListener",
        "stopShizukuClipboardListener",
        "readShizukuClipboard",
        "register_listener",
        "remove_listener",
        "readClipboardText",
    ];

    tauri_plugin::Builder::new(COMMANDS)
        .android_path("android")
        .try_build()
        .unwrap();
}
