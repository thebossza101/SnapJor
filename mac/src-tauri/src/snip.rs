//! Region capture: one overlay per display, drags across displays, and live scrolling.
use crate::app::{self, floating, lock, send, App, Core};
use crate::image_ops::encode_png;
use crate::input::{self, Glide};
use crate::macos::{self, on_main, OVERLAY};
use crate::screen::{self, cursor, displays, Live, Rect};
use crate::store::{data_url, err, text, Res};
use crate::{clipboard, hotkeys, widget};
use serde_json::{json, Value};
use std::sync::atomic::Ordering;
use std::time::Duration;
use tauri::{Manager, WebviewWindow};

const DRAG_MIN: f64 = 7.0;

#[derive(Default)]
pub struct Snip {
    /// Label and `get-snip-data` answer of every overlay.
    shots: Vec<(String, Value)>,
    windows: Vec<screen::Window>,
    main_was_focused: bool,
    starting: bool,
    drag: Option<(f64, f64)>,
    live: Option<Live>,
    glide: Option<Glide>,
}

fn label(display: u32) -> String {
    format!("snip-{display}")
}

pub fn start(app: &App, mode: &str) -> Res<()> {
    let core = app.state::<Core>();
    {
        let mut snip = lock(&core.snip);
        if snip.starting {
            return Ok(());
        }
        snip.starting = true;
    }
    let (was_visible, _) = app::main_state(app);
    let result = open(app, mode);
    lock(&core.snip).starting = false;
    if result.is_err() {
        close(app, None);
        app::log("quick bar", widget::sync(app));
        if was_visible {
            app::log("editor", app::show_main(app));
        }
    }
    result
}

fn permission(app: &App) -> Res<()> {
    if screen::allowed() {
        return Ok(());
    }
    let english = app::english(&app.state::<Core>().store);
    Err(if english {
        "SnapJor needs Screen Recording permission: System Settings > Privacy & Security > Screen & System Audio Recording, then reopen SnapJor"
    } else {
        "SnapJor ต้องได้รับสิทธิ์บันทึกหน้าจอ: System Settings > Privacy & Security > Screen & System Audio Recording แล้วเปิด SnapJor ใหม่"
    }.into())
}

fn open(app: &App, mode: &str) -> Res<()> {
    permission(app)?;
    let core = app.state::<Core>();
    close(app, None);
    let (_, focused) = app::main_state(app);
    let hide = app::hidden_from_capture(app);
    if let Some(w) = app.get_webview_window("widget") {
        w.hide().map_err(err)?;
    }
    app::hide_main(app)?;

    let active = screen::display_at(cursor())?.id;
    let windows = screen::windows();
    // Every display at the same moment, so a drag across them fits together.
    let shots: Vec<Res<(String, Value, Rect)>> = std::thread::scope(|scope| {
        let jobs: Vec<_> = displays().into_iter().map(|d| {
            let (hide, windows) = (&hide, &windows);
            scope.spawn(move || {
                let image = data_url("image/png", &encode_png(&screen::capture(&d, hide)?)?);
                let bounds = d.bounds.json();
                let shot = json!({ "id": d.id, "sourceId": format!("screen:{}", d.id), "image": image, "bounds": bounds, "scale": d.scale, "isActive": d.id == active });
                let data = json!({
                    "image": image, "sourceId": shot["sourceId"], "bounds": bounds, "activeBounds": bounds, "scale": d.scale, "displays": [shot],
                    "regions": screen::regions(windows, &d.bounds), "isActiveDisplay": d.id == active, "initialMode": mode
                });
                Ok((label(d.id), data, d.bounds))
            })
        }).collect();
        jobs.into_iter().map(|j| j.join().unwrap_or(Err("The screenshot failed".into()))).collect()
    });
    let shots = shots.into_iter().collect::<Res<Vec<_>>>()?;
    {
        let mut snip = lock(&core.snip);
        snip.shots = shots.iter().map(|(l, d, _)| (l.clone(), d.clone())).collect();
        (snip.windows, snip.main_was_focused) = (windows, focused);
    }
    hotkeys::escape(app, true);
    for (label, data, bounds) in shots {
        let window = floating(app, &label, "snipper.html", bounds, OVERLAY)?;
        if data["isActiveDisplay"] == true {
            window.show().and_then(|_| window.set_focus()).map_err(err)?;
        } else {
            lock(&core.pointer_windows).insert(label, false);
            macos::show_inactive(&window)?;
        }
    }
    Ok(())
}

/// Close the overlays, all or all but one.
fn close(app: &App, keep: Option<&str>) {
    let core = app.state::<Core>();
    {
        let mut snip = lock(&core.snip);
        snip.drag = None;
        snip.glide = None;
        if keep.is_none() {
            // Taken out first: stopping a stream can wait for a frame that needs this lock.
            let live = snip.live.take();
            snip.shots.clear();
            drop(snip);
            drop(live);
        }
    }
    for (label, window) in app.webview_windows() {
        if label.starts_with("snip-") && Some(label.as_str()) != keep {
            lock(&core.pointer_windows).remove(&label);
            app::log("close overlay", window.destroy().map_err(err));
        }
    }
    if keep.is_none() {
        hotkeys::escape(app, false);
        hotkeys::enter(app, false);
    }
}

pub fn cancel(app: &App) -> Res<()> {
    let core = app.state::<Core>();
    let focused = std::mem::take(&mut lock(&core.snip).main_was_focused);
    close(app, None);
    widget::sync(app)?;
    if focused {
        app::show_main(app)?;
        send(app, "main", "snip-cancelled", Value::Null);
    } else {
        macos::activate(app, core.last_app.load(Ordering::Relaxed));
    }
    Ok(())
}

/// Escape: during live scrolling the page decides, as it holds the picture so far.
pub fn escape(app: &App) {
    let live = lock(&app.state::<Core>().snip).live.is_some();
    if live { command(app, "cancel") } else { app::log("cancel capture", cancel(app)) }
}

pub fn command(app: &App, what: &str) {
    for label in app.webview_windows().keys().filter(|l| l.starts_with("snip-")) {
        send(app, label, "live-scroll-command", json!(what));
    }
}

pub fn finish(app: &App, url: &str) -> Res<()> {
    close(app, None);
    widget::sync(app)?;
    let copied = if url.is_empty() { Ok(()) } else { copy(app, url) };
    app::show_main(app)?;
    if !url.is_empty() {
        send(app, "main", "snip-completed", json!(url));
    }
    copied
}

pub fn copy(app: &App, url: &str) -> Res<()> {
    let url = url.to_owned();
    on_main(app, move || clipboard::copy_data_url(&url))?
}

pub fn fullscreen(app: &App) -> Res<()> {
    let url = data_url("image/png", &capture_now(app)?);
    finish(app, &url)
}

/// PNG of the display under the pointer, without our own windows.
pub fn capture_now(app: &App) -> Res<Vec<u8>> {
    permission(app)?;
    encode_png(&screen::capture(&screen::display_at(cursor())?, &app::hidden_from_capture(app))?)
}

pub fn data(app: &App, label: &str) -> Value {
    lock(&app.state::<Core>().snip).shots.iter().find(|(l, _)| l == label).map(|(_, d)| d.clone()).unwrap_or_default()
}

// ---- drag across displays ----

fn between(a: (f64, f64), b: (f64, f64)) -> (bool, Rect) {
    let r = Rect { x: a.0.min(b.0), y: a.1.min(b.1), w: (a.0 - b.0).abs(), h: (a.1 - b.1).abs() };
    (r.w.hypot(r.h) > DRAG_MIN, r)
}

fn short(r: &Rect) -> Value {
    json!({ "x": r.x, "y": r.y, "w": r.w, "h": r.h })
}

fn broadcast(app: &App, payload: Value) {
    let labels: Vec<String> = lock(&app.state::<Core>().snip).shots.iter().map(|s| s.0.clone()).collect();
    labels.iter().for_each(|l| send(app, l, "cross-drag-update", payload.clone()));
}

/// A point on the page as a point on the desktop.
fn on_desktop(window: &WebviewWindow, page: &Value) -> (f64, f64) {
    match (app::frame(window), page["x"].as_f64(), page["y"].as_f64()) {
        (Some(f), Some(x), Some(y)) => (f.x + x, f.y + y),
        _ => cursor(),
    }
}

pub fn drag_start(app: &App, window: &WebviewWindow, page: &Value) -> Value {
    let from = on_desktop(window, page);
    lock(&app.state::<Core>().snip).drag = Some(from);
    let app = app.clone();
    std::thread::spawn(move || {
        let mut last = None;
        while lock(&app.state::<Core>().snip).drag == Some(from) {
            let now = cursor();
            if last != Some(now) {
                last = Some(now);
                let (moved, r) = between(from, now);
                broadcast(&app, json!({ "active": true, "moved": moved, "globalRect": short(&r), "cursorX": now.0, "cursorY": now.1 }));
            }
            std::thread::sleep(Duration::from_millis(16));
        }
    });
    json!({ "ok": true, "startX": from.0, "startY": from.1 })
}

pub fn drag_cancel(app: &App) {
    lock(&app.state::<Core>().snip).drag = None;
    broadcast(app, json!({ "active": false }));
}

pub fn drag_finish(app: &App, window: &WebviewWindow, page: &Value) -> Value {
    let from = lock(&app.state::<Core>().snip).drag;
    drag_cancel(app);
    let Some(from) = from else { return json!({ "ok": false, "moved": false }) };
    let (moved, r) = between(from, on_desktop(window, page));
    if !moved || r.w < 10.0 || r.h < 10.0 {
        return json!({ "ok": true, "moved": false, "globalRect": short(&r) });
    }
    let core = app.state::<Core>();
    let snip = lock(&core.snip);
    let touched: Vec<&Value> = snip.shots.iter().map(|(_, d)| &d["displays"][0]).filter(|d| touches(&r, &d["bounds"])).collect();
    if touched.len() < 2 {
        return json!({ "ok": true, "moved": true, "spanning": false, "globalRect": short(&r), "displayId": touched.first().map(|d| d["id"].clone()) });
    }
    json!({ "ok": true, "moved": true, "spanning": true, "globalRect": short(&r), "slices": touched })
}

fn touches(r: &Rect, bounds: &Value) -> bool {
    let n = |k: &str| bounds[k].as_f64().unwrap_or(0.0);
    r.clip(&Rect { x: n("x"), y: n("y"), w: n("width"), h: n("height") }).is_some_and(|c| c.w >= 2.0 && c.h >= 2.0)
}

// ---- live scrolling ----

pub fn live_enter(app: &App, window: &WebviewWindow, args: &Value) -> Res<Value> {
    let core = app.state::<Core>();
    close(app, Some(window.label()));
    window.set_ignore_cursor_events(true).map_err(err)?;
    lock(&core.pointer_windows).insert(window.label().into(), false);
    let point = (args["centerX"].as_f64().ok_or("centerX is required")?, args["centerY"].as_f64().ok_or("centerY is required")?);
    let target = lock(&core.snip).windows.iter().find(|w| w.frame.contains(point)).map(|w| w.pid);
    if let Some(pid) = target {
        macos::activate(app, pid);
    }
    hotkeys::enter(app, true);
    Ok(json!({ "success": true, "physX": point.0, "physY": point.1 }))
}

pub fn live_start(app: &App, window: &WebviewWindow) -> Res<()> {
    let core = app.state::<Core>();
    let display = displays().into_iter().find(|d| label(d.id) == window.label()).ok_or("The display is gone")?;
    let live = Live::start(&display, &app::hidden_from_capture(app))?;
    let mut snip = lock(&core.snip);
    if snip.shots.is_empty() {
        return Err("The capture was cancelled".into());
    }
    snip.live = Some(live);
    Ok(())
}

pub fn live_stop(app: &App) {
    let live = lock(&app.state::<Core>().snip).live.take();
    drop(live);
}

pub fn live_frame(app: &App) -> Res<Vec<u8>> {
    lock(&app.state::<Core>().snip).live.as_ref().ok_or("No live capture")?.frame()
}

fn scroll_args(args: &Value) -> Res<(f64, f64, bool, u64)> {
    let point = (args["x"].as_f64().ok_or("x is required")?, args["y"].as_f64().ok_or("y is required")?);
    Ok((point.0, point.1, text(args, "direction") == "vertical", args["strategy"].as_u64().unwrap_or(0)))
}

pub fn glide(app: &App, args: &Value) -> Res<()> {
    let (x, y, vertical, strategy) = scroll_args(args)?;
    if !input::allowed() {
        cancel(app)?;
        let english = app::english(&app.state::<Core>().store);
        return Err(if english {
            "Auto-scroll needs Accessibility permission: System Settings > Privacy & Security > Accessibility"
        } else {
            "การเลื่อนอัตโนมัติต้องได้รับสิทธิ์ Accessibility: System Settings > Privacy & Security > Accessibility"
        }.into());
    }
    let core = app.state::<Core>();
    let mut snip = lock(&core.snip);
    snip.glide = None;
    snip.glide = Some(Glide::start(x, y, vertical, strategy));
    Ok(())
}

pub fn glide_stop(app: &App) {
    lock(&app.state::<Core>().snip).glide = None;
}

pub fn nudge(args: &Value) -> Res<()> {
    let (x, y, vertical, strategy) = scroll_args(args)?;
    input::nudge(x, y, vertical, strategy);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_drag_in_any_direction_gives_the_same_area() {
        let (moved, r) = between((50.0, 80.0), (-10.0, 20.0));
        assert!(moved);
        assert_eq!(r, Rect { x: -10.0, y: 20.0, w: 60.0, h: 60.0 });
        assert!(!between((1.0, 1.0), (4.0, 4.0)).0);
        let left = json!({ "x": -100.0, "y": 0.0, "width": 100.0, "height": 100.0 });
        assert!(touches(&r, &left));
        assert!(!touches(&Rect { x: -1.0, ..r }, &left));
    }
}
