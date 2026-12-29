//! Phone Sync: a page on the local network that sends pictures from a phone.
use crate::app::{self, lock, send, App, Core};
use crate::store::{data_url, decode_data_url, err, now_ms, text, Res, Store};
use crate::web::{self, header, Reply};
use crate::{clipboard, macos::on_main};
use serde_json::{json, Value};
use std::net::Ipv4Addr;
use std::process::Command;
use std::sync::{Arc, Mutex};
use tauri::Manager;
use tiny_http::{Method, Request, Server};

const FILE: &str = "phone_sync_config.json";
const LIMIT: usize = 25 * 1024 * 1024;
const PAGE: &str = include_str!("phone.html");
const DENIED: &str = "<html><meta charset=\"utf-8\"><body style=\"font-family:sans-serif;background:#0b1120;color:#f8fafc;display:flex;align-items:center;justify-content:center;height:100vh;text-align:center;padding:20px;\"><div><h2>🔒 รหัสเชื่อมต่อไม่ถูกต้องหรือหมดอายุ</h2><p style=\"color:#94a3b8;\">กรุณาสแกน QR Code ใหม่จากหน้าต่าง 📱 Phone Sync ใน SnapJor บนคอมพิวเตอร์</p></div></body></html>";

#[derive(Default)]
struct Running {
    server: Option<Arc<Server>>,
    port: u16,
    received: u64,
    last: Option<i64>,
}

pub struct Phone(Mutex<Running>);

fn new_token() -> Res<String> {
    Ok(web::hex(&web::token()?[..4]).to_uppercase())
}

fn config(store: &Store) -> Value {
    let saved = store.config(FILE, json!({}));
    let flag = |k: &str, d: bool| saved[k].as_bool().unwrap_or(d);
    json!({
        "autoStart": flag("autoStart", false), "autoCopy": flag("autoCopy", true), "autoFocus": flag("autoFocus", true),
        "port": saved["port"].as_u64().filter(|p| (1025..=65525).contains(p)).unwrap_or(47890),
        "preferredIp": text(&saved, "preferredIp"), "token": text(&saved, "token")
    })
}

/// Private IPv4 addresses, Wi-Fi and Ethernet before virtual networks.
fn addresses() -> Vec<Value> {
    let out = Command::new("/sbin/ifconfig").arg("-u").output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    parse_addresses(&out)
}

fn parse_addresses(ifconfig: &str) -> Vec<Value> {
    let mut name = "";
    let mut found: Vec<(bool, Value)> = vec![];
    for line in ifconfig.lines() {
        if !line.starts_with(char::is_whitespace) {
            name = line.split(':').next().unwrap_or_default();
        } else if let Some(ip) = line.trim().strip_prefix("inet ").and_then(|l| l.split(' ').next()?.parse::<Ipv4Addr>().ok()).filter(Ipv4Addr::is_private) {
            let virtual_ = !name.starts_with("en");
            found.push((virtual_, json!({ "name": name, "ip": ip.to_string(), "isVirtual": virtual_ })));
        }
    }
    found.sort_by_key(|f| f.0);
    found.into_iter().map(|f| f.1).collect()
}

impl Phone {
    pub fn new(store: &Store) -> Self {
        Self(Mutex::new(Running { port: config(store)["port"].as_u64().unwrap_or(47890) as u16, ..Default::default() }))
    }

    pub fn status(&self, store: &Store) -> Res<Value> {
        let mut cfg = config(store);
        if text(&cfg, "token").is_empty() {
            cfg["token"] = json!(new_token()?);
            store.save_config(FILE, &cfg)?;
        }
        let (all, run) = (addresses(), lock(&self.0));
        let ip = all.iter().find(|a| a["ip"] == cfg["preferredIp"]).or(all.first()).map_or("127.0.0.1", |a| text(a, "ip"));
        let (base, token) = (format!("http://{ip}:{}", run.port), text(&cfg, "token"));
        let url = format!("{base}/?token={token}");
        let qr = qrcode::QrCode::new(&url).map_err(err)?.render::<qrcode::render::svg::Color>().min_dimensions(210, 210).build();
        Ok(json!({
            "running": run.server.is_some(), "ip": ip, "port": run.port, "token": token, "addresses": all, "webUrl": url,
            "uploadUrl": format!("{base}/upload?token={token}"), "receivedCount": run.received, "lastReceivedAt": run.last,
            "config": cfg, "qrSvg": qr.trim_start_matches("<?xml version=\"1.0\" standalone=\"yes\"?>")
        }))
    }

    pub fn update(&self, store: &Store, patch: &Value) -> Res<()> {
        let mut cfg = config(store);
        for (key, value) in patch.as_object().into_iter().flatten().filter(|(k, _)| cfg.get(k.as_str()).is_some()).collect::<Vec<_>>() {
            cfg[key.as_str()] = value.clone();
        }
        store.save_config(FILE, &cfg)
    }

    pub fn new_token(&self, store: &Store) -> Res<()> {
        self.update(store, &json!({ "token": new_token()? }))
    }

    pub fn start(&self, app: &App) -> Res<()> {
        let store = &app.state::<Core>().store;
        self.status(store)?; // makes the first token
        let mut run = lock(&self.0);
        if run.server.is_some() {
            return Ok(());
        }
        let first = config(store)["port"].as_u64().unwrap_or(47890) as u16;
        let (port, server) = (first..=first + 10).find_map(|p| Some((p, Server::http(("0.0.0.0", p)).ok()?))).ok_or("No free port for Phone Sync")?;
        let server = Arc::new(server);
        (run.port, run.server) = (port, Some(server.clone()));
        let app = app.clone();
        web::serve(server, move |request| {
            let core = app.state::<Core>();
            answer(request, text(&config(&core.store), "token"), |picture| receive(&app, picture))
        });
        Ok(())
    }

    pub fn stop(&self) {
        if let Some(server) = lock(&self.0).server.take() {
            web::stop(&server);
        }
    }

    pub fn running(&self) -> bool {
        lock(&self.0).server.is_some()
    }
}

pub fn auto_start(app: &App) {
    let core = app.state::<Core>();
    if config(&core.store)["autoStart"] == true {
        app::log("Phone Sync", core.phone.start(app));
    }
}

struct Picture {
    bytes: Vec<u8>,
    name: String,
    from: String,
}

fn receive(app: &App, picture: Picture) -> Res<()> {
    let core = app.state::<Core>();
    let cfg = config(&core.store);
    let copy = cfg["autoCopy"] == true;
    let png = on_main(app, move || {
        let png = clipboard::to_png(&picture.bytes)?;
        if copy {
            app::log("Phone Sync clipboard", clipboard::write_png(&png));
        }
        Ok::<_, String>(png)
    })??;
    {
        let mut run = lock(&core.phone.0);
        (run.received, run.last) = (run.received + 1, Some(now_ms()));
    }
    if cfg["autoFocus"] == true {
        app::show_main(app)?;
    }
    send(app, "main", "phone-sync-image", json!({ "dataUrl": data_url("image/png", &png), "filename": picture.name, "sourceIp": picture.from, "autoCopied": copy }));
    Ok(())
}

fn percent_decode(s: &str) -> String {
    reqwest::Url::parse(&format!("x:?v={}", s.replace('+', "%2B"))).ok().and_then(|u| Some(u.query_pairs().next()?.1.into_owned())).unwrap_or_default()
}

fn is_image(b: &[u8]) -> bool {
    let heic = b.len() > 12 && &b[4..8] == b"ftyp" && [b"heic", b"heix", b"mif1"].iter().any(|k| &b[8..12] == *k);
    heic || image::guess_format(b).is_ok()
}

fn split<'a>(body: &'a [u8], by: &[u8]) -> Vec<&'a [u8]> {
    let (mut parts, mut start, mut at) = (vec![], 0, 0);
    while at + by.len() <= body.len() {
        if &body[at..at + by.len()] == by {
            parts.push(&body[start..at]);
            (at, start) = (at + by.len(), at + by.len());
        } else {
            at += 1;
        }
    }
    parts.push(&body[start..]);
    parts
}

fn multipart(body: &[u8], kind: &str) -> Vec<(Vec<u8>, Option<String>)> {
    let Some(boundary) = kind.split("boundary=").nth(1).map(|b| b.split(';').next().unwrap_or(b).trim().trim_matches('"')).filter(|b| !b.is_empty()) else { return vec![] };
    split(body, format!("--{boundary}").as_bytes()).into_iter().filter_map(|part| {
        let end = part.windows(4).position(|w| w == b"\r\n\r\n")?;
        let head = String::from_utf8_lossy(&part[..end]);
        let name = head.split("filename=\"").nth(1).and_then(|n| n.split('"').next()).map(str::to_owned);
        let data = &part[end + 4..];
        Some((data.strip_suffix(b"\r\n").unwrap_or(data).to_vec(), name))
    }).filter(|(b, _)| is_image(b)).collect()
}

/// Pictures in a body sent as a file, a form, JSON or base64 text.
fn pictures(body: Vec<u8>, kind: &str) -> Vec<(Vec<u8>, Option<String>)> {
    let base64 = |s: &str| {
        let url = if s.starts_with("data:") { s.to_owned() } else { format!("data:image/png;base64,{}", s.split_whitespace().collect::<String>()) };
        decode_data_url(&url).ok().filter(|b| is_image(b))
    };
    let lower = kind.to_lowercase();
    if lower.contains("multipart/form-data") {
        return multipart(&body, kind);
    }
    if lower.contains("application/json") {
        let v: Value = serde_json::from_slice(&body).unwrap_or_default();
        let source = ["image", "dataUrl", "base64"].iter().map(|k| text(&v, k)).find(|s| !s.is_empty()).unwrap_or_default();
        return base64(source).map(|b| (b, v["filename"].as_str().map(str::to_owned))).into_iter().collect();
    }
    if is_image(&body) {
        return vec![(body, None)];
    }
    std::str::from_utf8(&body).ok().and_then(|s| base64(s.trim())).map(|b| (b, None)).into_iter().collect()
}

fn answer(request: &mut Request, token: &str, receive: impl Fn(Picture) -> Res<()>) -> Reply {
    let no = |status: u16, error: &str| Reply::json(status, json!({ "ok": false, "error": error }));
    let Ok(url) = reqwest::Url::parse(&format!("http://phone{}", request.url())) else { return no(400, "Bad URL") };
    let given = url.query_pairs().find(|(k, _)| k == "token").map(|(_, v)| v.into_owned()).unwrap_or_default();
    let bearer = header(request, "Authorization").trim_start_matches("Bearer ").trim();
    let allowed = !token.is_empty() && [given.trim(), header(request, "X-SnapJor-Token").trim(), bearer].contains(&token);
    let post = *request.method() == Method::Post;
    match (post, url.path()) {
        (false, "/ping") => Reply::json(200, json!({ "ok": true, "app": "SnapJor", "running": true })),
        (false, "/" | "/index.html") if allowed => Reply { status: 200, kind: "text/html; charset=utf-8", body: PAGE.replace("{{TOKEN}}", token) },
        (false, "/" | "/index.html") => Reply { status: 403, kind: "text/html; charset=utf-8", body: DENIED.into() },
        (true, "/upload") if !allowed => no(403, "Invalid or missing token"),
        (true, "/upload") => {
            let (kind, name) = (header(request, "Content-Type").to_owned(), percent_decode(header(request, "X-SnapJor-Filename")));
            let from = request.remote_addr().map(|a| a.ip().to_string()).unwrap_or_default();
            let body = match web::body(request, LIMIT) {
                Ok(Some(body)) => body,
                Ok(None) => return no(413, "Image too large (max 25 MB)"),
                Err(e) => return no(400, &e),
            };
            let found = pictures(body, &kind);
            if found.is_empty() {
                return no(400, "No valid image found (supported: PNG, JPG, WEBP, HEIC)");
            }
            let count = found.len();
            let fallback = if name.is_empty() { format!("phone_{}.png", now_ms()) } else { name };
            let sent = found.into_iter().try_for_each(|(bytes, name)| receive(Picture { bytes, name: name.unwrap_or(fallback.clone()), from: from.clone() }));
            match sent {
                Ok(()) => Reply::json(200, json!({ "ok": true, "received": count })),
                Err(e) => no(500, &e),
            }
        }
        _ => no(404, "Not found"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png() -> Vec<u8> {
        crate::image_ops::encode_png(&image::RgbaImage::new(4, 4)).unwrap()
    }

    #[test]
    fn addresses_put_real_networks_first_and_drop_public_ones() {
        let found = parse_addresses("lo0: flags\n\tinet 127.0.0.1 netmask\nutun3: flags\n\tinet 10.8.0.2 --> 10.8.0.1\nen0: flags\n\tinet6 fe80::1\n\tinet 192.168.1.5 netmask\nen5: flags\n\tinet 8.8.8.8 netmask\n");
        assert_eq!(found.iter().map(|a| text(a, "ip")).collect::<Vec<_>>(), ["192.168.1.5", "10.8.0.2"]);
    }

    #[test]
    fn finds_pictures_in_every_supported_body() {
        let url = data_url("image/png", &png());
        assert_eq!(pictures(png(), "image/png").len(), 1);
        assert_eq!(pictures(url.split_once(',').unwrap().1.into(), "text/plain").len(), 1);
        assert_eq!(pictures(json!({ "image": url, "filename": "a.png" }).to_string().into(), "application/json")[0].1.as_deref(), Some("a.png"));
        let mut form = b"--XX\r\nContent-Disposition: form-data; name=\"f\"; filename=\"b.png\"\r\n\r\n".to_vec();
        form.extend(png());
        form.extend(b"\r\n--XX\r\nContent-Disposition: form-data; name=\"note\"\r\n\r\nhello\r\n--XX--\r\n");
        assert_eq!(pictures(form, "multipart/form-data; boundary=XX"), [(png(), Some("b.png".into()))]);
        assert!(pictures(b"plain words".to_vec(), "text/plain").is_empty());
    }

    #[test]
    fn the_server_checks_the_token_and_the_size() {
        let server = Arc::new(Server::http("127.0.0.1:0").unwrap());
        let base = format!("http://{}", server.server_addr().to_ip().unwrap());
        let got = Arc::new(Mutex::new(vec![]));
        let sink = got.clone();
        web::serve(server.clone(), move |r| answer(r, "SECRET", |p| { sink.lock().unwrap().push(p.name); Ok(()) }));
        let http = reqwest::blocking::Client::builder().no_proxy().build().unwrap();
        let post = |url: &str, body: Vec<u8>| http.post(format!("{base}{url}")).header("X-SnapJor-Filename", "%E0%B8%81.png").body(body).send().map(|r| r.status().as_u16());
        assert_eq!(post("/upload", png()).unwrap(), 403);
        assert_eq!(post("/upload?token=wrong", png()).unwrap(), 403);
        assert_eq!(post("/upload?token=SECRET", png()).unwrap(), 200);
        assert_eq!(post("/upload?token=SECRET", b"text".to_vec()).unwrap(), 400);
        // The server may answer 413 or hang up while the rest is still being sent.
        assert!(post("/upload?token=SECRET", vec![0; LIMIT + 10]).map_or(true, |s| s == 413));
        let stuck = || {
            let mut phone = std::net::TcpStream::connect(server.server_addr().to_ip().unwrap()).unwrap();
            std::io::Write::write_all(&mut phone, b"POST /upload HTTP/1.1\r\nHost: x\r\nContent-Length: 100000\r\n\r\nabc").unwrap();
            phone
        };
        let _stuck: Vec<_> = (0..8).map(|_| stuck()).collect();
        assert_eq!(http.get(format!("{base}/")).send().unwrap().status(), 403);
        assert!(http.get(format!("{base}/?token=SECRET")).send().unwrap().text().unwrap().contains("\"SECRET\""));
        assert_eq!(*got.lock().unwrap(), ["ก.png"]);
        web::stop(&server);
    }

    #[test]
    fn the_page_is_the_one_the_windows_app_serves() {
        let windows = include_str!("../../../src/phone-sync-server.js").replace("\r\n", "\n");
        assert!(windows.contains(PAGE.trim_end().replace("\"{{TOKEN}}\"", "${JSON.stringify(safeToken)}").as_str()));
    }
}
