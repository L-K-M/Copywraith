fn main() {
    const COMMANDS: &[&str] = &[
        "collectPendingShare",
        "shizukuStatus",
        "startShizukuClipboardListener",
        "stopShizukuClipboardListener",
        "readShizukuClipboard",
        // Plugin events (shizuku-clipboard-staged, shizuku-status) are
        // registered from JavaScript with addPluginListener, which invokes
        // these two base plugin commands.
        "register_listener",
        "remove_listener",
    ];

    tauri_plugin::Builder::new(COMMANDS)
        .android_path("android")
        .try_build()
        .unwrap();
}
