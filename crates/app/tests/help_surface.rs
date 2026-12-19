//! `throng --help` is the product's front door: the product sentence first,
//! at most 12 commands, and every other command one step away under
//! `throng help experimental`, still working as before.

use std::process::{Command, Output};

const IDENTITY: &str = "throng is the open-source coding agent that hands back only the changes your tests verified.";

/// Every subcommand on main before 0.6.0 (`arena` is feature-gated). A build
/// that compiles some of them out (cargo features) skips those.
const ALL: &[&str] = &[
    "models",
    "doctor",
    "app",
    "mcp",
    "run",
    "ci",
    "badge",
    "check",
    "grade",
    "sandbox",
    "stats",
    "knowledge",
    "vault",
    "export-traces",
    "forge",
    "forged",
    "cache",
    "evolve",
    "eval",
    "objective",
    "decide",
    "gate",
    "discover",
    "economy",
    "scout",
    "worker",
    "remote",
    "serve",
    "bench-llm",
    "bench-runtime",
];

fn throng(args: &[&str]) -> Output {
    let tmp = tempfile::tempdir().unwrap();
    Command::new(env!("CARGO_BIN_EXE_throng"))
        .current_dir(tmp.path())
        .env("THRONG_HOME", tmp.path().join("data"))
        .env("THRONG_CONFIG", tmp.path().join("config.toml"))
        .env("THRONG_TOOLS_HOME", tmp.path().join("tools"))
        .env("NO_COLOR", "1")
        .args(args)
        .output()
        .unwrap()
}

fn stdout(o: &Output) -> String {
    assert!(o.status.success(), "{o:?}");
    String::from_utf8(o.stdout.clone()).unwrap()
}

/// The names in the first "Commands:" section of a clap help text.
fn command_names(help: &str) -> Vec<String> {
    help.lines()
        .skip_while(|l| l.trim() != "Commands:")
        .skip(1)
        .take_while(|l| !l.trim().is_empty())
        .filter(|l| l.starts_with("  ") && !l.starts_with("   "))
        .filter_map(|l| l.split_whitespace().next().map(str::to_string))
        .collect()
}

/// The names listed by `throng help experimental` (two-space indented rows).
fn listed_names(listing: &str) -> Vec<String> {
    listing.lines().filter(|l| l.starts_with("  ") && !l.starts_with("   ")).filter_map(|l| l.split_whitespace().next().map(str::to_string)).collect()
}

#[test]
fn help_leads_with_the_product_sentence_and_at_most_twelve_commands() {
    let help = stdout(&throng(&["--help"]));
    assert_eq!(help.lines().next(), Some(IDENTITY), "{help}");
    assert!(help.contains("Usage: throng "), "usage names the binary without .exe: {help}");
    assert!(help.contains("throng help experimental"), "the footer points to the hidden commands: {help}");
    let names = command_names(&help);
    assert!(names.len() <= 12, "{} commands in --help: {names:?}", names.len());
    assert_eq!(names.first().map(String::as_str), Some("doctor"), "core commands come in a fixed order: {names:?}");
    for core in ["doctor", "run", "check", "ci", "mcp", "serve"] {
        assert!(names.iter().any(|n| n == core), "{core} missing from --help: {names:?}");
    }
    for hidden in ["evolve", "objective", "decide", "gate", "discover", "economy", "scout", "worker", "remote", "forge", "bench-llm"] {
        assert!(!names.iter().any(|n| n == hidden), "{hidden} should be hidden from --help: {names:?}");
    }
    // -h is the short form of the same page.
    let short = stdout(&throng(&["-h"]));
    assert_eq!(short.lines().next(), Some(IDENTITY), "{short}");
    assert_eq!(command_names(&short), names);
}

#[test]
fn every_hidden_command_is_listed_by_help_experimental() {
    let names = command_names(&stdout(&throng(&["--help"])));
    let listing = stdout(&throng(&["help", "experimental"]));
    assert!(listing.contains("Experimental"), "{listing}");
    let listed = listed_names(&listing);
    for cmd in ALL {
        if !throng(&[cmd, "--help"]).status.success() {
            continue; // not in this build
        }
        let shown = names.iter().any(|n| n == cmd);
        let hidden = listed.iter().any(|n| n == cmd);
        assert!(shown != hidden, "{cmd}: in --help {shown}, in help experimental {hidden}\n{listing}");
    }
    assert!(!listed.iter().any(|n| n == "experimental" || n == "help"), "{listed:?}");
    // `throng experimental` prints the same listing.
    assert_eq!(stdout(&throng(&["experimental"])), listing);
}

#[test]
fn hidden_commands_still_parse_and_run() {
    for cmd in ["gate", "decide", "evolve", "vault", "grade"] {
        let help = stdout(&throng(&[cmd, "--help"]));
        assert!(help.contains("Usage: throng "), "{cmd}: {help}");
    }
    // A hidden command with a real effect: `throng forged` lists forged tools as JSON.
    let forged = stdout(&throng(&["forged"]));
    assert!(serde_json::from_str::<serde_json::Value>(&forged).is_ok(), "{forged}");
    // A typo is still a usage error (exit 2), not the listing.
    let typo = throng(&["experimentl"]);
    assert_eq!(typo.status.code(), Some(2), "{typo:?}");
}

/// A build without the node commands names the node build, with a cargo
/// command that also works on a headless Linux box: the default `desktop`
/// feature needs the webkit2gtk development libraries there.
#[cfg(not(feature = "node"))]
#[test]
fn node_commands_name_the_node_build() {
    for cmd in ["worker", "remote", "economy"] {
        let out = throng(&[cmd]);
        assert_eq!(out.status.code(), Some(2), "{cmd}: {out:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains("throng-node-<target>"), "{cmd}: {err}");
        assert!(err.contains("`cargo install throng --locked --no-default-features --features node`"), "{cmd}: {err}");
    }
}
