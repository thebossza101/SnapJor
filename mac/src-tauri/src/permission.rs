//! Missing macOS permissions: a dialog with a button that opens the right page of System Settings.
use crate::app::{self, log, App, Core};
use crate::store::{err, Store};
use crate::screen;
use serde_json::json;
use tauri::Manager;
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
use tauri_plugin_opener::OpenerExt;

const FILE: &str = "permissions.json";

pub fn screen(app: &App) -> bool {
    screen::allowed() || ask(app, "Privacy_ScreenCapture",
        "SnapJor ต้องได้รับสิทธิ์บันทึกหน้าจอ: กดปุ่มด้านล่าง เปิดสวิตช์ SnapJor แล้วเปิดแอปใหม่",
        "SnapJor needs Screen Recording permission: press the button below, turn on SnapJor, then reopen the app")
}

pub fn ask_accessibility(app: &App) {
    ask(app, "Privacy_Accessibility",
        "การเลื่อนอัตโนมัติต้องได้รับสิทธิ์ควบคุมเครื่อง (Accessibility): กดปุ่มด้านล่าง แล้วเปิดสวิตช์ SnapJor",
        "Auto-scroll needs Accessibility permission: press the button below, then turn on SnapJor");
}

/// Always false: the permission is still missing.
fn ask(app: &App, page: &'static str, thai: &str, english: &str) -> bool {
    let store = &app.state::<Core>().store;
    if first_time(store, page) {
        return false;
    }
    let en = app::english(store);
    let (message, open, later) = if en { (english, "Open System Settings", "Not Now") } else { (thai, "เปิด System Settings", "ไว้ทีหลัง") };
    let handle = app.clone();
    app.dialog().message(message).title("SnapJor").kind(MessageDialogKind::Warning)
        .buttons(MessageDialogButtons::OkCancelCustom(open.into(), later.into()))
        .show(move |yes| if yes {
            let url = format!("x-apple.systempreferences:com.apple.preference.security?{page}");
            log("open System Settings", handle.opener().open_url(url, None::<&str>).map_err(err));
        });
    false
}

/// macOS shows its own dialog with the same button, but only the first time an app asks.
fn first_time(store: &Store, page: &str) -> bool {
    let mut asked = store.config(FILE, json!({}));
    if asked[page] == true {
        return false;
    }
    asked[page] = json!(true);
    log("remember the permission question", store.save_config(FILE, &asked));
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_asks_first_and_our_dialog_follows_for_each_permission() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().into()).unwrap();
        assert!(first_time(&store, "a"));
        assert!(!first_time(&store, "a"));
        assert!(first_time(&store, "b"));
        assert!(!first_time(&store, "a"));
    }
}
