# SnapJor for macOS

The macOS app: a Rust backend ([Tauri 2](https://tauri.app)) around the same web UI as the Windows app (`../src`). `src-tauri/src/bridge.js` offers the pages the same `window.snapjorAPI` as `preload.js`, plus a few functions only this app has.

Needs macOS 15 or later on Apple silicon.

## Install

1. Unpack `SnapJor_<version>_aarch64.app.tar.gz` and move `SnapJor.app` to Applications.
2. The app is not notarized by Apple. The first time, open it, then choose **Open Anyway** in System Settings > Privacy & Security.
3. Allow what you use, then reopen SnapJor. When Screen Recording or Accessibility is missing, SnapJor shows a button that opens the right page of System Settings > Privacy & Security:

| Permission | For |
| :--- | :--- |
| Screen & System Audio Recording | Every capture and video |
| Accessibility | Auto-scroll capture |
| Microphone | Voice in videos (optional) |

`Ctrl` in the shortcuts is the `control ⌃` key. `Cmd+Q` still quits.

## Different from Windows

- Videos are `.mp4`. Quick Bar's top edge is below the menu bar.
- Auto-detect finds whole windows, not the panels inside them.
- Rollback downloads the older version again: there are no local backups.
- Starting at login is off until you turn it on.

## Develop

Needs Rust 1.92+ and the Xcode Command Line Tools.

```sh
cd mac/src-tauri
cargo run      # settings and captures: ~/Library/Application Support/SnapJor
cargo test
```

## Release

1. Set the new version in `mac/src-tauri/Cargo.toml` and `mac/version.json` (with date and changelog). A test checks that they match.
2. Run `node mac/release.mjs`. It builds and signs into `mac/dist/<version>` and prints the commands that publish it. The Release `v<version>` also holds the Windows zip. Keep the Release `mac-latest`: the app reads it to find updates.

Signing needs these files, which are not in the repository. **Back them up** in the [private Drive folder](https://drive.google.com/drive/folders/1dCqMycMA5o6HuLg5Y4TXbshM2466Sswe) (owner only, never share it):

| File | If it is lost |
| :--- | :--- |
| `~/.tauri/snapjor-mac.key` | Installed apps can never be updated again: they accept only this key |
| `~/.tauri/snapjor-mac.keychain-db` | A new certificate is made, and macOS asks every user for the permissions again |
