//! Quick Bar: the tab on a screen edge.
use crate::app::{self, floating, lock, send, set_frame, work_area, App, Core};
use crate::macos::{show_inactive, FLOATING};
use crate::screen::{cursor, display_at, displays, Display, Rect};
use crate::store::{err, Res};
use crate::{snip, tray};
use serde_json::{json, Value};
use tauri::Manager;

const SIZE: (f64, f64) = (380.0, 540.0);
const TAB_H: f64 = 144.0;
const TAB_W: f64 = 152.0;
const FILE: &str = "widget_config.json";

pub fn config(core: &Core) -> Value {
    let saved = core.store.config(FILE, json!({}));
    let edge = saved["edge"].as_str().filter(|e| ["top", "right", "left"].contains(e)).unwrap_or("top");
    let ratio = saved["offsetRatio"].as_f64().unwrap_or(0.68).clamp(0.0, 1.0);
    json!({
        "enabled": saved["enabled"].as_bool().unwrap_or(true), "edge": edge, "offsetRatio": ratio,
        "displayId": saved["displayId"], "anchorBottom": edge != "top" && ratio > 0.55
    })
}

/// Unlike on Windows the top edge is under the menu bar, which macOS keeps for itself.
fn place(edge: &str, ratio: f64, bounds: &Rect, work: &Rect) -> Rect {
    let (w, h) = SIZE;
    if edge == "top" {
        let overflow = (w - TAB_W) / 2.0;
        return Rect { x: (bounds.x - overflow + (bounds.w - TAB_W) * ratio).round(), y: work.y, w, h };
    }
    let tab = work.y + ((work.h - TAB_H).max(0.0) * ratio).round();
    let top = if ratio > 0.55 { tab + TAB_H - h } else { tab };
    let x = if edge == "right" { bounds.x + bounds.w - w } else { bounds.x };
    Rect { x, y: top.min(work.y + work.h - h).max(work.y), w, h }
}

/// Edge and ratio for a tab dragged to `p`.
fn snap(p: (f64, f64), display: &Display, all: &[Display], work: &Rect) -> (&'static str, f64) {
    let b = display.bounds;
    // A seam shared with another display snaps later, so the tab can cross it.
    let near = |x: f64| if all.iter().any(|d| d.id != display.id && ((d.bounds.x - x).abs() <= 40.0 || (d.bounds.x + d.bounds.w - x).abs() <= 40.0)) { 36.0 } else { 95.0 };
    let (top, right, left) = ((p.1 - b.y).abs(), (b.x + b.w - p.0).abs(), (p.0 - b.x).abs());
    let side = ((p.1 - work.y - TAB_H / 2.0) / (work.h - TAB_H).max(1.0)).clamp(0.0, 1.0);
    if right < near(b.x + b.w) && right < top {
        ("right", side)
    } else if left < near(b.x) && left < top {
        ("left", side)
    } else {
        ("top", ((p.0 - b.x - TAB_W / 2.0) / (b.w - TAB_W).max(1.0)).clamp(0.0, 1.0))
    }
}

fn target(app: &App, cfg: &Value) -> Res<Rect> {
    let all = displays();
    let display = all.iter().find(|d| cfg["displayId"] == d.id).or(all.first()).ok_or("No display found")?;
    let work = work_area(app, (display.bounds.x, display.bounds.y))?;
    Ok(place(cfg["edge"].as_str().unwrap_or("top"), cfg["offsetRatio"].as_f64().unwrap_or(0.68), &display.bounds, &work))
}

/// Make the window match the saved settings.
pub fn sync(app: &App) -> Res<()> {
    let core = app.state::<Core>();
    let cfg = config(&core);
    let existing = app.get_webview_window("widget");
    if cfg["enabled"] != true {
        lock(&core.pointer_windows).remove("widget");
        return existing.map_or(Ok(()), |w| w.destroy().map_err(err));
    }
    let r = target(app, &cfg)?;
    let window = match existing {
        Some(w) => w,
        None => floating(app, "widget", "widget.html", r, FLOATING)?,
    };
    window.set_ignore_cursor_events(true).map_err(err)?;
    lock(&core.pointer_windows).insert("widget".into(), false);
    set_frame(&window, r)?;
    send(app, "widget", "widget-edge-changed", cfg);
    show_inactive(&window)
}

pub fn set_enabled(app: &App, enabled: bool) -> Res<Value> {
    let core = app.state::<Core>();
    let mut cfg = config(&core);
    cfg["enabled"] = json!(enabled);
    core.store.save_config(FILE, &cfg)?;
    sync(app)?;
    tray::refresh(app)?;
    send(app, "main", "widget-status-changed", json!(enabled));
    Ok(cfg)
}

pub fn drag(app: &App) -> Res<()> {
    let core = app.state::<Core>();
    let Some(window) = app.get_webview_window("widget") else { return Ok(()) };
    let point = cursor();
    let display = display_at(point)?;
    let work = work_area(app, point)?;
    let (edge, ratio) = snap(point, &display, &displays(), &work);
    let old = config(&core);
    let new = json!({ "enabled": true, "edge": edge, "offsetRatio": ratio, "displayId": display.id });
    core.store.save_config(FILE, &new)?;
    let new = config(&core);
    set_frame(&window, target(app, &new)?)?;
    if old["edge"] != new["edge"] || old["anchorBottom"] != new["anchorBottom"] {
        send(app, "widget", "widget-edge-changed", new);
    }
    Ok(())
}

pub fn action(app: &App, name: &str) -> Res<()> {
    if let Some(w) = app.get_webview_window("widget") {
        w.set_ignore_cursor_events(true).map_err(err)?;
    }
    match name {
        "capture-all" => snip::start(app, "all-in-one"),
        "capture-panoramic" => snip::start(app, "panoramic"),
        "capture-scroll-down" => snip::start(app, "scroll-down"),
        "capture-scroll-right" => snip::start(app, "scroll-right"),
        "capture-fullscreen" => snip::fullscreen(app),
        "record-video" => { send(app, "main", "trigger-start-recording", Value::Null); Ok(()) }
        "open-combiner" => app::open_combiner(app),
        "open-editor" => app::show_main(app),
        "hide-widget" => set_enabled(app, false).map(drop),
        _ => Err(format!("Unknown action: {name}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: Rect = Rect { x: 0.0, y: 0.0, w: 1440.0, h: 900.0 };
    const WORK: Rect = Rect { x: 0.0, y: 30.0, w: 1440.0, h: 800.0 };

    #[test]
    fn the_tab_reaches_both_ends_of_every_edge() {
        let tab = (SIZE.0 - TAB_W) / 2.0;
        assert_eq!(place("top", 0.0, &SCREEN, &WORK).x + tab, 0.0);
        assert_eq!(place("top", 1.0, &SCREEN, &WORK).x + tab + TAB_W, 1440.0);
        assert_eq!(place("left", 0.0, &SCREEN, &WORK).y, 30.0);
        let low = place("right", 1.0, &SCREEN, &WORK);
        assert_eq!((low.x + low.w, low.y + low.h), (1440.0, 830.0));
    }

    #[test]
    fn dragging_snaps_to_the_near_edge_and_crosses_a_shared_seam() {
        let one = Display { id: 1, bounds: SCREEN, scale: 2.0 };
        let two = Display { id: 2, bounds: Rect { x: 1440.0, ..SCREEN }, scale: 1.0 };
        assert_eq!(snap((1380.0, 500.0), &one, &[one], &WORK).0, "right");
        assert_eq!(snap((1380.0, 500.0), &one, &[one, two], &WORK).0, "top");
        assert_eq!(snap((5.0, 500.0), &one, &[one, two], &WORK).0, "left");
        assert_eq!(snap((720.0, 0.0), &one, &[one], &WORK), ("top", 0.5));
    }
}
