//! Repository map: extraction, ranking, rendering, focus, caching, the
//! `repo_map` tool and the worker prompt section. No network.

use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::Arc;
use throng_engine::tree::{BaseTree, HashMemo, WorkspaceState};
use throng_engine::{Engine, EngineConfig};
use throng_harness::bus::Bus;
use throng_harness::guard::{Guard, GuardPolicy};
use throng_harness::llm::ToolCall;
use throng_harness::repomap::*;
use throng_harness::tools::{specs, ToolCtx};

fn find<'a>(syms: &'a [Symbol], name: &str) -> &'a Symbol {
    syms.iter().find(|s| s.name == name).unwrap_or_else(|| panic!("no symbol {name} in {:#?}", syms.iter().map(|s| (&s.name, s.kind, s.line)).collect::<Vec<_>>()))
}

const RUST: &str = r#"use std::fmt;

pub const MAX_ITEMS: usize = 10;

/// A shape.
pub struct Rect {
    pub w: f64,
    pub h: f64,
}

pub enum Color {
    Red,
    Blue,
}

pub trait Shape {
    fn area(&self) -> f64;
}

impl Shape for Rect {
    fn area(&self) -> f64 {
        fn nested_helper() {}
        self.w * self.h
    }
}

pub type Grid = Vec<Vec<u8>>;

pub fn make_rect(
    w: f64,
    h: f64,
) -> Rect {
    Rect { w, h }
}

macro_rules! square {
    ($x:expr) => {
        $x * $x
    };
}

static COUNTER: u32 = 0;
"#;

#[test]
fn extracts_rust_definitions_with_lines() {
    let syms = extract("src/lib.rs", RUST);
    let c = find(&syms, "MAX_ITEMS");
    assert_eq!((c.kind, c.line), (Kind::Const, 3));
    assert_eq!(c.signature, "pub const MAX_ITEMS: usize = 10");
    let r = find(&syms, "Rect");
    assert_eq!((r.kind, r.line, r.signature.as_str()), (Kind::Struct, 6, "pub struct Rect"));
    assert_eq!((find(&syms, "Color").kind, find(&syms, "Color").line), (Kind::Enum, 11));
    let t = find(&syms, "Shape");
    assert_eq!((t.kind, t.line), (Kind::Trait, 16));
    let areas: Vec<&Symbol> = syms.iter().filter(|s| s.name == "area").collect();
    assert_eq!(areas.len(), 2, "trait declaration and impl method");
    assert!(areas.iter().all(|s| s.kind == Kind::Method));
    assert_eq!((areas[0].line, areas[1].line), (17, 21));
    assert_eq!(areas[0].parent.as_ref().map(|p| p.line), Some(16));
    assert_eq!(areas[1].parent.as_ref().map(|p| (p.line, p.signature.as_str())), Some((20, "impl Shape for Rect")));
    assert_eq!(areas[1].signature, "fn area(&self) -> f64");
    assert!(syms.iter().all(|s| s.name != "nested_helper"), "function bodies are not mapped");
    assert_eq!((find(&syms, "Grid").kind, find(&syms, "Grid").line), (Kind::Type, 27));
    let f = find(&syms, "make_rect");
    assert_eq!((f.kind, f.line), (Kind::Function, 29));
    assert_eq!(f.signature, "pub fn make_rect(w: f64, h: f64) -> Rect");
    assert_eq!((find(&syms, "square").kind, find(&syms, "square").line), (Kind::Macro, 36));
    assert_eq!((find(&syms, "COUNTER").kind, find(&syms, "COUNTER").line), (Kind::Const, 42));
}

const PYTHON: &str = r#"import os

MAX_RETRIES = 3
lowercase_value = 4


class Client(Base):
    """A client."""

    def __init__(self, url):
        self.url = url

    @property
    def name(self) -> str:
        return "x"


def fetch(url: str,
          retries: int = MAX_RETRIES) -> bytes:
    def inner():
        pass
    return b""


async def main():
    pass
"#;

#[test]
fn extracts_python_definitions_with_lines() {
    let syms = extract("pkg/client.py", PYTHON);
    assert_eq!((find(&syms, "MAX_RETRIES").kind, find(&syms, "MAX_RETRIES").line), (Kind::Const, 3));
    assert!(syms.iter().all(|s| s.name != "lowercase_value"));
    let c = find(&syms, "Client");
    assert_eq!((c.kind, c.line, c.signature.as_str()), (Kind::Class, 7, "class Client(Base)"));
    let init = find(&syms, "__init__");
    assert_eq!((init.kind, init.line), (Kind::Method, 10));
    assert_eq!(init.parent.as_ref().map(|p| p.line), Some(7));
    let name = find(&syms, "name");
    assert_eq!((name.kind, name.line, name.signature.as_str()), (Kind::Method, 14, "def name(self) -> str"));
    let f = find(&syms, "fetch");
    assert_eq!((f.kind, f.line), (Kind::Function, 18));
    assert_eq!(f.signature, "def fetch(url: str, retries: int = MAX_RETRIES) -> bytes");
    assert!(syms.iter().all(|s| s.name != "inner"));
    assert_eq!((find(&syms, "main").kind, find(&syms, "main").line), (Kind::Function, 25));
}

const TS: &str = r#"import { x } from "./x";

export interface Shape {
  area(): number;
  name: string;
}

export type Id = string | number;

export enum Color { Red, Blue }

export const MAX_SIZE = 10;

export const add = (a: number, b: number): number => a + b;

export class Circle implements Shape {
  constructor(private r: number) {}

  area(): number {
    return Math.PI * this.r * this.r;
  }
}

export function makeCircle(r: number): Circle {
  return new Circle(r);
}

abstract class Base {
  abstract run(): void;
}

namespace Util {
  export function helper(): void {}
}
"#;

#[test]
fn extracts_typescript_definitions_with_lines() {
    let syms = extract("src/shapes.ts", TS);
    let i = find(&syms, "Shape");
    assert_eq!((i.kind, i.line, i.signature.as_str()), (Kind::Interface, 3, "export interface Shape"));
    let areas: Vec<&Symbol> = syms.iter().filter(|s| s.name == "area").collect();
    assert_eq!(areas.iter().map(|s| (s.kind, s.line)).collect::<Vec<_>>(), vec![(Kind::Method, 4), (Kind::Method, 19)]);
    assert_eq!(areas[1].parent.as_ref().map(|p| p.line), Some(16));
    assert_eq!((find(&syms, "Id").kind, find(&syms, "Id").line), (Kind::Type, 8));
    assert_eq!((find(&syms, "Color").kind, find(&syms, "Color").line), (Kind::Enum, 10));
    let m = find(&syms, "MAX_SIZE");
    assert_eq!((m.kind, m.line, m.signature.as_str()), (Kind::Const, 12, "export const MAX_SIZE = 10"));
    let add = find(&syms, "add");
    assert_eq!((add.kind, add.line), (Kind::Function, 14));
    let c = find(&syms, "Circle");
    assert_eq!((c.kind, c.line, c.signature.as_str()), (Kind::Class, 16, "export class Circle implements Shape"));
    assert_eq!((find(&syms, "constructor").kind, find(&syms, "constructor").line), (Kind::Method, 17));
    let f = find(&syms, "makeCircle");
    assert_eq!((f.kind, f.line, f.signature.as_str()), (Kind::Function, 24, "export function makeCircle(r: number): Circle"));
    assert_eq!((find(&syms, "Base").kind, find(&syms, "Base").line), (Kind::Class, 28));
    assert_eq!((find(&syms, "run").kind, find(&syms, "run").line), (Kind::Method, 29));
    assert_eq!((find(&syms, "Util").kind, find(&syms, "Util").line), (Kind::Module, 32));
    assert_eq!((find(&syms, "helper").kind, find(&syms, "helper").line), (Kind::Function, 33));
    // TSX parses with its own grammar.
    let tsx = extract("src/App.tsx", "export function App(props: Props) {\n  return <div>{props.title}</div>;\n}\n");
    assert_eq!((find(&tsx, "App").kind, find(&tsx, "App").line), (Kind::Function, 1));
}

const GO: &str = r#"package shapes

import "math"

const Pi = 3.14

const (
	A = iota
	B
)

type Shape interface {
	Area() float64
}

type Rect struct {
	W, H float64
}

type ID = string

func (r *Rect) Area() float64 {
	return r.W * r.H
}

func NewRect(w, h float64) *Rect {
	return &Rect{W: w, H: h}
}
"#;

#[test]
fn extracts_go_definitions_with_lines() {
    let syms = extract("shapes/shapes.go", GO);
    assert_eq!((find(&syms, "Pi").kind, find(&syms, "Pi").line), (Kind::Const, 5));
    assert_eq!((find(&syms, "A").kind, find(&syms, "A").line), (Kind::Const, 8));
    assert_eq!(find(&syms, "B").line, 9);
    let s = find(&syms, "Shape");
    assert_eq!((s.kind, s.line, s.signature.as_str()), (Kind::Interface, 12, "type Shape interface"));
    let areas: Vec<&Symbol> = syms.iter().filter(|s| s.name == "Area").collect();
    assert_eq!(areas.iter().map(|s| (s.kind, s.line)).collect::<Vec<_>>(), vec![(Kind::Method, 13), (Kind::Method, 22)]);
    assert_eq!(areas[1].signature, "func (r *Rect) Area() float64");
    let r = find(&syms, "Rect");
    assert_eq!((r.kind, r.line, r.signature.as_str()), (Kind::Struct, 16, "type Rect struct"));
    assert_eq!((find(&syms, "ID").kind, find(&syms, "ID").line), (Kind::Type, 20));
    let f = find(&syms, "NewRect");
    assert_eq!((f.kind, f.line, f.signature.as_str()), (Kind::Function, 26, "func NewRect(w, h float64) *Rect"));
}

#[test]
fn extracts_java_c_cpp_and_regex_fallback() {
    let java = "package a;\n\npublic class Greeter {\n    public static final int LIMIT = 5;\n    @Override\n    public String greet(String who) {\n        return who;\n    }\n}\n\ninterface Named { String name(); }\n";
    let syms = extract("src/Greeter.java", java);
    assert_eq!((find(&syms, "Greeter").kind, find(&syms, "Greeter").line), (Kind::Class, 3));
    assert_eq!((find(&syms, "LIMIT").kind, find(&syms, "LIMIT").line), (Kind::Const, 4));
    let g = find(&syms, "greet");
    assert_eq!((g.kind, g.line, g.signature.as_str()), (Kind::Method, 6, "public String greet(String who)"));
    assert_eq!(find(&syms, "Named").kind, Kind::Interface);
    assert_eq!(find(&syms, "name").kind, Kind::Method);

    let c = "#include <stdio.h>\n#define MAX 10\n\ntypedef struct {\n  int x;\n} Point;\n\nstruct Node { int v; };\n\nint add(int a, int b);\n\nstatic int\nadd(int a, int b) {\n  return a + b;\n}\n";
    let syms = extract("src/m.c", c);
    assert_eq!((find(&syms, "MAX").kind, find(&syms, "MAX").line), (Kind::Const, 2));
    assert_eq!((find(&syms, "Point").kind, find(&syms, "Point").line), (Kind::Type, 6));
    assert_eq!((find(&syms, "Node").kind, find(&syms, "Node").line), (Kind::Struct, 8));
    let adds: Vec<(Kind, usize)> = syms.iter().filter(|s| s.name == "add").map(|s| (s.kind, s.line)).collect();
    assert_eq!(adds, vec![(Kind::Function, 10), (Kind::Function, 13)]);

    let cpp = "namespace geo {\nclass Box {\npublic:\n  double volume() const;\n  void grow(double f) { s *= f; }\n  double s;\n};\n}\ndouble geo::Box::volume() const { return s * s * s; }\n";
    let syms = extract("src/box.cpp", cpp);
    assert_eq!((find(&syms, "geo").kind, find(&syms, "geo").line), (Kind::Module, 1));
    assert_eq!((find(&syms, "Box").kind, find(&syms, "Box").line), (Kind::Class, 2));
    let vols: Vec<(Kind, usize)> = syms.iter().filter(|s| s.name == "volume").map(|s| (s.kind, s.line)).collect();
    assert_eq!(vols, vec![(Kind::Method, 4), (Kind::Method, 9)]);
    assert_eq!((find(&syms, "grow").kind, find(&syms, "grow").line), (Kind::Method, 5));
    assert!(syms.iter().all(|s| s.name != "s"), "fields are not definitions");

    let rb = "module Shop\n  class Cart\n    def total\n      0\n    end\n  end\nend\n";
    let syms = extract("lib/cart.rb", rb);
    assert_eq!((find(&syms, "Shop").kind, find(&syms, "Shop").line), (Kind::Module, 1));
    assert_eq!((find(&syms, "Cart").kind, find(&syms, "Cart").line), (Kind::Class, 2));
    assert_eq!((find(&syms, "total").kind, find(&syms, "total").line), (Kind::Method, 3));
    assert!(extract("README.md", "class Foo\nfn bar()\n").is_empty(), "docs are not code");
}

fn ranking_sources() -> Vec<(String, String)> {
    let mut v = vec![(
        "src/core.rs".to_string(),
        "pub fn heavily_used_helper(x: u32) -> u32 { x }\npub fn rarely_touched_thing() {}\npub struct CoreConfig;\n".to_string(),
    )];
    for (i, name) in ["alpha", "beta", "gamma", "delta"].iter().enumerate() {
        v.push((
            format!("src/{name}.rs"),
            format!("pub fn {name}_entry() -> u32 {{\n    heavily_used_helper(1) + heavily_used_helper(2) + heavily_used_helper({i})\n}}\npub fn {name}_private_detail() {{}}\n"),
        ));
    }
    v.push(("src/lonely.rs".to_string(), "pub fn lonely_function_nobody_calls() {}\npub struct LonelyType;\n".to_string()));
    v
}

fn map_of(v: &[(String, String)]) -> RepoMap {
    RepoMap::from_sources(v.iter().map(|(p, s)| (p.as_str(), s.as_str())))
}

#[test]
fn ranking_puts_heavily_referenced_symbol_first() {
    let m = map_of(&ranking_sources());
    let r = m.ranked("");
    assert_eq!(r[0].symbol.name, "heavily_used_helper", "{:?}", r.iter().take(5).map(|x| (&x.symbol.name, x.score)).collect::<Vec<_>>());
    assert_eq!(r[0].path, "src/core.rs");
    assert!(r[0].score > r[1].score);
    let text = m.render("", 2000);
    assert!(text.starts_with("src/core.rs:\n  1: pub fn heavily_used_helper(x: u32) -> u32\n"), "{text}");
}

#[test]
fn rendering_respects_the_budget_and_keeps_whole_lines() {
    let mut v = ranking_sources();
    for i in 0..40 {
        v.push((format!("src/gen/mod{i}.rs"), format!("pub fn generated_function_number_{i}(a: u32, b: u32) -> u32 {{ a + b }}\npub struct GeneratedType{i} {{ x: u32 }}\n")));
    }
    let m = map_of(&v);
    let full = m.render("", 100_000);
    let full_lines: HashSet<&str> = full.lines().collect();
    let mut prev = 0;
    for budget in [0usize, 5, 20, 50, 100, 200, 400] {
        let out = m.render("", budget);
        assert!(out.len() <= budget * CHARS_PER_TOKEN, "budget {budget}: {} bytes", out.len());
        assert!(out.is_empty() || out.ends_with('\n'));
        for l in out.lines() {
            assert!(full_lines.contains(l), "line cut or invented: {l:?}");
        }
        assert!(out.len() >= prev, "a bigger budget never shows less");
        prev = out.len();
    }
    assert!(!m.render("", 50).is_empty());
    assert!(m.render("", 400).len() > 400 * CHARS_PER_TOKEN / 2, "the budget is used");
    assert!(full.len() > 400 * CHARS_PER_TOKEN);
}

#[test]
fn focus_boosts_a_file_and_identifiers() {
    let m = map_of(&ranking_sources());
    let plain = m.ranked("");
    assert_ne!(plain[0].path, "src/lonely.rs");
    let focused = m.ranked("please fix src/lonely.rs");
    assert_eq!(focused[0].path, "src/lonely.rs");
    let small = m.render("", 30);
    assert!(!small.contains("src/lonely.rs"), "{small}");
    let small = m.render("look at lonely.rs", 30);
    assert!(small.starts_with("src/lonely.rs:\n"), "{small}");
    let by_ident = m.ranked("why is gamma_private_detail slow?");
    assert_eq!(by_ident[0].symbol.name, "gamma_private_detail");
}

#[test]
fn cache_reuses_unchanged_files() {
    let src = "pub fn cached_once_marker_fn() {}\n";
    let a = RepoMap::from_sources([("src/c1.rs", src)]);
    let b = RepoMap::from_sources([("src/c1.rs", src), ("src/c2.rs", "pub fn other() {}\n")]);
    assert!(Arc::ptr_eq(&a.files()[0].tags, &b.files()[0].tags));
    // Same content under another language is parsed separately.
    let c = RepoMap::from_sources([("src/c1.py", src)]);
    assert!(!Arc::ptr_eq(&a.files()[0].tags, &c.files()[0].tags));
}

#[test]
fn map_of_workspace_state_sees_overlay_edits() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join("src/lib.rs"), "pub fn base_fn() {}\n").unwrap();
    std::fs::write(dir.path().join(".env"), "SECRET_TOKEN=1\n").unwrap();
    let base = BaseTree::index(dir.path(), &Default::default()).unwrap();
    let st = WorkspaceState::new(base).with_file("src/new.py", b"def added_in_overlay():\n    pass\n".to_vec());
    let out = render_state(&st, "", 500);
    assert!(out.contains("src/lib.rs:\n  1: pub fn base_fn()"), "{out}");
    assert!(out.contains("src/new.py:\n  1: def added_in_overlay()"), "{out}");
    assert!(!out.contains(".env"));
}

fn call(name: &str, args: Value) -> ToolCall {
    ToolCall { id: "t1".into(), name: name.into(), args }
}

#[tokio::test]
async fn repo_map_tool_maps_a_tiny_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("tiny");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("src/lib.rs"), "pub struct Ledger { total: u64 }\n\nimpl Ledger {\n    pub fn record_entry(&mut self, amount: u64) {\n        self.total += amount;\n    }\n}\n").unwrap();
    std::fs::write(repo.join("src/main.rs"), "fn main() {\n    let mut l = tiny::Ledger { total: 0 };\n    l.record_entry(5);\n}\n").unwrap();
    let engine = Engine::new(EngineConfig::default_in(dir.path().join("data")));
    let project = engine.open_project(&repo, "tiny").unwrap();
    let base = BaseTree::index(&repo, &HashMemo::default()).unwrap();
    let ctx = ToolCtx {
        agent: "a1".into(),
        state: parking_lot::Mutex::new(WorkspaceState::new(base)),
        project,
        engine,
        guard: Arc::new(Guard::new(GuardPolicy::default())),
        bus: Arc::new(Bus::default()),
        emit: Arc::new(|_| {}),
        notes: Default::default(),
        speculate: false,
        requests: None,
        last_check: Default::default(),
        scope: vec![],
        writable: vec![],
        target: None,
    };
    assert!(specs().iter().any(|t| t.name == "repo_map"));

    let out = ctx.execute(&call("repo_map", json!({}))).await;
    assert!(out.ok, "{}", out.content);
    assert!(out.content.contains("src/lib.rs:\n  1: pub struct Ledger\n  3: impl Ledger\n    4: pub fn record_entry(&mut self, amount: u64)\n"), "{}", out.content);
    assert!(out.content.contains("src/main.rs:\n  1: fn main()"), "{}", out.content);
    // The most referenced file comes first.
    assert!(out.content.find("src/lib.rs").unwrap() < out.content.find("src/main.rs").unwrap(), "{}", out.content);

    // The map follows the agent's edits, a focus reorders it, and the budget holds.
    ctx.execute(&call("write_file", json!({"path": "src/audit.py", "content": "def audit_ledger(rows):\n    return len(rows)\n"}))).await;
    let out = ctx.execute(&call("repo_map", json!({"focus": "src/audit.py", "max_tokens": 1000}))).await;
    assert!(out.content.contains("src/audit.py:\n  1: def audit_ledger(rows)"), "{}", out.content);
    assert!(out.content.find("src/audit.py").unwrap() < out.content.find("src/lib.rs").unwrap(), "{}", out.content);
    let small = ctx.execute(&call("repo_map", json!({"max_tokens": "100"}))).await;
    assert!(small.content.len() <= 100 * CHARS_PER_TOKEN, "{}", small.content);
}

#[test]
fn worker_prompt_repo_map_is_short_and_focused() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    for i in 0..60 {
        std::fs::write(dir.path().join(format!("src/m{i}.rs")), format!("pub fn module_function_{i}(input: &str) -> usize {{ input.len() }}\npub struct ModuleState{i};\n")).unwrap();
    }
    std::fs::write(dir.path().join("src/target.rs"), "pub fn the_task_target() {}\n").unwrap();
    let base = BaseTree::index(dir.path(), &Default::default()).unwrap();
    let st = WorkspaceState::new(base);
    let s = throng_harness::agent::repo_map_section(&st, "Fix the bug in src/target.rs", DEFAULT_PROMPT_TOKENS);
    assert!(s.starts_with("\nRepository map"), "{s}");
    let map = s.split_once(":\n").unwrap().1;
    assert!(map.len() <= DEFAULT_PROMPT_TOKENS * CHARS_PER_TOKEN);
    assert!(map.starts_with("src/target.rs:\n  1: pub fn the_task_target()\n"), "{map}");
    let empty = WorkspaceState::new(BaseTree::index(tempfile::tempdir().unwrap().path(), &Default::default()).unwrap());
    assert!(throng_harness::agent::repo_map_section(&empty, "anything", 1000).is_empty());
}
