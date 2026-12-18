//! Finds the web UI to embed and, with the `desktop` feature, runs tauri-build.
//!
//! The UI is built separately (`cd ui && npm run build`) into a git-ignored
//! folder, so a fresh checkout or a bare package may not have it. Where it
//! comes from, first match wins:
//! 1. THRONG_UI_DIST: a built UI anywhere on disk;
//! 2. ../../ui/dist in a workspace checkout (a placeholder page is written
//!    there when it is missing, so the next `npm run build` replaces it);
//! 3. ui-dist/ inside the crate: the copy a published package carries;
//! 4. a placeholder page in OUT_DIR, so the crate always builds.
//!
//! The chosen folder reaches rust-embed as THRONG_UI_DIR and Tauri as
//! `build.frontendDist` (through TAURI_CONFIG).

use std::path::{Path, PathBuf};

const PLACEHOLDER: &str = "<!doctype html><meta charset=utf-8><title>throng</title><body style=\"font:15px system-ui;background:#0b0c0e;color:#e8e6e1;padding:40px\"><h2>The throng UI is not built.</h2><p>Run <code>cd ui &amp;&amp; npm install &amp;&amp; npm run build</code>, then rebuild. The terminal mode, MCP server and CLI work without it.</p>";

fn main() {
    // Unoptimized CLI dispatch can exceed the default MSVC main thread stack.
    if std::env::var("TARGET").unwrap_or_default().ends_with("windows-msvc") && std::env::var("PROFILE").as_deref() == Ok("debug") {
        println!("cargo:rustc-link-arg-bin=throng=/STACK:16777216");
    }
    let manifest = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let ui = ui_dir(&manifest);
    println!("cargo:rustc-env=THRONG_UI_DIR={}", ui.display());
    #[cfg(feature = "desktop")]
    desktop(&manifest, &ui);
}

/// `to` relative to `from` (both absolute), when they share a root.
#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
fn relative(from: &Path, to: &Path) -> Option<PathBuf> {
    use std::path::Component;
    let a: Vec<Component> = from.components().filter(|c| !matches!(c, Component::CurDir)).collect();
    let b: Vec<Component> = to.components().filter(|c| !matches!(c, Component::CurDir)).collect();
    if a.first() != b.first() {
        return None;
    }
    let common = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let mut out = PathBuf::new();
    for _ in common..a.len() {
        out.push("..");
    }
    for c in &b[common..] {
        out.push(c.as_os_str());
    }
    Some(out)
}

fn placeholder(dir: &Path) {
    let _ = std::fs::create_dir_all(dir);
    let _ = std::fs::write(dir.join("index.html"), PLACEHOLDER);
    println!("cargo:warning=the web UI was not built; embedding a placeholder page (cd ui && npm run build)");
}

fn ui_dir(manifest: &Path) -> PathBuf {
    println!("cargo:rerun-if-env-changed=THRONG_UI_DIST");
    if let Some(p) = std::env::var_os("THRONG_UI_DIST").filter(|p| !p.is_empty()) {
        let p = PathBuf::from(p);
        if p.join("index.html").is_file() {
            println!("cargo:rerun-if-changed={}", p.join("index.html").display());
            return p;
        }
        println!("cargo:warning=THRONG_UI_DIST={} has no index.html; ignoring it", p.display());
    }
    if let Some(ui) = manifest.parent().and_then(Path::parent).map(|root| root.join("ui")).filter(|ui| ui.join("package.json").is_file()) {
        let dist = ui.join("dist");
        if !dist.join("index.html").exists() {
            placeholder(&dist);
        }
        println!("cargo:rerun-if-changed={}", dist.join("index.html").display());
        return dist;
    }
    let packaged = manifest.join("ui-dist");
    if packaged.join("index.html").is_file() {
        println!("cargo:rerun-if-changed={}", packaged.join("index.html").display());
        return packaged;
    }
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR")).join("ui-placeholder");
    placeholder(&out);
    out
}

#[cfg(feature = "desktop")]
fn desktop(manifest: &Path, ui: &Path) {
    // tauri-build reads TAURI_CONFIG in this process; generate_context! reads
    // it inside rustc. A TAURI_CONFIG from the Tauri CLI is left alone.
    if std::env::var_os("TAURI_CONFIG").is_none() {
        // Relative to tauri.conf.json: Tauri reads "C:/..." as a URL with
        // scheme "c" and would embed nothing. A verbatim path (\\?\C:\...) is
        // not a URL either, for a UI on another drive.
        let dist = match relative(manifest, ui) {
            Some(rel) => rel.display().to_string().replace('\\', "/"),
            None if cfg!(windows) => format!(r"\\?\{}", ui.display()),
            None => ui.display().to_string(),
        };
        let dist = dist.replace('\\', "\\\\").replace('"', "\\\"");
        let patch = format!("{{\"build\":{{\"frontendDist\":\"{dist}\"}}}}");
        std::env::set_var("TAURI_CONFIG", &patch);
        println!("cargo:rustc-env=TAURI_CONFIG={patch}");
    }
    tauri_build::build()
}
