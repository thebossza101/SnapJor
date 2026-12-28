//! Scrolling and key presses sent to the app under the overlay.
use objc2_core_foundation::CGPoint;
use objc2_core_graphics::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

const KEY_DOWN: u16 = 125;
const KEY_RIGHT: u16 = 124;

pub fn allowed() -> bool {
    CGPreflightPostEventAccess() || CGRequestPostEventAccess()
}

fn wheel(point: CGPoint, dx: i32, dy: i32, shift: bool) {
    if let Some(event) = CGEvent::new_scroll_wheel_event2(None, CGScrollEventUnit::Pixel, 2, dy, dx, 0) {
        CGEvent::set_location(Some(&event), point);
        if shift {
            CGEvent::set_flags(Some(&event), CGEventFlags::MaskShift);
        }
        CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&event));
    }
}

fn key(code: u16) {
    for down in [true, false] {
        CGEvent::post(CGEventTapLocation::HIDEventTap, CGEvent::new_keyboard_event(None, code, down).as_deref());
    }
}

/// One movement: `strategy` goes from the wheel to its fallbacks, like the Windows version.
fn step(point: CGPoint, vertical: bool, strategy: u64, amount: i32, keys: u32) {
    match (vertical, strategy) {
        (true, 0) => wheel(point, 0, -amount, false),
        (false, 0) => wheel(point, -amount, 0, false),
        (false, 1) => wheel(point, 0, -amount, true),
        _ => (0..keys).for_each(|_| key(if vertical { KEY_DOWN } else { KEY_RIGHT })),
    }
}

/// macOS sends the wheel to the window under the pointer, so the pointer has to be there.
fn aim(x: f64, y: f64) -> CGPoint {
    let point = CGPoint::new(x, y);
    CGWarpMouseCursorPosition(point);
    point
}

pub fn nudge(x: f64, y: f64, vertical: bool, strategy: u64) {
    step(aim(x, y), vertical, strategy, 350, 6);
}

/// Scrolls gently until dropped.
pub struct Glide(Arc<AtomicBool>);

impl Glide {
    pub fn start(x: f64, y: f64, vertical: bool, strategy: u64) -> Self {
        let running = Arc::new(AtomicBool::new(true));
        let (flag, by_key) = (running.clone(), strategy > if vertical { 0 } else { 1 });
        let point = aim(x, y);
        std::thread::spawn(move || {
            while flag.load(Ordering::Relaxed) {
                step(point, vertical, strategy, 18, 1);
                std::thread::sleep(Duration::from_millis(if by_key { 110 } else { 42 }));
            }
        });
        Self(running)
    }
}

impl Drop for Glide {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Relaxed);
    }
}
