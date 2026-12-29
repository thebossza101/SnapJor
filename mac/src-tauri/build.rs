use std::{path::Path, process::Command};
fn main() {
    // The ScreenCaptureKit crate links Swift compatibility libraries that live beside swiftc.
    let out = Command::new("xcrun").args(["--find", "swiftc"]).output().expect("xcrun");
    let swiftc = String::from_utf8(out.stdout).expect("swiftc path");
    let usr = Path::new(swiftc.trim()).ancestors().nth(2).expect("toolchain");
    println!("cargo:rustc-link-search=native={}", usr.join("lib/swift/macosx").display());
    tauri_build::build()
}
