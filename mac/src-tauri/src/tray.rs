//! Menu bar icon.
use crate::app::{self, english, log, send, App, Core};
use crate::hotkeys::{self, label};
use crate::store::{err, Res};
use crate::{snip, widget};
use serde_json::json;
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::Manager;
use tauri_plugin_autostart::ManagerExt;
use tauri_plugin_dialog::{DialogExt, MessageDialogKind};

fn menu(app: &App) -> Res<Menu<tauri::Wry>> {
    let core = app.state::<Core>();
    let (en, keys) = (english(&core.store), hotkeys::config(&core));
    let key = |k: &str| label(keys[k].as_str().unwrap_or_default());
    let item = |id: &str, th: String, english: String| MenuItem::with_id(app, id, if en { english } else { th }, true, None::<&str>).map_err(err);
    let check = |id: &str, th: &str, english: &str, on: bool| CheckMenuItem::with_id(app, id, if en { english } else { th }, true, on, None::<&str>).map_err(err);
    let line = || PredefinedMenuItem::separator(app).map_err(err);
    Menu::with_items(app, &[
        &item("all-in-one", format!("📷 แคปหน้าจอ All-in-One ({})", key("capture")), format!("📷 All-in-One Capture ({})", key("capture")))?,
        &item("panoramic", "↔️ แคปเลื่อนเมาส์ & Merge อัตโนมัติ (Panoramic)".into(), "↔️ Panoramic Scroll & Merge".into())?,
        &item("scroll-down", "⬇️ แคปเลื่อนลงอัตโนมัติ (Scroll Down)".into(), "⬇️ Auto-Scroll Down".into())?,
        &item("scroll-right", "➡️ แคปเลื่อนขวาอัตโนมัติ (Scroll Right)".into(), "➡️ Auto-Scroll Right".into())?,
        &line()?,
        &item("editor", format!("🖼️ เปิด SnapJor Editor ({})", key("toggleWindow")), format!("🖼️ Open SnapJor Editor ({})", key("toggleWindow")))?,
        &item("combiner", format!("🧩 รวมภาพหลายรูป ({})", key("openCombiner")), format!("🧩 Combine Images ({})", key("openCombiner")))?,
        &line()?,
        &check("quick-bar", "📌 แสดงแถบเมนูด่วนขอบจอ (Quick Bar)", "📌 Show Floating Quick Bar", widget::config(&core)["enabled"] == true)?,
        &check("autostart", "🚀 รันอัตโนมัติเมื่อเปิดเครื่อง", "🚀 Start Automatically at Login", autostart(app))?,
        &line()?,
        &item("quit", "❌ ออกจากโปรแกรม (Quit)".into(), "❌ Quit SnapJor".into())?,
    ]).map_err(err)
}

pub fn refresh(app: &App) -> Res<()> {
    let menu = menu(app)?;
    app.tray_by_id("main").map_or(Ok(()), |tray| tray.set_menu(Some(menu)).map_err(err))
}

pub fn create(app: &App) -> Res<()> {
    let icon = app.default_window_icon().ok_or("No app icon")?.clone();
    TrayIconBuilder::with_id("main").icon(icon).tooltip("SnapJor").menu(&menu(app)?).on_menu_event(|app, event| {
        let (app, id) = (app.clone(), event.id.0.clone());
        std::thread::spawn(move || log("menu", choose(&app, &id)));
    }).build(app).map_err(err)?;
    Ok(())
}

fn choose(app: &App, id: &str) -> Res<()> {
    let core = app.state::<Core>();
    match id {
        "editor" => app::toggle_main(app),
        "combiner" => app::open_combiner(app),
        "quick-bar" => widget::set_enabled(app, widget::config(&core)["enabled"] != true).map(drop),
        "autostart" => {
            let on = set_autostart(app, !autostart(app))?;
            send(app, "main", "autostart-changed", json!(on));
            Ok(())
        }
        "quit" => { app.exit(0); Ok(()) }
        // The app menu sends its own items here too.
        "all-in-one" | "panoramic" | "scroll-down" | "scroll-right" => capture(app, id),
        _ => Ok(()),
    }
}

/// Outside the editor there is no toast, so a failure needs a dialog.
pub fn capture(app: &App, mode: &str) -> Res<()> {
    snip::start(app, mode).inspect_err(|e| complain(app, e))
}

pub fn complain(app: &App, message: &str) {
    app.dialog().message(message).title("SnapJor").kind(MessageDialogKind::Warning).show(|_| {});
}

pub fn autostart(app: &App) -> bool {
    app.autolaunch().is_enabled().unwrap_or(false)
}

pub fn set_autostart(app: &App, on: bool) -> Res<bool> {
    let login = app.autolaunch();
    // Turning it off when it is off already is an error for the plugin.
    if on != autostart(app) {
        if on { login.enable() } else { login.disable() }.map_err(err)?;
    }
    refresh(app)?;
    Ok(autostart(app))
}
