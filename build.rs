use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.png");

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let src_icon = manifest_dir.join("assets/icon.png");
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let dst_icon = out_dir.join("icon_256.png");

    let resized = Command::new("ffmpeg")
        .args(["-y", "-loglevel", "error", "-i"])
        .arg(&src_icon)
        .args([
            "-vf",
            "scale=256:256:flags=lanczos,format=rgba",
            "-frames:v",
            "1",
        ])
        .arg(&dst_icon)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);

    if !resized
        || fs::metadata(&dst_icon)
            .map(|m| m.len() == 0)
            .unwrap_or(true)
    {
        fs::copy(&src_icon, &dst_icon).expect("failed to copy assets/icon.png to OUT_DIR");
    }
}
