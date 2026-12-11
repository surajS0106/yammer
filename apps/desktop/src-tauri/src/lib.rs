//! Yammer: hold a hotkey anywhere, speak, and the transcript is pasted
//! where your cursor is. This crate is the OS shell (hotkey, microphone,
//! tray, overlay, paste); `voice-core` holds the platform-free logic.
//! Android has its own shell in `android`, and shares `pipeline` and `commands`.

#[cfg(target_os = "android")]
mod android;
mod calendar;
#[cfg(desktop)]
mod calls;
mod commands;
#[cfg(desktop)]
mod dictation;
#[cfg(target_os = "macos")]
mod dock;
mod error;
#[cfg(desktop)]
mod focus;
#[cfg(desktop)]
mod gnome;
#[cfg(desktop)]
mod hotkey;
#[cfg(desktop)]
mod lone;
mod meeting;
#[cfg(desktop)]
mod mute;
#[cfg(desktop)]
mod overlay;
mod overlay_state;
#[cfg(target_os = "macos")]
mod panel;
#[cfg(desktop)]
mod paste;
mod pipeline;
mod platform;
#[cfg(target_os = "linux")]
mod portal;
#[cfg(desktop)]
mod recorder;
mod secrets;
#[cfg(desktop)]
mod sounds;
mod state;
#[cfg(desktop)]
mod sush;
#[cfg(desktop)]
mod tray;
#[cfg(desktop)]
mod whisper;

#[cfg(target_os = "android")]
use android::overlay;
#[cfg(desktop)]
use tauri::{Manager, WindowEvent};
#[cfg(desktop)]
use tauri_plugin_autostart::MacosLauncher;

#[cfg(desktop)]
use crate::dictation::{Dictation, Input, Mode};

#[cfg(target_os = "android")]
#[tauri::mobile_entry_point]
pub fn run() {
    android::run();
}

/// Tauri's app identifier (`identifier` in tauri.conf.json), which names the data dir.
#[cfg(desktop)]
const IDENTIFIER: &str = "com.sush.yammer";

/// `yammer --mcp`: serve the meetings to an MCP client (Sush, Claude Desktop, Cursor) over
/// stdio, then exit. Runs before Tauri, and before the single-instance plugin, which would
/// otherwise hand the launch to the running app. No windows, tray or microphone: it only
/// reads the meeting files, so it's safe beside the app.
#[cfg(desktop)]
fn mcp() -> ! {
    let Some(data) = dirs::data_dir() else {
        eprintln!("yammer --mcp: couldn't find the app data folder");
        std::process::exit(1);
    };
    let server = voice_core::mcp::Server::new(data.join(IDENTIFIER).join("meetings"), env!("CARGO_PKG_VERSION"));
    let result = server.serve(std::io::stdin().lock(), std::io::stdout().lock());
    if let Err(e) = result {
        eprintln!("yammer --mcp: {e}");
        std::process::exit(1);
    }
    std::process::exit(0)
}

/// Tell Sush how to reach the meetings: `mcp.json` in the config dir names this binary
/// with `--mcp`. Sush adds its Yammer connector only once it finds this, so a Yammer too
/// old to serve them is never launched with a flag it doesn't know.
#[cfg(desktop)]
fn advertise_mcp(config_dir: &std::path::Path) {
    // An AppImage runs from a mount that's gone once it quits; $APPIMAGE is the file itself.
    let exe = std::env::var_os("APPIMAGE").map(std::path::PathBuf::from).or_else(|| std::env::current_exe().ok());
    let Some(exe) = exe else { return };
    let spec = serde_json::json!({ "command": exe, "args": ["--mcp"], "version": env!("CARGO_PKG_VERSION") });
    let path = config_dir.join("mcp.json");
    if std::fs::read(&path).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()).as_ref() == Some(&spec) {
        return;
    }
    let _ = std::fs::create_dir_all(config_dir);
    if let Err(e) = std::fs::write(&path, spec.to_string()) {
        eprintln!("couldn't write {}: {e}", path.display());
    }
}

#[cfg(desktop)]
pub fn run() {
    if std::env::args().any(|a| a == "--mcp") {
        mcp();
    }
    // Wayland has no keep-above, so GNOME lets other apps cover the overlay and ignores
    // where it's placed. Under XWayland both work. Must be set before GTK starts.
    // Overrides an inherited GDK_BACKEND=wayland, which VS Code's terminal (for one) passes on.
    if paste::is_wayland() {
        std::env::set_var("GDK_BACKEND", "x11");
    }
    let app = tauri::Builder::default()
        // Must come first: a second launch hands its arguments to this instance and exits.
        // `yammer --toggle` is how Wayland users bind a system shortcut to dictation (gnome.rs
        // binds it, `--edit`, `--transform=<id>` and `--meeting` for the other hotkeys, and `--cancel`
        // to Esc while recording, on GNOME). Sush starts and stops meetings with `--meeting=start|stop`,
        // which do nothing when the meeting is already in that state, unlike the toggle.
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            let transform = args.iter().find_map(|a| a.strip_prefix("--transform="));
            if args.iter().any(|a| a == "--toggle") {
                app.state::<Dictation>().send(Input::Toggle(Mode::Dictate));
            } else if args.iter().any(|a| a == "--edit") {
                app.state::<Dictation>().send(Input::Toggle(Mode::Edit));
            } else if let Some(id) = transform {
                app.state::<Dictation>().send(Input::Toggle(Mode::Transform(id.into())));
            } else if args.iter().any(|a| a == "--meeting") {
                meeting::toggle(app);
            } else if let Some(id) = args.iter().find_map(|a| a.strip_prefix("--open-meeting=")).and_then(|id| id.parse::<u64>().ok()) {
                // A yammer://meeting/<id> link Sush cited: show that meeting.
                tray::show_main(app);
                let _ = tauri::Emitter::emit_to(app, "main", "open-meeting", id);
            } else if args.iter().any(|a| a == "--meeting=start") {
                meeting::set_live(app, true);
            } else if args.iter().any(|a| a == "--meeting=stop") {
                meeting::set_live(app, false);
            } else if args.iter().any(|a| a == "--cancel") {
                app.state::<Dictation>().send(Input::Cancel);
            } else {
                tray::show_main(app);
            }
        }))
        .plugin(tauri_plugin_autostart::init(MacosLauncher::LaunchAgent, Some(vec!["--hidden"])))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_global_shortcut::Builder::new().with_handler(hotkey::on_event).build())
        .manage(whisper::Whisper::default())
        .manage(hotkey::Hotkey::default())
        .setup(|app| {
            // Esc stays bound to `--cancel` if Yammer died while recording. Free it rather than open the app.
            if std::env::args().any(|a| a == "--cancel") {
                gnome::set_cancel(false);
                std::process::exit(0);
            }
            let config_dir = app.path().app_config_dir()?;
            let data_dir = app.path().app_data_dir()?;
            adopt_larp_dir(&config_dir);
            adopt_larp_dir(&data_dir);
            secrets::init(&config_dir);
            advertise_mcp(&config_dir);
            #[cfg(target_os = "linux")]
            if gnome::available() {
                portal::init(&config_dir);
            }
            app.manage(meeting::Meetings::new(data_dir.join("meetings")));
            app.manage(calendar::Calendar::default());
            app.manage(state::AppState::new(config_dir, data_dir)?);
            app.manage(dictation::spawn(app.handle().clone()));

            let settings = app.state::<state::AppState>().settings();
            secrets::migrate(&settings);
            overlay::create(app.handle())?;
            overlay::set_always_visible(app.handle(), settings.overlay_always_visible);
            calendar::watch(app.handle().clone());
            calls::watch(app.handle().clone());
            tray::create(app.handle(), &settings)?;
            if let Err(e) = hotkey::register(app.handle(), &settings) {
                eprintln!("{e}");
                #[cfg(target_os = "macos")]
                hotkey::register_once_trusted(app.handle());
            }
            #[cfg(target_os = "macos")]
            lone::watch_fn(app.handle());
            commands::preload(app.handle());

            // The UI draws its own title bar. macOS keeps its traffic lights over the content
            // (`titleBarStyle: Overlay` in tauri.conf.json); elsewhere the frame goes entirely.
            #[cfg(not(target_os = "macos"))]
            if let Some(window) = app.get_webview_window("main") {
                window.set_decorations(false)?;
            }

            // No Dock icon until the main window opens (dock::show); see dock::start_hidden.
            #[cfg(target_os = "macos")]
            {
                dock::dedupe_recents(app.handle());
                if let Some(window) = app.get_webview_window("main") {
                    dock::follow_minimize(&window);
                }
            }

            // Launched at login → stay in the tray. Otherwise, or before setup is done, show the window.
            let hidden = std::env::args().any(|a| a == "--hidden");
            if !hidden || !settings.onboarded {
                tray::show_main(app.handle());
            }
            Ok(())
        })
        .on_window_event(|window, event| match event {
            // Closing the window keeps the app running in the tray.
            WindowEvent::CloseRequested { api, .. } if window.label() == "main" => {
                api.prevent_close();
                let _ = window.hide();
                #[cfg(target_os = "macos")]
                dock::show(window.app_handle(), false);
            }
            #[cfg(target_os = "macos")]
            WindowEvent::ThemeChanged(theme) => dock::set_icon(*theme),
            WindowEvent::Moved(pos) if window.label() == overlay::LABEL => overlay::moved(window.app_handle(), *pos),
            _ => {}
        })
        .invoke_handler(tauri::generate_handler![
            commands::settings_get,
            commands::settings_set,
            commands::overlay_state,
            commands::overlay_hit_areas,
            commands::overlay_reset_position,
            commands::overlay_toggle_dictation,
            commands::overlay_open,
            commands::overlay_hide,
            commands::overlay_dismiss,
            commands::dictionary_add,
            commands::quit,
            commands::hotkey_label,
            commands::hotkey_suspend,
            commands::hotkey_error,
            commands::mic_devices,
            commands::reference_check,
            commands::secret_status,
            commands::secret_set,
            commands::history_list,
            commands::history_delete,
            commands::history_clear,
            commands::history_retry,
            commands::overlay_retry,
            commands::export_file,
            commands::meeting_start,
            commands::meeting_stop,
            commands::meeting_toggle,
            commands::meeting_status,
            commands::meetings_list,
            commands::meeting_get,
            commands::meeting_update,
            commands::meeting_delete,
            commands::meeting_summarize,
            commands::meeting_revise,
            commands::meeting_ask,
            commands::meeting_delete_segments,
            commands::meeting_search,
            commands::meeting_templates,
            commands::meeting_set_template,
            commands::calendar_status,
            commands::calendar_connect,
            commands::calendar_refresh,
            sush::sush_installed,
            sush::ask_in_sush,
            commands::call_answer,
            commands::scratchpad_list,
            commands::scratchpad_save,
            commands::copy_text,
            commands::text_rewrite,
            commands::platform_info,
            commands::autostart_get,
            commands::autostart_set,
            commands::open_permission_settings,
            commands::models_dir,
            whisper::models_list,
            whisper::model_download,
            whisper::model_delete,
        ])
        .build(tauri::generate_context!())
        .expect("error while building Yammer");
    #[cfg(target_os = "macos")]
    let app = dock::start_hidden(app);
    app.run(|app, event| match event {
        // Keep running in the tray when the last window is hidden or closed.
        tauri::RunEvent::ExitRequested { api, code: None, .. } => api.prevent_exit(),
        // Every way out (tray Quit, Dock Quit, logout) passes here before exit() runs C++ destructors.
        tauri::RunEvent::Exit => {
            mute::restore_now();
            app.state::<meeting::Meetings>().save_on_exit();
            app.state::<whisper::Whisper>().unload();
        }
        // After Tauri's own startup icon (dev builds set one on Ready), so ours wins.
        #[cfg(target_os = "macos")]
        tauri::RunEvent::Ready => {
            if let Some(window) = app.get_webview_window("main") {
                dock::set_icon(window.theme().unwrap_or(tauri::Theme::Light));
            }
        }
        // Clicking the Dock icon brings back the hidden window.
        #[cfg(target_os = "macos")]
        tauri::RunEvent::Reopen { .. } => tray::show_main(app),
        _ => {}
    });
}

/// Yammer was called Larp (bundle id `com.sush.larp`), and the app's folders are named after the bundle id.
/// On the first launch after the rename, move Larp's folder into place so settings, history and the
/// downloaded whisper models carry over. On macOS and Windows config and data share one folder, so the
/// second call finds nothing left to move.
#[cfg(desktop)]
fn adopt_larp_dir(dir: &std::path::Path) {
    let old = dir.with_file_name("com.sush.larp");
    if dir.exists() || !old.is_dir() {
        return;
    }
    if let Err(e) = std::fs::rename(&old, dir) {
        eprintln!("couldn't move {} to {}: {e}", old.display(), dir.display());
    }
}
