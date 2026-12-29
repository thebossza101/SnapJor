#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod api;
mod app;
mod clipboard;
mod control;
mod hotkeys;
mod image_ops;
mod input;
mod macos;
mod mcp;
mod permission;
mod phone;
mod recorder;
mod screen;
mod snip;
mod store;
mod tray;
mod update;
mod web;
mod widget;

use app::{log, App, Core};
use store::{Res, Store};
use tauri::http::Response;
use tauri::{Manager, RunEvent, WindowEvent};
use tauri_plugin_autostart::MacosLauncher;
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons};

const HIDDEN: &str = "--hidden";

fn main() {
    if std::env::args().any(|a| a == "--mcp") {
        if let Err(e) = mcp::run() {
            eprintln!("[snapjor-mcp] {e}");
            std::process::exit(1);
        }
        return;
    }
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| log("second start", app::show_main(app))))
        .plugin(tauri_plugin_autostart::init(MacosLauncher::LaunchAgent, Some(vec![HIDDEN])))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .register_asynchronous_uri_scheme_protocol("snapjor-confirm", |context, request, responder| {
            let app = context.app_handle().clone();
            let message = String::from_utf8_lossy(request.body()).into_owned();
            std::thread::spawn(move || {
                let mut dialog = app.dialog().message(message).title("SnapJor").buttons(MessageDialogButtons::OkCancel);
                if let Some(main) = app.get_webview_window("main") {
                    dialog = dialog.parent(&main);
                }
                let yes = dialog.blocking_show();
                let reply = Response::builder().header("Access-Control-Allow-Origin", "*").body(if yes { "yes" } else { "no" }.as_bytes().to_vec());
                responder.respond(reply.unwrap_or_default());
            });
        })
        .invoke_handler(tauri::generate_handler![api::api, api::live_frame])
        .setup(|app| Ok(setup(app.handle())?))
        .on_window_event(|window, event| match event {
            WindowEvent::CloseRequested { api, .. } if window.label() == "main" => {
                api.prevent_close();
                log("hide editor", app::hide_main(window.app_handle()));
            }
            WindowEvent::Destroyed => drop(app::lock(&window.state::<Core>().pins).remove(window.label())),
            _ => {}
        })
        .build(tauri::generate_context!())
        .expect("SnapJor failed to start")
        .run(|app, event| match event {
            RunEvent::Reopen { .. } => log("reopen", app::show_main(app)),
            RunEvent::Exit => control::stop(&app.state::<Core>()),
            _ => {}
        });
}

fn setup(app: &App) -> Res<()> {
    let store = Store::open_default()?;
    let hidden = std::env::args().any(|a| a == HIDDEN) && !update::just_updated(&store);
    app.manage(Core::new(store));
    app::create_main(app)?;
    macos::watch(app);
    tray::create(app)?;
    hotkeys::register(app);
    log("Quick Bar", widget::sync(app));
    log("MCP bridge", control::start(app));
    phone::auto_start(app);
    api::prune_recordings(&app.state::<Core>());
    if hidden { app::hide_main(app) } else { app::show_main(app) }
}
