#[cfg(desktop)]
mod clipboard;
mod commands;
#[cfg(target_os = "linux")]
mod linux;
mod models;
#[cfg(desktop)]
mod native_clipboard;
#[cfg(desktop)]
mod paste;

#[cfg(desktop)]
mod shortcuts;
mod storage;
mod sync;
mod window_activity;

use std::sync::Arc;
use std::time::Duration;
use tauri::{Emitter, Manager};

pub struct AppState {
    pub storage: Arc<storage::LocalStorage>,
    pub sync_client: Arc<sync::SyncClient>,
    /// The clipboard monitor ignores changes while this is paused.
    pub capture_pause: std::sync::Mutex<models::CapturePause>,
    #[cfg(desktop)]
    pub last_focused_app: std::sync::Mutex<Option<String>>,
    /// HWND of the window that was foreground before the popup opened, used
    /// to restore focus and paste there on Windows.
    #[cfg(target_os = "windows")]
    pub last_foreground_window: std::sync::atomic::AtomicIsize,
    #[cfg(desktop)]
    pub popup_open: std::sync::atomic::AtomicBool,
    #[cfg(desktop)]
    pub last_popup_toggle_at: std::sync::Mutex<Option<std::time::Instant>>,
    #[cfg(desktop)]
    pub last_popup_opened_at: std::sync::Mutex<Option<std::time::Instant>>,
    /// The frontend of the popup has drawn itself once.
    #[cfg(desktop)]
    pub popup_ready: std::sync::atomic::AtomicBool,
    /// A start without a command asked for the popup before it was drawn.
    #[cfg(desktop)]
    pub popup_show_requested: std::sync::atomic::AtomicBool,
    /// How the global shortcuts ended up bound, surfaced in the Settings dialog.
    #[cfg(desktop)]
    pub shortcut_status: std::sync::Mutex<models::ShortcutStatus>,
    #[cfg(target_os = "macos")]
    pub popup_panel_initialized: std::sync::atomic::AtomicBool,
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // Linux/KDE: bind the single-instance socket before the app is built, or
    // forward this invocation's arguments (e.g. a KDE global shortcut bound to
    // `copywraith --toggle`) to the running instance and exit. Binding here
    // keeps two cold starts from both becoming owners, and lets a later launch
    // connect even before the setup hook starts accepting commands.
    #[cfg(target_os = "linux")]
    let (single_instance, single_instance_warning) = match linux::acquire_single_instance() {
        Ok(linux::SingleInstance::Forwarded) => return,
        Ok(linux::SingleInstance::Owner(listener)) => (Some(listener), None),
        Ok(linux::SingleInstance::Unresponsive(message)) => {
            eprintln!("{message}");
            return;
        }
        Err(error) => (
            None,
            Some(format!("Single-instance listener disabled: {error}")),
        ),
    };

    let mut builder = tauri::Builder::default();

    // Desktop-only plugins
    #[cfg(desktop)]
    {
        builder = builder.plugin(tauri_plugin_global_shortcut::Builder::new().build());

        #[cfg(target_os = "macos")]
        {
            builder = builder.plugin(tauri_nspanel::init());
        }
    }

    // Android: official clipboard-manager plugin for read/write
    #[cfg(target_os = "android")]
    {
        builder = builder
            .plugin(tauri_plugin_clipboard_manager::init())
            .plugin(copywraith_share_target::init());
    }

    builder
        .setup(move |app| {
            let app_handle = app.handle().clone();
            if let Some(popup) = app.get_webview_window("popup") {
                // Activity tracking must not prevent the clipboard app from starting.
                window_activity::track(&popup).unwrap_or_else(|error| {
                    log::warn!("Failed to track window activity: {error}");
                });
            }

            let data_dir = app
                .path()
                .app_data_dir()
                .expect("failed to get app data dir");
            std::fs::create_dir_all(&data_dir).expect("failed to create data dir");
            commands::cleanup_history_import_temp_files(&data_dir);

            let storage =
                Arc::new(storage::LocalStorage::new(&data_dir).expect("failed to init storage"));

            let sync_client = Arc::new(sync::SyncClient::new(&storage));

            let state = AppState {
                storage: storage.clone(),
                sync_client: sync_client.clone(),
                capture_pause: std::sync::Mutex::new(models::CapturePause::default()),
                #[cfg(desktop)]
                last_focused_app: std::sync::Mutex::new(None),
                #[cfg(target_os = "windows")]
                last_foreground_window: std::sync::atomic::AtomicIsize::new(0),
                #[cfg(desktop)]
                popup_open: std::sync::atomic::AtomicBool::new(false),
                #[cfg(desktop)]
                last_popup_toggle_at: std::sync::Mutex::new(None),
                #[cfg(desktop)]
                last_popup_opened_at: std::sync::Mutex::new(None),
                #[cfg(desktop)]
                popup_ready: std::sync::atomic::AtomicBool::new(false),
                #[cfg(desktop)]
                popup_show_requested: std::sync::atomic::AtomicBool::new(false),
                #[cfg(desktop)]
                shortcut_status: std::sync::Mutex::new(models::ShortcutStatus::default()),
                #[cfg(target_os = "macos")]
                popup_panel_initialized: std::sync::atomic::AtomicBool::new(false),
            };

            app.manage(state);

            // Desktop: start clipboard monitoring and register global shortcuts
            #[cfg(desktop)]
            {
                app.manage(
                    native_clipboard::NativeClipboard::new().map_err(std::io::Error::other)?,
                );
                paste::start_frontmost_app_cache(&app_handle);

                let settings = storage.get_settings();
                register_shortcuts(&app_handle, &settings);

                clipboard::start_monitoring(
                    app_handle.clone(),
                    storage.clone(),
                    sync_client.clone(),
                );
            }

            // Start periodic two-way sync loop (push unsynced + pull remote)
            start_sync_loop(app_handle.clone(), storage.clone(), sync_client.clone());
            start_graveyard_maintenance_loop(storage.clone());

            // Linux/KDE: system tray, single-instance listener, and a command
            // passed on first launch (e.g. `copywraith --toggle` bound to a KDE
            // global shortcut).
            #[cfg(target_os = "linux")]
            {
                if let Err(e) = build_tray(&app_handle) {
                    log::warn!("Failed to build system tray: {}", e);
                }

                if let Some(warning) = single_instance_warning {
                    log::warn!("{warning}");
                }

                // Listen for forwarded commands from later invocations. The
                // socket is already bound, so commands that arrive meanwhile
                // wait in the kernel queue for this thread.
                if let Some(listener) = single_instance {
                    let listener_app = app_handle.clone();
                    linux::start_single_instance_listener(listener, move |argv| {
                        let dispatch_app = listener_app.clone();
                        let _ = listener_app.run_on_main_thread(move || {
                            dispatch_cli_command(&dispatch_app, &argv);
                        });
                    });
                }

                let argv: Vec<String> = std::env::args().collect();
                dispatch_cli_command(&app_handle, &argv);
                // After the start was read: an old autostart entry has to be
                // there still to tell the login start by. Now it follows this
                // copy of Copywraith.
                linux::refresh_autostart_entry();
            }

            #[cfg(target_os = "android")]
            if storage.get_settings().shizuku_clipboard_enabled {
                use copywraith_share_target::ShareTargetExt;
                let settings = storage.get_settings();
                let config = copywraith_share_target::ShizukuClipboardConfig {
                    server_url_primary: settings.server_url_primary,
                    server_url_fallback: settings.server_url_fallback,
                    api_key: settings.api_key,
                };

                if let Err(e) = app_handle
                    .share_target()
                    .start_shizuku_clipboard_listener(config)
                {
                    log::debug!("Shizuku clipboard listener not started: {}", e);
                }
            }

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_entries,
            commands::get_entry_text,
            commands::reveal_entry_text,
            commands::get_entry_image,
            commands::reveal_entry_image,
            commands::set_entry_sensitive,
            commands::toggle_star,
            commands::delete_entry,
            commands::restore_entry,
            commands::get_deleted_entries,
            commands::delete_entry_permanently,
            commands::empty_graveyard,
            commands::paste_entry,
            commands::paste_entry_plaintext,
            commands::get_settings,
            commands::update_settings,
            commands::get_storage_usage,
            commands::preview_retention,
            commands::apply_retention,
            commands::export_history,
            commands::begin_history_import,
            commands::append_history_import_chunk,
            commands::cancel_history_import,
            commands::import_history,
            commands::reregister_shortcuts,
            commands::get_shortcut_status,
            commands::capture_clipboard,
            commands::has_pending_shares,
            commands::import_pending_shares,
            commands::sync_now,
            commands::reset_sync_cursor,
            commands::shizuku_clipboard_status,
            commands::set_shizuku_clipboard_enabled,
            commands::open_licenses,
            commands::get_platform,
            commands::hide_popup,
            popup_ready,
            commands::get_capture_pause,
            commands::pause_capture,
            commands::resume_capture,
            commands::get_refused_push_counts,
            window_activity::is_window_active,
        ])
        .build(tauri::generate_context!())
        .expect("error while building copywraith")
        .run(|app, event| {
            // Release the callback's AppHandle and join before app state teardown.
            #[cfg(desktop)]
            if matches!(event, tauri::RunEvent::Exit) {
                if let Some(clipboard) = app.try_state::<native_clipboard::NativeClipboard>() {
                    log::debug!(
                        "Clipboard monitor at exit: {:?}",
                        clipboard.monitor_status()
                    );
                    if let Err(error) = clipboard.stop_monitor() {
                        log::error!("Failed to stop clipboard monitor: {error}");
                    }
                }
            }
            #[cfg(target_os = "linux")]
            if matches!(event, tauri::RunEvent::Exit) {
                linux::shortcuts::shutdown();
            }
            #[cfg(not(desktop))]
            let _ = (app, event);
        });
}

#[cfg(desktop)]
pub fn register_shortcuts(
    app: &tauri::AppHandle,
    settings: &models::Settings,
) -> models::ShortcutStatus {
    use tauri_plugin_global_shortcut::GlobalShortcutExt;

    // Unregister all existing shortcuts first
    let _ = app.global_shortcut().unregister_all();

    // Linux: the plugin can only grab keys on X11. On Wayland (the Ubuntu
    // default) registration reports success but never fires, so hand the
    // shortcuts to the desktop environment instead and stop here.
    #[cfg(target_os = "linux")]
    {
        let shortcut_app = app.clone();
        let outcome = linux::shortcuts::sync(settings, move |action| {
            let dispatch_app = shortcut_app.clone();
            let argv = vec![String::new(), action.cli_flag().to_string()];
            let _ = shortcut_app.run_on_main_thread(move || {
                dispatch_cli_command(&dispatch_app, &argv);
            });
        });
        log::info!(
            "Global shortcuts bound via `{}`: {}",
            outcome.status.mechanism,
            outcome.status.message
        );
        if !outcome.use_in_process {
            return remember_shortcut_status(app, outcome.status);
        }
    }

    // Every accelerator is checked before any is registered, and one the
    // system refuses is reported instead of being logged away.
    let bindings = shortcuts::register(app, settings);
    remember_shortcut_status(
        app,
        models::ShortcutStatus {
            mechanism: "in_process".to_string(),
            message: String::new(),
            commands: Vec::new(),
            bindings,
        },
    )
}

/// Keep the last answer for the Settings dialog and hand it back to the caller.
#[cfg(desktop)]
fn remember_shortcut_status(
    app: &tauri::AppHandle,
    status: models::ShortcutStatus,
) -> models::ShortcutStatus {
    // A refused registration was logged with the system's reason when it happened.
    for binding in status.bindings.iter().filter(|binding| {
        binding.problem.is_some() && binding.problem != Some(models::ShortcutProblem::Refused)
    }) {
        log::warn!(
            "The shortcut for {:?} ({}) is not in effect: {:?}",
            binding.action,
            binding.accelerator,
            binding.problem
        );
    }

    if let Some(state) = app.try_state::<AppState>() {
        if let Ok(mut current) = state.shortcut_status.lock() {
            *current = status.clone();
        }
    }
    status
}

#[cfg(desktop)]
pub(crate) fn toggle_popup(
    app: &tauri::AppHandle,
    starred_only: bool,
    from_shortcut: bool,
) -> Result<(), String> {
    // Shortcut callbacks can run on worker threads. NSWindow needs the main
    // thread, as do Linux monitor conversions: Tauri returns native monitor
    // handles, then reads their GDK properties on the caller's thread.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        let app = app.clone();
        if let Some(popup) = app.get_webview_window("popup") {
            let _ = popup.run_on_main_thread(move || {
                let _ = toggle_popup_impl(&app, starred_only, from_shortcut);
            });
        }
        Ok(())
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        toggle_popup_impl(app, starred_only, from_shortcut)
    }
}

#[cfg(desktop)]
fn toggle_popup_impl(
    app: &tauri::AppHandle,
    starred_only: bool,
    from_shortcut: bool,
) -> Result<(), String> {
    let _ = from_shortcut;
    // Guard against key auto-repeat causing immediate open->close toggles.
    {
        let state = app.state::<AppState>();
        let lock_result = state.last_popup_toggle_at.lock();
        if let Ok(mut last_toggle_at) = lock_result {
            let now = std::time::Instant::now();
            if let Some(last) = *last_toggle_at {
                if now.duration_since(last) < Duration::from_millis(100) {
                    return Ok(());
                }
            }
            *last_toggle_at = Some(now);
        }
    }

    if let Some(popup) = app.get_webview_window("popup") {
        let state = app.state::<AppState>();

        let actually_visible = popup.is_visible().unwrap_or(false);
        let recorded_open = state.popup_open.load(std::sync::atomic::Ordering::SeqCst);

        let popup_open = if recorded_open && !actually_visible {
            log::debug!("popup_open=true but window invisible; reconciling to closed");
            state
                .popup_open
                .store(false, std::sync::atomic::Ordering::SeqCst);
            false
        } else if !recorded_open && actually_visible {
            log::debug!("popup_open=false but window visible; reconciling to open");
            state
                .popup_open
                .store(true, std::sync::atomic::Ordering::SeqCst);
            true
        } else {
            recorded_open
        };

        if popup_open {
            log::debug!("Toggle requested close for popup");
            let state = app.state::<AppState>();
            let lock_result = state.last_popup_opened_at.lock();
            if let Ok(last_opened_at) = lock_result {
                if let Some(last_opened) = *last_opened_at {
                    if std::time::Instant::now().duration_since(last_opened)
                        < Duration::from_millis(200)
                    {
                        return Ok(());
                    }
                }
            }

            hide_popup_window(app);
            return Ok(());
        }

        log::debug!("Toggle requested open for popup");
        if !from_shortcut {
            // Only a shortcut knows the app to paste into. Opening from the
            // tray or another command must not reuse an old shortcut target.
            paste::forget_paste_target(app);
        }
        position_popup_near_cursor(&popup);
        #[cfg(target_os = "macos")]
        ensure_popup_panel_for_fullscreen_spaces(app, &popup);

        #[cfg(target_os = "macos")]
        show_popup_and_panel_on_main_thread(app, &popup);

        #[cfg(target_os = "linux")]
        linux::show_popup(&popup).map_err(|error| error.to_string())?;

        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            let _ = popup.set_always_on_top(true);
            let _ = popup.unminimize();
            let _ = popup.show();
            let _ = popup.set_focus();
        }

        {
            let state = app.state::<AppState>();
            let lock_result = state.last_popup_opened_at.lock();
            if let Ok(mut last_opened_at) = lock_result {
                *last_opened_at = Some(std::time::Instant::now());
            }
            state
                .popup_open
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }

        // Emit event to frontend to update filter mode
        let _ = popup.emit("popup-show", starred_only);
    }
    Ok(())
}

#[cfg(desktop)]
fn position_popup_near_cursor(popup: &tauri::WebviewWindow) {
    const CURSOR_OFFSET_LOGICAL_PX: f64 = 14.0;

    let cursor = match popup.cursor_position() {
        Ok(pos) => pos,
        Err(e) => {
            log::debug!("Could not read cursor position: {}", e);
            let _ = popup.center();
            return;
        }
    };

    let monitor = match resolve_monitor_for_cursor(popup, cursor) {
        Some(monitor) => monitor,
        None => {
            log::debug!("Could not resolve a monitor for cursor position; centering popup");
            let _ = popup.center();
            return;
        }
    };

    let popup_size = popup
        .outer_size()
        .or_else(|_| popup.inner_size())
        .unwrap_or_else(|_| tauri::PhysicalSize::new(560_u32, 480_u32));

    let cursor_logical = cursor.to_logical::<f64>(monitor.scale_factor());
    let candidate_logical = tauri::LogicalPosition::new(
        cursor_logical.x + CURSOR_OFFSET_LOGICAL_PX,
        cursor_logical.y + CURSOR_OFFSET_LOGICAL_PX,
    );
    let candidate_position = candidate_logical.to_physical::<i32>(monitor.scale_factor());

    let work_area = monitor.work_area();
    let final_x = clamp_popup_axis(
        candidate_position.x,
        popup_size.width,
        work_area.position.x,
        work_area.size.width,
    );
    let final_y = clamp_popup_axis(
        candidate_position.y,
        popup_size.height,
        work_area.position.y,
        work_area.size.height,
    );

    log::debug!(
        "Popup cursor=({}, {}), candidate_position=({}, {}), work_area=({}, {}, {}x{}), popup_size={}x{}, final_position=({}, {})",
        cursor.x.round() as i32,
        cursor.y.round() as i32,
        candidate_position.x,
        candidate_position.y,
        work_area.position.x,
        work_area.position.y,
        work_area.size.width,
        work_area.size.height,
        popup_size.width,
        popup_size.height,
        final_x,
        final_y
    );

    let _ = popup.set_position(tauri::PhysicalPosition::new(final_x, final_y));
}

#[cfg(desktop)]
fn resolve_monitor_for_cursor(
    popup: &tauri::WebviewWindow,
    cursor: tauri::PhysicalPosition<f64>,
) -> Option<tauri::window::Monitor> {
    popup
        .available_monitors()
        .ok()
        .and_then(|monitors| {
            monitors
                .into_iter()
                .find(|monitor| monitor_contains_cursor(monitor, cursor))
        })
        .or_else(|| popup.current_monitor().ok().flatten())
}

#[cfg(desktop)]
fn monitor_contains_cursor(
    monitor: &tauri::window::Monitor,
    cursor: tauri::PhysicalPosition<f64>,
) -> bool {
    let monitor_position = monitor.position();
    let monitor_size = monitor.size();

    let left = f64::from(monitor_position.x);
    let top = f64::from(monitor_position.y);
    let right = left + f64::from(monitor_size.width);
    let bottom = top + f64::from(monitor_size.height);

    cursor.x >= left && cursor.x < right && cursor.y >= top && cursor.y < bottom
}

#[cfg(desktop)]
fn clamp_popup_axis(candidate: i32, popup_extent: u32, work_start: i32, work_extent: u32) -> i32 {
    let candidate = i64::from(candidate);
    let popup_extent = i64::from(popup_extent);
    let work_start = i64::from(work_start);
    let work_extent = i64::from(work_extent);

    let max_origin = if popup_extent >= work_extent {
        work_start
    } else {
        work_start + work_extent - popup_extent
    };

    candidate.clamp(work_start, max_origin) as i32
}

#[cfg(desktop)]
pub(crate) fn hide_popup_window(app: &tauri::AppHandle) {
    hide_popup_window_impl(app, true);
}

#[cfg(desktop)]
pub(crate) fn hide_popup_window_for_paste(app: &tauri::AppHandle) {
    hide_popup_window_impl(app, false);
}

#[cfg(desktop)]
fn hide_popup_window_impl(app: &tauri::AppHandle, restore_focus: bool) {
    if let Some(popup) = app.get_webview_window("popup") {
        #[cfg(target_os = "macos")]
        hide_popup_and_panel_on_main_thread(app, &popup);

        #[cfg(not(target_os = "macos"))]
        let _ = popup.hide();

        let state = app.state::<AppState>();
        state
            .popup_open
            .store(false, std::sync::atomic::Ordering::SeqCst);

        if restore_focus {
            paste::restore_previous_focus(app);
        }
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn show_popup_and_panel_on_main_thread(
    app: &tauri::AppHandle,
    popup: &tauri::WebviewWindow,
) {
    use tauri_nspanel::ManagerExt as NSPanelManagerExt;

    let app_for_task = app.clone();
    if let Err(e) = popup.run_on_main_thread(move || {
        if let Some(p) = app_for_task.get_webview_window("popup") {
            let _ = p.unminimize();
            let _ = p.show();
        }
        if let Ok(panel) = app_for_task.get_webview_panel("popup") {
            log::debug!("Running panel.show on main thread (atomic with window.show)");
            panel.show();
        }
        if let Some(p) = app_for_task.get_webview_window("popup") {
            let _ = p.set_focus();
        }
    }) {
        log::debug!("Failed to schedule atomic popup show on main thread: {}", e);
    }
}

#[cfg(target_os = "macos")]
fn hide_popup_and_panel_on_main_thread(app: &tauri::AppHandle, popup: &tauri::WebviewWindow) {
    use tauri_nspanel::ManagerExt as NSPanelManagerExt;

    let app_for_task = app.clone();
    if let Err(e) = popup.run_on_main_thread(move || {
        if let Ok(panel) = app_for_task.get_webview_panel("popup") {
            log::debug!("Running panel.order_out on main thread (atomic with window.hide)");
            panel.order_out(None);
        }
        if let Some(p) = app_for_task.get_webview_window("popup") {
            let _ = p.hide();
        }
    }) {
        log::debug!("Failed to schedule atomic popup hide on main thread: {}", e);
    }
}

#[cfg(target_os = "macos")]
fn ensure_popup_panel_for_fullscreen_spaces(app: &tauri::AppHandle, popup: &tauri::WebviewWindow) {
    let state = app.state::<AppState>();
    if state
        .popup_panel_initialized
        .swap(true, std::sync::atomic::Ordering::SeqCst)
    {
        return;
    }
    let app_for_task = app.clone();

    let run_result = popup.run_on_main_thread(move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            configure_popup_panel_for_fullscreen_spaces_now(&app_for_task)
        }));

        match result {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                log::warn!(
                    "NSPanel fullscreen-space setup failed (will retry next open): {}",
                    e
                );
                app_for_task
                    .state::<AppState>()
                    .popup_panel_initialized
                    .store(false, std::sync::atomic::Ordering::SeqCst);
            }
            Err(panic_payload) => {
                log::warn!(
                    "NSPanel setup panicked; disabling panel mode for this run: {}",
                    panic_payload_to_string(&panic_payload)
                );
            }
        }
    });

    if let Err(e) = run_result {
        state
            .popup_panel_initialized
            .store(false, std::sync::atomic::Ordering::SeqCst);
        log::warn!("Failed to run NSPanel setup on main thread: {}", e);
    }
}

#[cfg(target_os = "macos")]
fn panic_payload_to_string(panic_payload: &Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = panic_payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = panic_payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "<non-string panic payload>".to_string()
    }
}

#[cfg(target_os = "macos")]
#[allow(deprecated)]
fn configure_popup_panel_for_fullscreen_spaces_now(app: &tauri::AppHandle) -> Result<(), String> {
    use tauri_nspanel::cocoa::appkit::{NSMainMenuWindowLevel, NSWindowCollectionBehavior};
    use tauri_nspanel::objc::{msg_send, sel, sel_impl};
    use tauri_nspanel::{ManagerExt as NSPanelManagerExt, WebviewWindowExt};

    let popup = app
        .get_webview_window("popup")
        .ok_or_else(|| "Popup window not found".to_string())?;

    popup
        .ns_window()
        .map_err(|e| format!("Popup NSWindow handle unavailable: {}", e))?;

    let panel = match app.get_webview_panel("popup") {
        Ok(existing) => {
            log::info!("NSPanel: reusing existing panel for popup window");
            existing
        }
        Err(_) => {
            log::info!(
                "NSPanel: converting popup NSWindow to NSPanel for fullscreen-space support"
            );
            popup
                .to_panel()
                .map_err(|e| format!("to_panel conversion failed: {}", e))?
        }
    };

    #[allow(non_upper_case_globals)]
    const NSWindowStyleMaskResizable: i32 = 1 << 3;
    #[allow(non_upper_case_globals)]
    const NSWindowStyleMaskNonActivatingPanel: i32 = 1 << 7;

    let target_level = NSMainMenuWindowLevel + 1;
    log::info!(
        "NSPanel: setting window level to {} (NSMainMenuWindowLevel + 1)",
        target_level
    );
    panel.set_level(target_level);

    let current_style_mask_raw: usize = unsafe { msg_send![&*panel, styleMask] };
    let current_style_mask = current_style_mask_raw as i32;
    let target_style_mask =
        current_style_mask | NSWindowStyleMaskResizable | NSWindowStyleMaskNonActivatingPanel;
    log::info!(
        "NSPanel: setting style mask raw={:#x} -> {:#x} (non-activating + resizable)",
        current_style_mask,
        target_style_mask
    );
    panel.set_style_mask(target_style_mask);

    let target_behavior = NSWindowCollectionBehavior::NSWindowCollectionBehaviorFullScreenAuxiliary
        | NSWindowCollectionBehavior::NSWindowCollectionBehaviorCanJoinAllSpaces;
    log::info!("NSPanel: setting collection behavior = FullScreenAuxiliary | CanJoinAllSpaces");
    panel.set_collection_behaviour(target_behavior);

    let actual_behavior: NSWindowCollectionBehavior =
        unsafe { msg_send![&*panel, collectionBehavior] };
    let has_fullscreen_auxiliary = actual_behavior
        .contains(NSWindowCollectionBehavior::NSWindowCollectionBehaviorFullScreenAuxiliary);
    let has_can_join_all_spaces = actual_behavior
        .contains(NSWindowCollectionBehavior::NSWindowCollectionBehaviorCanJoinAllSpaces);
    if has_fullscreen_auxiliary && has_can_join_all_spaces {
        log::info!(
            "NSPanel: collection behavior verified (raw={:#x})",
            actual_behavior.bits()
        );
    } else {
        log::warn!(
            "NSPanel: collection behavior verification failed (raw={:#x}, has_fullscreen_auxiliary={}, has_can_join_all_spaces={})",
            actual_behavior.bits(),
            has_fullscreen_auxiliary,
            has_can_join_all_spaces
        );
    }

    panel.set_hides_on_deactivate(false);
    log::info!("NSPanel: set hides_on_deactivate = false");

    log::info!(
        "NSPanel: popup window fully configured for macOS fullscreen Spaces (level={})",
        target_level
    );
    Ok(())
}

/// What a start's arguments ask of the Copywraith that keeps running. Only
/// Linux reads arguments; the tests run on every desktop.
#[cfg(all(desktop, any(target_os = "linux", test)))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Request {
    TogglePopup,
    StarredPopup,
    PastePlaintext,
    /// The autostart entry's start: nothing is shown.
    StartInBackground,
    /// The application menu, an AppImage or the Flatpak ran Copywraith without
    /// a command. It has to show something, and the popup is what it has.
    ShowPopup,
}

/// Read the arguments after the program's name. Arguments that are not known
/// are ignored.
#[cfg(all(desktop, any(target_os = "linux", test)))]
fn requests_in(argv: &[String]) -> Vec<Request> {
    let mut requests = Vec::new();
    for argument in argv.iter().skip(1) {
        match argument.as_str() {
            "--toggle" | "toggle" => requests.push(Request::TogglePopup),
            "--starred" | "starred" => requests.push(Request::StarredPopup),
            "--paste-plaintext" | "paste-plaintext" => requests.push(Request::PastePlaintext),
            autostart_entry::START_IN_BACKGROUND => requests.push(Request::StartInBackground),
            _ => {}
        }
    }
    if requests.is_empty() {
        requests.push(Request::ShowPopup);
    }
    requests
}

/// Carry out the arguments of a start.
///
/// Used at first launch and when a later start hands its arguments over the
/// single-instance socket, typically by a GNOME or KDE shortcut bound to
/// `copywraith --toggle` / `--starred` / `--paste-plaintext`.
#[cfg(target_os = "linux")]
fn dispatch_cli_command(app: &tauri::AppHandle, argv: &[String]) {
    for request in requests_in(argv) {
        match request {
            Request::TogglePopup => {
                let _ = toggle_popup(app, false, false);
            }
            Request::StarredPopup => {
                let _ = toggle_popup(app, true, false);
            }
            Request::PastePlaintext => {
                paste::forget_paste_target(app);
                paste::paste_most_recent_plaintext(app);
            }
            Request::StartInBackground => {}
            Request::ShowPopup => show_popup_after_a_plain_start(app),
        }
    }
}

/// A start without a command shows the popup, except while an autostart entry
/// written before entries had the background argument still exists: that start
/// is the login start, and it brings the entry up to date. So it is read
/// before the entry is refreshed at a start.
#[cfg(target_os = "linux")]
fn show_popup_after_a_plain_start(app: &tauri::AppHandle) {
    if linux::autostart_entry_opens_the_popup() {
        log::info!("A start without a command while an old autostart entry exists is the login start; the popup stays hidden");
        linux::refresh_autostart_entry();
        return;
    }
    show_popup_when_drawn(app);
}

/// Show the popup when it is not open yet, unlike the toggle of a shortcut.
/// The window itself is asked: the recorded state can say "open" for a window
/// that is hidden, and the toggle would then close it instead of showing it.
#[cfg(desktop)]
fn show_popup(app: &tauri::AppHandle, starred_only: bool) {
    let Some(popup) = app.get_webview_window("popup") else {
        return;
    };
    if popup.is_visible().unwrap_or(false) {
        return;
    }
    let _ = toggle_popup(app, starred_only, false);
}

/// Show the popup as soon as it has been drawn, or now if it has been.
#[cfg(target_os = "linux")]
fn show_popup_when_drawn(app: &tauri::AppHandle) {
    let state = app.state::<AppState>();
    if state.popup_ready.load(std::sync::atomic::Ordering::SeqCst) {
        show_popup(app, false);
    } else {
        state
            .popup_show_requested
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

/// The frontend of the popup calls this once it is drawn. A start that asked
/// for the popup before that shows it now, instead of an empty window.
#[tauri::command]
fn popup_ready(app: tauri::AppHandle) {
    #[cfg(desktop)]
    {
        let state = app.state::<AppState>();
        state
            .popup_ready
            .store(true, std::sync::atomic::Ordering::SeqCst);
        if state
            .popup_show_requested
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            show_popup(&app, false);
        }
    }
    #[cfg(not(desktop))]
    let _ = app;
}

#[cfg(all(test, desktop))]
mod request_tests {
    use super::{requests_in, Request};

    fn requests(arguments: &[&str]) -> Vec<Request> {
        let argv: Vec<String> = std::iter::once("copywraith")
            .chain(arguments.iter().copied())
            .map(String::from)
            .collect();
        requests_in(&argv)
    }

    #[test]
    fn a_start_without_a_command_shows_the_popup() {
        assert_eq!(requests(&[]), [Request::ShowPopup]);
        // What is not known is ignored; it does not hide the popup.
        assert_eq!(requests(&["--verbose"]), [Request::ShowPopup]);
    }

    #[test]
    fn the_autostart_start_shows_nothing() {
        assert_eq!(requests(&["--background"]), [Request::StartInBackground]);
    }

    #[test]
    fn the_shortcuts_keep_their_commands() {
        assert_eq!(requests(&["--toggle"]), [Request::TogglePopup]);
        assert_eq!(requests(&["--starred"]), [Request::StarredPopup]);
        assert_eq!(requests(&["--paste-plaintext"]), [Request::PastePlaintext]);
        assert_eq!(
            requests(&["toggle", "--paste-plaintext"]),
            [Request::TogglePopup, Request::PastePlaintext]
        );
    }
}

/// Build the KDE/Plasma system-tray icon and menu.
#[cfg(target_os = "linux")]
fn build_tray(app: &tauri::AppHandle) -> tauri::Result<()> {
    use tauri::menu::{CheckMenuItemBuilder, MenuBuilder, MenuItemBuilder};
    use tauri::tray::TrayIconBuilder;

    let show = MenuItemBuilder::with_id("tray_show", "Show Copywraith").build(app)?;
    let starred = MenuItemBuilder::with_id("tray_starred", "Show Starred").build(app)?;
    let paste_plain =
        MenuItemBuilder::with_id("tray_paste_plain", "Paste last entry as plain text")
            .build(app)?;
    let autostart = CheckMenuItemBuilder::with_id("tray_autostart", "Start at login")
        .checked(linux::autostart_is_enabled())
        .build(app)?;
    let quit = MenuItemBuilder::with_id("tray_quit", "Quit Copywraith").build(app)?;

    let menu = MenuBuilder::new(app)
        .item(&show)
        .item(&starred)
        .item(&paste_plain)
        .separator()
        .item(&autostart)
        .separator()
        .item(&quit)
        .build()?;

    let autostart_item = autostart.clone();
    let mut tray = TrayIconBuilder::with_id("copywraith-tray")
        .tooltip("Copywraith")
        .menu(&menu)
        .on_menu_event(move |app, event| match event.id.as_ref() {
            "tray_show" => {
                let _ = toggle_popup(app, false, false);
            }
            "tray_starred" => {
                let _ = toggle_popup(app, true, false);
            }
            "tray_paste_plain" => {
                paste::forget_paste_target(app);
                paste::paste_most_recent_plaintext(app);
            }
            "tray_autostart" => {
                let enable = !linux::autostart_is_enabled();
                match linux::autostart_set_enabled(enable) {
                    Ok(()) => {
                        let _ = autostart_item.set_checked(enable);
                    }
                    Err(e) => {
                        log::warn!("Failed to update autostart: {}", e);
                        let _ = autostart_item.set_checked(linux::autostart_is_enabled());
                    }
                }
            }
            "tray_quit" => app.exit(0),
            _ => {}
        });

    if let Some(icon) = app.default_window_icon().cloned() {
        tray = tray.icon(icon);
    }
    if let Some(dir) = linux::tray_icon_dir() {
        tray = tray.temp_dir_path(dir);
    }

    tray.build(app)?;
    Ok(())
}

/// Remove expired graveyard rows hourly while the app keeps running.
fn start_graveyard_maintenance_loop(storage: Arc<storage::LocalStorage>) {
    tauri::async_runtime::spawn(async move {
        const PURGE_INTERVAL_SECS: u64 = 60 * 60;
        loop {
            tokio::time::sleep(Duration::from_secs(PURGE_INTERVAL_SECS)).await;
            if let Err(error) = storage.purge_expired_graveyard_at(chrono::Utc::now()) {
                log::warn!("Failed to purge expired graveyard entries: {}", error);
            }
        }
    });
}

fn start_sync_loop(
    app: tauri::AppHandle,
    storage: Arc<storage::LocalStorage>,
    sync_client: Arc<sync::SyncClient>,
) {
    tauri::async_runtime::spawn(async move {
        const BASE_INTERVAL_SECS: u64 = 5;
        const MAX_INTERVAL_SECS: u64 = 120;

        let mut current_interval = BASE_INTERVAL_SECS;

        loop {
            // Start pushing local unsynced entries without waiting. A slow
            // upload must not hold up pulling entries from other devices; the
            // push lock makes extra passes while one batch runs return at once.
            let push_client = sync_client.clone();
            let push_storage = storage.clone();
            drop(tauri::async_runtime::spawn(async move {
                let _ = push_client.sync_unsynced_entries(&push_storage).await;
            }));

            // Pull entries created on other devices while the push runs.
            match sync_client.pull_new_entries(&storage).await {
                Ok(result) => {
                    let _ = app.emit("sync-endpoint-status", &result.endpoint_status);

                    if result.pulled > 0 {
                        let _ = app.emit("clipboard-updated", ());
                        log::info!("Applied {} updates from server", result.pulled);
                    }

                    // Back off on any failure. A rejected password in
                    // particular costs the server an Argon2id run per request.
                    if result.endpoint_status.state.is_failure() {
                        current_interval = (current_interval * 2).min(MAX_INTERVAL_SECS);
                    } else {
                        current_interval = BASE_INTERVAL_SECS;
                    }
                }
                Err(e) => {
                    log::debug!("Pull sync failed: {}", e);
                    let _ = app.emit(
                        "sync-endpoint-status",
                        sync::SyncEndpointStatus {
                            state: sync::SyncState::Unreachable,
                            role: None,
                            url: None,
                            message: Some(e.to_string()),
                            checked_at: Some(chrono::Utc::now().to_rfc3339()),
                        },
                    );
                    // Exponential backoff on failure, capped at MAX_INTERVAL_SECS
                    current_interval = (current_interval * 2).min(MAX_INTERVAL_SECS);
                }
            }

            // Sleep after the pass, not before it: the first sync starts at
            // launch instead of after a guaranteed idle interval. A sync
            // request (e.g. a star toggle) cuts the wait short.
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(current_interval)) => {}
                _ = sync_client.sync_requested() => {}
            }
        }
    });
}

#[cfg(all(desktop, any(target_os = "linux", test)))]
mod autostart_entry;
