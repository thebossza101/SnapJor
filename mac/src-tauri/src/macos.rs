//! AppKit details Tauri does not cover.
use crate::app::{App, Core};
use crate::screen;
use crate::store::{err, Res};
use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2_app_kit::*;
use objc2_foundation::{NSNotification, NSString};
use serde_json::json;
use std::ptr::NonNull;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use tauri::{Emitter, EventTarget, Manager, WebviewWindow};

/// Above the menu bar and the Dock.
pub const OVERLAY: NSWindowLevel = 1000;
/// Above normal windows and the menu bar, under the overlay.
pub const FLOATING: NSWindowLevel = 25;

pub fn on_main<T: Send + 'static>(app: &App, f: impl FnOnce() -> T + Send + 'static) -> Res<T> {
    if MainThreadMarker::new().is_some() {
        return Ok(f());
    }
    let (tx, rx) = mpsc::channel();
    app.run_on_main_thread(move || drop(tx.send(f()))).map_err(err)?;
    rx.recv().map_err(err)
}

fn with_ns_window<T: Send + 'static>(window: &WebviewWindow, f: impl FnOnce(&NSWindow) -> T + Send + 'static) -> Res<T> {
    let target = window.clone();
    on_main(window.app_handle(), move || {
        let ptr = target.ns_window().map_err(err)?;
        // SAFETY: on the main thread, and `target` keeps the window alive.
        Ok(f(unsafe { &*ptr.cast::<NSWindow>() }))
    })?
}

/// Show on every space, also over full-screen apps.
pub fn float(window: &WebviewWindow, level: NSWindowLevel) -> Res<()> {
    with_ns_window(window, move |w| {
        w.setLevel(level);
        w.setCollectionBehavior(NSWindowCollectionBehavior::CanJoinAllSpaces | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::Stationary | NSWindowCollectionBehavior::IgnoresCycle);
        w.setAnimationBehavior(NSWindowAnimationBehavior::None);
    })
}

/// Show without taking focus from the app in use.
pub fn show_inactive(window: &WebviewWindow) -> Res<()> {
    with_ns_window(window, |w| w.orderFrontRegardless())
}

pub fn window_number(window: &WebviewWindow) -> Option<u32> {
    with_ns_window(window, |w| w.windowNumber() as u32).ok()
}

pub fn activate(app: &App, pid: i32) {
    let _ = on_main(app, move || {
        if let Some(target) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) {
            target.activateWithOptions(NSApplicationActivationOptions::empty());
        }
    });
}

/// Remember which other app was in front, and forward the pointer to click-through windows.
pub fn watch(app: &App) {
    let own = std::process::id() as i32;
    let handle = app.clone();
    let activated = RcBlock::new(move |_: NonNull<NSNotification>| {
        let pid = NSWorkspace::sharedWorkspace().frontmostApplication().map(|a| a.processIdentifier());
        if let Some(pid) = pid.filter(|p| *p != own) {
            handle.state::<Core>().last_app.store(pid, Ordering::Relaxed);
        }
    });
    let center = NSWorkspace::sharedWorkspace().notificationCenter();
    // SAFETY: the block takes the notification argument this method documents. Both observers live as long as the app.
    let observer = unsafe { center.addObserverForName_object_queue_usingBlock(Some(NSWorkspaceDidActivateApplicationNotification), None, None, &activated) };
    std::mem::forget(observer);

    let mask = NSEventMask::MouseMoved | NSEventMask::LeftMouseDragged;
    let handle = app.clone();
    let elsewhere = RcBlock::new(move |_: NonNull<NSEvent>| forward_pointer(&handle));
    std::mem::forget(NSEvent::addGlobalMonitorForEventsMatchingMask_handler(mask, &elsewhere));
    let handle = app.clone();
    let ours = RcBlock::new(move |event: NonNull<NSEvent>| {
        forward_pointer(&handle);
        event.as_ptr()
    });
    // SAFETY: the block returns the event it was given.
    std::mem::forget(unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(mask, &ours) });
}

fn forward_pointer(app: &App) {
    let core = app.state::<Core>();
    let Ok(mut watched) = core.pointer_windows.lock() else { return };
    let point = screen::cursor();
    for (label, was_inside) in watched.iter_mut() {
        let Some(window) = app.get_webview_window(label).filter(|w| w.is_visible().unwrap_or(false)) else { continue };
        let Some(frame) = crate::app::frame(&window) else { continue };
        let inside = frame.contains(point);
        if inside || *was_inside {
            let payload = json!({ "x": point.0 - frame.x, "y": point.1 - frame.y, "inside": inside });
            let _ = app.emit_to(EventTarget::webview_window(label.as_str()), "pointer-moved", payload);
        }
        *was_inside = inside;
    }
}

/// Blocks until answered. Main thread only.
pub fn ask(message: &str, english: bool) -> bool {
    let Some(mtm) = MainThreadMarker::new() else { return false };
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("SnapJor"));
    alert.setInformativeText(&NSString::from_str(message));
    alert.addButtonWithTitle(&NSString::from_str(if english { "OK" } else { "ตกลง" }));
    alert.addButtonWithTitle(&NSString::from_str(if english { "Cancel" } else { "ยกเลิก" }));
    alert.runModal() == NSAlertFirstButtonReturn
}
