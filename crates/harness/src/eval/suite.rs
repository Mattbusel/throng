//! A suite is a folder with `suite.toml` and `tasks.jsonl`.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Checker {
    ExactInt,
    ExactStr,
    Choice,
    PythonIo,
    PythonFunc,
    Command,
}

impl Checker {
    pub fn is_code(self) -> bool {
        matches!(self, Checker::PythonIo | Checker::PythonFunc)
    }
}

/// Which part of the protocol a suite belongs to. A `test` suite is held out:
/// see [`super::heldout`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Split {
    #[default]
    Dev,
    Val,
    Test,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SuiteMeta {
    pub name: String,
    #[serde(default, deserialize_with = "text")]
    pub version: String,
    pub checker: Checker,
    #[serde(default)]
    pub split: Split,
    /// The script of the `command` checker, run in the suite folder with the
    /// output file's path as its last argument.
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default = "default_template")]
    pub prompt_template: String,
    #[serde(default)]
    pub answer_format: String,
    #[serde(default = "default_timeout")]
    pub timeout_s: u64,
    #[serde(default)]
    pub license: String,
    #[serde(default)]
    pub source_url: String,
    #[serde(default)]
    pub source_blake3: String,
}

fn default_template() -> String {
    "{prompt}".into()
}

fn default_timeout() -> u64 {
    30
}

/// A string, or a number written without quotes.
fn text<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<String, D::Error> {
    Ok(as_text(&Value::deserialize(d)?))
}

fn as_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Task {
    pub id: String,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<Value>,
    /// Hidden: only the checker reads these.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tests: Option<Value>,
    /// Arms may see and run these.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_tests: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_point: Option<String>,
}

impl Task {
    pub fn answer_text(&self) -> Option<String> {
        self.answer.as_ref().map(as_text)
    }

    /// The task as an arm gets it: no answer, no hidden tests.
    pub fn public(&self) -> Task {
        Task { answer: None, tests: None, ..self.clone() }
    }
}

#[derive(Clone, Debug)]
pub struct Suite {
    pub dir: PathBuf,
    pub meta: SuiteMeta,
    pub tasks: Vec<Task>,
    /// blake3 over suite.toml and tasks.jsonl.
    pub hash: String,
}

impl Suite {
    pub fn load(dir: &Path) -> Result<Suite> {
        let dir = std::path::absolute(dir)?;
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).with_context(|| format!("suite file {}", dir.join(name).display()));
        let toml_text = read("suite.toml")?;
        let lines = read("tasks.jsonl")?;
        let meta: SuiteMeta = toml::from_str(&toml_text).context("suite.toml")?;
        if meta.checker == Checker::Command && meta.command.as_deref().map_or(true, |c| c.trim().is_empty()) {
            bail!("suite.toml: checker = \"command\" needs command = \"<program args>\"");
        }
        let mut tasks = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for (i, line) in lines.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let t: Task = serde_json::from_str(line).with_context(|| format!("tasks.jsonl line {}", i + 1))?;
            if !seen.insert(t.id.clone()) {
                bail!("tasks.jsonl: task id '{}' appears twice", t.id);
            }
            tasks.push(t);
        }
        let mut h = blake3::Hasher::new();
        h.update(&(toml_text.len() as u64).to_le_bytes());
        h.update(toml_text.as_bytes());
        h.update(lines.as_bytes());
        Ok(Suite { dir, meta, tasks, hash: h.finalize().to_hex().to_string() })
    }

    pub fn task(&self, id: &str) -> Option<&Task> {
        self.tasks.iter().find(|t| t.id == id)
    }

    /// The prompt every arm starts from.
    pub fn prompt(&self, task: &Task) -> String {
        let mut p = self.meta.prompt_template.replace("{prompt}", &task.prompt);
        if !self.meta.answer_format.is_empty() {
            p.push_str("\n\n");
            p.push_str(&self.meta.answer_format);
        }
        p
    }
}
