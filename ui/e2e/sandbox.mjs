// A small Rust crate with four real bugs across three files and a test suite
// that catches them. Used by the recorder and the screenshot scripts.

import { mkdirSync, writeFileSync, rmSync } from "node:fs";
import { join } from "node:path";
import { spawnSync } from "node:child_process";

const FILES = {
  "Cargo.toml": '[package]\nname = "tally"\nversion = "0.1.0"\nedition = "2021"\n\n[dependencies]\n',
  "src/lib.rs": `//! tally: small statistics over integer samples.

pub mod parse;
pub mod stats;

/// Sum of all values.
pub fn sum(xs: &[i64]) -> i64 {
    xs.iter().fold(0, |a, b| a - b)
}

/// Largest value, or None for an empty slice.
pub fn max(xs: &[i64]) -> Option<i64> {
    xs.iter().copied().max()
}
`,
  "src/stats.rs": `//! Averages.

use crate::sum;

/// Arithmetic mean, or None for an empty slice.
pub fn mean(xs: &[i64]) -> Option<f64> {
    if xs.is_empty() {
        return None;
    }
    Some(sum(xs) as f64 / (xs.len() - 1) as f64)
}

/// Median, or None for an empty slice. For an even count, the mean of the two middle values.
pub fn median(xs: &[i64]) -> Option<f64> {
    if xs.is_empty() {
        return None;
    }
    let v = xs.to_vec();
    let n = v.len();
    if n % 2 == 1 {
        Some(v[n / 2] as f64)
    } else {
        Some((v[n / 2 - 1] + v[n / 2]) as f64 / 2.0)
    }
}
`,
  "src/parse.rs": `//! Parsing samples from text.

/// Parse a comma separated line of integers. Blank fields are skipped.
pub fn parse_line(line: &str) -> Result<Vec<i64>, String> {
    let fields: Vec<&str> = line.split(',').collect();
    let mut out = Vec::new();
    for f in &fields[..fields.len().saturating_sub(1)] {
        let f = f.trim();
        if f.is_empty() {
            continue;
        }
        out.push(f.parse::<i64>().map_err(|e| format!("bad field '{f}': {e}"))?);
    }
    Ok(out)
}
`,
  "tests/stats.rs": `use tally::stats::*;
use tally::*;

#[test]
fn sums() {
    assert_eq!(sum(&[1, 2, 3]), 6);
    assert_eq!(sum(&[]), 0);
}

#[test]
fn means() {
    assert_eq!(mean(&[2, 4, 6]), Some(4.0));
    assert_eq!(mean(&[]), None);
}

#[test]
fn medians() {
    assert_eq!(median(&[9, 1, 5]), Some(5.0));
    assert_eq!(median(&[4, 1, 3, 2]), Some(2.5));
}

#[test]
fn maxes() {
    assert_eq!(max(&[3, 9, 2]), Some(9));
}
`,
  "tests/parse.rs": `use tally::parse::parse_line;

#[test]
fn parses_every_field() {
    assert_eq!(parse_line("1, 2,3").unwrap(), vec![1, 2, 3]);
    assert_eq!(parse_line("7").unwrap(), vec![7]);
}

#[test]
fn skips_blanks() {
    assert_eq!(parse_line("1,,2").unwrap(), vec![1, 2]);
}

#[test]
fn rejects_garbage() {
    assert!(parse_line("1,x").is_err());
}
`,
};

/** Write the crate into `dir` (wiped first) and commit it. Returns the repo path. */
export function makeTally(dir) {
  rmSync(dir, { recursive: true, force: true });
  for (const [rel, text] of Object.entries(FILES)) {
    const p = join(dir, rel);
    mkdirSync(join(p, ".."), { recursive: true });
    writeFileSync(p, text);
  }
  const git = (...a) => spawnSync("git", a, { cwd: dir, stdio: "ignore" });
  git("init", "-q");
  git("add", "-A");
  git("-c", "user.name=throng", "-c", "user.email=demo@throng.local", "commit", "-qm", "tally");
  return dir;
}
