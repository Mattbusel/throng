//! throng-fix serve --config FILE      run the webhook server
//! throng-fix check-config --config FILE
//! throng-fix replay --config FILE --event check_run --payload FILE
//!     work the jobs in a saved delivery once (no signature check)

use anyhow::{anyhow, Context, Result};
use std::path::PathBuf;
use std::sync::Arc;
use throng_fix::billing::ConfiguredMeter;
use throng_fix::config::Config;
use throng_fix::fixer::ThrongFixer;
use throng_fix::github::GitHubApp;
use throng_fix::server::{router, AppState};
use throng_fix::service::Service;
use throng_fix::usage::Usage;

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

fn build(cfg: Config) -> Result<Arc<Service>> {
    let pem = std::fs::read(&cfg.github.private_key_path).with_context(|| format!("reading {}", cfg.github.private_key_path.display()))?;
    let gh = Arc::new(GitHubApp::new(&cfg.github.api_url, cfg.github.app_id, &pem)?);
    let fixer = Arc::new(ThrongFixer::new(&cfg.data_dir, cfg.provider(), cfg.fix.max_steps, cfg.fix.time_limit_secs, &cfg.fix.test_edits));
    let usage = Arc::new(Usage::open(cfg.data_dir.join("usage.json"))?);
    let meter = Arc::new(ConfiguredMeter::new(cfg.billing.clone()));
    Ok(Arc::new(Service::new(cfg, gh, fixer, usage, meter)))
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into())).init();
    let args: Vec<String> = std::env::args().collect();
    let cmd = args.get(1).map(String::as_str).unwrap_or("help");
    let cfg_path = || arg(&args, "--config").map(PathBuf::from).ok_or_else(|| anyhow!("--config FILE is required"));
    match cmd {
        "serve" => {
            let cfg = Config::load(&cfg_path()?)?;
            let secret = cfg.webhook_secret()?;
            let admin = cfg.admin_token().map(Arc::new);
            let bind = cfg.bind.clone();
            if cfg.dry_run {
                tracing::warn!("dry_run = true: fixes and comments are logged, not pushed or posted");
            }
            let service = build(cfg)?;
            let app = router(AppState { service, webhook_secret: Arc::new(secret.into_bytes()), admin_token: admin });
            let listener = tokio::net::TcpListener::bind(&bind).await?;
            tracing::info!("listening on {bind}");
            axum::serve(listener, app).await?;
        }
        "check-config" => {
            let cfg = Config::load(&cfg_path()?)?;
            let mut problems = vec![];
            if cfg.webhook_secret().is_err() {
                problems.push(format!("webhook secret: {} is not set", cfg.github.webhook_secret_env));
            }
            if let Err(e) = std::fs::read(&cfg.github.private_key_path).map_err(anyhow::Error::from).and_then(|p| GitHubApp::new(&cfg.github.api_url, cfg.github.app_id, &p).map(|_| ())) {
                problems.push(format!("private key: {e:#}"));
            }
            println!("dry_run = {}, attempts = {}, model = {}:{}, billing = {:?}", cfg.dry_run, cfg.fix.attempts, cfg.model.kind, cfg.model.model, cfg.billing.mode);
            if problems.is_empty() {
                println!("config ok");
            } else {
                for p in &problems {
                    println!("problem: {p}");
                }
                std::process::exit(1);
            }
        }
        "replay" => {
            let cfg = Config::load(&cfg_path()?)?;
            let event = arg(&args, "--event").unwrap_or_else(|| "check_run".into());
            let payload: serde_json::Value = serde_json::from_slice(&std::fs::read(arg(&args, "--payload").ok_or_else(|| anyhow!("--payload FILE is required"))?)?)?;
            let jobs = throng_fix::webhook::jobs_from_event(&event, &payload, cfg.github.app_id);
            let service = build(cfg)?;
            println!("{} job(s)", jobs.len());
            for j in jobs {
                println!("{} #{} -> {:?}", j.key(), j.pr_number, service.handle(&j).await);
            }
        }
        _ => {
            println!("usage: throng-fix <serve|check-config|replay> --config FILE [--event NAME --payload FILE]");
        }
    }
    Ok(())
}
