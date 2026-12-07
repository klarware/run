use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../assets/klar-run.ico");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let icon_path = manifest_dir.join("../../assets/klar-run.ico");
    if !icon_path.exists() {
        return;
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let rc_path = out_dir.join("klar-run.rc");
    let res_path = out_dir.join("klar-run.res");
    let icon_escaped = icon_path.to_string_lossy().replace('\\', "/");
    fs::write(&rc_path, format!("1 ICON \"{icon_escaped}\"\n")).unwrap();

    let windres = env::var("WINDRES").unwrap_or_else(|_| "x86_64-w64-mingw32-windres".to_owned());
    let status = Command::new(&windres)
        .args([
            rc_path.to_str().unwrap(),
            "-O",
            "coff",
            "-o",
            res_path.to_str().unwrap(),
        ])
        .status();

    if let Ok(st) = status
        && st.success()
    {
        println!("cargo:rustc-link-arg={}", res_path.display());
    }
}
