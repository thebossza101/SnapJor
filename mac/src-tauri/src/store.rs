//! Capture history, JSON settings and the searchable memory index.
//! File formats match the Windows app, so a captures folder can be copied between the two.
use crate::image_ops::{decode, encode_png};
use base64::{engine::general_purpose::STANDARD, Engine};
use chrono::{Local, TimeZone};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::{fs, io};

pub type Res<T> = Result<T, String>;

pub fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

#[derive(Clone)]
pub struct Store {
    pub dir: PathBuf,
}

pub fn iso_date(ts: i64) -> String {
    Local.timestamp_millis_opt(ts).single().map(|d| d.format("%Y-%m-%d").to_string()).unwrap_or_default()
}

pub fn now_ms() -> i64 {
    Local::now().timestamp_millis()
}

pub fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("")
}

/// Ids were written as strings, but older files may hold numbers.
pub fn id_of(v: &Value) -> String {
    v["id"].as_str().map(str::to_owned).unwrap_or_else(|| v["id"].to_string())
}

pub fn timestamp(v: &Value) -> i64 {
    v["timestamp"].as_i64().or_else(|| id_of(v).parse().ok()).unwrap_or(0)
}

pub fn decode_data_url(url: &str) -> Res<Vec<u8>> {
    let b64 = if url.starts_with("data:") { url.split_once(";base64,").ok_or("Invalid data URL")?.1 } else { url };
    STANDARD.decode(b64.trim()).map_err(err)
}

pub fn data_url(mime: &str, bytes: &[u8]) -> String {
    format!("data:{mime};base64,{}", STANDARD.encode(bytes))
}

pub fn png_size(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 24 || !bytes.starts_with(b"\x89PNG") {
        return None;
    }
    let n = |i: usize| u32::from_be_bytes(bytes[i..i + 4].try_into().unwrap());
    Some((n(16), n(20)))
}

pub fn png_file_size(path: &Path) -> Option<(u32, u32)> {
    let mut head = [0u8; 24];
    io::Read::read_exact(&mut fs::File::open(path).ok()?, &mut head).ok()?;
    png_size(&head)
}

/// Write to a sibling file and rename, so a crash never leaves a half-written file behind.
/// New files are private to this user, and existing ones keep their permissions.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Res<()> {
    let name = path.file_name().and_then(|n| n.to_str()).ok_or("Invalid path")?;
    // Unique, because several threads can save the same file at once.
    static COUNT: AtomicUsize = AtomicUsize::new(0);
    let tmp = path.with_file_name(format!(".{name}.{}-{}.tmp", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed)));
    let write = || {
        fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?.write_all(bytes)?;
        if let Ok(old) = fs::metadata(path) {
            fs::set_permissions(&tmp, old.permissions())?;
        }
        fs::rename(&tmp, path)
    };
    write().inspect_err(|_| drop(fs::remove_file(&tmp))).map_err(err)
}

fn sorted(list: Vec<Value>) -> Vec<Value> {
    let key = |v: &Value| {
        let pinned = v["pinned"].as_bool().unwrap_or(false);
        let ts = timestamp(v);
        (pinned, if pinned { v["pinnedAt"].as_i64().unwrap_or(ts) } else { ts })
    };
    let mut out = list;
    out.sort_by_key(|v| std::cmp::Reverse(key(v)));
    out
}

/// Opened and dropped pictures can be JPEG, WebP or GIF, or HEIC and TIFF through macOS, but the library holds PNG files.
fn as_png(bytes: Vec<u8>) -> Res<Vec<u8>> {
    if png_size(&bytes).is_some() {
        return Ok(bytes);
    }
    decode(&bytes).and_then(|image| encode_png(&image.to_rgba8())).or_else(|_| crate::clipboard::to_png(&bytes))
}

fn safe_id(id: &str) -> Option<String> {
    let s: String = id.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').collect();
    (!s.is_empty()).then_some(s)
}

fn with(base: &Value, patch: Value) -> Value {
    let mut out = base.as_object().cloned().unwrap_or_default();
    out.extend(patch.as_object().cloned().unwrap_or_default());
    Value::Object(out)
}

impl Store {
    pub fn open_default() -> Res<Self> {
        let home = std::env::var_os("HOME").ok_or("HOME is not set")?;
        Self::open(Path::new(&home).join("Library/Application Support/SnapJor"))
    }

    pub fn open(dir: PathBuf) -> Res<Self> {
        fs::create_dir_all(dir.join("captures/thumbs")).map_err(err)?;
        Ok(Self { dir })
    }

    // ---- settings ----

    /// Settings files are optional; an unreadable one falls back to defaults like the Windows app.
    pub fn config(&self, file: &str, defaults: Value) -> Value {
        let saved = fs::read_to_string(self.dir.join(file)).ok().and_then(|s| serde_json::from_str(&s).ok());
        with(&defaults, saved.unwrap_or(Value::Null))
    }

    pub fn save_config(&self, file: &str, value: &Value) -> Res<()> {
        write_atomic(&self.dir.join(file), &serde_json::to_vec_pretty(value).map_err(err)?)
    }

    // ---- history ----

    pub fn captures_dir(&self) -> PathBuf {
        self.dir.join("captures")
    }

    fn metadata_file(&self) -> PathBuf {
        self.captures_dir().join("metadata.json")
    }

    /// Errors on a damaged file: treating it as empty would let the next save erase the history.
    pub fn list(&self) -> Res<Vec<Value>> {
        match fs::read_to_string(self.metadata_file()) {
            Ok(s) => serde_json::from_str(s.trim_start_matches('\u{feff}')).map(sorted).map_err(|e| format!("metadata.json: {e}")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(vec![]),
            Err(e) => Err(err(e)),
        }
    }

    /// Read-change-write under a file lock, because the MCP process edits the same history.
    fn update<T>(&self, change: impl FnOnce(Vec<Value>) -> Res<(Vec<Value>, T)>) -> Res<T> {
        let lock = fs::File::create(self.captures_dir().join(".lock")).map_err(err)?;
        lock.lock().map_err(err)?;
        let (list, out) = change(self.list()?)?;
        write_atomic(&self.metadata_file(), &serde_json::to_vec_pretty(&sorted(list)).map_err(err)?)?;
        Ok(out)
    }

    pub fn capture_path(&self, item: &Value) -> Option<PathBuf> {
        let name = Path::new(item["filename"].as_str()?).file_name()?;
        let path = self.captures_dir().join(name);
        path.is_file().then_some(path)
    }

    fn project_path(&self, id: &str) -> Option<PathBuf> {
        Some(self.captures_dir().join(format!("capture_{}.project.json", safe_id(id)?)))
    }

    fn thumb_path(&self, id: &str) -> Option<PathBuf> {
        Some(self.captures_dir().join(format!("thumbs/thumb_{}.jpg", safe_id(id)?)))
    }

    fn write_thumb(&self, id: &str, png: &[u8]) -> Res<String> {
        let img = decode(png)?;
        let img = if img.width() > 320 { img.thumbnail(320, u32::MAX) } else { img };
        let mut jpg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpg, 78).encode_image(&img.to_rgb8()).map_err(err)?;
        write_atomic(&self.thumb_path(id).ok_or("Invalid capture id")?, &jpg)?;
        Ok(data_url("image/jpeg", &jpg))
    }

    fn thumb(&self, id: &str, file: &Path) -> Res<String> {
        let path = self.thumb_path(id).ok_or("Invalid capture id")?;
        let modified = |p: &Path| fs::metadata(p).and_then(|m| m.modified()).ok();
        if modified(&path).is_some_and(|t| Some(t) >= modified(file)) {
            return Ok(data_url("image/jpeg", &fs::read(&path).map_err(err)?));
        }
        self.write_thumb(id, &fs::read(file).map_err(err)?)
    }

    pub fn save_png(&self, png: &[u8]) -> Res<Value> {
        png_size(png).ok_or("Not a PNG image")?;
        self.update(|list| {
            // Two captures in one millisecond must not share an id, or the second overwrites the first.
            let mut ts = now_ms();
            while list.iter().any(|i| id_of(i) == ts.to_string()) {
                ts += 1;
            }
            let now = Local.timestamp_millis_opt(ts).single().ok_or("Invalid clock")?;
            let filename = format!("capture_{ts}.png");
            write_atomic(&self.captures_dir().join(&filename), png)?;
            let record = json!({
                "id": ts.to_string(), "filename": filename,
                "time": now.format("%H:%M").to_string(), "date": now.format("%-d/%-m/%Y").to_string(),
                "timestamp": ts, "isoDate": iso_date(ts), "pinned": false, "pinnedAt": null
            });
            Ok(([vec![record.clone()], list].concat(), record))
        })
    }

    pub fn save_capture(&self, url: &str) -> Res<Value> {
        let png = as_png(decode_data_url(url)?)?;
        let record = self.save_png(&png)?;
        let thumb = self.write_thumb(&id_of(&record), &png).unwrap_or_else(|_| url.to_owned());
        Ok(with(&record, json!({ "thumbDataUrl": thumb, "dataUrl": url, "isThumbOnly": false })))
    }

    pub fn history(&self) -> Res<Vec<Value>> {
        let row = |item: &Value| {
            let file = self.capture_path(item)?;
            let id = id_of(item);
            // A capture without a preview still belongs in the list.
            let thumb = self.thumb(&id, &file).unwrap_or_default();
            Some(with(item, json!({
                "id": id, "timestamp": timestamp(item), "isoDate": self.iso(item),
                "pinned": item["pinned"].as_bool().unwrap_or(false),
                "thumbDataUrl": thumb, "dataUrl": thumb, "isThumbOnly": true,
                "hasProjectState": self.project_path(&id).is_some_and(|p| p.exists())
            })))
        };
        Ok(self.list()?.iter().filter_map(row).collect())
    }

    pub fn iso(&self, item: &Value) -> String {
        item["isoDate"].as_str().map(str::to_owned).unwrap_or_else(|| iso_date(timestamp(item)))
    }

    pub fn detail(&self, id: &str) -> Res<Value> {
        let list = self.list()?;
        let item = list.iter().find(|i| id_of(i) == id).ok_or("Item not found")?;
        let png = fs::read(self.capture_path(item).ok_or("File not found")?).map_err(err)?;
        let project = self.project_path(id).and_then(|p| fs::read_to_string(p).ok());
        let project: Value = project.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null);
        Ok(json!({ "success": true, "id": id, "dataUrl": data_url("image/png", &png), "projectState": project }))
    }

    /// `project`: None leaves the saved layers alone, Some(null) removes them.
    pub fn update_capture(&self, id: &str, url: &str, project: Option<&Value>) -> Res<Value> {
        let list = self.list()?;
        let item = list.iter().find(|i| id_of(i) == id).ok_or("Item not found")?;
        let png = as_png(decode_data_url(url)?)?;
        write_atomic(&self.capture_path(item).ok_or("File not found")?, &png)?;
        let path = self.project_path(id).ok_or("Invalid capture id")?;
        match project {
            Some(Value::Null) if path.exists() => fs::remove_file(&path).map_err(err)?,
            Some(p @ Value::Object(_)) => write_atomic(&path, p.to_string().as_bytes())?,
            _ => {}
        }
        Ok(json!({ "success": true, "thumbDataUrl": self.write_thumb(id, &png).ok() }))
    }

    /// `pinned`: None toggles.
    pub fn set_pinned(&self, id: &str, pinned: Option<bool>) -> Res<Value> {
        self.update(|list| {
            let old = list.iter().find(|i| id_of(i) == id).ok_or("Item not found")?;
            let pin = pinned.unwrap_or(!old["pinned"].as_bool().unwrap_or(false));
            let item = with(old, json!({ "pinned": pin, "pinnedAt": pin.then(now_ms) }));
            let next = list.iter().map(|i| if id_of(i) == id { item.clone() } else { i.clone() }).collect();
            Ok((next, item))
        })
    }

    pub fn delete(&self, ids: &[String]) -> Res<usize> {
        self.update(|list| {
            let (gone, keep): (Vec<_>, Vec<_>) = list.into_iter().partition(|i| ids.contains(&id_of(i)));
            for item in &gone {
                let id = id_of(item);
                let files = [self.capture_path(item), self.project_path(&id), self.thumb_path(&id)];
                for file in files.into_iter().flatten().filter(|f| f.exists()) {
                    fs::remove_file(file).map_err(err)?;
                }
            }
            Ok((keep, gone.len()))
        })
    }

    pub fn clear(&self) -> Res<usize> {
        let ids: Vec<_> = self.list()?.iter().map(id_of).collect();
        self.delete(&ids)
    }

    /// "latest" means newest by time, even when an older capture is pinned above it.
    pub fn resolve(&self, id: &str) -> Res<Value> {
        let list = self.list()?;
        let item = match id {
            "" | "latest" => list.iter().max_by_key(|i| timestamp(i)),
            _ => list.iter().find(|i| id_of(i) == id),
        };
        let item = item.ok_or_else(|| format!("Capture not found: {id}"))?;
        let path = self.capture_path(item).ok_or_else(|| format!("Capture file missing: {id}"))?;
        let size = png_file_size(&path);
        Ok(with(item, json!({
            "id": id_of(item), "timestamp": timestamp(item), "isoDate": self.iso(item),
            "pinned": item["pinned"].as_bool().unwrap_or(false), "filePath": path,
            "sizeBytes": fs::metadata(&path).map_err(err)?.len(),
            "width": size.map(|s| s.0), "height": size.map(|s| s.1)
        })))
    }

    // ---- searchable memory ----

    pub fn memory_file(&self) -> PathBuf {
        self.dir.join("memory_index.sqlite")
    }

    fn db(&self) -> Res<Connection> {
        let db = Connection::open(self.memory_file()).map_err(err)?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS capture_memory (capture_id TEXT PRIMARY KEY, title TEXT DEFAULT '',
               summary TEXT DEFAULT '', ocr_text TEXT DEFAULT '', tags_json TEXT DEFAULT '[]',
               tags_text TEXT DEFAULT '', app_name TEXT DEFAULT '', updated_at INTEGER NOT NULL);
             CREATE VIRTUAL TABLE IF NOT EXISTS capture_memory_fts USING fts5(
               capture_id UNINDEXED, title, summary, ocr_text, tags_text, app_name);",
        )
        .map_err(err)?;
        Ok(db)
    }

    fn memory_row(r: &rusqlite::Row) -> rusqlite::Result<Value> {
        let tags: String = r.get("tags_json")?;
        Ok(json!({
            "captureId": r.get::<_, String>("capture_id")?, "title": r.get::<_, String>("title")?,
            "summary": r.get::<_, String>("summary")?, "ocrText": r.get::<_, String>("ocr_text")?,
            "tags": serde_json::from_str::<Value>(&tags).unwrap_or(json!([])),
            "appName": r.get::<_, String>("app_name")?, "updatedAt": r.get::<_, i64>("updated_at")?
        }))
    }

    pub fn memory(&self, id: &str) -> Res<Option<Value>> {
        self.db()?
            .query_row("SELECT * FROM capture_memory WHERE capture_id = ?", [id], Self::memory_row)
            .optional()
            .map_err(err)
    }

    pub fn memories(&self) -> Res<HashMap<String, Value>> {
        let db = self.db()?;
        let mut stmt = db.prepare("SELECT * FROM capture_memory").map_err(err)?;
        let rows = stmt.query_map([], Self::memory_row).map_err(err)?;
        rows.map(|r| r.map(|v| (text(&v, "captureId").to_owned(), v)).map_err(err)).collect()
    }

    /// Fields missing from `fields` keep their stored value.
    pub fn index(&self, id: &str, fields: &Value) -> Res<Value> {
        let old = self.memory(id)?.unwrap_or(json!({ "tags": [] }));
        let pick = |k: &str| fields[k].as_str().unwrap_or(text(&old, k)).to_owned();
        let (title, summary, ocr, app) = (pick("title"), pick("summary"), pick("ocrText"), pick("appName"));
        let mut tags: Vec<String> = vec![];
        let source = fields["tags"].as_array().or(old["tags"].as_array());
        for tag in source.into_iter().flatten().filter_map(|t| t.as_str()).map(str::trim) {
            if !tag.is_empty() && !tags.iter().any(|t| t == tag) {
                tags.push(tag.to_owned());
            }
        }
        let (tags_json, tags_text, now) = (json!(tags).to_string(), tags.join(" "), now_ms());
        let mut db = self.db()?;
        let tx = db.transaction().map_err(err)?;
        tx.execute(
            "INSERT OR REPLACE INTO capture_memory VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            params![id, title, summary, ocr, tags_json, tags_text, app, now],
        )
        .map_err(err)?;
        tx.execute("DELETE FROM capture_memory_fts WHERE capture_id = ?", [id]).map_err(err)?;
        tx.execute(
            "INSERT INTO capture_memory_fts VALUES (?, ?, ?, ?, ?, ?)",
            params![id, title, summary, ocr, tags_text, app],
        )
        .map_err(err)?;
        tx.commit().map_err(err)?;
        Ok(json!({ "captureId": id, "title": title, "summary": summary, "ocrText": ocr, "tags": tags, "appName": app, "updatedAt": now }))
    }

    fn scores(&self, query: &str, memories: &HashMap<String, Value>) -> Res<HashMap<String, i64>> {
        let mut scores = HashMap::new();
        let clean = |t: &str| t.chars().filter(|c| !"\"'()*^:+-".contains(*c)).collect::<String>();
        let fts: Vec<_> = query.split_whitespace().map(clean).filter(|t| !t.is_empty()).map(|t| format!("\"{t}\"*")).collect();
        if !fts.is_empty() {
            let db = self.db()?;
            let sql = "SELECT capture_id FROM capture_memory_fts WHERE capture_memory_fts MATCH ? ORDER BY bm25(capture_memory_fts) LIMIT 100";
            let mut stmt = db.prepare(sql).map_err(err)?;
            let rows = stmt.query_map([fts.join(" OR ")], |r| r.get::<_, String>(0)).map_err(err)?;
            for (rank, id) in rows.enumerate() {
                scores.insert(id.map_err(err)?, 100 - rank as i64);
            }
        }
        // Thai has no spaces between words, so FTS alone misses matches inside a phrase.
        for (id, m) in memories {
            let tags = m["tags"].as_array().into_iter().flatten().filter_map(|t| t.as_str()).collect::<Vec<_>>().join(" ").to_lowercase();
            let title = text(m, "title").to_lowercase();
            let all = format!("{title}\n{}\n{}\n{tags}\n{}", text(m, "summary"), text(m, "ocrText"), text(m, "appName")).to_lowercase();
            let score: i64 = query.to_lowercase().split_whitespace()
                .map(|t| 20 * all.contains(t) as i64 + 30 * title.contains(t) as i64 + 25 * tags.contains(t) as i64)
                .sum();
            if score > 0 {
                *scores.entry(id.clone()).or_insert(0) += score;
            }
        }
        Ok(scores)
    }

    pub fn search(&self, args: &Value) -> Res<Vec<Value>> {
        let query = text(args, "query").trim();
        let memories = self.memories()?;
        let scores = self.scores(query, &memories)?;
        let want: Vec<_> = args["tags"].as_array().into_iter().flatten().filter_map(|t| t.as_str()).map(|t| t.trim().to_lowercase()).filter(|t| !t.is_empty()).collect();
        let mut out: Vec<Value> = vec![];
        for item in self.list()?.iter().filter(|i| in_range(self, i, args)) {
            let Some(path) = self.capture_path(item) else { continue };
            let (id, iso) = (id_of(item), self.iso(item));
            let memory = memories.get(&id);
            let has = |t: &String| memory.and_then(|m| m["tags"].as_array()).is_some_and(|l| l.iter().any(|x| x.as_str().is_some_and(|x| x.to_lowercase() == *t)));
            if !want.iter().all(has) || !(query.is_empty() || scores.contains_key(&id) || id.contains(query) || iso.contains(query)) {
                continue;
            }
            out.push(json!({
                "id": id, "isoDate": iso, "time": item["time"], "pinned": item["pinned"].as_bool().unwrap_or(false),
                "filePath": path, "score": scores.get(&id).unwrap_or(&0), "timestamp": timestamp(item), "memory": memory
            }));
        }
        out.sort_by_key(|v| std::cmp::Reverse((v["score"].as_i64(), v["pinned"].as_bool(), v["timestamp"].as_i64())));
        out.truncate(args["limit"].as_u64().unwrap_or(20).clamp(1, 100) as usize);
        Ok(out)
    }
}

/// Shared date and pinned filter for listing and searching.
pub fn in_range(store: &Store, item: &Value, args: &Value) -> bool {
    let (iso, from, to) = (store.iso(item), text(args, "dateFrom"), text(args, "dateTo"));
    (from.is_empty() || iso.as_str() >= from)
        && (to.is_empty() || iso.as_str() <= to)
        && (args["pinnedOnly"] != json!(true) || item["pinned"] == json!(true))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("SnapJor")).unwrap();
        (dir, store)
    }

    fn png() -> Vec<u8> {
        let mut out = io::Cursor::new(vec![]);
        image::RgbaImage::from_pixel(640, 20, image::Rgba([9, 9, 9, 255])).write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    #[test]
    fn history_round_trip_pin_and_delete() {
        let (_d, s) = store();
        let a = id_of(&s.save_capture(&data_url("image/png", &png())).unwrap());
        let b = id_of(&s.save_png(&png()).unwrap());
        assert_ne!(a, b);
        assert_eq!(id_of(&s.history().unwrap()[0]), b);
        s.set_pinned(&a, None).unwrap();
        assert_eq!(id_of(&s.history().unwrap()[0]), a);
        assert_eq!(id_of(&s.resolve("latest").unwrap()), b);
        s.update_capture(&a, &data_url("image/png", &png()), Some(&json!({ "layers": 1 }))).unwrap();
        assert_eq!(s.detail(&a).unwrap()["projectState"]["layers"], 1);
        assert_eq!(s.delete(&[a]).unwrap(), 1);
        assert_eq!(s.clear().unwrap(), 1);
        let left: Vec<_> = fs::read_dir(s.captures_dir().join("thumbs")).unwrap().collect();
        assert!(s.history().unwrap().is_empty() && left.is_empty());
    }

    #[test]
    fn damaged_metadata_is_never_overwritten() {
        let (_d, s) = store();
        fs::write(s.metadata_file(), "[{\"id\":").unwrap();
        assert!(s.save_png(&png()).is_err());
        assert_eq!(fs::read_to_string(s.metadata_file()).unwrap(), "[{\"id\":");
    }

    #[test]
    fn capture_paths_stay_inside_the_library() {
        let (_d, s) = store();
        fs::write(s.dir.join("secret.png"), "x").unwrap();
        assert!(s.capture_path(&json!({ "filename": "../secret.png" })).is_none());
    }

    #[test]
    fn search_finds_thai_inside_a_phrase_and_filters_tags() {
        let (_d, s) = store();
        let id = id_of(&s.save_png(&png()).unwrap());
        s.index(&id, &json!({ "title": "หน้าใบเสนอราคาลูกค้า", "tags": ["Sales", "Sales"] })).unwrap();
        s.index(&id, &json!({ "summary": "invoice page" })).unwrap();
        let hits = |q: Value| s.search(&q).unwrap().len();
        assert_eq!(hits(json!({ "query": "เสนอราคา" })), 1);
        assert_eq!(hits(json!({ "query": "invo", "tags": ["sales"] })), 1);
        assert_eq!(hits(json!({ "query": "\"*(" })), 0);
        assert_eq!(hits(json!({ "tags": ["other"] })), 0);
        assert_eq!(s.memory(&id).unwrap().unwrap()["tags"], json!(["Sales"]));
    }

    #[test]
    fn saves_from_many_threads_do_not_break_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().into()).unwrap();
        std::thread::scope(|scope| {
            for n in 0..4 {
                let store = &store;
                scope.spawn(move || (0..100).for_each(|i| store.save_config("a.json", &json!({ "n": n, "i": i })).unwrap()));
            }
        });
        assert_eq!(store.config("a.json", json!({}))["i"], 99);
        fs::create_dir(dir.path().join("folder.json")).unwrap();
        assert!(store.save_config("folder.json", &json!({})).is_err());
        assert!(fs::read_dir(dir.path()).unwrap().all(|f| !f.unwrap().file_name().to_string_lossy().ends_with(".tmp")));
    }

    #[test]
    fn other_picture_formats_are_kept_as_png_and_a_broken_one_stays_listed() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().into()).unwrap();
        let mut jpg = io::Cursor::new(vec![]);
        image::RgbImage::new(8, 4).write_to(&mut jpg, image::ImageFormat::Jpeg).unwrap();
        let saved = store.save_capture(&data_url("image/jpeg", jpg.get_ref())).unwrap();
        assert_eq!(png_file_size(&store.capture_path(&saved).unwrap()), Some((8, 4)));
        let png = objc2_foundation::NSData::with_bytes(&encode_png(&image::RgbaImage::new(6, 3)).unwrap());
        let tiff = objc2_app_kit::NSBitmapImageRep::imageRepWithData(&png).unwrap().TIFFRepresentation().unwrap().to_vec();
        let from_tiff = store.save_capture(&data_url("image/tiff", &tiff)).unwrap();
        assert_eq!(png_file_size(&store.capture_path(&from_tiff).unwrap()), Some((6, 3)));
        store.delete(&[id_of(&from_tiff)]).unwrap();
        assert!(store.save_capture(&data_url("image/jpeg", b"nonsense")).is_err());
        fs::write(store.capture_path(&saved).unwrap(), b"broken").unwrap();
        fs::remove_file(store.thumb_path(&id_of(&saved)).unwrap()).unwrap();
        assert_eq!(store.history().unwrap().len(), 1);
    }
}
