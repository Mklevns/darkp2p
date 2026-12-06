//! The desktop app: one window, a tray, and the OS hooks (single instance,
//! `darkp2p://` links, "Send with darkp2p", sleep inhibition, keychain).
//! The room itself is the same driver as the CLI's (`session`).
#![cfg_attr(not(test), windows_subsystem = "windows")]

#[cfg(test)]
mod command_names;
mod commands;
mod io;
mod pro;
mod qr;
mod session;
mod settings;
mod speed;
mod state;
mod tray;
mod update;
mod wording;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use os_integration::deeplink::{self, Launch, LaunchError};
use tauri::{DragDropEvent, Emitter, Manager, RunEvent, WindowEvent};
use tauri_plugin_deep_link::DeepLinkExt;

use crate::state::AppState;

/// What the command line asked for; a bad one is told in the window.
fn launch_from(args: &[String]) -> (Launch, Option<&'static str>) {
    match deeplink::parse_args(args) {
        Ok(l) => (l, None),
        Err(LaunchError::NotARoomLink) => (Launch::Show, Some("That is not a darkp2p room link.")),
        Err(LaunchError::TooManyFiles) => (
            Launch::Show,
            Some("Too many files at once: send a folder instead."),
        ),
        Err(LaunchError::NoFiles) => (Launch::Show, Some("No files were given to send.")),
    }
}

/// `cwd`: the directory of the launch that gave `args`, which relative
/// `--send` paths are taken from.
fn hand_over(app: &tauri::AppHandle, args: Vec<String>, cwd: Option<PathBuf>) {
    let Some(state) = app.try_state::<Arc<AppState>>().map(|s| s.inner().clone()) else {
        return;
    };
    let (launch, error) = launch_from(&args);
    let launch = match cwd {
        Some(cwd) => launch.resolved_against(&cwd),
        None => launch,
    };
    tauri::async_runtime::spawn(async move {
        if let Some(e) = error {
            state.ui().log_line(e, "err");
        }
        state.launch(launch).await;
    });
}

fn main() {
    // Answered before any window or webview exists, so an install smoke test
    // (the AppImage in CI) can run it with no display. Windows builds have no
    // console: there the CLI's `darkp2p --version` is the check.
    if std::env::args().skip(1).eq(["--version"]) {
        println!("darkp2p-app {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    let app = tauri::Builder::default()
        // First, so a second launch exits before it opens anything.
        .plugin(tauri_plugin_single_instance::init(|app, argv, cwd| {
            let args: Vec<String> = argv.into_iter().skip(1).collect();
            // A lone `darkp2p://` link comes back through the deep-link plugin.
            if let [only] = args.as_slice()
                && only.starts_with("darkp2p:")
            {
                tray::show_window(app);
                return;
            }
            hand_over(app, args, Some(PathBuf::from(cwd)));
        }))
        .plugin(tauri_plugin_deep_link::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .invoke_handler(tauri::generate_handler![
            commands::get_state,
            commands::new_room,
            commands::open_link,
            commands::answer_join,
            commands::leave_room,
            commands::pick_files,
            commands::pick_folder,
            commands::cancel_send,
            commands::clear_queue,
            commands::cancel_receive,
            commands::send_chat,
            commands::set_privacy,
            commands::update_settings,
            commands::choose_download_dir,
            commands::open_download_dir,
            commands::reconnect,
            commands::resume_relay,
            commands::qr_code,
            commands::save_token,
            commands::clear_token,
            commands::pro_checkout,
            commands::set_file_manager,
            commands::check_update,
            commands::install_update,
        ])
        .setup(|app| {
            let handle = app.handle().clone();
            let config_dir = app.path().app_config_dir()?;
            let download = app
                .path()
                .download_dir()
                .or_else(|_| app.path().home_dir())?
                .join("darkp2p");
            let state = Arc::new(AppState::new(handle.clone(), config_dir, download));
            app.manage(state.clone());

            state.tray.store(tray::build(&handle), Ordering::Relaxed);

            // Linux and Windows register the scheme at run time; a failure
            // leaves pasted links working.
            #[cfg(any(target_os = "linux", windows))]
            if app.deep_link().register_all().is_err() {
                state.ui().log_line(
                    "darkp2p:// links could not be registered with the system.",
                    "err",
                );
            }
            let links = state.clone();
            app.deep_link().on_open_url(move |event| {
                let args: Vec<String> =
                    event.urls().into_iter().map(String::from).take(1).collect();
                let (launch, error) = launch_from(&args);
                let state = links.clone();
                tauri::async_runtime::spawn(async move {
                    if let Some(e) = error {
                        state.ui().log_line(e, "err");
                    }
                    state.launch(launch).await;
                });
            });

            let args: Vec<String> = std::env::args().skip(1).collect();
            hand_over(&handle, args, std::env::current_dir().ok());
            tauri::async_runtime::spawn(state.clone().claim_poller());
            // Only when the user turned it on. A found version is announced,
            // never installed on its own; a failed check stays quiet.
            let updates = state.clone();
            tauri::async_runtime::spawn(async move {
                let wanted = updates.inner.lock().await.settings.update_check;
                if !wanted || !update::available() {
                    return;
                }
                if let Ok(commands::UpdateView { version: Some(v) }) =
                    commands::find_update(&updates).await
                {
                    updates.ui().log_line(
                        format!("darkp2p {v} is available. Install it from Settings."),
                        "ok",
                    );
                    let _ = updates.handle.emit("update", v);
                }
            });
            Ok(())
        })
        .on_window_event(|window, event| {
            let Some(state) = window.try_state::<Arc<AppState>>() else {
                return;
            };
            match event {
                WindowEvent::CloseRequested { api, .. } => {
                    if state.tray.load(Ordering::Relaxed) {
                        // Transfers go on; Quit is in the tray menu.
                        api.prevent_close();
                        let _ = window.hide();
                    } else if state.ui().is_busy() {
                        // No tray: the window is the app, so it stays.
                        api.prevent_close();
                        let _ = window.minimize();
                    }
                }
                WindowEvent::DragDrop(DragDropEvent::Drop { paths, .. }) => {
                    // Refused whole, as a launch with too many is: never a
                    // silent part of the selection.
                    if paths.len() > deeplink::MAX_SEND_PATHS {
                        state
                            .ui()
                            .log_line("Too many files at once: send a folder instead.", "err");
                        return;
                    }
                    let paths = paths.clone();
                    let state = state.inner().clone();
                    tauri::async_runtime::spawn(async move { state.send_paths(paths).await });
                }
                _ => {}
            }
        })
        .build(tauri::generate_context!());
    let app = match app {
        Ok(a) => a,
        Err(e) => {
            eprintln!("darkp2p could not start: {e}");
            std::process::exit(1);
        }
    };
    app.run(|handle, event| {
        if let RunEvent::Exit = event
            && let Some(state) = handle.try_state::<Arc<AppState>>()
        {
            let state = state.inner().clone();
            tauri::async_runtime::block_on(state.leave_room());
        }
    });
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use protocol::json::{self, JsonValue};

    use crate::command_names::COMMANDS;

    fn source(name: &str) -> String {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(name);
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{name}: {e}"))
    }

    /// The window may call exactly the commands in `COMMANDS`: the handler,
    /// the command functions and the capability list all match it, and the
    /// capability grants nothing else.
    #[test]
    fn ipc_allowlist() {
        let listed: BTreeSet<&str> = COMMANDS.iter().copied().collect();
        assert_eq!(listed.len(), COMMANDS.len(), "a command is listed twice");

        let commands = source("src/commands.rs");
        let defined: BTreeSet<String> = commands
            .split("#[tauri::command]")
            .skip(1)
            .filter_map(|rest| {
                let after = rest.split("fn ").nth(1)?;
                Some(after.split(['(', '<']).next()?.trim().to_owned())
            })
            .collect();
        assert_eq!(
            defined,
            listed.iter().map(|s| (*s).to_owned()).collect(),
            "commands.rs"
        );

        let main = source("src/main.rs");
        let handler = main
            .split("generate_handler![")
            .nth(1)
            .and_then(|r| r.split(']').next())
            .expect("generate_handler!");
        let handled: BTreeSet<String> = handler
            .split(',')
            .map(|s| s.trim().trim_start_matches("commands::").to_owned())
            .filter(|s| !s.is_empty())
            .collect();
        assert_eq!(
            handled,
            listed.iter().map(|s| (*s).to_owned()).collect(),
            "generate_handler!"
        );

        let capability = json::parse_utf8(source("capabilities/main.json").as_bytes())
            .expect("capabilities/main.json");
        let obj = capability.as_obj().expect("an object");
        let windows: Vec<&str> = obj
            .get("windows")
            .and_then(JsonValue::as_arr)
            .expect("windows")
            .iter()
            .filter_map(JsonValue::as_str)
            .collect();
        assert_eq!(windows, ["main"], "only the main window");
        assert!(
            obj.get("remote").is_none(),
            "no remote URL may call commands"
        );
        let granted: BTreeSet<String> = obj
            .get("permissions")
            .and_then(JsonValue::as_arr)
            .expect("permissions")
            .iter()
            .map(|p| p.as_str().expect("plain permission names").to_owned())
            .collect();
        let mut expected: BTreeSet<String> = COMMANDS
            .iter()
            .map(|c| format!("allow-{}", c.replace('_', "-")))
            .collect();
        expected.insert("core:event:allow-listen".into());
        expected.insert("core:event:allow-unlisten".into());
        assert_eq!(granted, expected, "capabilities/main.json");

        // No other capability file adds to it.
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("capabilities");
        let files: Vec<_> = std::fs::read_dir(dir)
            .expect("capabilities/")
            .filter_map(Result::ok)
            .map(|e| e.file_name())
            .collect();
        assert_eq!(files, ["main.json"]);
    }

    /// The window loads only local files and runs no inline script.
    #[test]
    fn content_security_policy() {
        let conf = json::parse_utf8(source("tauri.conf.json").as_bytes()).expect("tauri.conf.json");
        let security = conf
            .as_obj()
            .and_then(|o| o.get("app"))
            .and_then(JsonValue::as_obj)
            .and_then(|a| a.get("security"))
            .and_then(JsonValue::as_obj)
            .expect("app.security");
        let csp = security
            .get("csp")
            .and_then(JsonValue::as_str)
            .expect("a CSP");
        for part in [
            "default-src 'self'",
            "script-src 'self'",
            "connect-src ipc: http://ipc.localhost",
            "object-src 'none'",
            "frame-src 'none'",
        ] {
            assert!(csp.contains(part), "{part}");
        }
        assert!(!csp.contains("unsafe-inline") || csp.contains("style-src 'self' 'unsafe-inline'"));
        assert!(!csp.contains("unsafe-eval"));
        assert_eq!(
            security.get("freezePrototype").and_then(JsonValue::as_bool),
            Some(true)
        );
        let ui = source("ui/app.js");
        assert!(
            !ui.contains("innerHTML"),
            "the window builds no HTML from strings"
        );
        assert!(!ui.contains("eval("));
    }
}
