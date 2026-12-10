fn main() {
    // The desktop UI is built separately (`cd ui && npm run build`) into a
    // git-ignored folder. A fresh checkout does not have it, and both Tauri and
    // rust-embed refuse to build without it, so put a placeholder page there.
    let dist = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ui/dist");
    if !dist.join("index.html").exists() {
        let _ = std::fs::create_dir_all(&dist);
        let _ = std::fs::write(
            dist.join("index.html"),
            "<!doctype html><meta charset=utf-8><title>throng</title><body style=\"font:15px system-ui;background:#0b0c0e;color:#e8e6e1;padding:40px\"><h2>The throng UI is not built.</h2><p>Run <code>cd ui &amp;&amp; npm install &amp;&amp; npm run build</code>, then rebuild. The terminal mode, MCP server and CLI work without it.</p>",
        );
        println!("cargo:warning=ui/dist was missing; built with a placeholder page");
    }
    println!("cargo:rerun-if-changed=../../ui/dist/index.html");
    tauri_build::build()
}
