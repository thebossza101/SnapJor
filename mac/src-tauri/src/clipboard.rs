//! Pasteboard access. Call on the main thread.
use crate::store::{data_url, err, png_size, Res};
use objc2_app_kit::*;
use objc2_foundation::*;
use serde_json::{json, Value};
use std::path::Path;

const IMAGE_EXTENSIONS: [&str; 7] = ["png", "jpg", "jpeg", "webp", "bmp", "gif", "heic"];

pub fn write_png(png: &[u8]) -> Res<()> {
    let board = NSPasteboard::generalPasteboard();
    board.clearContents();
    let ok = board.setData_forType(Some(&NSData::with_bytes(png)), unsafe { NSPasteboardTypePNG });
    ok.then_some(()).ok_or("The clipboard refused the image".into())
}

pub fn write_text(text: &str) -> Res<()> {
    let board = NSPasteboard::generalPasteboard();
    board.clearContents();
    let ok = board.setString_forType(&NSString::from_str(text), unsafe { NSPasteboardTypeString });
    ok.then_some(()).ok_or("The clipboard refused the text".into())
}

/// Any picture macOS can decode (HEIC and TIFF included) as PNG.
pub fn to_png(bytes: &[u8]) -> Res<Vec<u8>> {
    if png_size(bytes).is_some() {
        return Ok(bytes.to_vec());
    }
    let rep = NSBitmapImageRep::imageRepWithData(&NSData::with_bytes(bytes)).ok_or("Not a readable image")?;
    let png = unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new()) };
    Ok(png.ok_or("Could not convert the image")?.to_vec())
}

fn found(bytes: &[u8]) -> Option<Value> {
    let png = to_png(bytes).ok()?;
    let (w, h) = png_size(&png)?;
    Some(json!({ "success": true, "dataUrl": data_url("image/png", &png), "width": w, "height": h }))
}

fn from_file(path: &Path) -> Option<Value> {
    let ext = path.extension()?.to_str()?.to_lowercase();
    IMAGE_EXTENSIONS.contains(&ext.as_str()).then(|| std::fs::read(path).ok()).flatten().and_then(|b| found(&b))
}

/// The first `data:image/` address in some HTML or text.
fn embedded(source: &str) -> Option<Value> {
    let url = &source[source.find("data:image/")?..];
    let url = &url[..url.find(['"', '\'', ' ', '>']).unwrap_or(url.len())];
    found(&crate::store::decode_data_url(url).ok()?)
}

pub fn read_image() -> Value {
    let board = NSPasteboard::generalPasteboard();
    let string = |kind: &NSPasteboardType| board.stringForType(kind).map(|s| s.to_string());
    // A copied file also carries its icon as a picture, so the file has to win.
    let file = || {
        let url = NSURL::URLWithString(&NSString::from_str(&string(unsafe { NSPasteboardTypeFileURL })?))?;
        from_file(Path::new(&url.path()?.to_string()))
    };
    let picture = || unsafe { [NSPasteboardTypePNG, NSPasteboardTypeTIFF] }.iter().find_map(|t| found(&board.dataForType(t)?.to_vec()));
    let html = || embedded(&string(unsafe { NSPasteboardTypeHTML })?);
    let plain = || {
        let text = string(unsafe { NSPasteboardTypeString })?;
        let text = text.trim().trim_matches(['"', '\'']);
        if text.starts_with("data:image/") { embedded(text) } else { from_file(Path::new(text)) }
    };
    file().or_else(picture).or_else(html).or_else(plain).unwrap_or(json!({ "success": false, "empty": true }))
}

pub fn copy_data_url(url: &str) -> Res<()> {
    write_png(&to_png(&crate::store::decode_data_url(url)?)?).map_err(err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_a_picture_inside_html_and_converts_other_formats() {
        let img = image::RgbaImage::from_pixel(3, 2, image::Rgba([1, 2, 3, 255]));
        let mut bmp = std::io::Cursor::new(vec![]);
        image::DynamicImage::from(img).to_rgb8().write_to(&mut bmp, image::ImageFormat::Bmp).unwrap();
        let html = format!("<p><img src='{}'></p>", data_url("image/bmp", bmp.get_ref()));
        let v = embedded(&html).unwrap();
        assert_eq!((&v["width"], &v["height"]), (&json!(3), &json!(2)));
        assert!(v["dataUrl"].as_str().unwrap().starts_with("data:image/png"));
        assert!(embedded("<img src='https://example.com/a.png'>").is_none());
        assert!(to_png(b"not an image").is_err());
    }
}
