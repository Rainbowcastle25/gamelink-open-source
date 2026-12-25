#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod bridge;
mod game_icons;
mod host;
mod host_connection;
mod hosting;
mod minecraft_lists;
mod panel_inventory;
mod presence;
mod profile;
#[cfg(target_os = "linux")]
mod restart;
mod startup;
mod updater;
#[cfg(windows)]
mod windows_notice;

use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use tauri::{Emitter, Manager};
use tauri_plugin_clipboard_manager::ClipboardExt;
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
#[cfg(not(windows))]
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_opener::OpenerExt;

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn public_method(method: &str) -> bool {
    matches!(
        method,
        "version"
            | "identity"
            | "paths"
            | "overview"
            | "servers"
            | "settings"
            | "gameIcons"
            | "activity"
            | "clearActivity"
            | "join"
            | "keepTrying"
            | "disconnect"
            | "removeServer"
            | "launchGame"
            | "check"
            | "checkAll"
            | "diagnostics"
            | "previewInvite"
            | "importInvite"
            | "addServer"
            | "updateServer"
            | "updateSettings"
            | "panelConnection"
            | "refreshPanelInventory"
            | "hostConnection"
            | "configureHost"
            | "removeHost"
            | "hostStatus"
            | "refreshHost"
            | "importHostGame"
            | "hostedGames"
            | "createHostedGame"
            | "shareLanWorld"
            | "scanLanWorlds"
            | "stopLanScan"
            | "approveHostedRequest"
            | "dismissHostedRequest"
            | "approveHostedDevice"
            | "revokeHostedDevice"
            | "renameHostedDevice"
            | "replaceHostedInvitation"
            | "hostedActivity"
            | "setHostingEnabled"
            | "removeHostedGame"
            | "copyHostedInvitation"
            | "copyLinkedInvitation"
            | "approveLinkedRequest"
            | "dismissLinkedRequest"
            | "revokeLinkedDevice"
            | "renameLinkedDevice"
            | "replaceLinkedInvitation"
            | "linkedActivity"
            | "copyText"
            | "pickExecutable"
            | "openConfigFolder"
            | "openReleaseNotes"
            | "openAptUpdateGuide"
    )
}

#[tauri::command]
async fn desktop(app: tauri::AppHandle, request: Value) -> Result<Value, String> {
    let size = serde_json::to_vec(&request)
        .map_err(|_| "invalid desktop request")?
        .len();
    if size > bridge::MAX_INPUT {
        return Err("desktop request exceeds size limit".into());
    }
    let method = request
        .get("method")
        .and_then(Value::as_str)
        .ok_or("invalid desktop command")?;
    if !public_method(method) {
        return Err("unknown desktop command".into());
    }
    tauri::async_runtime::spawn_blocking(move || native_or_manager(&app, request))
        .await
        .map_err(|_| "desktop command failed".to_owned())?
}
fn native_or_manager(app: &tauri::AppHandle, request: Value) -> Result<Value, String> {
    if matches!(
        request["method"].as_str().unwrap_or(""),
        "hostConnection"
            | "configureHost"
            | "removeHost"
            | "hostStatus"
            | "refreshHost"
            | "importHostGame"
            | "approveLinkedRequest"
            | "dismissLinkedRequest"
            | "revokeLinkedDevice"
            | "renameLinkedDevice"
            | "replaceLinkedInvitation"
            | "linkedActivity"
    ) {
        return host_connection::call(request);
    }
    match request["method"].as_str().unwrap_or("") {
        "panelConnection" | "refreshPanelInventory" => panel_inventory::call(request),
        "openReleaseNotes" => {
            if let Some(notice) = host::release_check_dir()
                .and_then(|dir| gamelink_core::update::cached_notice(&dir, VERSION))
            {
                app.opener()
                    .open_url(notice.release.release_notes_url, None::<&str>)
                    .map_err(|_| "could not open release notes")?;
            }
            Ok(Value::Null)
        }
        "openAptUpdateGuide" => {
            app.opener()
                .open_url(
                    "https://github.com/Rainbowcastle25/gamelink-open-source/blob/master/docs/agent-setup.md#enable-desktop-updates-with-apt",
                    None::<&str>,
                )
                .map_err(|_| "could not open the apt update guide")?;
            Ok(Value::Null)
        }
        "copyHostedInvitation" | "copyLinkedInvitation" => {
            let invite = if request["method"] == "copyLinkedInvitation" {
                host_connection::invitation(&request)?
            } else {
                host::call(json!({"method":"hostedInvitation","id":request["id"]}))?
                    .as_str()
                    .ok_or("could not create the invitation")?
                    .to_owned()
            };
            app.clipboard()
                .write_text(invite)
                .map_err(|_| "could not access the clipboard")?;
            Ok(Value::Null)
        }
        "copyText" => {
            let text = request["text"].as_str().ok_or("invalid clipboard text")?;
            if text.len() > 4096 {
                return Err("text too long".into());
            }
            app.clipboard()
                .write_text(text)
                .map_err(|_| "could not access the clipboard")?;
            Ok(Value::Null)
        }
        "pickExecutable" => {
            let title = request["title"].as_str().ok_or("invalid dialog title")?;
            let dialog = app.dialog().file().set_title(title);
            // Linux programs have no extension to filter on.
            #[cfg(windows)]
            let dialog = dialog.add_filter("Programs", &["exe", "bat", "cmd", "lnk"]);
            let file = dialog.add_filter("All files", &["*"]).blocking_pick_file();
            match file {
                None => Ok(json!("")),
                Some(file) => {
                    let path = file
                        .into_path()
                        .map_err(|_| "could not read selected file path")?;
                    Ok(json!(path
                        .to_str()
                        .ok_or("selected file path is not valid UTF-8")?))
                }
            }
        }
        "openConfigFolder" => {
            let paths = host::call(json!({"method":"paths"}))?;
            let path = paths["configDir"]
                .as_str()
                .ok_or("could not locate configuration folder")?;
            app.opener()
                .open_path(path, None::<&str>)
                .map_err(|_| "could not open configuration folder")?;
            Ok(Value::Null)
        }
        "gameIcons" => {
            let settings = host::call(json!({"method":"settings"}))?;
            let executables = &settings["gameExecutables"];
            Ok(app
                .state::<game_icons::Cache>()
                .get_or_load(executables, || game_icons::load(app, executables)))
        }
        _ => host::call(request),
    }
}

struct Worker {
    running: Arc<AtomicBool>,
    thread: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
}
impl Worker {
    fn stop(&self) {
        self.running.store(false, Ordering::Release);
        host::wake_worker();
        if let Some(thread) = self.thread.lock().unwrap().take() {
            let _ = thread.join();
        }
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Asks before a closing window ends someone's game. Returns whether to wait
/// for the answer; choosing Close closes the window again without asking.
fn ask_before_closing(window: &tauri::Window) -> bool {
    static ASKING: AtomicBool = AtomicBool::new(false);
    static CONFIRMED: AtomicBool = AtomicBool::new(false);
    let Some(warning) = host::Disconnects::current().warning() else {
        return false;
    };
    if CONFIRMED.load(Ordering::Acquire) {
        return false;
    }
    if !ASKING.swap(true, Ordering::AcqRel) {
        let closing = window.clone();
        window
            .dialog()
            .message(warning)
            .title("Close GameLink?")
            .kind(MessageDialogKind::Warning)
            .buttons(MessageDialogButtons::OkCancelCustom(
                "Close GameLink".into(),
                "Keep it open".into(),
            ))
            .parent(window)
            .show(move |close| {
                CONFIRMED.store(close, Ordering::Release);
                ASKING.store(false, Ordering::Release);
                if close {
                    let _ = closing.close();
                }
            });
    }
    true
}

fn run_worker(handle: &tauri::AppHandle, active: &AtomicBool) {
    while active.load(Ordering::Acquire) {
        if let Ok(bits) = host::call(json!({"method":"updates"})) {
            let bits = bits.as_u64().unwrap_or(0);
            for (bit, topic) in [(1, "servers"), (2, "activity"), (4, "settings")] {
                if bits & bit != 0 {
                    let _ = handle.emit("gamelink:update", topic);
                }
            }
            #[cfg(windows)]
            if bits & 8 != 0 {
                let app = handle.clone();
                let _ = handle.run_on_main_thread(move || windows_notice::remove(&app));
            }
        }
        if let Some(message) = host::take_notification() {
            #[cfg(not(windows))]
            let _ = handle.notification().builder().title(message).show();
            #[cfg(windows)]
            {
                let app = handle.clone();
                let _ = handle.run_on_main_thread(move || windows_notice::show(&app, &message));
            }
        }
        host::wait_for_work();
    }
}

fn fail_to_start(reason: &str) -> ! {
    startup::open(
        || -> Result<(), _> { Err(startup::Failure::other(reason, None)) },
        startup::show,
    );
    std::process::exit(1)
}

fn main() {
    #[cfg(target_os = "linux")]
    restart::wait_for_parent();
    if tauri::webview_version().is_err() {
        fail_to_start(if cfg!(windows) {
            "Microsoft Edge WebView2 is missing. Install the WebView2 Runtime from Microsoft, then open GameLink again."
        } else {
            "WebKitGTK is missing."
        });
    }
    let builder = tauri::Builder::default()
        // This plugin must be first: a second process never opens private state.
        .plugin(tauri_plugin_single_instance::init(|app, _, _| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.unminimize();
                let _ = window.show();
                let _ = window.set_focus();
            }
        }));
    #[cfg(not(windows))]
    let builder = builder.plugin(tauri_plugin_notification::init());
    #[cfg(target_os = "linux")]
    let builder = builder.manage(restart::Handoff::default());
    let app = builder
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if ask_before_closing(window) {
                    api.prevent_close();
                } else {
                    #[cfg(windows)]
                    windows_notice::remove(window.app_handle());
                }
            }
        })
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(updater::UpdateState::default())
        .manage(game_icons::Cache::default())
        .invoke_handler(tauri::generate_handler![
            desktop,
            updater::check_release,
            updater::update_linked_agent,
            updater::install_update,
            #[cfg(target_os = "linux")]
            restart::restart_game_link
        ])
        .build(tauri::generate_context!())
        .unwrap_or_else(|error| {
            fail_to_start(&format!("The app window could not be prepared: {error}"))
        });
    // A second process has exited by now, and no window exists until `run`.
    let Some(session) = startup::open(bridge::Session::open, startup::show) else {
        std::process::exit(1);
    };
    app.manage(session);
    let running = Arc::new(AtomicBool::new(true));
    let (handle, active) = (app.handle().clone(), running.clone());
    app.manage(Worker {
        running,
        thread: std::sync::Mutex::new(Some(std::thread::spawn(move || {
            run_worker(&handle, &active);
        }))),
    });
    app.run(|app, event| {
        if matches!(event, tauri::RunEvent::Exit) {
            app.state::<Worker>().stop();
            // Explicitly release Manager/tunnels, even while app handles remain
            // in the event worker. Shutdown is idempotent with Session::drop.
            let _ = host::call(json!({"method":"shutdown"}));
        }
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn webview_cannot_control_ownership() {
        for method in [
            "init",
            "shutdown",
            "updates",
            "launch.program",
            "launch.uri",
            "hostedInvitation",
            "host_start",
            "host_address",
        ] {
            assert!(!super::public_method(method));
        }
    }

    #[test]
    fn every_command_of_the_real_frontend_is_allowed() {
        let source = include_str!("../../desktop/frontend/src/lib/realBackend.ts");
        let methods: Vec<_> = source
            .lines()
            .filter(|line| {
                line.contains("call(") || line.contains("call<") || line.contains("lanCall(")
            })
            .filter_map(|line| line.split_once("(\"")?.1.split_once('"'))
            .map(|(method, _)| method)
            .collect();
        assert!(methods.len() > 45, "found only {methods:?}");
        for method in methods {
            assert!(super::public_method(method), "{method} is not allowed");
        }
    }
}
