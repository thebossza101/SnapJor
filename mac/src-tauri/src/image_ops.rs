//! Drawing for the MCP tools: redaction, annotations, note cards, crop and OCR.
use crate::store::{err, text, Res};
use image::{Rgba, RgbaImage};
use objc2::{rc::Retained, runtime::AnyObject, AnyThread};
use objc2_app_kit::*;
use objc2_core_graphics::CGContext;
use objc2_foundation::*;
use objc2_vision::*;
use serde_json::Value;
use std::path::Path;

type Rgb = (u8, u8, u8);
const RED: Rgb = (0xEF, 0x44, 0x44);
const MASK: Rgb = (0x0F, 0x17, 0x2A);
const WHITE: Rgb = (255, 255, 255);

fn hex(value: &Value, fallback: Rgb) -> Rgb {
    let parse = |s: &str| {
        let s = s.strip_prefix('#')?;
        let long = if s.len() == 3 { s.chars().flat_map(|c| [c, c]).collect() } else { s.to_owned() };
        let n = (long.len() == 6).then(|| u32::from_str_radix(&long, 16).ok())??;
        Some(((n >> 16) as u8, (n >> 8) as u8, n as u8))
    };
    value.as_str().and_then(parse).unwrap_or(fallback)
}

fn num(v: &Value, key: &str) -> Option<f64> {
    v[key].as_f64()
}

/// Coordinates are ratios when asked for, or when none of them is above 1.
fn normalized(v: &Value) -> bool {
    let given: Vec<f64> = ["x", "y", "width", "height", "x1", "y1", "x2", "y2"].iter().filter_map(|k| num(v, k)).collect();
    v["normalized"] == true || (!given.is_empty() && given.iter().all(|n| *n <= 1.0))
}

struct Scale {
    x: f64,
    y: f64,
}

impl Scale {
    fn of(v: &Value, img: &RgbaImage) -> Self {
        if normalized(v) { Self { x: img.width() as f64, y: img.height() as f64 } } else { Self { x: 1.0, y: 1.0 } }
    }
    fn rect(&self, v: &Value) -> Res<NSRect> {
        let get = |k: &str| num(v, k).ok_or_else(|| format!("Missing number: {k}"));
        Ok(rect(get("x")? * self.x, get("y")? * self.y, get("width")? * self.x, get("height")? * self.y))
    }
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}

/// Whole pixels covering the region, so no edge pixel of a secret stays visible.
fn pixels(v: &Value, img: &RgbaImage) -> Res<(u32, u32, u32, u32)> {
    let r = Scale::of(v, img).rect(v)?;
    let (w, h) = (img.width() as f64, img.height() as f64);
    let (x1, y1) = (r.origin.x.floor().clamp(0.0, w - 1.0), r.origin.y.floor().clamp(0.0, h - 1.0));
    let x2 = (r.origin.x + r.size.width).ceil().clamp(x1 + 1.0, w);
    let y2 = (r.origin.y + r.size.height).ceil().clamp(y1 + 1.0, h);
    Ok((x1 as u32, y1 as u32, (x2 - x1) as u32, (y2 - y1) as u32))
}

fn mask(img: &RgbaImage, v: &Value, default_block: u32) -> Res<RgbaImage> {
    let (x, y, w, h) = pixels(v, img)?;
    let mut out = img.clone();
    let mut fill = |x: u32, y: u32, w: u32, h: u32, c: Rgba<u8>| {
        for py in y..y + h {
            for px in x..x + w {
                out.put_pixel(px, py, c);
            }
        }
    };
    let mode = text(v, "mode");
    if mode != "pixelate" && mode != "blur" {
        let (r, g, b) = hex(&v["color"], MASK);
        fill(x, y, w, h, Rgba([r, g, b, 255]));
        return Ok(out);
    }
    let block = v["strength"].as_u64().map(|s| s.clamp(4, 60) as u32).unwrap_or(default_block);
    for by in (y..y + h).step_by(block as usize) {
        for bx in (x..x + w).step_by(block as usize) {
            let (bw, bh) = (block.min(x + w - bx), block.min(y + h - by));
            let mut sum = [0u64; 3];
            for (px, py) in (by..by + bh).flat_map(|py| (bx..bx + bw).map(move |px| (px, py))) {
                (0..3).for_each(|i| sum[i] += img.get_pixel(px, py)[i] as u64);
            }
            let avg = sum.map(|s| (s / (bw * bh) as u64) as u8);
            fill(bx, by, bw, bh, Rgba([avg[0], avg[1], avg[2], 255]));
        }
    }
    Ok(out)
}

fn color(c: Rgb, alpha: f64) -> Retained<NSColor> {
    let f = |n: u8| n as f64 / 255.0;
    NSColor::colorWithDeviceRed_green_blue_alpha(f(c.0), f(c.1), f(c.2), alpha)
}

/// Run `draw` over the image with a top-left origin, as in the tool's coordinates.
fn paint(img: &RgbaImage, draw: impl FnOnce() -> Res<()>) -> Res<RgbaImage> {
    let (w, h) = (img.width() as usize, img.height() as usize);
    let rep = unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(), std::ptr::null_mut(), w as isize, h as isize, 8, 4, true, false,
            NSDeviceRGBColorSpace, (w * 4) as isize, 32,
        )
    }
    .ok_or("Could not create a drawing surface")?;
    let len = w * h * 4;
    // SAFETY: the bitmap was created above with exactly w * 4 bytes per row and h rows.
    let data = unsafe { std::slice::from_raw_parts_mut(rep.bitmapData(), len) };
    let scaled = |p: &[u8]| [0, 1, 2].map(|i| (p[i] as u16 * p[3] as u16 / 255) as u8);
    for (dst, src) in data.as_chunks_mut::<4>().0.iter_mut().zip(img.as_raw().as_chunks::<4>().0) {
        dst[..3].copy_from_slice(&scaled(src));
        dst[3] = src[3];
    }
    let base = NSGraphicsContext::graphicsContextWithBitmapImageRep(&rep).ok_or("Could not create a drawing context")?;
    let cg = base.CGContext();
    CGContext::translate_ctm(Some(&cg), 0.0, h as f64);
    CGContext::scale_ctm(Some(&cg), 1.0, -1.0);
    let context = NSGraphicsContext::graphicsContextWithCGContext_flipped(&cg, true);
    NSGraphicsContext::saveGraphicsState_class();
    NSGraphicsContext::setCurrentContext(Some(&context));
    let result = draw();
    context.flushGraphics();
    NSGraphicsContext::restoreGraphicsState_class();
    result?;
    // SAFETY: same buffer as above; drawing has finished.
    let data = unsafe { std::slice::from_raw_parts(rep.bitmapData(), len) };
    let plain = |p: &[u8]| match p[3] {
        0 => [0, 0, 0, 0],
        a => [0, 1, 2, 3].map(|i| if i == 3 { a } else { (p[i] as u16 * 255 / a as u16).min(255) as u8 }),
    };
    RgbaImage::from_raw(w as u32, h as u32, data.as_chunks::<4>().0.iter().flat_map(|p| plain(p)).collect()).ok_or("Bad drawing size".into())
}

struct Text {
    string: Retained<NSAttributedString>,
}

impl Text {
    fn new(s: &str, size: f64, bold: bool, c: Rgb, centered: bool) -> Self {
        let font = if bold { NSFont::boldSystemFontOfSize(size) } else { NSFont::systemFontOfSize(size) };
        let style = NSMutableParagraphStyle::new();
        style.setAlignment(if centered { NSTextAlignment::Center } else { NSTextAlignment::Left });
        let color = color(c, 1.0);
        let keys = unsafe { [NSFontAttributeName, NSForegroundColorAttributeName, NSParagraphStyleAttributeName] };
        let values: [&AnyObject; 3] = [font.as_ref(), color.as_ref(), style.as_ref()];
        let attrs = NSDictionary::from_slices(&keys, &values);
        let string = unsafe { NSAttributedString::initWithString_attributes(NSAttributedString::alloc(), &NSString::from_str(s), Some(&attrs)) };
        Self { string }
    }
    fn size(&self, width: f64) -> NSSize {
        let options = NSStringDrawingOptions::UsesLineFragmentOrigin;
        let r = self.string.boundingRectWithSize_options_context(NSSize::new(width, 1e6), options, None);
        NSSize::new(r.size.width.ceil(), r.size.height.ceil())
    }
    fn draw(&self, r: NSRect) {
        self.string.drawWithRect_options_context(r, NSStringDrawingOptions::UsesLineFragmentOrigin, None);
    }
    fn draw_middle(&self, r: NSRect) {
        let h = self.size(r.size.width).height;
        self.draw(rect(r.origin.x, r.origin.y + (r.size.height - h) / 2.0, r.size.width, h));
    }
}

fn fill_rect(r: NSRect, c: Rgb, alpha: f64) {
    color(c, alpha).setFill();
    NSBezierPath::bezierPathWithRect(r).fill();
}

fn fill_oval(r: NSRect, c: Rgb, alpha: f64) {
    color(c, alpha).setFill();
    NSBezierPath::bezierPathWithOvalInRect(r).fill();
}

fn polygon(points: &[(f64, f64)], c: Rgb) {
    let path = NSBezierPath::bezierPath();
    path.moveToPoint(NSPoint::new(points[0].0, points[0].1));
    points[1..].iter().for_each(|p| path.lineToPoint(NSPoint::new(p.0, p.1)));
    path.closePath();
    color(c, 1.0).setFill();
    path.fill();
}

fn stroke(path: &NSBezierPath, c: Rgb, width: f64) {
    path.setLineWidth(width);
    color(c, 1.0).setStroke();
    path.stroke();
}

fn draw_shape(a: &Value, s: &Scale, kind: &str) -> Res<()> {
    let (r, c) = (s.rect(a)?, hex(&a["color"], RED));
    let oval = kind == "ellipse";
    if a["fillColor"].is_string() {
        let fill = hex(&a["fillColor"], RED);
        if oval { fill_oval(r, fill, 60.0 / 255.0) } else { fill_rect(r, fill, 60.0 / 255.0) }
    }
    let path = if oval { NSBezierPath::bezierPathWithOvalInRect(r) } else { NSBezierPath::bezierPathWithRect(r) };
    stroke(&path, c, num(a, "strokeWidth").unwrap_or(4.0));
    if !oval && !text(a, "label").is_empty() {
        let label = Text::new(text(a, "label"), 15.0, true, WHITE, false);
        let size = label.size(1e6);
        let y = (r.origin.y - size.height - 8.0).max(2.0);
        fill_rect(rect(r.origin.x, y, size.width + 14.0, size.height + 6.0), c, 1.0);
        label.draw(rect(r.origin.x + 7.0, y + 3.0, size.width, size.height));
    }
    Ok(())
}

fn draw_arrow(a: &Value, s: &Scale) -> Res<()> {
    let get = |k: &str| num(a, k).ok_or_else(|| format!("Missing number: {k}"));
    let (x1, y1, x2, y2) = (get("x1")? * s.x, get("y1")? * s.y, get("x2")? * s.x, get("y2")? * s.y);
    let (width, c) = (num(a, "strokeWidth").unwrap_or(4.0), hex(&a["color"], RED));
    let (angle, head) = ((y2 - y1).atan2(x2 - x1), (width * 3.8).max(14.0));
    let at = |len: f64, turn: f64| (x2 - len * (angle + turn).cos(), y2 - len * (angle + turn).sin());
    let end = at(head * 0.65, 0.0);
    let path = NSBezierPath::bezierPath();
    path.moveToPoint(NSPoint::new(x1, y1));
    path.lineToPoint(NSPoint::new(end.0, end.1));
    stroke(&path, c, width);
    let spread = std::f64::consts::PI / 6.5;
    polygon(&[(x2, y2), at(head, -spread), at(head, spread)], c);
    Ok(())
}

fn draw_step(a: &Value, s: &Scale) -> Res<()> {
    let (x, y) = (num(a, "x").ok_or("Missing number: x")? * s.x, num(a, "y").ok_or("Missing number: y")? * s.y);
    let r = num(a, "radius").unwrap_or(18.0);
    let circle = |r: f64| rect(x - r, y - r, r * 2.0, r * 2.0);
    fill_oval(circle(r + 2.5), WHITE, 1.0);
    fill_oval(circle(r), hex(&a["color"], RED), 1.0);
    let n = a["number"].as_u64().unwrap_or(1).to_string();
    Text::new(&n, (r * 0.95).max(10.0), true, WHITE, true).draw_middle(circle(r));
    Ok(())
}

fn draw_callout(a: &Value, s: &Scale) -> Res<()> {
    let (x, y) = (num(a, "x").ok_or("Missing number: x")? * s.x, num(a, "y").ok_or("Missing number: y")? * s.y);
    let r = rect(x, y, num(a, "width").map_or(190.0, |w| w * s.x), num(a, "height").map_or(46.0, |h| h * s.y));
    let c = hex(&a["color"], RED);
    if let (Some(tx), Some(ty)) = (num(a, "tailX"), num(a, "tailY")) {
        let (tx, ty) = (tx * s.x, ty * s.y);
        let (cx, cy) = (x + r.size.width / 2.0, y + r.size.height / 2.0);
        let side = (ty - cy).atan2(tx - cx) + std::f64::consts::FRAC_PI_2;
        let (dx, dy) = (9.0 * side.cos(), 9.0 * side.sin());
        polygon(&[(tx, ty), (cx + dx, cy + dy), (cx - dx, cy - dy)], c);
    }
    fill_rect(r, c, 1.0);
    stroke(&NSBezierPath::bezierPathWithRect(r), WHITE, 2.0);
    let label = if text(a, "text").is_empty() { "Note" } else { text(a, "text") };
    let inner = rect(x + 6.0, y + 4.0, r.size.width - 12.0, r.size.height - 8.0);
    Text::new(label, num(a, "fontSize").unwrap_or(13.0) * 4.0 / 3.0, true, WHITE, true).draw_middle(inner);
    Ok(())
}

fn draw_text(a: &Value, s: &Scale) -> Res<()> {
    let (x, y) = (num(a, "x").ok_or("Missing number: x")? * s.x, num(a, "y").ok_or("Missing number: y")? * s.y);
    let label = Text::new(text(a, "text"), num(a, "fontSize").unwrap_or(16.0) * 4.0 / 3.0, true, hex(&a["color"], RED), false);
    let size = label.size(1e6);
    if a["bgColor"].is_string() {
        fill_rect(rect(x - 6.0, y - 4.0, size.width + 12.0, size.height + 8.0), hex(&a["bgColor"], WHITE), 235.0 / 255.0);
    }
    label.draw(rect(x, y, size.width, size.height));
    Ok(())
}

fn items<'a>(list: &'a Value, what: &str) -> Res<&'a Vec<Value>> {
    list.as_array().filter(|l| !l.is_empty()).ok_or_else(|| format!("At least one {what} is required."))
}

pub fn redact(img: &RgbaImage, regions: &Value) -> Res<RgbaImage> {
    items(regions, "redaction region")?.iter().try_fold(img.clone(), |img, r| {
        let out = mask(&img, r, if text(r, "mode") == "blur" { 18 } else { 14 })?;
        if text(r, "label").is_empty() || ["pixelate", "blur"].contains(&text(r, "mode")) {
            return Ok(out);
        }
        let (x, y, w, h) = pixels(r, &img)?;
        let area = rect(x as f64, y as f64, w as f64, h as f64);
        let size = (h as f64 * 0.42).clamp(9.0, 16.0) * 4.0 / 3.0;
        paint(&out, || {
            Text::new(text(r, "label"), size, true, (248, 250, 252), true).draw_middle(area);
            Ok(())
        })
    })
}

pub fn annotate(img: &RgbaImage, annotations: &Value) -> Res<RgbaImage> {
    items(annotations, "annotation")?.iter().try_fold(img.clone(), |img, a| {
        let (s, kind) = (Scale::of(a, &img), text(a, "type"));
        match kind {
            "redact" => mask(&img, a, 14),
            // The schema offers "blur" as a type of its own, so it must not become a solid box.
            "blur" if a["mode"].is_null() => {
                let mut region = a.as_object().cloned().unwrap_or_default();
                region.insert("mode".into(), "blur".into());
                mask(&img, &Value::Object(region), 14)
            }
            "blur" => mask(&img, a, 14),
            "rect" | "ellipse" => paint(&img, || draw_shape(a, &s, kind)),
            "highlight" => paint(&img, || {
                let alpha = num(a, "opacity").unwrap_or(96.0 / 255.0).clamp(0.08, 0.86);
                fill_rect(s.rect(a)?, hex(&a["color"], (0xFA, 0xCC, 0x15)), alpha);
                Ok(())
            }),
            "arrow" => paint(&img, || draw_arrow(a, &s)),
            "step" => paint(&img, || draw_step(a, &s)),
            "callout" => paint(&img, || draw_callout(a, &s)),
            "text" => paint(&img, || draw_text(a, &s)),
            _ => Err(format!("Unknown annotation type: {kind}")),
        }
    })
}

pub fn crop(img: &RgbaImage, area: &Value) -> Res<RgbaImage> {
    let (x, y, w, h) = pixels(area, img)?;
    Ok(image::imageops::crop_imm(img, x, y, w, h).to_image())
}

fn theme(name: &str) -> [Rgb; 5] {
    let hexes = match name {
        "amber" => [0xD97706, 0xFFFBEB, 0xFEF3C7, 0xFCD34D, 0x92400E],
        "green" => [0x059669, 0xFFFFFF, 0xECFDF5, 0xA7F3D0, 0x065F46],
        "rose" => [0xE11D48, 0xFFFFFF, 0xFFF1F2, 0xFECDD3, 0x881337],
        "slate" => [0x334155, 0xFFFFFF, 0xF1F5F9, 0xCBD5E1, 0x0F172A],
        _ => [0x0066FF, 0xFFFFFF, 0xEFF6FF, 0xBFDBFE, 0x1E3A8A],
    };
    hexes.map(|n: u32| ((n >> 16) as u8, (n >> 8) as u8, n as u8))
}

/// Drawn at twice the returned size so the floating card is sharp on Retina displays.
pub fn note_card(args: &Value) -> Res<(RgbaImage, u32, u32)> {
    const SCALE: f64 = 2.0;
    const PAD: f64 = 20.0;
    const HEADER: f64 = 54.0;
    let lines: Vec<&str> = items(&args["items"], "item")?.iter().filter_map(|i| i.as_str()).collect();
    let width = num(args, "width").unwrap_or(420.0).clamp(300.0, 720.0).round();
    let inner = width - PAD * 2.0;
    let footer = args["footer"].as_str().unwrap_or("SnapJor AI Note • Scroll to zoom • Esc to close");
    let [accent, bg, header_bg, border, title_color] = theme(text(args, "theme"));
    let body: Vec<(Text, f64)> = lines.iter().map(|l| {
        let t = Text::new(l, 14.0, false, (0x1E, 0x29, 0x3B), false);
        let h = t.size(inner - 16.0).height.max(16.0) + 10.0;
        (t, h)
    }).collect();
    let height = (HEADER + 14.0 + body.iter().map(|b| b.1).sum::<f64>() + if footer.is_empty() { 14.0 } else { 44.0 }).max(140.0).round();
    let blank = RgbaImage::new((width * SCALE) as u32, (height * SCALE) as u32);
    let img = paint(&blank, || {
        let scale = NSAffineTransform::transform();
        scale.scaleBy(SCALE);
        scale.concat();
        fill_rect(rect(0.0, 0.0, width, height), bg, 1.0);
        fill_rect(rect(0.0, 0.0, width, HEADER), header_bg, 1.0);
        fill_rect(rect(0.0, 0.0, width, 5.0), accent, 1.0);
        stroke(&NSBezierPath::bezierPathWithRect(rect(1.0, 1.0, width - 2.0, height - 2.0)), border, 2.0);
        Text::new(text(args, "title"), 17.0, true, title_color, false).draw_middle(rect(PAD, 6.0, inner, HEADER - 8.0));
        let mut y = HEADER + 12.0;
        for (line, h) in &body {
            fill_oval(rect(PAD + 2.0, y + 6.0, 6.0, 6.0), accent, 1.0);
            line.draw(rect(PAD + 16.0, y, inner - 16.0, *h));
            y += h;
        }
        if !footer.is_empty() {
            fill_rect(rect(PAD, height - 30.0, inner, 1.0), (0xE2, 0xE8, 0xF0), 1.0);
            Text::new(footer, 11.0, false, (0x64, 0x74, 0x8B), false).draw(rect(PAD, height - 23.0, inner, 18.0));
        }
        Ok(())
    })?;
    Ok((img, width as u32, height as u32))
}

pub fn open(path: &Path) -> Res<RgbaImage> {
    Ok(decode(&std::fs::read(path).map_err(err)?)?.to_rgba8())
}

/// Without the default 512 MB limit, which long scrolling captures exceed, and turned the way the camera held it.
pub fn decode(bytes: &[u8]) -> Res<image::DynamicImage> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().map_err(err)?;
    reader.no_limits();
    let mut decoder = reader.into_decoder().map_err(err)?;
    let orientation = image::ImageDecoder::orientation(&mut decoder).map_err(err)?;
    let mut img = image::DynamicImage::from_decoder(decoder).map_err(err)?;
    img.apply_orientation(orientation);
    Ok(img)
}

pub fn encode_png(img: &RgbaImage) -> Res<Vec<u8>> {
    let mut out = std::io::Cursor::new(vec![]);
    img.write_to(&mut out, image::ImageFormat::Png).map_err(err)?;
    Ok(out.into_inner())
}

/// Offline text recognition with Apple Vision (Thai and English).
pub fn ocr(png: &[u8]) -> Res<String> {
    let request = VNRecognizeTextRequest::new();
    request.setRecognitionLevel(VNRequestTextRecognitionLevel::Accurate);
    request.setRecognitionLanguages(&NSArray::from_retained_slice(&["th-TH", "en-US"].map(NSString::from_str)));
    let data = NSData::with_bytes(png);
    let handler = VNImageRequestHandler::initWithData_options(VNImageRequestHandler::alloc(), &data, &NSDictionary::new());
    let as_request: Retained<VNRequest> = Retained::into_super(Retained::into_super(request.clone()));
    handler.performRequests_error(&NSArray::from_retained_slice(&[as_request])).map_err(|e| e.localizedDescription().to_string())?;
    let line = |o: Retained<VNRecognizedTextObservation>| o.topCandidates(1).firstObject().map(|t| t.string().to_string());
    Ok(request.results().into_iter().flatten().filter_map(line).collect::<Vec<_>>().join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn noise() -> RgbaImage {
        RgbaImage::from_fn(200, 100, |x, y| if (x + y) % 2 == 0 { Rgba([0, 0, 0, 255]) } else { Rgba([255, 255, 255, 255]) })
    }

    #[test]
    fn every_redaction_mode_destroys_the_pixels_under_it_and_only_those() {
        for mode in ["solid", "pixelate", "blur"] {
            for region in [json!({"x": 10.4, "y": 10.4, "width": 50.2, "height": 30.2, "mode": mode}), json!({"x": 0.05, "y": 0.1, "width": 0.25, "height": 0.3, "mode": mode})] {
                let (src, out) = (noise(), redact(&noise(), &json!([region])).unwrap());
                let checker = (12..58).any(|x| out.get_pixel(x, 20) != out.get_pixel(12, 20) && [0, 255].contains(&out.get_pixel(x, 20)[0]));
                assert!(!checker, "{mode} left source pixels");
                assert_eq!(out.get_pixel(120, 80), src.get_pixel(120, 80));
            }
        }
    }

    #[test]
    fn blur_annotation_is_not_a_solid_box_and_bad_input_fails() {
        let out = annotate(&noise(), &json!([{"type": "blur", "x": 10, "y": 10, "width": 40, "height": 40}])).unwrap();
        assert!((100..155).contains(&out.get_pixel(20, 20)[0]));
        assert!(annotate(&noise(), &json!([])).is_err());
        assert!(annotate(&noise(), &json!([{"type": "rect", "x": 1}])).is_err());
        assert!(redact(&noise(), &json!([{"x": 1}])).is_err());
    }

    #[test]
    fn crop_stays_inside_the_image() {
        let out = crop(&noise(), &json!({"x": 150, "y": 50, "width": 500, "height": 500})).unwrap();
        assert_eq!(out.dimensions(), (50, 50));
    }

    #[test]
    fn drawing_keeps_orientation_and_ocr_reads_it_back() {
        let white = RgbaImage::from_pixel(900, 400, Rgba([255, 255, 255, 255]));
        let out = annotate(&white, &json!([
            {"type": "rect", "x": 20, "y": 60, "width": 300, "height": 80, "label": "ช่องค้นหา"},
            {"type": "arrow", "x1": 600, "y1": 300, "x2": 340, "y2": 110},
            {"type": "step", "x": 700, "y": 60, "number": 2},
            {"type": "callout", "x": 560, "y": 300, "width": 260, "height": 60, "text": "กดปุ่มนี้"},
            {"type": "text", "x": 30, "y": 250, "text": "Invoice total 1234", "color": "#111111", "fontSize": 24}
        ])).unwrap();
        assert_eq!(out.get_pixel(20, 100)[2], 0x44);
        assert_eq!(out.get_pixel(20, 300), &Rgba([255, 255, 255, 255]));
        let (card, w, h) = note_card(&json!({"title": "เช็กลิสต์", "items": ["ตรวจใบเสนอราคา", "Send invoice"], "theme": "amber"})).unwrap();
        assert_eq!(card.dimensions(), (w * 2, h * 2));
        if let Ok(dir) = std::env::var("SNAPJOR_TEST_OUT") {
            out.save(format!("{dir}/annotated.png")).unwrap();
            card.save(format!("{dir}/card.png")).unwrap();
        }
        let read = ocr(&encode_png(&out).unwrap()).unwrap();
        assert!(read.contains("1234"), "{read}");
    }
}
