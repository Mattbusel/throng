//! Arithmetic expressions over named nodes: point evaluation and sound
//! interval evaluation. Interval results are mathematical guarantees given
//! the inputs' supports; point results feed the Monte Carlo.
//!
//! Grammar: `expr := term (('+'|'-') term)*`, `term := unary (('*'|'/') unary)*`,
//! `unary := '-' unary | pow`, `pow := primary ('^' unary)?`,
//! `primary := number | ident | ident '(' expr (',' expr)* ')' | '(' expr ')'`.
//! Functions: `min`, `max` (n-ary), `floor`, `ceil`, `exp`, `ln`, `sqrt`.

use anyhow::{bail, Result};
use std::collections::BTreeSet;

#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    Num(f64),
    Var(String),
    Neg(Box<Expr>),
    Bin(char, Box<Expr>, Box<Expr>),
    Call(String, Vec<Expr>),
}

const FUNCS: &[&str] = &["min", "max", "floor", "ceil", "exp", "ln", "sqrt"];

struct P<'a> {
    s: &'a [u8],
    i: usize,
}

impl<'a> P<'a> {
    fn ws(&mut self) {
        while self.i < self.s.len() && (self.s[self.i] as char).is_whitespace() {
            self.i += 1;
        }
    }
    fn peek(&mut self) -> Option<char> {
        self.ws();
        self.s.get(self.i).map(|c| *c as char)
    }
    fn eat(&mut self, c: char) -> bool {
        if self.peek() == Some(c) {
            self.i += 1;
            true
        } else {
            false
        }
    }
    fn expr(&mut self) -> Result<Expr> {
        let mut l = self.term()?;
        loop {
            if self.eat('+') {
                l = Expr::Bin('+', Box::new(l), Box::new(self.term()?));
            } else if self.eat('-') {
                l = Expr::Bin('-', Box::new(l), Box::new(self.term()?));
            } else {
                return Ok(l);
            }
        }
    }
    fn term(&mut self) -> Result<Expr> {
        let mut l = self.unary()?;
        loop {
            if self.eat('*') {
                l = Expr::Bin('*', Box::new(l), Box::new(self.unary()?));
            } else if self.eat('/') {
                l = Expr::Bin('/', Box::new(l), Box::new(self.unary()?));
            } else {
                return Ok(l);
            }
        }
    }
    fn unary(&mut self) -> Result<Expr> {
        if self.eat('-') {
            return Ok(Expr::Neg(Box::new(self.unary()?)));
        }
        let b = self.primary()?;
        if self.eat('^') {
            return Ok(Expr::Bin('^', Box::new(b), Box::new(self.unary()?)));
        }
        Ok(b)
    }
    fn primary(&mut self) -> Result<Expr> {
        match self.peek() {
            Some('(') => {
                self.i += 1;
                let e = self.expr()?;
                if !self.eat(')') {
                    bail!("expected ')' at {}", self.i);
                }
                Ok(e)
            }
            Some(c) if c.is_ascii_digit() || c == '.' => {
                let st = self.i;
                while self.i < self.s.len() {
                    let c = self.s[self.i] as char;
                    let exp_sign = (c == '+' || c == '-') && self.i > st && matches!(self.s[self.i - 1] as char, 'e' | 'E');
                    if c.is_ascii_digit() || c == '.' || c == 'e' || c == 'E' || exp_sign {
                        self.i += 1;
                    } else {
                        break;
                    }
                }
                let t = std::str::from_utf8(&self.s[st..self.i]).unwrap();
                Ok(Expr::Num(t.parse().map_err(|_| anyhow::anyhow!("bad number '{t}'"))?))
            }
            Some(c) if c.is_ascii_alphabetic() || c == '_' => {
                let st = self.i;
                while self.i < self.s.len() {
                    let c = self.s[self.i] as char;
                    if c.is_ascii_alphanumeric() || c == '_' || c == '.' {
                        self.i += 1;
                    } else {
                        break;
                    }
                }
                let name = std::str::from_utf8(&self.s[st..self.i]).unwrap().to_string();
                if self.eat('(') {
                    if !FUNCS.contains(&name.as_str()) {
                        bail!("unknown function '{name}'");
                    }
                    let mut args = vec![self.expr()?];
                    while self.eat(',') {
                        args.push(self.expr()?);
                    }
                    if !self.eat(')') {
                        bail!("expected ')' after arguments of {name}");
                    }
                    let n = args.len();
                    if matches!(name.as_str(), "floor" | "ceil" | "exp" | "ln" | "sqrt") && n != 1 {
                        bail!("{name} takes one argument");
                    }
                    if n == 0 {
                        bail!("{name} needs arguments");
                    }
                    Ok(Expr::Call(name, args))
                } else {
                    Ok(Expr::Var(name))
                }
            }
            other => bail!("unexpected {:?} at {}", other, self.i),
        }
    }
}

pub fn parse(s: &str) -> Result<Expr> {
    let mut p = P { s: s.as_bytes(), i: 0 };
    let e = p.expr()?;
    p.ws();
    if p.i != s.len() {
        bail!("trailing input at {} in '{s}'", p.i);
    }
    Ok(e)
}

impl Expr {
    pub fn vars(&self) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        self.collect(&mut out);
        out
    }
    fn collect(&self, out: &mut BTreeSet<String>) {
        match self {
            Expr::Num(_) => {}
            Expr::Var(v) => {
                out.insert(v.clone());
            }
            Expr::Neg(a) => a.collect(out),
            Expr::Bin(_, a, b) => {
                a.collect(out);
                b.collect(out);
            }
            Expr::Call(_, a) => a.iter().for_each(|x| x.collect(out)),
        }
    }

    /// Point evaluation; `get` resolves a variable.
    pub fn eval(&self, get: &dyn Fn(&str) -> f64) -> f64 {
        match self {
            Expr::Num(x) => *x,
            Expr::Var(v) => get(v),
            Expr::Neg(a) => -a.eval(get),
            Expr::Bin(op, a, b) => {
                let (x, y) = (a.eval(get), b.eval(get));
                match op {
                    '+' => x + y,
                    '-' => x - y,
                    '*' => x * y,
                    '/' => {
                        if y == 0.0 {
                            if x == 0.0 {
                                0.0
                            } else {
                                f64::INFINITY * x.signum()
                            }
                        } else {
                            x / y
                        }
                    }
                    _ => x.powf(y),
                }
            }
            Expr::Call(f, args) => {
                let v: Vec<f64> = args.iter().map(|a| a.eval(get)).collect();
                match f.as_str() {
                    "min" => v.iter().cloned().fold(f64::INFINITY, f64::min),
                    "max" => v.iter().cloned().fold(f64::NEG_INFINITY, f64::max),
                    "floor" => v[0].floor(),
                    "ceil" => v[0].ceil(),
                    "exp" => v[0].exp(),
                    "ln" => v[0].ln(),
                    _ => v[0].sqrt(),
                }
            }
        }
    }

    /// Sound interval evaluation: the true value lies in the result whenever
    /// every variable lies in its interval.
    pub fn interval(&self, get: &dyn Fn(&str) -> (f64, f64)) -> (f64, f64) {
        match self {
            Expr::Num(x) => (*x, *x),
            Expr::Var(v) => get(v),
            Expr::Neg(a) => {
                let (l, h) = a.interval(get);
                (-h, -l)
            }
            Expr::Bin(op, a, b) => {
                let (al, ah) = a.interval(get);
                let (bl, bh) = b.interval(get);
                match op {
                    '+' => (al + bl, ah + bh),
                    '-' => (al - bh, ah - bl),
                    '*' => hull(&[mul(al, bl), mul(al, bh), mul(ah, bl), mul(ah, bh)]),
                    '/' => {
                        if bl <= 0.0 && bh >= 0.0 {
                            if bl == 0.0 && bh == 0.0 {
                                return (f64::NEG_INFINITY, f64::INFINITY);
                            }
                            if bl == 0.0 && al >= 0.0 {
                                // x / (0, bh] with x >= 0
                                return (if bh.is_infinite() { 0.0 } else { al / bh }, f64::INFINITY);
                            }
                            return (f64::NEG_INFINITY, f64::INFINITY);
                        }
                        hull(&[div(al, bl), div(al, bh), div(ah, bl), div(ah, bh)])
                    }
                    _ => {
                        // x^y: sound for x >= 0 with constant or any y via corner hull when x > 0.
                        if al >= 0.0 {
                            let c = [pw(al, bl), pw(al, bh), pw(ah, bl), pw(ah, bh)];
                            let mut r = hull(&c);
                            if al == 0.0 && bl <= 0.0 {
                                r.1 = f64::INFINITY;
                            }
                            r
                        } else if bl == bh && bl.fract() == 0.0 && bl >= 0.0 {
                            let n = bl as i32;
                            let c = [al.powi(n), ah.powi(n)];
                            let mut r = hull(&c);
                            if n % 2 == 0 && al < 0.0 && ah > 0.0 {
                                r.0 = 0.0;
                            }
                            r
                        } else {
                            (f64::NEG_INFINITY, f64::INFINITY)
                        }
                    }
                }
            }
            Expr::Call(f, args) => {
                let v: Vec<(f64, f64)> = args.iter().map(|a| a.interval(get)).collect();
                match f.as_str() {
                    "min" => (v.iter().map(|x| x.0).fold(f64::INFINITY, f64::min), v.iter().map(|x| x.1).fold(f64::INFINITY, f64::min)),
                    "max" => (v.iter().map(|x| x.0).fold(f64::NEG_INFINITY, f64::max), v.iter().map(|x| x.1).fold(f64::NEG_INFINITY, f64::max)),
                    "floor" => (v[0].0.floor(), v[0].1.floor()),
                    "ceil" => (v[0].0.ceil(), v[0].1.ceil()),
                    "exp" => (v[0].0.exp(), v[0].1.exp()),
                    "ln" => (if v[0].0 <= 0.0 { f64::NEG_INFINITY } else { v[0].0.ln() }, if v[0].1 <= 0.0 { f64::NEG_INFINITY } else { v[0].1.ln() }),
                    _ => (v[0].0.max(0.0).sqrt(), v[0].1.max(0.0).sqrt()),
                }
            }
        }
    }
}

fn mul(a: f64, b: f64) -> f64 {
    // 0 * inf counts as 0 (a zero factor dominates a bound at infinity).
    if a == 0.0 || b == 0.0 {
        0.0
    } else {
        a * b
    }
}

fn div(a: f64, b: f64) -> f64 {
    if a == 0.0 {
        0.0
    } else {
        a / b
    }
}

fn pw(a: f64, b: f64) -> f64 {
    if a == 0.0 && b > 0.0 {
        0.0
    } else {
        a.powf(b)
    }
}

fn hull(xs: &[f64]) -> (f64, f64) {
    let lo = xs.iter().cloned().filter(|x| !x.is_nan()).fold(f64::INFINITY, f64::min);
    let hi = xs.iter().cloned().filter(|x| !x.is_nan()).fold(f64::NEG_INFINITY, f64::max);
    if xs.iter().any(|x| x.is_nan()) {
        return (f64::NEG_INFINITY, f64::INFINITY);
    }
    (lo, hi)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(v: &str) -> f64 {
        match v {
            "a" => 2.0,
            "b" => 3.0,
            "c.d" => 0.5,
            _ => f64::NAN,
        }
    }

    #[test]
    fn parses_and_evaluates_with_precedence() {
        assert_eq!(parse("1 + 2 * 3").unwrap().eval(&|_| 0.0), 7.0);
        assert_eq!(parse("(1 + 2) * 3").unwrap().eval(&|_| 0.0), 9.0);
        assert_eq!(parse("a * b - c.d").unwrap().eval(&env), 5.5);
        assert_eq!(parse("-a ^ 2").unwrap().eval(&env), -4.0);
        assert_eq!(parse("min(a, b, 1) + max(a, b)").unwrap().eval(&env), 4.0);
        assert_eq!(parse("2.5e3 / 10").unwrap().eval(&|_| 0.0), 250.0);
        assert_eq!(parse("a*b").unwrap().vars().into_iter().collect::<Vec<_>>(), vec!["a".to_string(), "b".to_string()]);
    }

    #[test]
    fn rejects_bad_input() {
        assert!(parse("1 +").is_err());
        assert!(parse("foo(1)").is_err());
        assert!(parse("(1").is_err());
        assert!(parse("1 2").is_err());
    }

    #[test]
    fn interval_contains_every_sampled_point() {
        let e = parse("reach * conv * price - cost / max(conv, 0.01) + min(reach, 50) ^ 2").unwrap();
        let iv = |v: &str| match v {
            "reach" => (10.0, 100.0),
            "conv" => (0.0, 0.2),
            "price" => (50.0, 500.0),
            _ => (1.0, 3.0),
        };
        let (lo, hi) = e.interval(&iv);
        let mut rng = fastrand::Rng::with_seed(7);
        for _ in 0..20_000 {
            let r = 10.0 + 90.0 * rng.f64();
            let c = 0.2 * rng.f64();
            let p = 50.0 + 450.0 * rng.f64();
            let k = 1.0 + 2.0 * rng.f64();
            let x = e.eval(&|v| match v {
                "reach" => r,
                "conv" => c,
                "price" => p,
                _ => k,
            });
            assert!(x >= lo - 1e-9 && x <= hi + 1e-9, "{x} outside [{lo}, {hi}]");
        }
    }
}
