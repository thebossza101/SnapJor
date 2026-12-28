//! MCP server over stdio (`SnapJor --mcp`): JSON-RPC 2.0, one message per line.
use crate::image_ops as ops;
use crate::store::{data_url, err, id_of, in_range, iso_date, now_ms, png_file_size, text, timestamp, write_atomic, Res, Store};
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;
use std::{collections::HashMap, fs};

const TOOLS: &str = include_str!("mcp_tools.json");
const VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

pub fn run() -> Res<()> {
    let store = Store::open_default()?;
    let mut out = std::io::stdout().lock();
    for line in std::io::stdin().lock().lines() {
        let Ok(request) = serde_json::from_str::<Value>(&line.map_err(err)?) else { continue };
        if let Some(reply) = handle(&store, &request) {
            writeln!(out, "{reply}").and_then(|_| out.flush()).map_err(err)?;
        }
    }
    Ok(())
}

fn handle(store: &Store, request: &Value) -> Option<Value> {
    let id = request.get("id").filter(|id| !id.is_null())?;
    let params = &request["params"];
    let result = match text(request, "method") {
        "initialize" => {
            let asked = text(params, "protocolVersion");
            let version = if VERSIONS.contains(&asked) { asked } else { VERSIONS[0] };
            Ok(json!({
                "protocolVersion": version, "capabilities": { "tools": { "listChanged": false } },
                "serverInfo": { "name": "snapjor-mcp", "version": env!("CARGO_PKG_VERSION") }
            }))
        }
        "ping" => Ok(json!({})),
        "tools/list" => serde_json::from_str(TOOLS).map(|t: Value| json!({ "tools": t })).map_err(|e| (-32603, err(e))),
        "tools/call" => call(store, text(params, "name"), &params["arguments"]),
        method => Err((-32601, format!("Method not found: {method}"))),
    };
    Some(match result {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err((code, message)) => json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }),
    })
}

fn call(store: &Store, name: &str, args: &Value) -> Result<Value, (i32, String)> {
    let result = match name {
        "snapjor_status" => status(store),
        "snapjor_list_captures" => list(store, args),
        "snapjor_get_capture" => get(store, args),
        "snapjor_pin_history" => pin(store, args),
        "snapjor_trigger_capture" => trigger(store, args),
        "snapjor_open_in_editor" => open(store, args),
        "snapjor_float_image" => float_image(store, args),
        "snapjor_float_note" => float_note(store, args),
        "snapjor_annotate_capture" => edit(store, args, "annotations", "annotated"),
        "snapjor_redact_capture" => edit(store, args, "regions", "redacted"),
        "snapjor_export_sop_manual" => export_sop(store, args),
        "snapjor_create_github_issue" => github_issue(store, args),
        "snapjor_index_capture" => index(store, args),
        "snapjor_search_memory" => store.search(args).map(|m| json!({ "ok": true, "count": m.len(), "matches": m })),
        _ => return Err((-32602, format!("Unknown tool: {name}"))),
    };
    Ok(match result {
        Ok(mut value) => {
            // `png` is an internal path: the picture itself goes out as image content.
            let png = value.as_object_mut().and_then(|o| o.remove("png"));
            let image = png.as_ref().and_then(|p| p.as_str()).and_then(|p| fs::read(p).ok());
            let mut content = vec![json!({ "type": "text", "text": format!("{value:#}") })];
            if let Some(bytes) = image {
                let url = data_url("image/png", &bytes);
                content.push(json!({ "type": "image", "data": url.split_once(',').map(|p| p.1), "mimeType": "image/png" }));
            }
            json!({ "content": content })
        }
        Err(e) => json!({ "isError": true, "content": [{ "type": "text", "text": format!("{:#}", json!({ "ok": false, "error": e })) }] }),
    })
}

fn flag(args: &Value, key: &str, default: bool) -> bool {
    args[key].as_bool().unwrap_or(default)
}

// ---- calls to the running app ----

fn bridge(store: &Store, method: reqwest::Method, path: &str, body: Value) -> Res<Value> {
    let offline = "SnapJor is not running. Please open the SnapJor app first.";
    let info = store.config("mcp_bridge.json", json!({}));
    let (port, token) = (info["port"].as_u64().ok_or(offline)?, text(&info, "token"));
    let client = reqwest::blocking::Client::builder().no_proxy().timeout(Duration::from_secs(20)).build().map_err(err)?;
    let request = client.request(method, format!("http://127.0.0.1:{port}{path}")).bearer_auth(token).body(body.to_string());
    let reply: Value = serde_json::from_str(&request.send().map_err(|_| offline)?.text().map_err(err)?).map_err(err)?;
    if reply["ok"] == true { Ok(reply) } else { Err(reply["error"].as_str().unwrap_or("SnapJor refused the request").into()) }
}

fn post(store: &Store, path: &str, body: Value) -> Res<Value> {
    bridge(store, reqwest::Method::POST, path, body)
}

/// The change is already saved, so a closed app only means there is no window to refresh.
fn refresh(store: &Store, body: Value) {
    let _ = post(store, "/refresh-history", body);
}

// ---- tools ----

fn status(store: &Store) -> Res<Value> {
    let list = store.list()?;
    let bridge = bridge(store, reqwest::Method::GET, "/status", json!({})).unwrap_or_else(|e| json!({ "ok": false, "offline": true, "error": e }));
    Ok(json!({
        "ok": true, "capturesDir": store.captures_dir(), "memoryDbFile": store.memory_file(), "totalCaptures": list.len(),
        "pinnedCaptures": list.iter().filter(|c| c["pinned"] == true).count(), "indexedCaptures": store.memories()?.len(), "desktopBridge": bridge
    }))
}

fn list(store: &Store, args: &Value) -> Res<Value> {
    let (all, memories) = (store.list()?, store.memories()?);
    let row = |c: &Value| {
        let path = store.capture_path(c)?;
        let (size, m) = (png_file_size(&path), memories.get(&id_of(c)).cloned().unwrap_or_default());
        Some(json!({
            "id": id_of(c), "isoDate": store.iso(c), "time": c["time"], "pinned": c["pinned"] == true,
            "width": size.map(|s| s.0), "height": size.map(|s| s.1), "filePath": path,
            "title": text(&m, "title"), "summary": text(&m, "summary"), "tags": m["tags"].as_array().cloned().unwrap_or_default()
        }))
    };
    let limit = args["limit"].as_u64().unwrap_or(15).clamp(1, 100) as usize;
    let rows: Vec<_> = all.iter().filter(|c| in_range(store, c, args)).filter_map(row).take(limit).collect();
    Ok(json!({ "ok": true, "count": rows.len(), "totalInLibrary": all.len(), "captures": rows }))
}

fn get(store: &Store, args: &Value) -> Res<Value> {
    let mut capture = store.resolve(text(args, "captureId"))?;
    capture["memory"] = store.memory(text(&capture, "id"))?.unwrap_or_default();
    let png = flag(args, "includeImage", true).then(|| capture["filePath"].clone());
    Ok(json!({ "ok": true, "capture": capture, "png": png }))
}

fn pin(store: &Store, args: &Value) -> Res<Value> {
    let item = store.set_pinned(args["captureId"].as_str().ok_or("captureId is required")?, args["pinned"].as_bool())?;
    let toast = if item["pinned"] == true { "📌 ปักหมุดภาพให้อยู่อันแรกแล้ว (via MCP)" } else { "ยกเลิกปักหมุดภาพแล้ว (via MCP)" };
    refresh(store, json!({ "toast": toast }));
    Ok(json!({ "ok": true, "id": id_of(&item), "pinned": item["pinned"], "pinnedAt": item["pinnedAt"] }))
}

fn trigger(store: &Store, args: &Value) -> Res<Value> {
    let mode = args["mode"].as_str().unwrap_or("fullscreen");
    let mut out = post(store, "/capture", json!({
        "mode": mode, "openEditor": flag(args, "openEditor", false),
        "hideSnapJor": flag(args, "hideSnapJor", true), "copyToClipboard": flag(args, "copyToClipboard", false)
    }))?;
    if mode != "fullscreen" {
        return Ok(out);
    }
    let path = PathBuf::from(text(&out["capture"], "filePath"));
    if args["crop"].is_object() {
        let img = ops::crop(&ops::open(&path)?, &args["crop"])?;
        write_atomic(&path, &ops::encode_png(&img)?)?;
        (out["capture"]["width"], out["capture"]["height"], out["cropped"]) = (json!(img.width()), json!(img.height()), json!(true));
        let selected = flag(args, "openEditor", false).then(|| out["capture"]["id"].clone());
        refresh(store, json!({ "selectCaptureId": selected }));
    }
    if flag(args, "includeImage", true) {
        out["png"] = json!(path);
    }
    Ok(out)
}

fn open(store: &Store, args: &Value) -> Res<Value> {
    let c = store.resolve(text(args, "captureId"))?;
    post(store, "/open-capture", json!({ "captureId": c["id"] }))?;
    Ok(json!({ "ok": true, "captureId": c["id"], "filePath": c["filePath"] }))
}

fn float_image(store: &Store, args: &Value) -> Res<Value> {
    let c = store.resolve(text(args, "captureId"))?;
    let reply = post(store, "/float-image", json!({ "captureId": c["id"] }))?;
    Ok(json!({ "ok": true, "pinWindowId": reply["pinId"], "captureId": c["id"] }))
}

fn float_note(store: &Store, args: &Value) -> Res<Value> {
    if text(args, "title").is_empty() {
        return Err("title and non-empty items array are required".into());
    }
    let (img, width, height) = ops::note_card(args)?;
    let url = data_url("image/png", &ops::encode_png(&img)?);
    let reply = post(store, "/float-image", json!({ "dataUrl": url, "width": width, "height": height }))?;
    Ok(json!({ "ok": true, "pinWindowId": reply["pinId"], "width": width, "height": height, "title": args["title"] }))
}

/// Shared by annotate and redact, which differ only in how the picture is changed.
fn edit(store: &Store, args: &Value, key: &str, verb: &str) -> Res<Value> {
    let source = store.resolve(text(args, "captureId"))?;
    let img = ops::open(Path::new(text(&source, "filePath")))?;
    let redacting = key == "regions";
    let img = if redacting { ops::redact(&img, &args[key])? } else { ops::annotate(&img, &args[key])? };
    let png = ops::encode_png(&img)?;
    let as_new = flag(args, "saveAsNew", true);
    let id = if as_new {
        id_of(&store.save_png(&png)?)
    } else {
        // Drop the editor layers as well: they still hold the picture without the mask.
        store.update_capture(text(&source, "id"), &data_url("image/png", &png), Some(&Value::Null))?;
        text(&source, "id").to_owned()
    };
    let (target, count, show) = (store.resolve(&id)?, args[key].as_array().map_or(0, Vec::len), flag(args, "openInEditor", true));
    let toast = if redacting { format!("🛡️ เซ็นเซอร์ข้อมูลลับเรียบร้อย ({count} จุด)") } else { format!("🎨 AI ใส่กรอบ/สัญลักษณ์ให้เรียบร้อย ({count} จุด)") };
    refresh(store, json!({ "selectCaptureId": show.then_some(&id), "focusWindow": show, "toast": toast }));
    let mut out = json!({
        "ok": true, "sourceCaptureId": source["id"], "filePath": target["filePath"], "width": img.width(), "height": img.height(),
        "savedAsNew": as_new, "png": flag(args, "includeImage", true).then(|| target["filePath"].clone())
    });
    out[format!("{verb}CaptureId")] = json!(id);
    out[format!("{key}Applied")] = json!(count);
    Ok(out)
}

fn index(store: &Store, args: &Value) -> Res<Value> {
    let c = store.resolve(text(args, "captureId"))?;
    let auto = flag(args, "autoOcr", false);
    let read = if auto { ops::ocr(&fs::read(text(&c, "filePath")).map_err(err)?)? } else { String::new() };
    let mut fields = args.clone();
    if !read.is_empty() {
        let given = text(args, "ocrText");
        fields["ocrText"] = json!(if given.is_empty() { read.clone() } else { format!("{given}\n{read}") });
    }
    Ok(json!({ "ok": true, "memory": store.index(text(&c, "id"), &fields)?, "autoOcrRan": auto, "ocrChars": read.chars().count() }))
}

// ---- SOP manual ----

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn slug(title: &str) -> String {
    let kept: String = title.chars().filter(|c| !"<>:\"/\\|?*".contains(*c) && !c.is_control()).collect();
    let name: String = kept.split_whitespace().collect::<Vec<_>>().join("-").trim_start_matches('.').chars().take(60).collect();
    if name.is_empty() { "snapjor-sop".into() } else { name }
}

struct Step {
    heading: String,
    description: String,
    note: String,
    when: String,
    image: Option<PathBuf>,
}

fn sop_steps(store: &Store, args: &Value) -> Res<Vec<Step>> {
    let list = store.list()?;
    let by_id: HashMap<String, &Value> = list.iter().map(|c| (id_of(c), c)).collect();
    let memories = store.memories()?;
    let given = args["steps"].as_array().filter(|s| !s.is_empty()).cloned();
    let from_ids = || {
        let ids: Vec<String> = args["captureIds"].as_array().into_iter().flatten().filter_map(|i| i.as_str()).map(str::to_owned).collect();
        let ids = if ids.is_empty() {
            let mut newest: Vec<&Value> = list.iter().collect();
            newest.sort_by_key(|c| std::cmp::Reverse(timestamp(c)));
            let count = args["includeLatestCount"].as_u64().unwrap_or(5).clamp(1, 30) as usize;
            newest.into_iter().take(count).rev().map(id_of).collect()
        } else {
            ids
        };
        let exists = |id: &String| by_id.get(id).is_some_and(|c| store.capture_path(c).is_some());
        ids.into_iter().filter(exists).map(|id| json!({ "captureId": id })).collect()
    };
    let steps: Vec<Value> = given.unwrap_or_else(from_ids);
    if steps.is_empty() {
        return Err("No valid captures or steps found to export into SOP manual.".into());
    }
    Ok(steps.iter().enumerate().map(|(i, s)| {
        let id = text(s, "captureId");
        let (capture, memory) = (by_id.get(id), memories.get(id).cloned().unwrap_or_default());
        let first = |a: &str, b: &str| if a.is_empty() { b.to_owned() } else { a.to_owned() };
        Step {
            heading: first(&first(text(s, "heading"), text(&memory, "title")), &format!("ขั้นตอนที่ {}", i + 1)),
            description: first(text(s, "description"), text(&memory, "summary")),
            note: text(s, "note").into(),
            when: capture.map(|c| format!("{} {}", store.iso(c), text(c, "time"))).unwrap_or_default(),
            image: capture.and_then(|c| store.capture_path(c)),
        }
    }).collect())
}

fn sop_markdown(dir: &Path, title: &str, subtitle: &str, author: &str, steps: &[Step]) -> Res<PathBuf> {
    fs::create_dir_all(dir.join("images")).map_err(err)?;
    let intro = if subtitle.is_empty() { String::new() } else { format!("> {subtitle}\n\n") };
    let mut md = format!("# {title}\n\n{intro}- **วันที่จัดทำ:** {}\n- **ผู้จัดทำ:** {author}\n- **จำนวนขั้นตอน:** {} ขั้นตอน\n\n---\n", iso_date(now_ms()), steps.len());
    for (n, s) in steps.iter().enumerate().map(|(i, s)| (i + 1, s)) {
        md += &format!("\n## {n}. {}\n", s.heading);
        if !s.description.is_empty() {
            md += &format!("\n{}\n", s.description);
        }
        if let Some(image) = &s.image {
            fs::copy(image, dir.join(format!("images/step-{n:02}.png"))).map_err(err)?;
            md += &format!("\n![Step {n}: {}](./images/step-{n:02}.png)\n", s.heading);
        }
        if !s.note.is_empty() {
            md += &format!("\n> 💡 **หมายเหตุ:** {}\n", s.note);
        }
    }
    let path = dir.join("SOP-Manual.md");
    fs::write(&path, md).map_err(err)?;
    Ok(path)
}

fn sop_html(dir: &Path, title: &str, subtitle: &str, author: &str, steps: &[Step]) -> Res<PathBuf> {
    let part = |s: &str, before: &str, after: &str| if s.is_empty() { String::new() } else { format!("{before}{}{after}", escape(s).replace('\n', "<br>")) };
    let mut cards = String::new();
    for (n, s) in steps.iter().enumerate().map(|(i, s)| (i + 1, s)) {
        let image = match &s.image {
            Some(p) => format!("<div class=\"step-img-wrap\"><img src=\"{}\" alt=\"{}\"></div>", data_url("image/png", &fs::read(p).map_err(err)?), escape(&s.heading)),
            None => String::new(),
        };
        cards += &format!(
            "<section class=\"step-card\"><div class=\"step-head\"><span class=\"step-num\">{n}</span><div class=\"step-head-text\"><h2>{}</h2>{}</div></div>{}{image}{}</section>\n",
            escape(&s.heading), part(&s.when, "<span class=\"step-meta\">📅 ", "</span>"),
            part(&s.description, "<p class=\"step-desc\">", "</p>"), part(&s.note, "<div class=\"step-note\"><strong>💡 หมายเหตุ:</strong> ", "</div>")
        );
    }
    let html = format!(
        "<!DOCTYPE html>\n<html lang=\"th\"><head><meta charset=\"UTF-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1.0\"><title>{t}</title><style>\n{css}</style></head>\n<body><div class=\"doc-shell\"><header class=\"doc-hero\"><h1>{t}</h1>{sub}<div class=\"doc-meta-row\"><span class=\"doc-pill\">📅 {today}</span><span class=\"doc-pill\">👤 {author}</span><span class=\"doc-pill\">📋 {count} ขั้นตอน</span></div></header>\n{cards}<footer class=\"doc-footer\">Generated automatically by SnapJor MCP • Print or Save as PDF (⌘P)</footer></div></body></html>\n",
        t = escape(title), css = include_str!("sop.css"), sub = part(subtitle, "<p>", "</p>"), today = iso_date(now_ms()), author = escape(author), count = steps.len()
    );
    let path = dir.join("SOP-Manual.html");
    fs::write(&path, html).map_err(err)?;
    Ok(path)
}

fn export_sop(store: &Store, args: &Value) -> Res<Value> {
    let title = args["title"].as_str().filter(|t| !t.trim().is_empty()).ok_or("title is required")?;
    let (subtitle, author) = (text(args, "subtitle"), args["author"].as_str().unwrap_or("SnapJor + AI"));
    let steps = sop_steps(store, args)?;
    let home = PathBuf::from(std::env::var_os("HOME").ok_or("HOME is not set")?);
    let root = args["outputDir"].as_str().filter(|d| !d.is_empty()).map(PathBuf::from).unwrap_or(home.join("Desktop/SnapJor-SOP"));
    let dir = root.join(format!("{}-{}", slug(title), chrono::Local::now().format("%Y-%m-%dT%H-%M-%S")));
    fs::create_dir_all(&dir).map_err(err)?;
    let format = args["format"].as_str().unwrap_or("both");
    let mut files = vec![];
    if format != "html" {
        files.push(sop_markdown(&dir, title, subtitle, author, &steps)?);
    }
    if format != "markdown" {
        files.push(sop_html(&dir, title, subtitle, author, &steps)?);
    }
    Ok(json!({ "ok": true, "outputDir": dir, "files": files, "stepCount": steps.len() }))
}

// ---- GitHub issue ----

/// Never prompts: a missing login falls back to a prefilled link.
fn github_token() -> Option<String> {
    let run = |cmd: &str, args: &[&str], input: &str| {
        let mut child = Command::new(cmd).args(args).env("GIT_TERMINAL_PROMPT", "0").env("GCM_INTERACTIVE", "never")
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
        child.stdin.take()?.write_all(input.as_bytes()).ok()?;
        let out = child.wait_with_output().ok().filter(|o| o.status.success())?;
        String::from_utf8(out.stdout).ok()
    };
    let env = ["GITHUB_TOKEN", "GH_TOKEN"].iter().find_map(|k| std::env::var(k).ok().filter(|t| !t.trim().is_empty()));
    // Apps started from Finder do not get Homebrew on PATH.
    let gh = || ["gh", "/opt/homebrew/bin/gh", "/usr/local/bin/gh"].iter().find_map(|c| run(c, &["auth", "token"], ""));
    let git = || run("git", &["credential", "fill"], "protocol=https\nhost=github.com\n\n")?.lines().find_map(|l| l.strip_prefix("password=").map(str::to_owned));
    env.or_else(gh).or_else(git).map(|t| t.trim().to_owned()).filter(|t| !t.is_empty())
}

fn issue_body(args: &Value, capture: Option<&Value>) -> String {
    let mut parts = vec![];
    let mut add = |heading: &str, body: String| if !body.is_empty() { parts.push(format!("### {heading}\n{body}")) };
    let steps = args["stepsToReproduce"].as_array().into_iter().flatten().filter_map(|s| s.as_str());
    add("สรุปปัญหา / Summary", text(args, "summary").into());
    add("ขั้นตอนการทำซ้ำ / Steps to Reproduce", steps.enumerate().map(|(i, s)| format!("{}. {s}", i + 1)).collect::<Vec<_>>().join("\n"));
    add("ผลลัพธ์ที่คาดหวัง / Expected", text(args, "expectedBehavior").into());
    add("ผลลัพธ์ที่เกิดขึ้นจริง / Actual", text(args, "actualBehavior").into());
    if let Some(c) = capture {
        // Only the file name: the full path would publish the macOS user name.
        add("ภาพอ้างอิงจาก SnapJor", format!(
            "- **Capture ID:** `{}`\n- **วันที่/เวลา:** {} {}\n- **ขนาดภาพ:** {} × {} px\n- **ไฟล์:** `{}`",
            text(c, "id"), text(c, "isoDate"), text(c, "time"), c["width"], c["height"], text(c, "filename")
        ));
    }
    parts.push("---\n*Created via SnapJor MCP*".into());
    parts.join("\n\n")
}

fn github_issue(store: &Store, args: &Value) -> Res<Value> {
    let title = text(args, "title").trim();
    if title.is_empty() {
        return Err("Issue title is required.".into());
    }
    let asked = args["repo"].as_str().unwrap_or("wiraphong-work/SnapJor").trim();
    let repo = asked.trim_start_matches("https://github.com/").trim_end_matches('/');
    let valid = |p: &str| !p.is_empty() && p != "." && p != ".." && p.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c));
    if repo.split('/').count() != 2 || !repo.split('/').all(valid) {
        return Err(format!("Invalid GitHub repository format: {asked} (expected owner/repo)"));
    }
    let capture = args["captureId"].as_str().map(|id| store.resolve(id)).transpose()?;
    let body = issue_body(args, capture.as_ref());
    let labels: Vec<&str> = args["labels"].as_array().into_iter().flatten().filter_map(|l| l.as_str()).collect();
    let short: String = body.chars().take(5500).collect();
    let mut link = reqwest::Url::parse(&format!("https://github.com/{repo}/issues/new")).map_err(err)?;
    link.query_pairs_mut().append_pair("title", title).append_pair("body", &short);
    if !labels.is_empty() {
        link.query_pairs_mut().append_pair("labels", &labels.join(","));
    }
    if flag(args, "dryRun", false) {
        return Ok(json!({ "ok": true, "dryRun": true, "repo": repo, "title": title, "labels": labels, "body": body, "prefilledUrl": link.as_str() }));
    }
    let Some(token) = github_token() else {
        return Ok(json!({
            "ok": false, "needsAuth": true, "repo": repo, "prefilledUrl": link.as_str(),
            "message": "เครื่องนี้ยังไม่ได้ล็อกอิน GitHub — คลิก prefilledUrl เพื่อส่ง Issue หรือรัน `gh auth login` เพื่อให้ MCP สร้าง Issue ได้โดยตรง"
        }));
    };
    let client = reqwest::blocking::Client::builder().timeout(Duration::from_secs(20)).user_agent("SnapJor-MCP").build().map_err(err)?;
    let payload = json!({ "title": title, "body": body, "labels": labels });
    let reply = client.post(format!("https://api.github.com/repos/{repo}/issues")).bearer_auth(token)
        .header("Accept", "application/vnd.github+json").body(payload.to_string()).send().map_err(err)?;
    let status = reply.status();
    let data: Value = serde_json::from_str(&reply.text().map_err(err)?).unwrap_or_default();
    if !status.is_success() {
        return Err(format!("GitHub API error ({status}): {}", text(&data, "message")));
    }
    Ok(json!({ "ok": true, "dryRun": false, "repo": repo, "issueNumber": data["number"], "url": data["html_url"], "title": data["title"], "state": data["state"] }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::png_size;

    fn setup() -> (tempfile::TempDir, Store, String) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("SnapJor")).unwrap();
        let img = image::RgbaImage::from_fn(80, 60, |x, y| image::Rgba([((x + y) % 2 * 255) as u8, 0, 0, 255]));
        let id = id_of(&store.save_png(&ops::encode_png(&img).unwrap()).unwrap());
        (dir, store, id)
    }

    fn tool(store: &Store, name: &str, args: Value) -> (Value, Value) {
        let request = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": name, "arguments": args } });
        let result = handle(store, &request).unwrap()["result"].clone();
        (serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap(), result)
    }

    #[test]
    fn protocol_basics() {
        let (_d, s, _) = setup();
        let ask = |m: &str, p: Value| handle(&s, &json!({ "id": 7, "method": m, "params": p })).unwrap();
        assert_eq!(ask("initialize", json!({ "protocolVersion": "2025-03-26" }))["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(ask("initialize", json!({ "protocolVersion": "1999" }))["result"]["protocolVersion"], VERSIONS[0]);
        assert_eq!(ask("nope", json!({}))["error"]["code"], -32601);
        assert_eq!(ask("tools/call", json!({ "name": "nope" }))["error"]["code"], -32602);
        assert!(handle(&s, &json!({ "method": "notifications/initialized" })).is_none());
    }

    #[test]
    fn every_listed_tool_is_implemented_and_matches_the_windows_server() {
        let (_d, s, _) = setup();
        let tools: Value = serde_json::from_str(TOOLS).unwrap();
        let windows = include_str!("../../../mcp/server.mjs");
        assert_eq!(tools.as_array().unwrap().len(), windows.matches("name: 'snapjor_").count());
        for name in tools.as_array().unwrap().iter().map(|t| text(t, "name")) {
            assert!(windows.contains(&format!("name: '{name}'")));
            // No title and no app running: tools with side effects outside the temp folder stop early.
            assert!(call(&s, name, &json!({ "captureId": "missing" })).is_ok(), "{name}");
        }
    }

    #[test]
    fn redacting_in_place_also_drops_the_unmasked_layers() {
        let (_d, s, id) = setup();
        let before = s.detail(&id).unwrap()["dataUrl"].as_str().unwrap().to_owned();
        s.update_capture(&id, &before, Some(&json!({ "layers": [before] }))).unwrap();
        let area = json!([{ "x": 0, "y": 0, "width": 80, "height": 60 }]);
        let (out, raw) = tool(&s, "snapjor_redact_capture", json!({ "captureId": id, "regions": area, "saveAsNew": false }));
        assert_eq!((&out["redactedCaptureId"], &out["regionsApplied"], &out["png"]), (&json!(id), &json!(1), &Value::Null));
        assert_eq!(raw["content"][1]["mimeType"], "image/png");
        let after = s.detail(&id).unwrap();
        assert!(after["projectState"].is_null() && after["dataUrl"] != json!(before));
    }

    #[test]
    fn sop_export_escapes_html_and_stays_in_its_folder() {
        let (d, s, id) = setup();
        let steps = json!([{ "captureId": id, "heading": "<script>x</script>", "note": "a & b" }]);
        let (out, _) = tool(&s, "snapjor_export_sop_manual", json!({ "title": "../../คู่มือ", "outputDir": d.path().join("out"), "steps": steps }));
        let dir = PathBuf::from(text(&out, "outputDir"));
        assert_eq!(dir.parent().unwrap(), d.path().join("out"));
        let html = fs::read_to_string(dir.join("SOP-Manual.html")).unwrap();
        assert!(!html.contains("<script>") && html.contains("a &amp; b") && html.contains("data:image/png"));
        assert_eq!(png_size(&fs::read(dir.join("images/step-01.png")).unwrap()), Some((80, 60)));
    }

    #[test]
    fn issue_preview_hides_the_local_path_and_checks_the_repo() {
        let (_d, s, id) = setup();
        let (out, _) = tool(&s, "snapjor_create_github_issue", json!({ "title": "บั๊ก", "captureId": id, "dryRun": true }));
        assert!(text(&out, "body").contains(&id) && !text(&out, "body").contains(s.dir.to_str().unwrap()));
        let (bad, _) = tool(&s, "snapjor_create_github_issue", json!({ "title": "x", "repo": "a/../b", "dryRun": true }));
        assert_eq!(bad["ok"], false);
    }
}
