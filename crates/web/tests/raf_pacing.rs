//! Opt-in JS integration test: cargo test -p frame-web --test raf_pacing -- --ignored

use std::io::Write;
use std::process::{Command, Stdio};

use frame_web::shim::build_preload_shim_js;

#[test]
#[ignore = "requires Node.js"]
fn paces_wallpaper_animation_frames() {
    let mut child = Command::new("node")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/raf_pacing.cjs"))
        .stdin(Stdio::piped())
        .spawn()
        .expect("install Node.js to run this optional test");
    let preload = build_preload_shim_js("{}", r#"{"fps":30}"#);
    child
        .stdin
        .take()
        .expect("piped stdin")
        .write_all(preload.as_bytes())
        .expect("write actual preload");
    assert!(child.wait().expect("wait for JS assertions").success());
}
