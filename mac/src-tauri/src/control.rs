//! Loopback server through which the MCP process drives the running app, and one-click MCP setup.
use crate::app::{self, lock, send, App, Core};
use crate::store::{data_url, err, now_ms, png_size, text, write_atomic, Res};
use crate::web::{self, header, Reply};
use crate::snip;
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tauri::Manager;
use tiny_http::{Method, Request, Server};

const FILE: &str = "mcp_bridge.json";
const LIMIT: usize = 30 * 1024 * 1024;

pub fn start(app: &App) -> Res<()> {
    let core = app.state::<Core>();
    let server = Arc::new(Server::http("127.0.0.1:0").map_err(err)?);
    let port = server.server_addr().to_ip().ok_or("No bridge address")?.port();
    let token = web::hex(&web::token()?);
    // save_config writes files only this user can read.
    core.store.save_config(FILE, &json!({ "port": port, "token": token, "pid": std::process::id(), "version": env!("CARGO_PKG_VERSION"), "startedAt": now_ms() }))?;
    core.bridge_port.store(port, Ordering::Relaxed);
    let app = app.clone();
    web::serve(server, move |request| {
        if header(request, "Authorization") != format!("Bearer {token}") {
            return Reply::json(401, json!({ "ok": false, "error": "Unauthorized" }));
        }
        match answer(&app, request) {
            Ok(value) => Reply::json(200, value),
            Err(e) => Reply::json(500, json!({ "ok": false, "error": e })),
        }
    });
    Ok(())
}

pub fn stop(core: &Core) {
    let _ = fs::remove_file(core.store.dir.join(FILE));
}

fn answer(app: &App, request: &mut Request) -> Res<Value> {
    let raw = web::body(request, LIMIT)?.ok_or("Payload too large")?;
    let body: Value = if raw.is_empty() { json!({}) } else { serde_json::from_slice(&raw).map_err(|_| "Invalid JSON body")? };
    match (request.method(), request.url().split('?').next().unwrap_or_default()) {
        (Method::Get, "/status") => status(app),
        (Method::Post, "/capture") => capture(app, &body),
        (Method::Post, "/float-image") => float(app, &body),
        (Method::Post, "/open-capture") => {
            app::show_main(app)?;
            send(app, "main", "mcp-history-updated", json!({ "selectCaptureId": body["captureId"], "toast": body["captureId"].is_string().then_some("📂 เปิดภาพจาก MCP แล้ว") }));
            Ok(json!({ "ok": true, "captureId": body["captureId"] }))
        }
        (Method::Post, "/refresh-history") => {
            if body["focusWindow"] == true {
                app::show_main(app)?;
            }
            send(app, "main", "mcp-history-updated", json!({ "selectCaptureId": body["selectCaptureId"], "toast": body["toast"] }));
            Ok(json!({ "ok": true }))
        }
        _ => Err("Unknown bridge endpoint".into()),
    }
}

fn status(app: &App) -> Res<Value> {
    let core = app.state::<Core>();
    let pins = lock(&core.pins).len();
    Ok(json!({ "ok": true, "version": env!("CARGO_PKG_VERSION"), "pid": std::process::id(), "captureCount": core.store.list()?.len(), "pinnedWindowsCount": pins }))
}

fn capture(app: &App, body: &Value) -> Res<Value> {
    let mode = body["mode"].as_str().unwrap_or("fullscreen");
    if mode != "fullscreen" {
        let mode = if ["panoramic", "scroll-down", "scroll-right"].contains(&mode) { mode } else { "all-in-one" }.to_owned();
        let (handle, picked) = (app.clone(), mode.clone());
        std::thread::spawn(move || app::log("MCP capture", crate::tray::capture(&handle, &picked)));
        return Ok(json!({ "ok": true, "mode": mode, "interactive": true }));
    }
    let core = app.state::<Core>();
    // Our windows are left out of the picture without hiding them, unless they are wanted in it.
    let png = if body["hideSnapJor"] == false {
        crate::image_ops::encode_png(&crate::screen::capture(&crate::screen::display_at(crate::screen::cursor())?, &[])?)?
    } else {
        snip::capture_now(app)?
    };
    if body["copyToClipboard"] == true {
        snip::copy(app, &data_url("image/png", &png))?;
    }
    let mut record = core.store.save_png(&png)?;
    let (w, h) = png_size(&png).ok_or("Bad screenshot")?;
    record["filePath"] = json!(core.store.capture_path(&record));
    (record["width"], record["height"]) = (json!(w), json!(h));
    let open = body["openEditor"] == true;
    if open {
        app::show_main(app)?;
    }
    send(app, "main", "mcp-history-updated", json!({ "selectCaptureId": open.then(|| record["id"].clone()), "toast": "🤖 MCP แคปภาพหน้าจอใหม่ลง History แล้ว" }));
    Ok(json!({ "ok": true, "mode": "fullscreen", "capture": record }))
}

fn float(app: &App, body: &Value) -> Res<Value> {
    let core = app.state::<Core>();
    let url = match body["captureId"].as_str() {
        Some(id) if text(body, "dataUrl").is_empty() => data_url("image/png", &fs::read(text(&core.store.resolve(id)?, "filePath")).map_err(err)?),
        _ => text(body, "dataUrl").to_owned(),
    };
    let size = png_size(&crate::store::decode_data_url(&url)?).unwrap_or((520, 360));
    let pick = |key: &str, own: u32| body[key].as_f64().filter(|n| *n > 0.0).unwrap_or(own as f64);
    let mut out = app::pin(app, &json!({ "dataUrl": url, "width": pick("width", size.0), "height": pick("height", size.1) }))?;
    out["ok"] = json!(true);
    Ok(out)
}

// ---- one-click setup ----

fn clients() -> Res<[(&'static str, &'static str, PathBuf); 3]> {
    let home = PathBuf::from(std::env::var_os("HOME").ok_or("HOME is not set")?);
    Ok([
        ("antigravity", "Antigravity", home.join(".gemini/config/mcp_config.json")),
        ("claude", "Claude Desktop", home.join("Library/Application Support/Claude/claude_desktop_config.json")),
        ("cursor", "Cursor", home.join(".cursor/mcp.json")),
    ])
}

fn server_entry() -> Res<Value> {
    Ok(json!({ "command": std::env::current_exe().map_err(err)?, "args": ["--mcp"] }))
}

pub fn setup_info(core: &Core) -> Res<Value> {
    let entry = server_entry()?;
    let port = core.bridge_port.load(Ordering::Relaxed);
    let row = |(id, name, path): &(&str, &str, PathBuf)| {
        let config: Value = fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        json!({ "id": id, "name": name, "configPath": path, "configExists": path.exists(), "installed": config["mcpServers"]["snapjor"].is_object() })
    };
    Ok(json!({
        "bridgeActive": port != 0, "bridgePort": port, "serverExists": true, "exePath": entry["command"], "serverPath": "--mcp",
        "configSnippet": format!("{:#}", json!({ "mcpServers": { "snapjor": entry } })), "clients": clients()?.iter().map(row).collect::<Vec<_>>()
    }))
}

/// Add our server and keep everything else. A file we cannot read is left alone.
fn add_server(current: &str, entry: Value) -> Res<String> {
    let mut config: Value = if current.trim().is_empty() { json!({}) } else { serde_json::from_str(current.trim_start_matches('\u{feff}')).map_err(err)? };
    let servers = config.as_object_mut().ok_or("not a JSON object")?.entry("mcpServers").or_insert(json!({}));
    servers.as_object_mut().ok_or("mcpServers is not a JSON object")?.insert("snapjor".into(), entry);
    Ok(format!("{config:#}\n"))
}

pub fn install_client(id: &str) -> Res<Value> {
    let (id, name, path) = clients()?.into_iter().find(|c| c.0 == id).ok_or("Unsupported MCP client target")?;
    let current = match fs::read_to_string(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        other => other.map_err(err)?,
    };
    let file = path.file_name().unwrap_or_default().to_string_lossy();
    let updated = add_server(&current, server_entry()?).map_err(|e| format!("ไม่สามารถอ่านไฟล์ตั้งค่าเดิมได้ ({file}): {e}"))?;
    fs::create_dir_all(path.parent().ok_or("Bad config path")?).map_err(err)?;
    // Through a link, so a config kept in a dotfiles folder stays there.
    write_atomic(&fs::canonicalize(&path).unwrap_or(path.clone()), updated.as_bytes())?;
    Ok(json!({ "success": true, "clientId": id, "name": name, "configPath": path }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_keeps_other_servers_and_refuses_broken_files() {
        let entry = json!({ "command": "/x", "args": ["--mcp"] });
        let old = r#"{"theme":"dark","mcpServers":{"other":{"command":"y"}}}"#;
        let new: Value = serde_json::from_str(&add_server(old, entry.clone()).unwrap()).unwrap();
        assert_eq!((&new["theme"], &new["mcpServers"]["other"]["command"], &new["mcpServers"]["snapjor"]), (&json!("dark"), &json!("y"), &entry));
        assert!(add_server("", entry.clone()).is_ok());
        for broken in ["{ // comment\n}", "[]", r#"{"mcpServers":[]}"#] {
            assert!(add_server(broken, entry.clone()).is_err(), "{broken}");
        }
    }
}
