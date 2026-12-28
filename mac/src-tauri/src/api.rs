//! Answers `window.snapjorAPI` calls, by the channel names of the Windows app.
use crate::app::{self, english, lock, send, App, Core};
use crate::image_ops::encode_png;
use crate::macos::on_main;
use crate::recorder::Recorder;
use crate::screen::{self, displays};
use crate::store::{data_url, decode_data_url, err, id_of, text, Res};
use crate::{clipboard, control, hotkeys, snip, tray, update, widget};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::thread::ScopedJoinHandle;
use tauri::{Manager, WebviewWindow};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;

/// These reject on failure. The others answer `{ success: false, error }`, which the pages check.
const REJECTS: [&str; 9] = [
    "get-captures-history", "save-capture-to-history", "get-sources", "capture-source", "start-live",
    "recorder-start", "recorder-pause", "recorder-resume", "recorder-stop",
];
/// Started from windows that cannot show a message themselves.
const SILENT: [&str; 2] = ["widget-action", "start-continuous-scroll"];

#[tauri::command]
pub async fn api(app: App, window: WebviewWindow, channel: String, args: Vec<Value>) -> Result<Value, String> {
    // Off the async runtime: most calls block on the screen, the disk or the main thread.
    let task = tauri::async_runtime::spawn_blocking(move || {
        let arg = args.first().unwrap_or(&Value::Null);
        dispatch(&app, &window, &channel, arg).or_else(|e| {
            eprintln!("[snapjor] {channel}: {e}");
            if SILENT.contains(&channel.as_str()) {
                tray::complain(&app, &e);
            }
            if REJECTS.contains(&channel.as_str()) { Err(e) } else { Ok(json!({ "success": false, "error": e })) }
        })
    });
    task.await.map_err(err)?
}

#[tauri::command]
pub async fn live_frame(app: App) -> Result<tauri::ipc::Response, String> {
    let frame = tauri::async_runtime::spawn_blocking(move || snip::live_frame(&app)).await.map_err(err)??;
    Ok(tauri::ipc::Response::new(frame))
}

fn done(result: Res<()>) -> Res<Value> {
    result.map(|_| json!({ "success": true }))
}

fn dispatch(app: &App, window: &WebviewWindow, channel: &str, arg: &Value) -> Res<Value> {
    let core = app.state::<Core>();
    let word = arg.as_str().unwrap_or_default();
    match channel {
        "window-minimize" => done(window.minimize().map_err(err)),
        "window-maximize" => done(if window.is_maximized().map_err(err)? { window.unmaximize() } else { window.maximize() }.map_err(err)),
        "window-close" => done(app::hide_main(app)),
        "app-quit" => { app.exit(0); Ok(Value::Null) }
        "hide-window" => done(app::hide_main(app).map(|_| app::settle())),
        "show-window" => done(app::show_main(app)),
        "start-dragging" => done(app::drag(app, window, arg)),

        "start-desktop-snip" => done(snip::start(app, if word.is_empty() { "all-in-one" } else { word })),
        "get-snip-data" => Ok(snip::data(app, window.label())),
        "start-cross-drag" => Ok(snip::drag_start(app, window, arg)),
        "finish-cross-drag" => Ok(snip::drag_finish(app, window, arg)),
        "cancel-cross-drag" => { snip::drag_cancel(app); Ok(Value::Null) }
        "enter-live-scroll-mode" => snip::live_enter(app, window, arg),
        "start-live" => done(snip::live_start(app, window)),
        "stop-live" => { snip::live_stop(app); Ok(Value::Null) }
        "set-snipper-mouse-ignore" => done(window.set_ignore_cursor_events(arg == true).map_err(err)),
        "start-continuous-scroll" => done(snip::glide(app, arg)),
        "stop-continuous-scroll" => { snip::glide_stop(app); done(Ok(())) }
        "send-scroll-step" => done(snip::nudge(arg)),
        "finish-snip" => done(snip::finish(app, word)),
        "cancel-snip" => done(snip::cancel(app)),
        "get-sources" => sources(arg),
        "capture-source" => capture_source(app, word),

        "show-recorder-hud" => done(app::show_hud(app)),
        "hide-recorder-hud" => done(app::hide_hud(app)),
        "update-recorder-hud-state" => { send(app, "hud", "recorder-hud-state", arg.clone()); Ok(Value::Null) }
        "recorder-hud-action" => { send(app, "main", "recorder-hud-action-forward", arg.clone()); Ok(Value::Null) }
        "recorder-start" | "recorder-pause" | "recorder-resume" | "recorder-stop" => record(app, channel),
        "save-recording" => save_recording(app, arg),
        "discard-recording" => done(fs::remove_file(own_recording(&core, word)?).map_err(err)),

        "get-widget-config" => Ok(widget::config(&core)),
        "set-widget-enabled" => widget::set_enabled(app, arg == true),
        "set-widget-interactive" => done(window.set_ignore_cursor_events(arg != true).map_err(err)),
        "move-widget" => done(widget::drag(app)),
        "widget-action" => done(widget::action(app, word)),

        "get-autostart-status" => Ok(json!(tray::autostart(app))),
        // The page reads any object as "on", so a failure answers with the real state.
        "set-autostart" => {
            app::log(channel, tray::set_autostart(app, arg == true));
            Ok(json!(tray::autostart(app)))
        }
        "get-shortcuts-config" => Ok(hotkeys::config(&core)),
        "set-shortcuts-config" => hotkeys::save(app, arg),
        "reset-shortcuts-config" => hotkeys::save(app, &hotkeys::defaults()),
        "set-shortcuts-paused" => hotkeys::pause(app, arg == true),

        "get-captures-history" => core.store.history().map(Value::Array),
        "get-capture-detail" => core.store.detail(&any_id(arg)),
        "save-capture-to-history" => core.store.save_capture(word),
        "update-capture-in-history" => core.store.update_capture(&any_id(&arg["id"]), text(arg, "dataUrl"), arg.get("projectState")),
        "toggle-pin-capture-history" => {
            let item = core.store.set_pinned(&any_id(arg), None)?;
            Ok(json!({ "success": true, "id": id_of(&item), "pinned": item["pinned"], "pinnedAt": item["pinnedAt"] }))
        }
        "delete-capture-from-history" => {
            let ids = arg.as_array().map_or_else(|| vec![any_id(arg)], |list| list.iter().map(any_id).collect());
            Ok(json!({ "success": true, "deletedCount": core.store.delete(&ids)? }))
        }
        "clear-captures-history" => done(core.store.clear().map(drop)),

        "copy-image-to-clipboard" => done(snip::copy(app, word)),
        "copy-text-to-clipboard" => { let word = word.to_owned(); done(on_main(app, move || clipboard::write_text(&word))?) }
        "read-image-from-clipboard" => on_main(app, clipboard::read_image),
        "save-file-dialog" => save_dialog(app, arg),
        "write-file" => write_file(&core, arg),

        "pin-image" => app::pin(app, arg),
        "get-pin-data" => Ok(lock(&core.pins).get(window.label()).cloned().unwrap_or_default()),
        "resize-pin-window" => done(app::resize_pin(app, arg)),
        "close-pin-window" => done(if window.label().starts_with("pin-") { window.close().map_err(err) } else { Ok(()) }),

        "get-language" => Ok(json!(if english(&core.store) { "en" } else { "th" })),
        "set-language" => set_language(app, word),
        "open-external-url" => open_url(app, word),
        "get-mcp-setup-info" => control::setup_info(&core),
        "install-mcp-client" => control::install_client(word),

        "get-update-settings" => Ok(update::settings(app)),
        "save-update-settings" => update::save_settings(app, arg),
        "get-version-history" => Ok(update::history(app)),
        "check-for-update" => Ok(update::check(app)),
        "apply-app-update" => update::apply(app, arg),
        "consume-post-update-notice" => Ok(update::take_notice(app)),

        "phone-sync-get-status" => core.phone.status(&core.store),
        "phone-sync-toggle" => phone(app, |core| {
            let on = arg["enabled"].as_bool().unwrap_or(!core.phone.running());
            if on { core.phone.start(app) } else { core.phone.stop(); Ok(()) }
        }),
        "phone-sync-update-config" => phone(app, |core| core.phone.update(&core.store, arg)),
        "phone-sync-regenerate-token" => phone(app, |core| core.phone.new_token(&core.store)),
        _ => Err(format!("Unknown channel: {channel}")),
    }
}

fn any_id(v: &Value) -> String {
    v.as_str().map_or_else(|| v.to_string(), str::to_owned)
}

fn phone(app: &App, change: impl FnOnce(&Core) -> Res<()>) -> Res<Value> {
    let core = app.state::<Core>();
    let result = change(&core);
    let mut status = core.phone.status(&core.store)?;
    status["success"] = json!(result.is_ok());
    if let Err(e) = result {
        status["error"] = json!(e);
    }
    Ok(status)
}

fn set_language(app: &App, word: &str) -> Res<Value> {
    let core = app.state::<Core>();
    let lang = if word == "en" { "en" } else { "th" };
    let mut prefs = core.store.config("app_prefs.json", json!({}));
    prefs["language"] = json!(lang);
    core.store.save_config("app_prefs.json", &prefs)?;
    tray::refresh(app)?;
    ["main", "widget"].iter().for_each(|w| send(app, w, "language-changed", json!(lang)));
    Ok(json!(lang))
}

fn link_allowed(url: &reqwest::Url, repo: &str) -> bool {
    let path = url.path().to_lowercase();
    let inside = |repo: &str| path == format!("/{repo}") || path.starts_with(&format!("/{repo}/"));
    url.scheme() == "https" && url.host_str() == Some("github.com") && (inside("wiraphong-work/snapjor") || inside(&repo.to_lowercase()))
}

fn open_url(app: &App, url: &str) -> Res<Value> {
    let url = reqwest::Url::parse(url.trim()).map_err(err)?;
    if !link_allowed(&url, text(&update::settings(app), "repo")) {
        return Err("URL not in allowed domain".into());
    }
    done(app.opener().open_url(url.as_str(), None::<&str>).map_err(err))
}

// ---- sources ----

fn thumbnail(image: Res<image::RgbaImage>) -> Res<String> {
    let small = image::DynamicImage::from(image?).thumbnail(480, 270).to_rgba8();
    Ok(data_url("image/png", &encode_png(&small)?))
}

fn sources(types: &Value) -> Res<Value> {
    if !screen::allowed() {
        return Err("SnapJor needs Screen Recording permission (System Settings > Privacy & Security)".into());
    }
    let wants = |kind: &str| types.as_array().is_none_or(|t| t.iter().any(|t| t == kind));
    let screens = if wants("screen") { displays() } else { vec![] };
    let windows = if wants("window") { screen::windows() } else { vec![] };
    std::thread::scope(|scope| {
        let mut jobs: Vec<ScopedJoinHandle<Res<Value>>> = screens.iter().enumerate().map(|(i, d)| scope.spawn(move || {
            Ok(json!({ "id": format!("screen:{}", d.id), "name": format!("Screen {}", i + 1), "display_id": d.id.to_string(), "thumbnail": thumbnail(screen::capture(d, &[]))?, "appIcon": null }))
        })).collect();
        jobs.extend(windows.iter().filter(|w| w.frame.w >= 40.0 && w.frame.h >= 40.0).take(24).map(|w| scope.spawn(move || {
            let name = if w.title.is_empty() { w.app.clone() } else { format!("{} — {}", w.title, w.app) };
            Ok(json!({ "id": format!("window:{}", w.id), "name": name, "display_id": "", "thumbnail": thumbnail(screen::capture_window(w.id))?, "appIcon": null }))
        })));
        // A window that closed in the meantime is left out.
        Ok(jobs.into_iter().filter_map(|j| j.join().ok()?.ok()).collect())
    })
}

fn capture_source(app: &App, id: &str) -> Res<Value> {
    let (kind, number) = id.split_once(':').ok_or("Unknown source")?;
    let number: u32 = number.parse().map_err(err)?;
    let image = if kind == "window" {
        screen::capture_window(number)?
    } else {
        let display = displays().into_iter().find(|d| d.id == number).ok_or("The display is gone")?;
        screen::capture(&display, &app::hidden_from_capture(app))?
    };
    Ok(json!(data_url("image/png", &encode_png(&image)?)))
}

// ---- recording ----

fn recordings(core: &Core) -> PathBuf {
    core.store.dir.join("recordings")
}

fn record(app: &App, channel: &str) -> Res<Value> {
    let core = app.state::<Core>();
    let mut slot = lock(&core.recorder);
    match channel {
        "recorder-start" => {
            if !screen::allowed() {
                return Err("SnapJor needs Screen Recording permission (System Settings > Privacy & Security)".into());
            }
            let display = *displays().first().ok_or("No display found")?;
            *slot = Some(Recorder::start(app, display, app::hidden_from_capture(app), &recordings(&core))?);
            Ok(Value::Null)
        }
        "recorder-stop" => Ok(json!(slot.take().ok_or("Nothing is being recorded")?.stop()?)),
        _ => {
            let recorder = slot.as_mut().ok_or("Nothing is being recorded")?;
            done(if channel == "recorder-pause" { recorder.pause() } else { recorder.resume() })
        }
    }
}

fn own_recording(core: &Core, path: &str) -> Res<PathBuf> {
    let path = fs::canonicalize(path).map_err(err)?;
    let dir = fs::canonicalize(recordings(core)).map_err(err)?;
    if path.parent() == Some(&dir) { Ok(path) } else { Err("Not a SnapJor recording".into()) }
}

fn save_recording(app: &App, arg: &Value) -> Res<Value> {
    let core = app.state::<Core>();
    let from = own_recording(&core, text(arg, "path"))?;
    let filters = json!([{ "name": "MP4 Video", "extensions": ["mp4"] }]);
    let Some(to) = ask_path(app, text(arg, "defaultName"), &filters) else { return Ok(json!({ "canceled": true })) };
    // A rename cannot cross disks, and the original goes only after a full copy.
    if fs::rename(&from, &to).is_err() {
        fs::copy(&from, &to).map_err(err)?;
        fs::remove_file(&from).map_err(err)?;
    }
    Ok(json!({ "success": true, "canceled": false, "filePath": to }))
}

/// Videos nobody saved, after a week.
pub fn prune_recordings(core: &Core) {
    let week = std::time::Duration::from_secs(7 * 24 * 3600);
    for entry in fs::read_dir(recordings(core)).into_iter().flatten().flatten() {
        let old = entry.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age > week);
        if old {
            app::log("old recording", fs::remove_file(entry.path()).map_err(err));
        }
    }
}

// ---- files ----

fn ask_path(app: &App, name: &str, filters: &Value) -> Option<PathBuf> {
    let mut dialog = app.dialog().file().set_title("Save Capture").set_file_name(name);
    if let Some(main) = app.get_webview_window("main") {
        dialog = dialog.set_parent(&main);
    }
    for f in filters.as_array().into_iter().flatten() {
        let extensions: Vec<&str> = f["extensions"].as_array().into_iter().flatten().filter_map(|e| e.as_str()).filter(|e| *e != "*").collect();
        if !extensions.is_empty() {
            dialog = dialog.add_filter(text(f, "name"), &extensions);
        }
    }
    dialog.blocking_save_file()?.into_path().ok()
}

fn save_dialog(app: &App, arg: &Value) -> Res<Value> {
    let name = Some(text(arg, "defaultName")).filter(|n| !n.is_empty()).unwrap_or("SnapJor-Capture.png");
    let images = json!([{ "name": "Images", "extensions": ["png", "jpg", "jpeg", "webp"] }]);
    let filters = if arg["filters"].is_array() { &arg["filters"] } else { &images };
    let Some(path) = ask_path(app, name, filters) else { return Ok(json!({ "canceled": true })) };
    lock(&app.state::<Core>().approved_paths).insert(path.clone());
    Ok(json!({ "canceled": false, "filePath": path }))
}

/// Only paths just chosen in the save dialog, each once.
fn write_file(core: &Core, arg: &Value) -> Res<Value> {
    let path = Path::new(text(arg, "filePath"));
    if !lock(&core.approved_paths).remove(path) {
        return Err("Unauthorized file path (must be chosen via Save dialog)".into());
    }
    let bytes = match arg["bufferArray"].as_array() {
        Some(list) => list.iter().map(|n| n.as_u64().and_then(|n| u8::try_from(n).ok())).collect::<Option<Vec<u8>>>().ok_or("Invalid file data")?,
        None => decode_data_url(text(arg, "dataUrl"))?,
    };
    done(fs::write(path, bytes).map_err(err))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    #[test]
    fn every_channel_of_the_bridge_has_an_answer() {
        let (js, rust) = (app::BRIDGE_JS, include_str!("api.rs"));
        let calls = js[js.find("const calls").unwrap()..js.find("const events").unwrap()].split('\'').skip(1).step_by(2);
        let direct = js.split("call('").skip(1).map(|s| s.split('\'').next().unwrap());
        for channel in calls.chain(direct) {
            assert!(rust.contains(&format!("\"{channel}\"")), "{channel}");
        }
    }

    #[test]
    fn the_bridge_offers_everything_the_windows_preload_does() {
        let preload = include_str!("../../../preload.js");
        for name in preload.lines().filter_map(|l| l.strip_prefix("  ")?.split_once(": ")).map(|(n, _)| n).filter(|n| n.chars().all(char::is_alphanumeric)) {
            assert!(app::BRIDGE_JS.contains(&format!("{name}:")) || app::BRIDGE_JS.contains(&format!("api.{name} =")), "{name}");
        }
    }

    #[test]
    fn files_are_written_only_where_the_user_chose_and_only_once() {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::new(Store::open(dir.path().join("s")).unwrap());
        let path = dir.path().join("a.png");
        let ask = json!({ "filePath": path, "dataUrl": data_url("image/png", b"x") });
        assert!(write_file(&core, &ask).is_err());
        lock(&core.approved_paths).insert(path.clone());
        assert!(write_file(&core, &ask).is_ok() && write_file(&core, &ask).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"x");
        fs::create_dir_all(recordings(&core)).unwrap();
        assert!(own_recording(&core, path.to_str().unwrap()).is_err());
    }

    #[test]
    fn only_links_to_the_project_open() {
        let ok = |u: &str| link_allowed(&reqwest::Url::parse(u).unwrap(), "thebossza101/SnapJor");
        assert!(ok("https://github.com/wiraphong-work/SnapJor/issues/new?x=1") && ok("https://github.com/thebossza101/snapjor"));
        for bad in ["http://github.com/wiraphong-work/SnapJor", "https://github.com/wiraphong-work/SnapJor-evil", "https://github.com.evil.com/wiraphong-work/SnapJor", "file:///etc/passwd"] {
            assert!(!ok(bad), "{bad}");
        }
    }
}
