//! Global shortcuts, kept in the format the settings page uses on Windows.
use crate::app::{self, log, App, Core};
use crate::snip;
use crate::store::{err, Res};
use serde_json::{json, Value};
use std::sync::atomic::Ordering;
use tauri::Manager;
use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};

const FILE: &str = "shortcuts.json";

pub fn defaults() -> Value {
    json!({ "capture": "CommandOrControl+Q", "captureScreen": "CommandOrControl+Q", "toggleWindow": "CommandOrControl+Shift+S", "openCombiner": "CommandOrControl+Shift+M" })
}

fn clean(cfg: &Value) -> Value {
    let base = defaults();
    let pick = |keys: &[&str]| keys.iter().find_map(|k| cfg[*k].as_str().filter(|s| !s.is_empty())).or(base[keys[0]].as_str()).unwrap_or_default().to_owned();
    let capture = pick(&["capture", "captureScreen"]);
    json!({ "capture": capture, "captureScreen": capture, "toggleWindow": pick(&["toggleWindow"]), "openCombiner": pick(&["openCombiner"]) })
}

pub fn config(core: &Core) -> Value {
    clean(&core.store.config(FILE, json!({})))
}

/// The settings page writes Ctrl as CommandOrControl. It has to stay Ctrl here: Cmd+Q quits apps.
fn native(accelerator: &str) -> String {
    accelerator.replace("CommandOrControl", "Control")
}

pub fn label(accelerator: &str) -> String {
    native(accelerator).replace("Control", "Ctrl").replace("Command", "Cmd")
}

fn bind(app: &App, keys: &str, run: fn(&App) -> Res<()>) -> bool {
    let bound = app.global_shortcut().on_shortcut(native(keys).as_str(), move |app, _, event| {
        if event.state == ShortcutState::Pressed {
            // The handler runs on the main thread, which the capture needs free.
            let app = app.clone();
            std::thread::spawn(move || log("shortcut", run(&app)));
        }
    });
    log(keys, bound.as_ref().map(drop).map_err(err));
    bound.is_ok()
}

pub fn register(app: &App) -> Value {
    let core = app.state::<Core>();
    core.shortcuts_paused.store(false, Ordering::Relaxed);
    log("clear shortcuts", app.global_shortcut().unregister_all().map_err(err));
    let cfg = config(&core);
    let key = |k: &str| cfg[k].as_str().unwrap_or_default().to_owned();
    json!({
        "capture": bind(app, &key("capture"), |app| crate::tray::capture(app, "all-in-one")),
        "toggle": bind(app, &key("toggleWindow"), app::toggle_main),
        "combiner": bind(app, &key("openCombiner"), app::open_combiner)
    })
}

pub fn save(app: &App, cfg: &Value) -> Res<Value> {
    let core = app.state::<Core>();
    let cfg = clean(cfg);
    core.store.save_config(FILE, &cfg)?;
    let registered = register(app);
    crate::tray::refresh(app)?;
    Ok(json!({ "success": true, "config": cfg, "registered": registered }))
}

pub fn pause(app: &App, paused: bool) -> Res<Value> {
    let core = app.state::<Core>();
    if paused {
        core.shortcuts_paused.store(true, Ordering::Relaxed);
        app.global_shortcut().unregister_all().map_err(err)?;
    } else if core.shortcuts_paused.load(Ordering::Relaxed) {
        register(app);
    }
    Ok(json!({ "success": true, "paused": paused }))
}

fn temporary(app: &App, key: &str, on: bool, run: fn(&App) -> Res<()>) {
    let shortcuts = app.global_shortcut();
    match (on, shortcuts.is_registered(key)) {
        (true, false) => drop(bind(app, key, run)),
        (false, true) => log(key, shortcuts.unregister(key).map_err(err)),
        _ => {}
    }
}

pub fn escape(app: &App, on: bool) {
    temporary(app, "Escape", on, |app| { snip::escape(app); Ok(()) });
}

pub fn enter(app: &App, on: bool) {
    temporary(app, "Enter", on, |app| { snip::command(app, "finish"); Ok(()) });
}

#[cfg(test)]
mod tests {
    use super::*;
    use tauri_plugin_global_shortcut::{Code, Modifiers, Shortcut};

    #[test]
    fn ctrl_stays_ctrl_and_empty_values_fall_back() {
        let cfg = clean(&json!({ "captureScreen": "Command+Shift+2", "toggleWindow": "" }));
        assert_eq!((&cfg["capture"], &cfg["toggleWindow"]), (&json!("Command+Shift+2"), &defaults()["toggleWindow"]));
        let parse = |s: &str| native(s).parse::<Shortcut>().unwrap();
        assert!(parse("CommandOrControl+Q").matches(Modifiers::CONTROL, Code::KeyQ));
        assert!(parse("Command+Shift+2").matches(Modifiers::SUPER | Modifiers::SHIFT, Code::Digit2));
        assert_eq!((label("CommandOrControl+Q"), label("Command+2")), ("Ctrl+Q".into(), "Cmd+2".into()));
    }
}
