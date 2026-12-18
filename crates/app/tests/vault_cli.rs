use std::{fs, process::Command};

#[test]
fn vault_set_survives_restart_and_rejects_missing_folders() {
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("config.toml");
    fs::write(&config, "[vault]\npaths = ['missing']\nwrite = true\n").unwrap();
    let root = tmp.path().join("My Vault");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("Test.md"), "My test note").unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_throng"))
            .current_dir(tmp.path())
            .env("THRONG_CONFIG", &config)
            .env("THRONG_HOME", tmp.path().join("data"))
            .env_remove("THRONG_VAULT")
            .arg("vault")
            .args(args)
            .output()
            .unwrap()
    };
    assert!(String::from_utf8_lossy(&run(&["status"]).stdout).contains("unavailable"));
    let set = run(&["set", "My Vault"]);
    assert!(set.status.success(), "{set:?}");
    let saved = fs::read(&config).unwrap();
    assert!(!run(&["set", "My Vault", "missing"]).status.success());
    assert_eq!(fs::read(&config).unwrap(), saved);
    let status = run(&["status", "--json"]);
    let json: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(json["notes"], 1);
    assert_eq!(json["write"], true);
    assert_eq!(json["paths"].as_array().unwrap().len(), 1);
    let saved_root = std::path::Path::new(json["paths"][0].as_str().unwrap());
    assert!(saved_root.is_absolute());
    assert_eq!(saved_root.canonicalize().unwrap(), root.canonicalize().unwrap());
}
