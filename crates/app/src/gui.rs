//! Desktop shell: Tauri 2 + WebView2. One command (`api`) and one event
//! stream (`throng`) carry everything; the frontend never talks to anything else.

use crate::core::Core;
use serde_json::Value;
use std::sync::Arc;
use tauri::{Emitter, Manager};

#[tauri::command]
async fn api(core: tauri::State<'_, Arc<Core>>, cmd: String, args: Option<Value>) -> Result<Value, String> {
    core.call(&cmd, args.unwrap_or(Value::Null)).await.map_err(|e| format!("{e:#}"))
}

/// A swarm to start as soon as the window is up.
pub struct Launch {
    pub args: Value,
    pub title: String,
}

pub fn run(core: Arc<Core>, launch: Option<Launch>) -> anyhow::Result<()> {
    let pump = core.clone();
    let starter = core.clone();
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(core)
        .invoke_handler(tauri::generate_handler![api])
        .setup(move |app| {
            let handle = app.handle().clone();
            let mut rx = pump.subscribe();
            tauri::async_runtime::spawn(async move {
                loop {
                    match rx.recv().await {
                        Ok(m) => {
                            let _ = handle.emit("throng", m.as_str());
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(_) => break,
                    }
                }
            });
            if let Some(w) = app.get_webview_window("main") {
                let title = match &launch {
                    Some(l) if !l.title.is_empty() => format!("throng · {}", l.title),
                    _ => "throng".to_string(),
                };
                let _ = w.set_title(&title);
            }
            if let Some(l) = launch {
                tauri::async_runtime::spawn(async move {
                    // Give the page a moment to subscribe so it sees the swarm start.
                    tokio::time::sleep(std::time::Duration::from_millis(2500)).await;
                    if let Err(e) = starter.start(l.args).await {
                        tracing::error!("could not start the requested swarm: {e:#}");
                    }
                });
            }
            Ok(())
        })
        .run(tauri::generate_context!())
        .map_err(|e| anyhow::anyhow!("desktop shell failed: {e}"))
}
