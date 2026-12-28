//! Displays, screenshots, window outlines and the live frame stream.
//! All coordinates are points with the origin at the top left of the main display.
use crate::store::{err, Res};
use image::RgbaImage;
use objc2_core_graphics::*;
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString};
use screencapturekit::cv::{CVPixelBuffer, CVPixelBufferLockFlags};
use screencapturekit::prelude::*;
use screencapturekit::stream::delegate_trait::StreamCallbacks;
use screencapturekit::screenshot_manager::{CGImageExt, SCScreenshotManager};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub fn json(&self) -> Value {
        json!({ "x": self.x, "y": self.y, "width": self.w, "height": self.h })
    }
    pub fn contains(&self, (x, y): (f64, f64)) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
    pub fn clip(&self, to: &Rect) -> Option<Rect> {
        let (x, y) = (self.x.max(to.x), self.y.max(to.y));
        let (w, h) = ((self.x + self.w).min(to.x + to.w) - x, (self.y + self.h).min(to.y + to.h) - y);
        (w > 0.0 && h > 0.0).then_some(Rect { x, y, w, h })
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Display {
    pub id: u32,
    pub bounds: Rect,
    pub scale: f64,
}

pub fn displays() -> Vec<Display> {
    let (mut ids, mut count) = ([0u32; 32], 0u32);
    // SAFETY: the array has room for the 32 displays asked for.
    unsafe { CGGetActiveDisplayList(32, ids.as_mut_ptr(), &mut count) };
    ids[..count as usize].iter().map(|&id| {
        let b = CGDisplayBounds(id);
        let bounds = Rect { x: b.origin.x, y: b.origin.y, w: b.size.width, h: b.size.height };
        let pixels = CGDisplayMode::pixel_width(CGDisplayCopyDisplayMode(id).as_deref()) as f64;
        Display { id, bounds, scale: if pixels > 0.0 { pixels / bounds.w } else { 1.0 } }
    }).collect()
}

pub fn cursor() -> (f64, f64) {
    let p = CGEvent::location(CGEvent::new(None).as_deref());
    (p.x, p.y)
}

pub fn display_at(point: (f64, f64)) -> Res<Display> {
    let all = displays();
    all.iter().find(|d| d.bounds.contains(point)).or(all.first()).copied().ok_or("No display found".into())
}

pub fn allowed() -> bool {
    CGPreflightScreenCaptureAccess() || CGRequestScreenCaptureAccess()
}

fn filter(display: u32, hide: &[u32]) -> Res<SCContentFilter> {
    let content = SCShareableContent::get().map_err(err)?;
    let display = content.displays().into_iter().find(|d| d.display_id() == display).ok_or("Display not found")?;
    let windows: Vec<_> = content.windows().into_iter().filter(|w| hide.contains(&w.window_id())).collect();
    SCContentFilter::create().with_display(&display).with_excluding_windows(&windows.iter().collect::<Vec<_>>()).build().map_err(err)
}

fn config(width: f64, height: f64) -> Res<SCStreamConfiguration> {
    SCStreamConfiguration::new().with_width(width.round() as u32).with_height(height.round() as u32)
        .with_shows_cursor(false).with_pixel_format(PixelFormat::BGRA).with_color_space_name("kCGColorSpaceSRGB").map_err(err)
}

fn shoot(filter: &SCContentFilter, config: &SCStreamConfiguration) -> Res<RgbaImage> {
    let shot = SCScreenshotManager::capture_image(filter, config).map_err(err)?;
    RgbaImage::from_raw(shot.width() as u32, shot.height() as u32, shot.rgba_data().map_err(err)?).ok_or("Bad screenshot size".into())
}

/// `hide` lists window numbers left out of the picture: macOS 15 no longer honours content protection.
pub fn capture(display: &Display, hide: &[u32]) -> Res<RgbaImage> {
    let b = display.bounds;
    shoot(&filter(display.id, hide)?, &config(b.w * display.scale, b.h * display.scale)?)
}

pub fn capture_window(id: u32) -> Res<RgbaImage> {
    let content = SCShareableContent::get().map_err(err)?;
    let window = content.windows().into_iter().find(|w| w.window_id() == id).ok_or("Window not found")?;
    let filter = SCContentFilter::create().with_window(&window).build().map_err(err)?;
    let (f, scale) = (window.frame(), filter.point_pixel_scale() as f64);
    let config = config(f.size.width * scale, f.size.height * scale)?.with_ignores_shadows_single_window(true).map_err(err)?;
    shoot(&filter, &config)
}

pub struct Window {
    pub id: u32,
    pub pid: i32,
    pub title: String,
    pub app: String,
    pub frame: Rect,
}

/// Normal windows of other apps, front to back.
pub fn windows() -> Vec<Window> {
    let options = CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements;
    let Some(list) = CGWindowListCopyWindowInfo(options, 0) else { return vec![] };
    // SAFETY: the documented contents are an array of dictionaries with string keys, and CF arrays are NSArrays.
    let list: &NSArray<NSDictionary<NSString>> = unsafe { &*(&*list as *const _ as *const _) };
    let own = std::process::id() as i32;
    list.iter().filter_map(|info| {
        let get = |d: &NSDictionary<NSString>, k: &str| d.objectForKey(&NSString::from_str(k));
        let num = |d: &NSDictionary<NSString>, k: &str| get(d, k)?.downcast::<NSNumber>().ok().map(|n| n.doubleValue());
        let string = |k: &str| get(&info, k).and_then(|v| v.downcast::<NSString>().ok()).map(|s| s.to_string()).unwrap_or_default();
        let pid = num(&info, "kCGWindowOwnerPID")? as i32;
        if num(&info, "kCGWindowLayer")? != 0.0 || pid == own || num(&info, "kCGWindowAlpha")? == 0.0 {
            return None;
        }
        let bounds = get(&info, "kCGWindowBounds")?.downcast::<NSDictionary>().ok()?;
        // SAFETY: CGRectCreateDictionaryRepresentation always uses string keys.
        let bounds: &NSDictionary<NSString> = unsafe { &*(&*bounds as *const NSDictionary as *const _) };
        let frame = Rect { x: num(bounds, "X")?, y: num(bounds, "Y")?, w: num(bounds, "Width")?, h: num(bounds, "Height")? };
        Some(Window { id: num(&info, "kCGWindowNumber")? as u32, pid, title: string("kCGWindowName"), app: string("kCGWindowOwnerName"), frame })
    }).collect()
}

/// Outlines the overlay highlights under the pointer.
/// shortcut: whole windows only, add panels inside them through the Accessibility API if users miss them.
pub fn regions(windows: &[Window], display: &Rect) -> Value {
    windows.iter().take(20).filter_map(|w| {
        let r = w.frame.clip(display).filter(|r| r.w >= 40.0 && r.h >= 24.0)?;
        let title = if w.title.is_empty() { &w.app } else { &w.title };
        Some(json!({ "title": title, "x": r.x, "y": r.y, "width": r.w, "height": r.h, "children": [] }))
    }).collect()
}

/// Newest frame of one display, for live scrolling.
pub struct Live {
    stream: SCStream,
    latest: Arc<Mutex<Option<CVPixelBuffer>>>,
}

impl Live {
    pub fn start(display: &Display, hide: &[u32]) -> Res<Self> {
        let b = display.bounds;
        let config = config(b.w * display.scale, b.h * display.scale)?.with_fps(30).with_queue_depth(5);
        let latest = Arc::new(Mutex::new(None));
        let sink = latest.clone();
        let mut stream = SCStream::new(&filter(display.id, hide)?, &config).map_err(err)?;
        let keep = move |sample: CMSampleBuffer, _| {
            // Idle samples carry no picture: the last one is still what the screen shows.
            if let (Some(buffer), Ok(mut slot)) = (sample.pixel_buffer(), sink.lock()) {
                *slot = Some(buffer);
            }
        };
        stream.add_output_handler(keep, SCStreamOutputType::Screen).map_err(err)?;
        stream.start_capture().map_err(err)?;
        Ok(Self { stream, latest })
    }

    /// Width and height as little-endian u32, then RGBA pixels. Empty until the first frame.
    pub fn frame(&self) -> Res<Vec<u8>> {
        let Some(buffer) = self.latest.lock().map_err(err)?.clone() else { return Ok(vec![]) };
        let guard = buffer.lock(CVPixelBufferLockFlags::READ_ONLY).map_err(|e| format!("Frame lock failed: {e:?}"))?;
        let (w, h, stride) = (guard.width(), guard.height(), guard.bytes_per_row());
        // SAFETY: the buffer stays locked for reading while `guard` lives.
        let pixels = unsafe { guard.as_slice() }.ok_or("Frame has no pixels")?;
        let mut out = Vec::with_capacity(8 + w * h * 4);
        out.extend((w as u32).to_le_bytes());
        out.extend((h as u32).to_le_bytes());
        for row in pixels.chunks(stride).take(h) {
            out.extend(row[..w * 4].as_chunks::<4>().0.iter().flat_map(|p| [p[2], p[1], p[0], 255]));
        }
        Ok(out)
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        if let Err(e) = self.stream.stop_capture() {
            eprintln!("[snapjor] stop live stream: {e}");
        }
    }
}

/// Stream filter and size for a video of the whole display. `ended` runs when macOS stops it, not after `stop_capture`.
pub fn video_stream(display: &Display, hide: &[u32], microphone: bool, ended: impl Fn() + Send + Sync + 'static) -> Res<SCStream> {
    let b = display.bounds;
    // H.264 needs even sizes, and 4K keeps the encoder within its limits.
    let fit = (3840.0 / (b.w * display.scale)).min(2160.0 / (b.h * display.scale)).min(1.0) * display.scale;
    let even = |n: f64| (n * fit / 2.0).round() * 2.0;
    let config = config(even(b.w), even(b.h))?.with_shows_cursor(true).with_fps(30).with_captures_microphone(microphone).map_err(err)?;
    let events = StreamCallbacks::new().on_error(move |e| {
        eprintln!("[snapjor] macOS ended the recording: {e}");
        ended();
    });
    SCStream::new_with_delegate(&filter(display.id, hide)?, &config, events).map_err(err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_keeps_only_the_shared_area() {
        let screen = Rect { x: -100.0, y: 0.0, w: 100.0, h: 100.0 };
        let window = Rect { x: -20.0, y: 90.0, w: 200.0, h: 200.0 };
        assert_eq!(window.clip(&screen), Some(Rect { x: -20.0, y: 90.0, w: 20.0, h: 10.0 }));
        assert_eq!(Rect { x: 0.0, ..window }.clip(&screen), None);
        assert!(screen.contains((-100.0, 0.0)) && !screen.contains((0.0, 0.0)));
    }
}
