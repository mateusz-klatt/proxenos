//! Build script generating inline MCP icon data URIs and, on Windows targets, a deterministic
//! pure-Rust COFF `.rsrc` object containing the Proxenos icon and version metadata.
//!
//! The decisions live in `src/embed_icons.rs`, which the unit tests compile and cover. This file
//! reads the process environment and applies that plan.

#[path = "src/winres.rs"]
mod winres;

#[path = "src/embed_icons.rs"]
mod embed_icons;

use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    let manifest_dir =
        PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let svg = fs::read(manifest_dir.join("assets/proxenos.svg")).expect("read assets/proxenos.svg");
    let ico = fs::read(manifest_dir.join("assets/proxenos.ico")).expect("read assets/proxenos.ico");
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").expect("CARGO_CFG_TARGET_ARCH");
    let version = env::var("CARGO_PKG_VERSION").expect("CARGO_PKG_VERSION");
    let description = env::var("CARGO_PKG_DESCRIPTION").expect("CARGO_PKG_DESCRIPTION");
    let license = env::var("CARGO_PKG_LICENSE").expect("CARGO_PKG_LICENSE");
    let inputs = embed_icons::Inputs {
        out_dir: &out_dir,
        windows: env::var_os("CARGO_CFG_WINDOWS").is_some(),
        target_arch: &target_arch,
        version: &version,
        description: &description,
        license: &license,
    };
    let planned = embed_icons::plan(&inputs, &svg, &ico).expect("embed Proxenos icons");
    embed_icons::apply(&planned, &mut std::io::stdout().lock()).expect("write icon build outputs");
}
