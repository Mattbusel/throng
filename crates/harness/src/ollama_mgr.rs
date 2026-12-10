//! Managed Ollama: throng can run its own `ollama serve` on a private port,
//! tuned for swarms (parallel decode slots, flash attention, q8 KV cache),
//! owned by a job object so it dies with throng. It uses the same model store
//! as the user's normal Ollama.

use anyhow::{anyhow, Result};
use std::sync::Arc;
use std::time::{Duration, Instant};
use throng_engine::proc::JobObject;

pub struct ManagedOllama {
    pub base_url: String,
    pub parallel: usize,
    _job: Arc<JobObject>,
    _child: tokio::process::Child,
}

impl ManagedOllama {
    pub async fn start(port: u16, parallel: usize) -> Result<ManagedOllama> {
        let base_url = format!("http://127.0.0.1:{port}");
        let job = Arc::new(JobObject::new(0, false)?);
        let mut cmd = tokio::process::Command::new("ollama");
        cmd.arg("serve")
            .env("OLLAMA_HOST", format!("127.0.0.1:{port}"))
            .env("OLLAMA_NUM_PARALLEL", parallel.to_string())
            .env("OLLAMA_MAX_LOADED_MODELS", "1")
            .env("OLLAMA_MAX_QUEUE", "4096")
            .env("OLLAMA_FLASH_ATTENTION", "1")
            .env("OLLAMA_KV_CACHE_TYPE", "q8_0")
            .env("OLLAMA_KEEP_ALIVE", "30m")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        throng_engine::proc::own_group(&mut cmd);
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000 | 0x0000_0004);
        let child = cmd.spawn().map_err(|e| anyhow!("could not start `ollama serve` (is Ollama installed?): {e}"))?;
        job.adopt(&child)?;
        let http = reqwest::Client::new();
        let t0 = Instant::now();
        loop {
            if let Ok(r) = http.get(format!("{base_url}/api/version")).send().await {
                if r.status().is_success() {
                    break;
                }
            }
            if t0.elapsed() > Duration::from_secs(20) {
                return Err(anyhow!("managed ollama did not come up on port {port}"));
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        Ok(ManagedOllama { base_url, parallel, _job: job, _child: child })
    }
}

/// Is an Ollama server answering at this base URL?
pub async fn reachable(base_url: &str) -> bool {
    let c = reqwest::Client::builder().timeout(Duration::from_secs(2)).build().unwrap();
    c.get(format!("{base_url}/api/version")).send().await.map(|r| r.status().is_success()).unwrap_or(false)
}
