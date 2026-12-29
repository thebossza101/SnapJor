//! Shared state and the windows.
use crate::macos::{self, FLOATING};
use crate::phone::Phone;
use crate::recorder::Recorder;
use crate::screen::{self, Rect};
use crate::snip::Snip;
use crate::store::{err, now_ms, text, Res, Store};
use objc2_core_graphics::{CGEventSource, CGEventSourceStateID, CGMouseButton};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU16, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;
use tauri::utils::config::BackgroundThrottlingPolicy;
use tauri::{ActivationPolicy, Emitter, EventTarget, LogicalPosition, LogicalSize, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

pub type App = tauri::AppHandle;
pub const BRIDGE_JS: &str = include_str!("bridge.js");
const HUD: (f64, f64) = (344.0, 62.0);

pub struct Core {
    pub store: Store,
    pub snip: Mutex<Snip>,
    pub pins: Mutex<HashMap<String, Value>>,
    /// Windows that get the pointer from Rust, and whether it was inside.
    pub pointer_windows: Mutex<HashMap<String, bool>>,
    pub approved_paths: Mutex<HashSet<PathBuf>>,
    pub recorder: Mutex<Option<Recorder>>,
    pub phone: Phone,
    pub bridge_port: AtomicU16,
    pub last_app: AtomicI32,
    pub shortcuts_paused: AtomicBool,
    pin_count: AtomicUsize,
}

impl Core {
    pub fn new(store: Store) -> Self {
        Self {
            phone: Phone::new(&store), store, snip: Default::default(), pins: Default::default(), pointer_windows: Default::default(),
            approved_paths: Default::default(), recorder: Default::default(), bridge_port: Default::default(), last_app: Default::default(),
            shortcuts_paused: Default::default(), pin_count: Default::default(),
        }
    }
}

pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn log(what: &str, result: Res<impl Sized>) {
    if let Err(e) = result {
        eprintln!("[snapjor] {what}: {e}");
    }
}

pub fn send(app: &App, label: &str, event: &str, payload: Value) {
    log(event, app.emit_to(EventTarget::webview_window(label), event, payload).map_err(err));
}

pub fn english(store: &Store) -> bool {
    store.config("app_prefs.json", json!({}))["language"] == "en"
}

/// Position and size in points.
pub fn frame(window: &WebviewWindow) -> Option<Rect> {
    let scale = window.scale_factor().ok()?;
    let (p, s) = (window.outer_position().ok()?.to_logical::<f64>(scale), window.outer_size().ok()?.to_logical::<f64>(scale));
    Some(Rect { x: p.x, y: p.y, w: s.width, h: s.height })
}

pub fn set_frame(window: &WebviewWindow, r: Rect) -> Res<()> {
    window.set_size(LogicalSize::new(r.w, r.h)).map_err(err)?;
    window.set_position(LogicalPosition::new(r.x, r.y)).map_err(err)
}

/// Moves the window with the pointer until the button is up. AppKit's own drag needs the click as the current event,
/// and that is gone when the page's call arrives.
pub fn drag(app: &App, window: &WebviewWindow, grip: &Value) -> Res<()> {
    let (Some(x), Some(y)) = (grip["x"].as_f64(), grip["y"].as_f64()) else { return Err("x and y are required".into()) };
    let mut last = None;
    while CGEventSource::button_state(CGEventSourceStateID::CombinedSessionState, CGMouseButton::Left) {
        let now = screen::cursor();
        if last.replace(now) != Some(now) {
            // Not under the menu bar, where the title bar could not be reached again.
            let top = work_area(app, now)?.y;
            window.set_position(LogicalPosition::new(now.0 - x, (now.1 - y).max(top))).map_err(err)?;
        }
        std::thread::sleep(Duration::from_millis(8));
    }
    Ok(())
}

/// The part of the display holding `point` that the menu bar and the Dock leave free.
pub fn work_area(app: &App, point: (f64, f64)) -> Res<Rect> {
    let display = screen::display_at(point)?;
    let monitors = app.available_monitors().map_err(err)?;
    let area = monitors.iter().find_map(|m| {
        let (p, a, s) = (m.position().to_logical::<f64>(m.scale_factor()), m.work_area(), m.scale_factor());
        let (wp, ws) = (a.position.to_logical::<f64>(s), a.size.to_logical::<f64>(s));
        (p.x == display.bounds.x && p.y == display.bounds.y).then_some(Rect { x: wp.x, y: wp.y, w: ws.width, h: ws.height })
    });
    Ok(area.unwrap_or(display.bounds))
}

fn window<'a>(app: &'a App, label: &str, page: &str, r: Rect) -> WebviewWindowBuilder<'a, tauri::Wry, App> {
    WebviewWindowBuilder::new(app, label, WebviewUrl::App(page.into()))
        .initialization_script(BRIDGE_JS)
        .on_navigation(|url| url.scheme() == "tauri")
        .position(r.x, r.y).inner_size(r.w, r.h)
        .background_throttling(BackgroundThrottlingPolicy::Disabled) // the hidden editor runs the recording
        .decorations(false).visible(false).accept_first_mouse(true)
}

/// A borderless transparent window that stays above the others.
pub fn floating(app: &App, label: &str, page: &str, r: Rect, level: isize) -> Res<WebviewWindow> {
    let w = window(app, label, page, r).transparent(true).shadow(false).skip_taskbar(true).resizable(false).build().map_err(err)?;
    macos::float(&w, level)?;
    set_frame(&w, r)?;
    Ok(w)
}

pub fn create_main(app: &App) -> Res<()> {
    let work = work_area(app, (0.0, 0.0))?;
    window(app, "main", "index.html", work).title("SnapJor").min_inner_size(1000.0, 650.0).disable_drag_drop_handler().build().map_err(err)?;
    Ok(())
}

pub fn show_main(app: &App) -> Res<()> {
    let main = app.get_webview_window("main").ok_or("The editor window is missing")?;
    // The Dock icon is there only while the editor is: an accessory app can draw over full-screen apps.
    app.set_activation_policy(ActivationPolicy::Regular).map_err(err)?;
    main.unminimize().map_err(err)?;
    if !main.is_visible().map_err(err)? {
        let point = screen::cursor();
        set_frame(&main, work_area(app, point)?)?;
    }
    main.show().map_err(err)?;
    main.set_focus().map_err(err)
}

pub fn hide_main(app: &App) -> Res<()> {
    if let Some(main) = app.get_webview_window("main") {
        main.hide().map_err(err)?;
    }
    app.set_activation_policy(ActivationPolicy::Accessory).map_err(err)
}

pub fn main_state(app: &App) -> (bool, bool) {
    app.get_webview_window("main").map_or((false, false), |w| (w.is_visible().unwrap_or(false), w.is_focused().unwrap_or(false)))
}

pub fn toggle_main(app: &App) -> Res<()> {
    if main_state(app) == (true, true) { hide_main(app) } else { show_main(app) }
}

pub fn open_combiner(app: &App) -> Res<()> {
    show_main(app)?;
    send(app, "main", "open-combiner", Value::Null);
    Ok(())
}

/// Our own windows that must not be in a picture. Pinned images stay, as on Windows.
pub fn hidden_from_capture(app: &App) -> Vec<u32> {
    let own = app.webview_windows();
    own.iter().filter(|(label, _)| !label.starts_with("pin-")).filter_map(|(_, w)| macos::window_number(w)).collect()
}

// ---- pinned images ----

fn pin_size(image: (f64, f64), work: &Rect) -> (f64, f64, f64) {
    let scale = (work.w * 0.62 / image.0).min(work.h * 0.62 / image.1).min(1.0);
    ((image.0 * scale).round().max(144.0) + 16.0, (image.1 * scale).round().max(94.0) + 16.0, scale)
}

pub fn pin(app: &App, args: &Value) -> Res<Value> {
    let core = app.state::<Core>();
    if !text(args, "dataUrl").starts_with("data:image/") {
        return Err("Invalid image data".into());
    }
    let size = |key: &str, default: f64, min: f64| args[key].as_f64().filter(|n| *n > 0.0).unwrap_or(default).round().max(min);
    let image = (size("width", 480.0, 120.0), size("height", 320.0, 80.0));
    let work = work_area(app, screen::cursor())?;
    let (w, h, scale) = pin_size(image, &work);
    let id = format!("pin-{}-{}", now_ms(), core.pin_count.fetch_add(1, Ordering::Relaxed));
    let step = (lock(&core.pins).len() % 6) as f64 * 28.0;
    let r = Rect { x: work.x + ((work.w - w) / 2.0).max(20.0) + step, y: work.y + ((work.h - h) / 2.0).max(20.0) + step, w, h };
    let data = json!({ "pinId": id, "dataUrl": args["dataUrl"], "width": image.0, "height": image.1, "initialScale": scale });
    lock(&core.pins).insert(id.clone(), data);
    let window = floating(app, &id, "pin-window.html", r, FLOATING).inspect_err(|_| drop(lock(&core.pins).remove(&id)))?;
    macos::show_inactive(&window)?;
    Ok(json!({ "success": true, "pinId": id }))
}

pub fn resize_pin(app: &App, args: &Value) -> Res<()> {
    let Some(window) = app.get_webview_window(text(args, "pinId")).filter(|w| w.label().starts_with("pin-")) else { return Ok(()) };
    let old = frame(&window).ok_or("No window frame")?;
    let (w, h) = (args["width"].as_f64().unwrap_or(old.w).clamp(140.0, 2600.0), args["height"].as_f64().unwrap_or(old.h).clamp(100.0, 2000.0));
    set_frame(&window, Rect { x: old.x + (old.w - w) / 2.0, y: old.y + (old.h - h) / 2.0, w, h })
}

// ---- recorder bar ----

pub fn show_hud(app: &App) -> Res<()> {
    if let Some(widget) = app.get_webview_window("widget") {
        widget.hide().map_err(err)?;
    }
    hide_main(app)?;
    let window = match app.get_webview_window("hud") {
        Some(w) => w,
        None => {
            let work = work_area(app, (0.0, 0.0))?;
            let r = Rect { x: work.x + work.w - HUD.0 - 24.0, y: work.y + work.h - HUD.1 - 20.0, w: HUD.0, h: HUD.1 };
            floating(app, "hud", "recorder-hud.html", r, FLOATING)?
        }
    };
    macos::show_inactive(&window)
}

pub fn hide_hud(app: &App) -> Res<()> {
    if let Some(hud) = app.get_webview_window("hud") {
        hud.destroy().map_err(err)?;
    }
    crate::widget::sync(app)?;
    show_main(app)
}

pub fn settle() {
    std::thread::sleep(Duration::from_millis(120));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_pins_shrink_to_fit_and_small_ones_keep_their_size() {
        let work = Rect { x: 0.0, y: 0.0, w: 1000.0, h: 1000.0 };
        assert_eq!(pin_size((6200.0, 100.0), &work), (636.0, 110.0, 0.1));
        assert_eq!(pin_size((400.0, 300.0), &work), (416.0, 316.0, 1.0));
    }
}
