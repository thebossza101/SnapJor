//! In-app updates and rollback. Every version is a GitHub Release `v<version>`, shared with Windows, holding
//! `mac-version.json` and an archive signed with our key, so a changed repo setting cannot install foreign code.
//! The release `mac-latest` holds a copy of the newest `mac-version.json`: GitHub's own "latest" can be a Windows-only release.
use crate::app::{App, Core};
use crate::store::{err, now_ms, text, Res, Store};
use serde_json::{json, Value};
use std::cmp::Ordering;
use std::time::Duration;
use tauri::Manager;
use tauri_plugin_updater::UpdaterExt;

const LOCAL: &str = include_str!("../../version.json");
const SETTINGS: &str = "update_config.json";
const NOTICE: &str = "post_update_notice.json";
const MANIFEST: &str = "mac-version.json";

fn local() -> Value {
    serde_json::from_str(LOCAL).unwrap_or_default()
}

fn current(app: &App) -> String {
    app.package_info().version.to_string()
}

fn parts(version: &str) -> Option<[u32; 3]> {
    let numbers: Vec<u32> = version.split('.').map(|n| n.parse().ok()).collect::<Option<_>>()?;
    numbers.try_into().ok()
}

fn compare(a: &str, b: &str) -> Ordering {
    parts(a).cmp(&parts(b))
}

/// `owner/name` out of what the user typed, or nothing.
fn slug(input: &str) -> Option<String> {
    let path = input.trim().trim_start_matches("https://").trim_start_matches("www.").trim_start_matches("github.com/");
    let mut names = path.trim_end_matches('/').trim_end_matches(".git").split('/');
    let valid = |n: &&str| !n.is_empty() && !n.starts_with('.') && n.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c));
    let (owner, name) = (names.next().filter(valid)?, names.next().filter(valid)?);
    Some(format!("{owner}/{name}"))
}

pub fn settings(app: &App) -> Value {
    let saved = app.state::<Core>().store.config(SETTINGS, json!({}));
    let repo = slug(text(&saved, "repo")).or(slug(text(&local(), "repo"))).unwrap_or_default();
    json!({ "currentVersion": current(app), "repo": repo, "branch": "main", "autoUpdate": saved["autoUpdate"] == true })
}

pub fn save_settings(app: &App, cfg: &Value) -> Res<Value> {
    let saved = json!({ "repo": slug(text(cfg, "repo")), "autoUpdate": cfg["autoUpdate"] == true });
    app.state::<Core>().store.save_config(SETTINGS, &saved)?;
    Ok(settings(app))
}

/// The local update test builds with another base address.
fn releases(repo: &str) -> String {
    option_env!("SNAPJOR_UPDATE_BASE").map_or_else(|| format!("https://github.com/{repo}/releases"), str::to_owned)
}

/// Newest first, with the version in use marked.
fn versions(remote: &Value, current: &str) -> Vec<Value> {
    let own = json!({ "version": current, "releaseDate": local()["releaseDate"], "changelog": local()["changelog"] });
    let mut list: Vec<Value> = remote["versions"].as_array().cloned().unwrap_or_default();
    list.retain(|v| parts(text(v, "version")).is_some());
    if !list.iter().any(|v| v["version"] == current) {
        list.push(own);
    }
    list.sort_by(|a, b| compare(text(b, "version"), text(a, "version")));
    list.into_iter().map(|v| json!({
        "version": v["version"], "releaseDate": v["releaseDate"], "changelog": v["changelog"], "hasLocalBackup": false,
        "isCurrent": v["version"] == current,
        // The page only shows a switch button for versions with an address; `apply` builds the real one itself.
        "downloadUrl": if v["version"] == current { "" } else { "release" }
    })).collect()
}

pub fn history(app: &App) -> Value {
    let (now, info) = (current(app), local());
    json!({ "currentVersion": now, "releaseDate": info["releaseDate"], "changelog": info["changelog"], "versions": versions(&json!({}), &now) })
}

fn fetch(repo: &str) -> Res<Value> {
    let client = reqwest::blocking::Client::builder().timeout(Duration::from_secs(20)).user_agent("SnapJor").build().map_err(err)?;
    let reply = client.get(format!("{}/download/mac-latest/{MANIFEST}", releases(repo))).send().map_err(|e| format!("เชื่อมต่อ GitHub ไม่สำเร็จ: {e}"))?;
    if reply.status() == 404 {
        return Err("ไม่พบเวอร์ชันสำหรับ macOS บน GitHub Releases ของ Repository ที่ระบุ".into());
    }
    let body = reply.error_for_status().and_then(|r| r.text()).map_err(|e| format!("เชื่อมต่อ GitHub ไม่สำเร็จ: {e}"))?;
    let info: Value = serde_json::from_str(&body).map_err(err)?;
    parts(text(&info, "version")).ok_or("ข้อมูลเวอร์ชันบน GitHub ไม่ถูกต้อง")?;
    Ok(info)
}

pub fn check(app: &App) -> Value {
    let (set, now) = (settings(app), current(app));
    let repo = text(&set, "repo");
    let base = json!({ "configured": !repo.is_empty(), "hasUpdate": false, "currentVersion": now, "repo": repo, "autoUpdate": set["autoUpdate"] });
    let more = |extra: Value| {
        let mut out = base.as_object().cloned().unwrap_or_default();
        out.extend(extra.as_object().cloned().unwrap_or_default());
        Value::Object(out)
    };
    match fetch(repo) {
        Ok(info) => more(json!({
            "hasUpdate": compare(text(&info, "version"), &now).is_gt(), "latestVersion": info["version"], "releaseDate": info["releaseDate"],
            "changelog": info["changelog"], "downloadUrl": "release", "versions": versions(&info, &now)
        })),
        Err(e) => more(json!({ "error": e, "versions": versions(&json!({}), &now) })),
    }
}

/// Download, check the signature, replace the app and start it again. Older versions are allowed: that is the rollback.
pub fn apply(app: &App, args: &Value) -> Res<Value> {
    let wanted = text(args, "version").to_owned();
    parts(&wanted).ok_or("Invalid version")?;
    let (set, now) = (settings(app), current(app));
    let manifest = format!("{}/download/v{wanted}/{MANIFEST}", releases(text(&set, "repo")));
    let install = async {
        let updater = app.updater_builder().endpoints(vec![manifest.parse().map_err(err)?]).map_err(err)?
            .version_comparator(|current, update| update.version != current).build().map_err(err)?;
        let update = updater.check().await.map_err(err)?.ok_or("This version is already installed")?;
        if update.version != wanted {
            return Err(format!("The release holds version {}, not {wanted}", update.version));
        }
        update.download_and_install(|_, _| {}, || {}).await.map_err(err)
    };
    tauri::async_runtime::block_on(install)?;
    let action = if compare(&wanted, &now).is_lt() { "rollback" } else { "update" };
    let notice = json!({ "fromVersion": now, "toVersion": wanted, "action": action, "timestamp": now_ms() });
    crate::app::log("update notice", app.state::<Core>().store.save_config(NOTICE, &notice));
    app.request_restart();
    Ok(json!({ "success": true }))
}

pub fn just_updated(store: &Store) -> bool {
    store.dir.join(NOTICE).exists()
}

/// What to celebrate after a restart, once.
pub fn take_notice(app: &App) -> Value {
    let store = &app.state::<Core>().store;
    let notice = store.config(NOTICE, json!({}));
    let _ = std::fs::remove_file(store.dir.join(NOTICE));
    if notice["toVersion"] == json!(current(app)) { notice } else { Value::Null }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_sorted_as_numbers_and_the_current_one_is_always_listed() {
        let remote = json!({ "versions": [{ "version": "2.9.0" }, { "version": "2.10.0" }, { "version": "../evil" }] });
        let list = versions(&remote, "2.3.2");
        assert_eq!(list.iter().map(|v| text(v, "version")).collect::<Vec<_>>(), ["2.10.0", "2.9.0", "2.3.2"]);
        assert_eq!((&list[2]["isCurrent"], &list[2]["downloadUrl"], &list[0]["downloadUrl"]), (&json!(true), &json!(""), &json!("release")));
    }

    #[test]
    fn repo_names_are_cleaned_or_refused() {
        assert_eq!(slug("https://github.com/a/b.git/").as_deref(), Some("a/b"));
        assert_eq!(slug("a/b/tree/main").as_deref(), Some("a/b"));
        for bad in ["", "a", "a/..", "a/b?x", "https://evil.com/a b/c"] {
            assert_eq!(slug(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_version_file_matches_the_app() {
        assert_eq!(local()["version"], env!("CARGO_PKG_VERSION"));
    }
}
