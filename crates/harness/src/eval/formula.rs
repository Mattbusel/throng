//! Formula-shaped candidates in a quality-diversity archive, with and without
//! semantic deduplication by equality saturation.
//!
//! * [`parse`]      python-syntax formulas (`x**2 + c0*sin(y)`) into [`Expr`]
//! * [`EGraphIndex`] one persistent `egg` e-graph: a candidate whose e-class
//!   equals an earlier candidate's is a semantic duplicate (sound: only
//!   rewrites that hold on positive reals are used; incomplete: a duplicate the
//!   bounded saturation cannot prove equal is kept)
//! * [`fit`]        free constants `c0, c1, ..` fitted by Nelder-Mead (stands
//!   in for PySR, which needs Julia)
//! * [`Archive`]    MAP-Elites grid over (size, depth) (stands in for pyribs)
//! * arms `fsamp:k` (incumbent: only literal-text duplicates are skipped) and
//!   `fsamp-eg:k` (e-graph duplicates are rejected before evaluation and shown
//!   to the model as already tried). Both make at most k model calls.

use super::arms::{Arm, ArmCtx, ArmOutput, CallError};
use super::checkers::final_answer;
use super::suite::Task;
use crate::llm::Message;
use anyhow::{bail, Context, Result};
use egg::{define_language, rewrite as rw, Analysis, DidMerge, EGraph, Id, RecExpr, Rewrite, Runner, Symbol};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

// ---------------------------------------------------------------- syntax

#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    Num(f64),
    Var(String),
    Neg(Box<Expr>),
    Bin(char, Box<Expr>, Box<Expr>),
    Fun(&'static str, Box<Expr>),
}

const FUNS: [&str; 5] = ["sin", "cos", "exp", "log", "sqrt"];

struct P<'a> {
    s: &'a [u8],
    i: usize,
    depth: usize,
}

impl P<'_> {
    fn ws(&mut self) {
        while self.s.get(self.i).is_some_and(|c| c.is_ascii_whitespace()) {
            self.i += 1;
        }
    }
    fn eat(&mut self, t: &str) -> bool {
        self.ws();
        if self.s[self.i..].starts_with(t.as_bytes()) {
            self.i += t.len();
            true
        } else {
            false
        }
    }
    fn peek(&mut self) -> Option<u8> {
        self.ws();
        self.s.get(self.i).copied()
    }
    fn sum(&mut self) -> Result<Expr> {
        let mut l = self.prod()?;
        loop {
            match self.peek() {
                Some(b'+') => {
                    self.i += 1;
                    l = Expr::Bin('+', l.into(), self.prod()?.into());
                }
                Some(b'-') => {
                    self.i += 1;
                    l = Expr::Bin('-', l.into(), self.prod()?.into());
                }
                _ => return Ok(l),
            }
        }
    }
    fn prod(&mut self) -> Result<Expr> {
        let mut l = self.unary()?;
        loop {
            self.ws();
            if self.s[self.i..].starts_with(b"**") {
                return Ok(l);
            }
            match self.peek() {
                Some(b'*') => {
                    self.i += 1;
                    l = Expr::Bin('*', l.into(), self.unary()?.into());
                }
                Some(b'/') => {
                    self.i += 1;
                    l = Expr::Bin('/', l.into(), self.unary()?.into());
                }
                _ => return Ok(l),
            }
        }
    }
    fn unary(&mut self) -> Result<Expr> {
        match self.peek() {
            Some(b'-') => {
                self.i += 1;
                Ok(Expr::Neg(self.unary()?.into()))
            }
            Some(b'+') => {
                self.i += 1;
                self.unary()
            }
            _ => self.power(),
        }
    }
    fn power(&mut self) -> Result<Expr> {
        let b = self.atom()?;
        if self.eat("**") || self.eat("^") {
            // Right associative; the exponent may carry a sign.
            let e = self.unary()?;
            return Ok(Expr::Bin('^', b.into(), e.into()));
        }
        Ok(b)
    }
    fn atom(&mut self) -> Result<Expr> {
        self.depth += 1;
        if self.depth > 200 {
            bail!("formula nests too deeply");
        }
        let r = self.atom_inner();
        self.depth -= 1;
        r
    }
    fn atom_inner(&mut self) -> Result<Expr> {
        let Some(c) = self.peek() else { bail!("unexpected end of formula") };
        if c == b'(' {
            self.i += 1;
            let e = self.sum()?;
            if !self.eat(")") {
                bail!("missing ')'");
            }
            return Ok(e);
        }
        let start = self.i;
        if c.is_ascii_digit() || c == b'.' {
            while self.s.get(self.i).is_some_and(|c| c.is_ascii_digit() || *c == b'.') {
                self.i += 1;
            }
            if matches!(self.s.get(self.i), Some(b'e' | b'E')) {
                let save = self.i;
                self.i += 1;
                if matches!(self.s.get(self.i), Some(b'+' | b'-')) {
                    self.i += 1;
                }
                if self.s.get(self.i).is_some_and(u8::is_ascii_digit) {
                    while self.s.get(self.i).is_some_and(u8::is_ascii_digit) {
                        self.i += 1;
                    }
                } else {
                    self.i = save;
                }
            }
            let t = std::str::from_utf8(&self.s[start..self.i])?;
            return Ok(Expr::Num(t.parse::<f64>().with_context(|| format!("number '{t}'"))?));
        }
        if c.is_ascii_alphabetic() || c == b'_' {
            while self.s.get(self.i).is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_' || *c == b'.') {
                self.i += 1;
            }
            let mut name = std::str::from_utf8(&self.s[start..self.i])?.to_string();
            if let Some(n) = name.strip_prefix("math.").or_else(|| name.strip_prefix("np.")).or_else(|| name.strip_prefix("numpy.")) {
                name = n.to_string();
            }
            if self.peek() == Some(b'(') {
                let Some(f) = FUNS.iter().find(|f| **f == name) else { bail!("unknown function '{name}'") };
                self.i += 1;
                let a = self.sum()?;
                if !self.eat(")") {
                    bail!("missing ')'");
                }
                return Ok(Expr::Fun(f, a.into()));
            }
            return Ok(match name.as_str() {
                "pi" => Expr::Num(std::f64::consts::PI),
                "e" => Expr::Num(std::f64::consts::E),
                _ => Expr::Var(name),
            });
        }
        bail!("unexpected '{}' in formula", c as char)
    }
}

pub fn parse(text: &str) -> Result<Expr> {
    let t = text.trim().trim_matches('`').trim();
    // "y = ..." and "f(x) = ..." keep the right side.
    let t = match t.rsplit_once('=') {
        Some((l, r)) if !l.contains(['(', '=']) || l.contains(')') => r,
        _ => t,
    };
    if t.len() > 2000 {
        bail!("formula too long");
    }
    let mut p = P { s: t.as_bytes(), i: 0, depth: 0 };
    let e = p.sum()?;
    p.ws();
    if p.i != t.len() {
        bail!("trailing text '{}' after the formula", &t[p.i..]);
    }
    Ok(e)
}

impl Expr {
    pub fn size(&self) -> usize {
        match self {
            Expr::Num(_) | Expr::Var(_) => 1,
            Expr::Neg(a) | Expr::Fun(_, a) => 1 + a.size(),
            Expr::Bin(_, a, b) => 1 + a.size() + b.size(),
        }
    }
    pub fn depth(&self) -> usize {
        match self {
            Expr::Num(_) | Expr::Var(_) => 1,
            Expr::Neg(a) | Expr::Fun(_, a) => 1 + a.depth(),
            Expr::Bin(_, a, b) => 1 + a.depth().max(b.depth()),
        }
    }
    fn vars(&self, out: &mut Vec<String>) {
        match self {
            Expr::Num(_) => {}
            Expr::Var(v) => {
                if !out.contains(v) {
                    out.push(v.clone())
                }
            }
            Expr::Neg(a) | Expr::Fun(_, a) => a.vars(out),
            Expr::Bin(_, a, b) => {
                a.vars(out);
                b.vars(out)
            }
        }
    }
    pub fn eval(&self, env: &dyn Fn(&str) -> f64) -> f64 {
        match self {
            Expr::Num(v) => *v,
            Expr::Var(n) => env(n),
            Expr::Neg(a) => -a.eval(env),
            Expr::Fun(f, a) => {
                let x = a.eval(env);
                match *f {
                    "sin" => x.sin(),
                    "cos" => x.cos(),
                    "exp" => x.exp(),
                    "log" => x.ln(),
                    _ => x.sqrt(),
                }
            }
            Expr::Bin(op, a, b) => {
                let (x, y) = (a.eval(env), b.eval(env));
                match op {
                    '+' => x + y,
                    '-' => x - y,
                    '*' => x * y,
                    '/' => x / y,
                    _ => x.powf(y),
                }
            }
        }
    }
    /// Python text, with `c<i>` replaced by `consts[i]` when given.
    pub fn show(&self, consts: Option<&BTreeMap<String, f64>>) -> String {
        match self {
            Expr::Num(v) => fmt_num(*v),
            Expr::Var(n) => match consts.and_then(|c| c.get(n)) {
                Some(v) => format!("({})", fmt_num(*v)),
                None => n.clone(),
            },
            Expr::Neg(a) => format!("(-{})", a.show(consts)),
            Expr::Fun(f, a) => format!("{f}({})", a.show(consts)),
            Expr::Bin(op, a, b) => format!("({} {} {})", a.show(consts), if *op == '^' { "**".to_string() } else { op.to_string() }, b.show(consts)),
        }
    }
}

fn fmt_num(v: f64) -> String {
    if v == v.trunc() && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

/// Free constants: variables named `c` followed by digits.
pub fn is_const_name(n: &str) -> bool {
    n.len() > 1 && n.starts_with('c') && n[1..].bytes().all(|b| b.is_ascii_digit())
}

// ---------------------------------------------------------------- e-graph

define_language! {
    pub enum Math {
        "+" = Add([Id; 2]),
        "-" = Sub([Id; 2]),
        "*" = Mul([Id; 2]),
        "/" = Div([Id; 2]),
        "^" = Pow([Id; 2]),
        "neg" = Neg(Id),
        "sin" = Sin(Id),
        "cos" = Cos(Id),
        "exp" = Exp(Id),
        "log" = Log(Id),
        "sqrt" = Sqrt(Id),
        // Numbers and variables; numbers are folded by `Fold`.
        Leaf(Symbol),
    }
}

fn leaf_value(s: &str) -> Option<f64> {
    let b = s.as_bytes().first()?;
    (b.is_ascii_digit() || *b == b'-' || *b == b'.').then(|| s.parse::<f64>().ok()).flatten()
}

#[derive(Default)]
pub struct Fold;

impl Analysis<Math> for Fold {
    type Data = Option<f64>;

    fn merge(&mut self, to: &mut Self::Data, from: Self::Data) -> DidMerge {
        egg::merge_option(to, from, |_, _| DidMerge(false, false))
    }

    fn make(g: &mut EGraph<Math, Self>, n: &Math, _id: Id) -> Self::Data {
        let x = |i: &Id| g[*i].data;
        let v = match n {
            Math::Leaf(s) => leaf_value(s.as_str())?,
            Math::Add([a, b]) => x(a)? + x(b)?,
            Math::Sub([a, b]) => x(a)? - x(b)?,
            Math::Mul([a, b]) => x(a)? * x(b)?,
            Math::Div([a, b]) if x(b)? != 0.0 => x(a)? / x(b)?,
            Math::Pow([a, b]) if x(a)? > 0.0 => x(a)?.powf(x(b)?),
            Math::Neg(a) => -x(a)?,
            _ => return None,
        };
        v.is_finite().then_some(v)
    }

    fn modify(g: &mut EGraph<Math, Self>, id: Id) {
        if let Some(v) = g[id].data {
            let leaf = g.add(Math::Leaf(Symbol::from(fmt_num(v))));
            g.union(id, leaf);
        }
    }
}

fn rules() -> Vec<Rewrite<Math, Fold>> {
    let mut r = vec![
        rw!("add-comm"; "(+ ?a ?b)" => "(+ ?b ?a)"),
        rw!("mul-comm"; "(* ?a ?b)" => "(* ?b ?a)"),
        rw!("add-assoc"; "(+ (+ ?a ?b) ?c)" => "(+ ?a (+ ?b ?c))"),
        rw!("mul-assoc"; "(* (* ?a ?b) ?c)" => "(* ?a (* ?b ?c))"),
        rw!("distrib"; "(* ?a (+ ?b ?c))" => "(+ (* ?a ?b) (* ?a ?c))"),
        rw!("factor"; "(+ (* ?a ?b) (* ?a ?c))" => "(* ?a (+ ?b ?c))"),
        rw!("sub-add"; "(- ?a ?b)" => "(+ ?a (neg ?b))"),
        rw!("neg-neg"; "(neg (neg ?a))" => "?a"),
        rw!("neg-mul"; "(neg ?a)" => "(* -1 ?a)"),
        rw!("add-0"; "(+ ?a 0)" => "?a"),
        rw!("mul-1"; "(* ?a 1)" => "?a"),
        rw!("mul-0"; "(* ?a 0)" => "0"),
        rw!("add-self"; "(+ ?a ?a)" => "(* 2 ?a)"),
        rw!("mul-self"; "(* ?a ?a)" => "(^ ?a 2)"),
        rw!("div-mul"; "(/ ?a ?b)" => "(* ?a (^ ?b -1))"),
        rw!("sqrt-pow"; "(sqrt ?a)" => "(^ ?a 0.5)"),
        rw!("pow-1"; "(^ ?a 1)" => "?a"),
        rw!("pow-pow"; "(^ (^ ?a ?m) ?n)" => "(^ ?a (* ?m ?n))"),
        rw!("pow-mul"; "(^ (* ?a ?b) ?n)" => "(* (^ ?a ?n) (^ ?b ?n))"),
        rw!("pow-add"; "(* (^ ?a ?m) (^ ?a ?n))" => "(^ ?a (+ ?m ?n))"),
        rw!("exp-log"; "(exp (log ?a))" => "?a"),
    ];
    // x * x^n = x^(n+1) needs the bare factor as x^1.
    r.push(rw!("mul-pow-l"; "(* ?a (^ ?a ?n))" => "(^ ?a (+ ?n 1))"));
    r
}

fn to_rec(e: &Expr, out: &mut RecExpr<Math>) -> Id {
    match e {
        Expr::Num(v) => out.add(Math::Leaf(Symbol::from(fmt_num(*v)))),
        Expr::Var(n) => out.add(Math::Leaf(Symbol::from(n.as_str()))),
        Expr::Neg(a) => {
            let a = to_rec(a, out);
            out.add(Math::Neg(a))
        }
        Expr::Fun(f, a) => {
            let a = to_rec(a, out);
            out.add(match *f {
                "sin" => Math::Sin(a),
                "cos" => Math::Cos(a),
                "exp" => Math::Exp(a),
                "log" => Math::Log(a),
                _ => Math::Sqrt(a),
            })
        }
        Expr::Bin(op, a, b) => {
            let (a, b) = (to_rec(a, out), to_rec(b, out));
            out.add(match op {
                '+' => Math::Add([a, b]),
                '-' => Math::Sub([a, b]),
                '*' => Math::Mul([a, b]),
                '/' => Math::Div([a, b]),
                _ => Math::Pow([a, b]),
            })
        }
    }
}

/// The e-graph of every candidate accepted so far.
pub struct EGraphIndex {
    g: Option<EGraph<Math, Fold>>,
    roots: Vec<Id>,
    rules: Vec<Rewrite<Math, Fold>>,
}

impl Default for EGraphIndex {
    fn default() -> Self {
        EGraphIndex { g: Some(EGraph::default()), roots: Vec::new(), rules: rules() }
    }
}

impl EGraphIndex {
    /// Add `e` and saturate (bounded). `Some(i)` is the index of the earliest
    /// earlier candidate proved equal to it, `None` when it is new.
    pub fn insert(&mut self, e: &Expr) -> Option<usize> {
        let mut g = self.g.take().expect("e-graph present");
        let mut rec = RecExpr::default();
        to_rec(e, &mut rec);
        let root = g.add_expr(&rec);
        g.rebuild();
        let runner = Runner::default().with_egraph(g).with_iter_limit(6).with_node_limit(6000).with_time_limit(Duration::from_millis(400)).run(&self.rules);
        let g = runner.egraph;
        let r = g.find(root);
        let dup = self.roots.iter().position(|p| g.find(*p) == r);
        self.roots.push(root);
        self.g = Some(g);
        dup
    }
}

// ---------------------------------------------------------------- fitting

/// Public data of a task: `vars` input names, rows of `vars..., y`.
#[derive(Clone, Debug)]
pub struct Data {
    pub vars: Vec<String>,
    pub rows: Vec<Vec<f64>>,
}

impl Data {
    pub fn from_task(task: &Task) -> Result<Data> {
        let t = task.public_tests.as_ref().context("task has no public_tests data")?;
        let vars: Vec<String> = t.get("vars").and_then(Value::as_array).context("public_tests.vars")?.iter().filter_map(|v| v.as_str().map(String::from)).collect();
        let rows: Vec<Vec<f64>> =
            t.get("points").and_then(Value::as_array).context("public_tests.points")?.iter().map(|r| r.as_array().map(|a| a.iter().filter_map(Value::as_f64).collect()).unwrap_or_default()).collect();
        if vars.is_empty() || rows.is_empty() || rows.iter().any(|r| r.len() != vars.len() + 1) {
            bail!("malformed public_tests data");
        }
        Ok(Data { vars, rows })
    }

    fn mse(&self, e: &Expr, consts: &BTreeMap<String, f64>) -> f64 {
        let mut s = 0.0;
        for r in &self.rows {
            let env = |n: &str| match self.vars.iter().position(|v| v == n) {
                Some(i) => r[i],
                None => consts.get(n).copied().unwrap_or(f64::NAN),
            };
            let d = e.eval(&env) - r[self.vars.len()];
            s += d * d;
        }
        let m = s / self.rows.len() as f64;
        if m.is_finite() {
            m
        } else {
            f64::INFINITY
        }
    }

    /// Mean squared error over the variance of y.
    pub fn nmse(&self, e: &Expr, consts: &BTreeMap<String, f64>) -> f64 {
        let ys: Vec<f64> = self.rows.iter().map(|r| r[self.vars.len()]).collect();
        let mean = ys.iter().sum::<f64>() / ys.len() as f64;
        let var = ys.iter().map(|y| (y - mean).powi(2)).sum::<f64>() / ys.len() as f64;
        self.mse(e, consts) / var.max(1e-300)
    }
}

/// Fit the free constants of `e` by Nelder-Mead from a few starts. Returns the
/// constants and the normalized error. Unknown variables make the error infinite.
pub fn fit(e: &Expr, data: &Data) -> (BTreeMap<String, f64>, f64) {
    let mut names = Vec::new();
    e.vars(&mut names);
    if names.iter().any(|n| !data.vars.contains(n) && !is_const_name(n)) {
        return (BTreeMap::new(), f64::INFINITY);
    }
    let cs: Vec<String> = names.into_iter().filter(|n| is_const_name(n)).collect();
    let mk = |x: &[f64]| cs.iter().cloned().zip(x.iter().copied()).collect::<BTreeMap<_, _>>();
    if cs.is_empty() {
        let c = BTreeMap::new();
        let n = data.nmse(e, &c);
        return (c, n);
    }
    let f = |x: &[f64]| data.nmse(e, &mk(x));
    let mut best: (Vec<f64>, f64) = (vec![1.0; cs.len()], f64::INFINITY);
    for start in [1.0, -1.0, 0.1, 3.0, 10.0] {
        let (x, v) = nelder_mead(&f, &vec![start; cs.len()]);
        if v < best.1 {
            best = (x, v);
        }
        if best.1 < 1e-14 {
            break;
        }
    }
    (mk(&best.0), best.1)
}

fn nelder_mead(f: &dyn Fn(&[f64]) -> f64, x0: &[f64]) -> (Vec<f64>, f64) {
    let n = x0.len();
    let mut pts: Vec<(Vec<f64>, f64)> = Vec::new();
    pts.push((x0.to_vec(), f(x0)));
    for i in 0..n {
        let mut x = x0.to_vec();
        x[i] += if x[i].abs() > 1e-9 { 0.25 * x[i] } else { 0.1 };
        let v = f(&x);
        pts.push((x, v));
    }
    let cmp = |a: &(Vec<f64>, f64), b: &(Vec<f64>, f64)| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal);
    for _ in 0..400 * n {
        pts.sort_by(cmp);
        if pts[n].1.is_finite() && (pts[n].1 - pts[0].1).abs() < 1e-18 * (1.0 + pts[0].1.abs()) {
            break;
        }
        let cen: Vec<f64> = (0..n).map(|j| pts[..n].iter().map(|p| p.0[j]).sum::<f64>() / n as f64).collect();
        let at = |t: f64| -> Vec<f64> { (0..n).map(|j| cen[j] + t * (pts[n].0[j] - cen[j])).collect() };
        let xr = at(-1.0);
        let fr = f(&xr);
        if fr < pts[0].1 {
            let xe = at(-2.0);
            let fe = f(&xe);
            pts[n] = if fe < fr { (xe, fe) } else { (xr, fr) };
        } else if fr < pts[n - 1].1 {
            pts[n] = (xr, fr);
        } else {
            let xc = if fr < pts[n].1 { at(-0.5) } else { at(0.5) };
            let fc = f(&xc);
            if fc < pts[n].1.min(fr) {
                pts[n] = (xc, fc);
            } else {
                let b = pts[0].0.clone();
                for p in pts.iter_mut().skip(1) {
                    p.0 = (0..n).map(|j| b[j] + 0.5 * (p.0[j] - b[j])).collect();
                    p.1 = f(&p.0);
                }
            }
        }
    }
    pts.sort_by(cmp);
    pts.swap_remove(0)
}

// ---------------------------------------------------------------- archive

#[derive(Clone, Debug)]
pub struct Elite {
    pub text: String,
    pub fitted: String,
    pub nmse: f64,
}

/// MAP-Elites grid: one elite per (size bucket, depth bucket) cell.
#[derive(Default)]
pub struct Archive {
    cells: BTreeMap<(usize, usize), Elite>,
}

impl Archive {
    pub fn descriptor(e: &Expr) -> (usize, usize) {
        ((e.size() / 4).min(7), (e.depth() / 2).min(5))
    }
    /// Whether the candidate took its cell.
    pub fn add(&mut self, cell: (usize, usize), el: Elite) -> bool {
        match self.cells.get(&cell) {
            Some(old) if old.nmse <= el.nmse => false,
            _ => {
                self.cells.insert(cell, el);
                true
            }
        }
    }
    pub fn len(&self) -> usize {
        self.cells.len()
    }
    pub fn is_empty(&self) -> bool {
        self.cells.is_empty()
    }
    /// Elites by error, best first.
    pub fn ranked(&self) -> Vec<&Elite> {
        let mut v: Vec<&Elite> = self.cells.values().collect();
        v.sort_by(|a, b| a.nmse.partial_cmp(&b.nmse).unwrap_or(std::cmp::Ordering::Equal));
        v
    }
}

// ---------------------------------------------------------------- arms

/// Counters of one run; `unique` counts semantically distinct parsed
/// candidates by the e-graph in both arms (so the arms are comparable).
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Stats {
    pub samples: u64,
    pub unparsed: u64,
    pub evaluated: u64,
    pub rejected_duplicates: u64,
    pub unique_semantics: u64,
}

pub struct FormulaSearch {
    pub k: u64,
    pub egraph: bool,
}

pub struct Search<'a> {
    egraph_on: bool,
    data: &'a Data,
    index: EGraphIndex,
    seen_text: Vec<String>,
    pub archive: Archive,
    pub stats: Stats,
    /// Formulas the model is told were already tried.
    pub tried: Vec<String>,
}

pub enum Outcome {
    Unparsed(String),
    Duplicate(usize),
    Evaluated { nmse: f64, fitted: String },
}

impl<'a> Search<'a> {
    pub fn new(data: &'a Data, egraph_on: bool) -> Search<'a> {
        Search { egraph_on, data, index: EGraphIndex::default(), seen_text: Vec::new(), archive: Archive::default(), stats: Stats::default(), tried: Vec::new() }
    }

    /// One child: parse, deduplicate, fit, evaluate, archive.
    pub fn offer(&mut self, text: &str) -> Outcome {
        self.stats.samples += 1;
        let e = match parse(text) {
            Ok(e) => e,
            Err(err) => {
                self.stats.unparsed += 1;
                return Outcome::Unparsed(err.to_string());
            }
        };
        let canon = e.show(None);
        // Every arm skips a literal repeat; only the e-graph arm sees through rewrites.
        let literal = self.seen_text.iter().position(|t| *t == canon);
        let semantic = self.index.insert(&e);
        if semantic.is_none() {
            self.stats.unique_semantics += 1;
        }
        let dup = if self.egraph_on { semantic } else { literal };
        if let Some(i) = dup {
            self.stats.rejected_duplicates += 1;
            if self.egraph_on {
                self.tried.push(canon);
            }
            return Outcome::Duplicate(i);
        }
        self.seen_text.push(canon.clone());
        self.stats.evaluated += 1;
        let (consts, nmse) = fit(&e, self.data);
        let fitted = e.show(Some(&consts));
        self.tried.push(canon.clone());
        self.archive.add(Archive::descriptor(&e), Elite { text: canon, fitted: fitted.clone(), nmse });
        Outcome::Evaluated { nmse, fitted }
    }
}

fn history(s: &Search, with_tried: bool) -> String {
    let mut p = String::new();
    let ranked = s.archive.ranked();
    if !ranked.is_empty() {
        p.push_str("\n\nBest formulas so far (normalized error on the data, lower is better; constants c0, c1, .. were fitted for you):\n");
        for e in ranked.iter().take(4) {
            p.push_str(&format!("- {}  error {:.3e}\n", e.text, e.nmse));
        }
    }
    if with_tried && !s.tried.is_empty() {
        p.push_str("\nAlready tried, including rewrites of the same function (do not repeat these or algebraic rearrangements of them):\n");
        for t in s.tried.iter().rev().take(12) {
            p.push_str(&format!("- {t}\n"));
        }
    }
    p.push_str("\nPropose ONE new formula, different from the above, that fits the data better. Use free constants named c0, c1, .. when needed. End with a line: ANSWER: <formula>");
    p
}

#[async_trait::async_trait]
impl Arm for FormulaSearch {
    fn name(&self) -> String {
        format!("{}:{}", if self.egraph { "fsamp-eg" } else { "fsamp" }, self.k)
    }

    async fn solve(&self, task: &Task, ctx: &ArmCtx) -> Result<ArmOutput> {
        let data = Data::from_task(task)?;
        let mut s = Search::new(&data, self.egraph);
        let base = ctx.prompt(task);
        let mut failure = None;
        for i in 0..self.k {
            let prompt = format!("{base}{}", history(&s, self.egraph));
            match ctx.call(0, vec![Message::user(prompt)], i).await {
                Ok(text) => {
                    let formula = final_answer(&text).unwrap_or_else(|| text.lines().last().unwrap_or("").to_string());
                    let r = s.offer(&formula);
                    ctx.note(json!({"sample": i, "formula": formula, "outcome": match &r {
                        Outcome::Unparsed(e) => json!({"unparsed": e}),
                        Outcome::Duplicate(j) => json!({"duplicate_of": j}),
                        Outcome::Evaluated { nmse, fitted } => json!({"nmse": nmse, "fitted": fitted}),
                    }}));
                }
                Err(CallError::Budget(_)) => break,
                Err(e) => {
                    failure = Some(e);
                    break;
                }
            }
        }
        ctx.note(json!({"stats": {"samples": s.stats.samples, "unparsed": s.stats.unparsed, "evaluated": s.stats.evaluated,
            "rejected_duplicates": s.stats.rejected_duplicates, "unique_semantics": s.stats.unique_semantics, "archive_cells": s.archive.len()}}));
        match s.archive.ranked().first() {
            Some(best) => Ok(ctx.output(format!("ANSWER: {}", best.fitted))),
            None => match failure {
                Some(e) if s.stats.samples == 0 => Err(e.into()),
                _ => Ok(ctx.output(String::new())),
            },
        }
    }
}

fn k_of(p: &str) -> Result<u64> {
    match p.parse::<u64>() {
        Ok(k) if (1..=1000).contains(&k) => Ok(k),
        _ => bail!("expected a sample count, as in fsamp:6 or fsamp-eg:6 (got '{p}')"),
    }
}

pub(super) fn arm(p: &str, egraph: bool) -> Result<Arc<dyn Arm>> {
    Ok(Arc::new(FormulaSearch { k: k_of(p)?, egraph }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dup(a: &str, b: &str) -> bool {
        let mut i = EGraphIndex::default();
        i.insert(&parse(a).unwrap());
        i.insert(&parse(b).unwrap()).is_some()
    }

    #[test]
    fn parses_python_syntax() {
        let e = parse("y = 2*x**2 + -c0/sin(x)^2").unwrap();
        let env = |n: &str| if n == "x" { 1.0 } else { 3.0 };
        let want = 2.0 + -3.0 / (1f64.sin().powi(2));
        assert!((e.eval(&env) - want).abs() < 1e-12);
        assert_eq!(parse("2**3**2").unwrap().eval(&|_| 0.0), 512.0);
        assert_eq!(parse("-2**2").unwrap().eval(&|_| 0.0), -4.0);
        assert!(parse("x +").is_err());
        assert!(parse("__import__('os')").is_err());
        assert!(parse("foo(x)").is_err());
    }

    #[test]
    fn egraph_sees_through_algebra() {
        assert!(dup("x*(y+z)", "z*x + y*x"));
        assert!(dup("x**2", "x*x"));
        assert!(dup("x + x", "2*x"));
        assert!(dup("(a+b)+c", "c+(b+a)"));
        assert!(dup("x/y", "x*y**-1"));
        assert!(dup("sqrt(x)", "x**0.5"));
        assert!(dup("1/2*x", "x/2"));
        assert!(dup("x - y", "-y + x"));
    }

    #[test]
    fn egraph_keeps_different_functions() {
        assert!(!dup("x + 1", "x + 2"));
        assert!(!dup("x*y", "x+y"));
        assert!(!dup("sin(x)", "cos(x)"));
        assert!(!dup("x**2", "x**3"));
        assert!(!dup("x/y", "y/x"));
    }

    fn data() -> Data {
        let rows = (1..=12).map(|i| {
            let x = i as f64 * 0.5;
            vec![x, 3.0 * x * x + 2.0]
        });
        Data { vars: vec!["x".into()], rows: rows.collect() }
    }

    #[test]
    fn fits_constants() {
        let (c, err) = fit(&parse("c0*x**2 + c1").unwrap(), &data());
        assert!(err < 1e-9, "{err}");
        assert!((c["c0"] - 3.0).abs() < 1e-3 && (c["c1"] - 2.0).abs() < 1e-3);
        assert!(fit(&parse("q*x").unwrap(), &data()).1.is_infinite());
    }

    #[test]
    fn archive_keeps_one_elite_per_cell() {
        let mut a = Archive::default();
        let el = |n| Elite { text: "t".into(), fitted: "t".into(), nmse: n };
        assert!(a.add((0, 0), el(1.0)));
        assert!(!a.add((0, 0), el(2.0)));
        assert!(a.add((0, 0), el(0.5)));
        assert!(a.add((1, 0), el(9.0)));
        assert_eq!(a.len(), 2);
        assert_eq!(a.ranked()[0].nmse, 0.5);
    }

    #[test]
    fn dedupe_rejects_rewrites_only_in_the_egraph_arm() {
        let d = data();
        let children = ["c0*x**2 + c1", "x*x*c0 + c1", "c1 + c0*(x*x)", "c0*x + c1"];
        let mut with = Search::new(&d, true);
        let mut without = Search::new(&d, false);
        for c in children {
            with.offer(c);
            without.offer(c);
        }
        assert_eq!(with.stats.evaluated, 2);
        assert_eq!(with.stats.rejected_duplicates, 2);
        assert_eq!(without.stats.evaluated, 4);
        // Both measure the same number of distinct functions.
        assert_eq!(with.stats.unique_semantics, 2);
        assert_eq!(without.stats.unique_semantics, 2);
        assert!(with.archive.ranked()[0].nmse < 1e-9);
    }

    #[test]
    fn unparseable_children_are_counted_not_evaluated() {
        let d = data();
        let mut s = Search::new(&d, true);
        assert!(matches!(s.offer("not a formula ((("), Outcome::Unparsed(_)));
        assert_eq!((s.stats.samples, s.stats.unparsed, s.stats.evaluated), (1, 1, 0));
    }

    #[test]
    fn arm_names_and_parameters() {
        assert_eq!(super::super::arms::arm("fsamp:6").unwrap().name(), "fsamp:6");
        assert_eq!(super::super::arms::arm("fsamp-eg:6").unwrap().name(), "fsamp-eg:6");
        assert!(super::super::arms::arm("fsamp-eg").is_err());
    }
}
