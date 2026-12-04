//! `calculate`: exact arithmetic for the model (small models get sums wrong).
//!
//! A hand-written recursive-descent evaluator. Integers stay exact (`i128`,
//! checked) through `+ - * % ^ !`, `gcd`, `lcm` and division that comes out
//! even; anything else, or an overflow, continues in `f64`.

use anyhow::{Result, anyhow, bail};
use std::f64::consts;

const MAX_LEN: usize = 1000;
const MAX_DEPTH: usize = 64;
/// 2^53: every integer below it is exact as an f64.
const F64_EXACT: f64 = 9_007_199_254_740_992.0;

const FUNCTIONS: &[&str] = &[
    "sqrt", "cbrt", "abs", "exp", "ln", "log", "log10", "log2", "sin", "cos", "tan", "asin", "acos", "atan", "atan2",
    "sinh", "cosh", "tanh", "floor", "ceil", "round", "trunc", "min", "max", "pow", "hypot", "factorial", "gcd", "lcm",
];

/// Evaluate an arithmetic expression; returns the result as text.
pub fn evaluate(expr: &str) -> Result<String> {
    // Positions in errors count from the expression as given, so only trim the end.
    let s = expr.trim_end();
    let s = s.strip_suffix('=').unwrap_or(s);
    if s.trim().is_empty() {
        bail!("empty expression");
    }
    let len = s.chars().count();
    if len > MAX_LEN {
        bail!("expression too long ({len} characters, max {MAX_LEN})");
    }
    let mut p = Parser { toks: lex(s)?, i: 0, depth: 0 };
    let v = p.expr()?;
    let t = p.peek();
    if t.tok != Tok::End {
        return Err(unexpected(t));
    }
    Ok(show(v))
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Num {
    Int(i128),
    Float(f64),
}

impl Num {
    fn f(self) -> f64 {
        match self {
            Num::Int(i) => i as f64,
            Num::Float(x) => x,
        }
    }

    /// The value as an exact integer, if it is one (integral floats below 2^53 count).
    fn as_int(self) -> Option<i128> {
        match self {
            Num::Int(i) => Some(i),
            Num::Float(x) if x.fract() == 0.0 && x.abs() < F64_EXACT => Some(x as i128),
            Num::Float(_) => None,
        }
    }
}

fn float(x: f64) -> Result<Num> {
    if x.is_nan() {
        bail!("the result is not a real number");
    }
    if x.is_infinite() {
        bail!("the result is too large (beyond ±1.8e308)");
    }
    Ok(Num::Float(if x == 0.0 { 0.0 } else { x }))
}

/// The exact integer result, or the float fallback when it overflowed.
fn exact(r: Option<i128>, fallback: impl FnOnce() -> f64) -> Result<Num> {
    match r {
        Some(i) => Ok(Num::Int(i)),
        None => float(fallback()),
    }
}

/// An integral float small enough to be exact becomes an integer (floor(2.7) = 2).
fn int_if_exact(x: f64) -> Result<Num> {
    if x.fract() == 0.0 && x.abs() < F64_EXACT { Ok(Num::Int(x as i128)) } else { float(x) }
}

// ---- output -------------------------------------------------------------

fn show(n: Num) -> String {
    match n {
        Num::Int(i) => i.to_string(),
        Num::Float(x) => show_float(x),
    }
}

/// Up to 12 significant digits, trailing zeros trimmed; plain notation for
/// 1e-6 <= |x| < 1e12, scientific (`1.5e20`, `2e-7`) outside that.
fn show_float(x: f64) -> String {
    if x == 0.0 {
        return "0".into();
    }
    if x.fract() == 0.0 && x.abs() < 1e15 {
        return format!("{}", x as i128);
    }
    let s = format!("{:.11e}", x.abs());
    let (mant, exp) = s.split_once('e').unwrap_or((&s, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let digits: String = mant.chars().filter(char::is_ascii_digit).collect();
    let digits = digits.trim_end_matches('0');
    let digits = if digits.is_empty() { "0" } else { digits };
    let sign = if x < 0.0 { "-" } else { "" };
    if (-6..12).contains(&exp) {
        if exp >= 0 {
            let int_len = exp as usize + 1;
            if digits.len() <= int_len {
                format!("{sign}{digits}{}", "0".repeat(int_len - digits.len()))
            } else {
                format!("{sign}{}.{}", &digits[..int_len], &digits[int_len..])
            }
        } else {
            format!("{sign}0.{}{digits}", "0".repeat((-exp - 1) as usize))
        }
    } else if digits.len() > 1 {
        format!("{sign}{}.{}e{exp}", &digits[..1], &digits[1..])
    } else {
        format!("{sign}{digits}e{exp}")
    }
}

// ---- lexer --------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Num(Num),
    Name(String),
    Op(char),
    End,
}

#[derive(Debug, Clone)]
struct Token {
    tok: Tok,
    /// 1-based character position in the expression.
    pos: usize,
    text: String,
}

fn lex(s: &str) -> Result<Vec<Token>> {
    let cs: Vec<char> = s.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < cs.len() {
        let c = cs[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        let start = i;
        let tok = if c.is_ascii_digit() || (c == '.' && cs.get(i + 1).is_some_and(|d| d.is_ascii_digit())) {
            Tok::Num(lex_number(&cs, &mut i)?)
        } else if c.is_alphabetic() || c == '_' {
            while i < cs.len() && (cs[i].is_alphanumeric() || cs[i] == '_') {
                i += 1;
            }
            Tok::Name(cs[start..i].iter().collect::<String>().to_lowercase())
        } else {
            i += 1;
            match c {
                '*' if cs.get(i) == Some(&'*') => {
                    i += 1;
                    Tok::Op('^')
                }
                '+' | '-' | '*' | '/' | '%' | '^' | '!' | '(' | ')' | ',' => Tok::Op(c),
                '×' | '·' => Tok::Op('*'),
                '÷' => Tok::Op('/'),
                '−' => Tok::Op('-'),
                _ => bail!("unexpected character '{c}' at position {}", start + 1),
            }
        };
        out.push(Token { tok, pos: start + 1, text: cs[start..i].iter().collect() });
    }
    out.push(Token { tok: Tok::End, pos: cs.len() + 1, text: String::new() });
    Ok(out)
}

/// A number literal: digits with `_` separators, an optional fraction and an
/// optional exponent. Literals whose value is an integer (`3`, `1.5e6`) are exact.
fn lex_number(cs: &[char], i: &mut usize) -> Result<Num> {
    let start = *i;
    let digits = |i: &mut usize, into: &mut String| {
        while *i < cs.len() && (cs[*i].is_ascii_digit() || cs[*i] == '_') {
            if cs[*i] != '_' {
                into.push(cs[*i]);
            }
            *i += 1;
        }
    };
    let (mut int_part, mut frac) = (String::new(), String::new());
    digits(i, &mut int_part);
    if *i < cs.len() && cs[*i] == '.' {
        *i += 1;
        digits(i, &mut frac);
    }
    let mut exp: i64 = 0;
    if *i < cs.len() && (cs[*i] == 'e' || cs[*i] == 'E') {
        let mut j = *i + 1;
        let neg = match cs.get(j) {
            Some('-') => {
                j += 1;
                true
            }
            Some('+') => {
                j += 1;
                false
            }
            _ => false,
        };
        // Otherwise the `e` is not part of the number (`2e` is 2 then the name e).
        if cs.get(j).is_some_and(|d| d.is_ascii_digit()) {
            let mut e = String::new();
            while j < cs.len() && cs[j].is_ascii_digit() {
                e.push(cs[j]);
                j += 1;
            }
            *i = j;
            exp = e.parse::<i64>().unwrap_or(100_000).min(100_000);
            if neg {
                exp = -exp;
            }
        }
    }
    let text: String = cs[start..*i].iter().collect();
    // Exact when the value is an integer: digits × 10^(exp − fraction digits).
    let shift = exp - frac.len() as i64;
    let exact = format!("{int_part}{frac}").parse::<i128>().ok().and_then(|m| {
        let p = 10i128.checked_pow(u32::try_from(shift.unsigned_abs()).ok()?)?;
        if shift >= 0 { m.checked_mul(p) } else { (m % p == 0).then(|| m / p) }
    });
    if let Some(v) = exact {
        return Ok(Num::Int(v));
    }
    let int_part = if int_part.is_empty() { "0" } else { &int_part };
    let frac = if frac.is_empty() { "0" } else { &frac };
    match format!("{int_part}.{frac}e{exp}").parse::<f64>() {
        Ok(x) if x.is_finite() => Ok(Num::Float(x)),
        Ok(_) => bail!("the number {text} at position {} is too large (beyond ±1.8e308)", start + 1),
        Err(_) => bail!("bad number '{text}' at position {}", start + 1),
    }
}

// ---- parser / evaluator -------------------------------------------------
//
// expr    := term (('+' | '-') term)*
// term    := unary (('*' | '/' | '%') unary)*
// unary   := ('-' | '+') unary | power
// power   := postfix (('^' | '**') unary)?        right-associative; -2^2 = -4, 2^-1 = 0.5
// postfix := primary '!'*
// primary := number | name | name '(' args ')' | '(' expr ')'

struct Parser {
    toks: Vec<Token>,
    i: usize,
    depth: usize,
}

fn unexpected(t: &Token) -> anyhow::Error {
    match &t.tok {
        Tok::End => anyhow!("unexpected end of expression"),
        Tok::Num(_) | Tok::Name(_) | Tok::Op('(') => {
            anyhow!("unexpected '{}' at position {} (missing an operator? write 2*pi, not 2pi)", t.text, t.pos)
        }
        _ => anyhow!("unexpected '{}' at position {}", t.text, t.pos),
    }
}

impl Parser {
    fn peek(&self) -> &Token {
        &self.toks[self.i]
    }

    fn bump(&mut self) -> Token {
        let t = self.toks[self.i].clone();
        if self.i + 1 < self.toks.len() {
            self.i += 1;
        }
        t
    }

    fn at(&self, c: char) -> bool {
        self.peek().tok == Tok::Op(c)
    }

    fn expr(&mut self) -> Result<Num> {
        let mut acc = self.term()?;
        loop {
            if self.at('+') {
                self.bump();
                let r = self.term()?;
                acc = add(acc, r)?;
            } else if self.at('-') {
                self.bump();
                let r = self.term()?;
                acc = sub(acc, r)?;
            } else {
                return Ok(acc);
            }
        }
    }

    fn term(&mut self) -> Result<Num> {
        let mut acc = self.unary()?;
        loop {
            let op = self.peek().clone();
            match op.tok {
                Tok::Op('*') => {
                    self.bump();
                    let r = self.unary()?;
                    acc = mul(acc, r)?;
                }
                Tok::Op('/') => {
                    self.bump();
                    let r = self.unary()?;
                    acc = div(acc, r, op.pos)?;
                }
                Tok::Op('%') => {
                    self.bump();
                    let r = self.unary()?;
                    acc = modulo(acc, r, op.pos)?;
                }
                _ => return Ok(acc),
            }
        }
    }

    /// Every level of nesting (parentheses, arguments, exponents, signs) passes here.
    fn unary(&mut self) -> Result<Num> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            bail!("expression nested too deeply (max depth {MAX_DEPTH})");
        }
        let v = if self.at('-') {
            self.bump();
            let v = self.unary()?;
            neg(v)
        } else if self.at('+') {
            self.bump();
            self.unary()
        } else {
            self.power()
        };
        self.depth -= 1;
        v
    }

    fn power(&mut self) -> Result<Num> {
        let base = self.postfix()?;
        if self.at('^') {
            let op = self.bump();
            let e = self.unary()?;
            return pow(base, e, Some(op.pos));
        }
        Ok(base)
    }

    fn postfix(&mut self) -> Result<Num> {
        let mut v = self.primary()?;
        while self.at('!') {
            self.bump();
            v = factorial(v)?;
        }
        Ok(v)
    }

    fn primary(&mut self) -> Result<Num> {
        let t = self.bump();
        match t.tok {
            Tok::Num(n) => Ok(n),
            Tok::Op('(') => {
                let v = self.expr()?;
                self.close(t.pos, false)?;
                Ok(v)
            }
            Tok::Name(name) => {
                if !self.at('(') {
                    return constant(&name, t.pos);
                }
                if !FUNCTIONS.contains(&name.as_str()) {
                    bail!(
                        "unknown function '{name}' at position {}; available functions: {}",
                        t.pos,
                        FUNCTIONS.join(", ")
                    );
                }
                let open = self.bump();
                let mut args = Vec::new();
                if !self.at(')') {
                    loop {
                        args.push(self.expr()?);
                        if !self.at(',') {
                            break;
                        }
                        self.bump();
                    }
                }
                self.close(open.pos, true)?;
                call(&name, &args)
            }
            Tok::End => bail!("unexpected end of expression (expected a number, a name or '(')"),
            _ => Err(unexpected(&t)),
        }
    }

    fn close(&mut self, open_pos: usize, in_call: bool) -> Result<()> {
        let t = self.peek().clone();
        match t.tok {
            Tok::Op(')') => {
                self.bump();
                Ok(())
            }
            Tok::End => bail!("missing ')' for the '(' at position {open_pos}"),
            _ if in_call => {
                bail!("unexpected '{}' at position {} (expected ',' or ')' in the argument list)", t.text, t.pos)
            }
            _ => Err(unexpected(&t)),
        }
    }
}

fn constant(name: &str, pos: usize) -> Result<Num> {
    match name {
        "pi" | "π" => Ok(Num::Float(consts::PI)),
        "e" => Ok(Num::Float(consts::E)),
        "tau" | "τ" => Ok(Num::Float(consts::TAU)),
        _ if FUNCTIONS.contains(&name) => bail!("{name} is a function: call it like {name}(x)"),
        _ => bail!("unknown name '{name}' at position {pos}; the constants are pi, e and tau (there are no variables)"),
    }
}

// ---- operators ----------------------------------------------------------

fn add(a: Num, b: Num) -> Result<Num> {
    match (a, b) {
        (Num::Int(x), Num::Int(y)) => exact(x.checked_add(y), || x as f64 + y as f64),
        _ => float(a.f() + b.f()),
    }
}

fn sub(a: Num, b: Num) -> Result<Num> {
    match (a, b) {
        (Num::Int(x), Num::Int(y)) => exact(x.checked_sub(y), || x as f64 - y as f64),
        _ => float(a.f() - b.f()),
    }
}

fn mul(a: Num, b: Num) -> Result<Num> {
    match (a, b) {
        (Num::Int(x), Num::Int(y)) => exact(x.checked_mul(y), || x as f64 * y as f64),
        _ => float(a.f() * b.f()),
    }
}

fn neg(a: Num) -> Result<Num> {
    match a {
        Num::Int(x) => exact(x.checked_neg(), || -(x as f64)),
        Num::Float(x) => float(-x),
    }
}

/// A float unless the division is exact.
fn div(a: Num, b: Num, pos: usize) -> Result<Num> {
    if b.f() == 0.0 {
        bail!("division by zero (the '/' at position {pos})");
    }
    if let (Num::Int(x), Num::Int(y)) = (a, b)
        && x.checked_rem(y) == Some(0)
        && let Some(q) = x.checked_div(y)
    {
        return Ok(Num::Int(q));
    }
    float(a.f() / b.f())
}

/// Floored modulo, as in Python: the result has the sign of the divisor (-7 % 3 = 2).
fn modulo(a: Num, b: Num, pos: usize) -> Result<Num> {
    if b.f() == 0.0 {
        bail!("modulo by zero (the '%' at position {pos})");
    }
    if let (Num::Int(x), Num::Int(y)) = (a, b)
        && let Some(r) = x.checked_rem(y)
    {
        return Ok(Num::Int(if r != 0 && (r < 0) != (y < 0) { r + y } else { r }));
    }
    let (x, y) = (a.f(), b.f());
    let r = x % y;
    float(if r != 0.0 && (r < 0.0) != (y < 0.0) { r + y } else { r })
}

/// `pos` is the position of the `^` operator (None for `pow()`).
fn pow(a: Num, b: Num, pos: Option<usize>) -> Result<Num> {
    if let (Num::Int(x), Num::Int(y)) = (a, b)
        && y >= 0
    {
        if let Some(r) = u32::try_from(y).ok().and_then(|e| x.checked_pow(e)) {
            return Ok(Num::Int(r));
        }
        match x {
            0 | 1 => return Ok(Num::Int(x)),
            -1 => return Ok(Num::Int(if y % 2 == 0 { 1 } else { -1 })),
            _ => {}
        }
    }
    let (x, y) = (a.f(), b.f());
    let at = pos.map(|p| format!(" (the '^' at position {p})")).unwrap_or_default();
    if x == 0.0 && y < 0.0 {
        bail!("division by zero: 0 raised to a negative power{at}");
    }
    if x < 0.0 && y.fract() != 0.0 {
        bail!("a negative number raised to a fractional power is not a real number{at}");
    }
    float(x.powf(y))
}

fn factorial(n: Num) -> Result<Num> {
    let Some(k) = n.as_int().filter(|k| *k >= 0) else {
        bail!("factorial needs a non-negative integer, got {}", show(n));
    };
    if k > 170 {
        bail!("factorial of {k} is too large (max 170)");
    }
    let mut acc: i128 = 1;
    for i in 2..=k {
        match acc.checked_mul(i) {
            Some(v) => acc = v,
            None => {
                let mut f = acc as f64;
                for j in i..=k {
                    f *= j as f64;
                }
                return float(f);
            }
        }
    }
    Ok(Num::Int(acc))
}

fn gcd_u(mut a: u128, mut b: u128) -> u128 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

fn isqrt(n: i128) -> i128 {
    let mut r = (n as f64).sqrt() as i128;
    while r > 0 && r.checked_mul(r).is_none_or(|s| s > n) {
        r -= 1;
    }
    while (r + 1).checked_mul(r + 1).is_some_and(|s| s <= n) {
        r += 1;
    }
    r
}

fn less(a: Num, b: Num) -> bool {
    match (a, b) {
        (Num::Int(x), Num::Int(y)) => x < y,
        _ => a.f() < b.f(),
    }
}

/// sin(pi) is 1.2e-16 in floating point; show 0 instead.
fn trig(x: f64, r: f64) -> Result<Num> {
    float(if r.abs() < 1e-15 && x.abs() >= 1e-6 { 0.0 } else { r })
}

fn call(name: &str, a: &[Num]) -> Result<Num> {
    let n = a.len();
    let arity = |lo: usize, hi: usize| -> Result<()> {
        if (lo..=hi).contains(&n) {
            return Ok(());
        }
        let s = |k: usize| if k == 1 { "" } else { "s" };
        let want = if lo == hi {
            format!("{lo} argument{}", s(lo))
        } else if hi == usize::MAX {
            format!("at least {lo} argument{}", s(lo))
        } else {
            format!("{lo} or {hi} arguments")
        };
        bail!("{name}() takes {want}, got {n}")
    };
    let ints = || -> Result<Vec<i128>> {
        a.iter().map(|v| v.as_int().ok_or_else(|| anyhow!("{name}() needs integers, got {}", show(*v)))).collect()
    };
    let positive = |v: Num| -> Result<f64> {
        if v.f() <= 0.0 {
            bail!("{name}() needs a positive number, got {}", show(v));
        }
        Ok(v.f())
    };
    match name {
        "sqrt" => {
            arity(1, 1)?;
            if a[0].f() < 0.0 {
                bail!("sqrt() of a negative number ({}) is not a real number", show(a[0]));
            }
            if let Num::Int(i) = a[0] {
                let r = isqrt(i);
                if r * r == i {
                    return Ok(Num::Int(r));
                }
            }
            float(a[0].f().sqrt())
        }
        "cbrt" => {
            arity(1, 1)?;
            float(a[0].f().cbrt())
        }
        "abs" => {
            arity(1, 1)?;
            match a[0] {
                Num::Int(i) => exact(i.checked_abs(), || (i as f64).abs()),
                Num::Float(x) => float(x.abs()),
            }
        }
        "exp" => {
            arity(1, 1)?;
            float(a[0].f().exp())
        }
        "ln" => {
            arity(1, 1)?;
            float(positive(a[0])?.ln())
        }
        "log" | "log10" | "log2" => {
            if name == "log" { arity(1, 2)? } else { arity(1, 1)? }
            let x = positive(a[0])?;
            let base = match (name, a.get(1)) {
                ("log2", _) => 2.0,
                (_, Some(b)) => b.f(),
                _ => 10.0,
            };
            if base <= 0.0 || base == 1.0 {
                bail!("log() base must be positive and not 1, got {}", show(a[1]));
            }
            float(if base == 10.0 {
                x.log10()
            } else if base == 2.0 {
                x.log2()
            } else {
                x.ln() / base.ln()
            })
        }
        "sin" | "cos" | "tan" => {
            arity(1, 1)?;
            let x = a[0].f();
            let r = match name {
                "sin" => x.sin(),
                "cos" => x.cos(),
                _ => x.tan(),
            };
            trig(x, r)
        }
        "asin" | "acos" => {
            arity(1, 1)?;
            let x = a[0].f();
            if !(-1.0..=1.0).contains(&x) {
                bail!("{name}() needs a value between -1 and 1, got {}", show(a[0]));
            }
            float(if name == "asin" { x.asin() } else { x.acos() })
        }
        "atan" => {
            arity(1, 1)?;
            float(a[0].f().atan())
        }
        "atan2" => {
            arity(2, 2)?;
            float(a[0].f().atan2(a[1].f()))
        }
        "sinh" | "cosh" | "tanh" => {
            arity(1, 1)?;
            let x = a[0].f();
            float(match name {
                "sinh" => x.sinh(),
                "cosh" => x.cosh(),
                _ => x.tanh(),
            })
        }
        "floor" | "ceil" | "trunc" => {
            arity(1, 1)?;
            match a[0] {
                Num::Int(i) => Ok(Num::Int(i)),
                Num::Float(x) => int_if_exact(match name {
                    "floor" => x.floor(),
                    "ceil" => x.ceil(),
                    _ => x.trunc(),
                }),
            }
        }
        "round" => {
            arity(1, 2)?;
            match (a[0], a.get(1)) {
                (Num::Int(i), None) => Ok(Num::Int(i)),
                (v, None) => int_if_exact(v.f().round()),
                (v, Some(d)) => {
                    let Some(d) = d.as_int().filter(|d| (-15..=15).contains(d)) else {
                        bail!("round() digits must be an integer from -15 to 15, got {}", show(*d));
                    };
                    if let (Num::Int(_), true) = (v, d >= 0) {
                        return Ok(v);
                    }
                    if d >= 0 {
                        let p = 10f64.powi(d as i32);
                        float((v.f() * p).round() / p)
                    } else {
                        let q = 10f64.powi(-d as i32);
                        int_if_exact((v.f() / q).round() * q)
                    }
                }
            }
        }
        "min" | "max" => {
            arity(1, usize::MAX)?;
            let mut best = a[0];
            for v in &a[1..] {
                if (name == "min" && less(*v, best)) || (name == "max" && less(best, *v)) {
                    best = *v;
                }
            }
            Ok(best)
        }
        "pow" => {
            arity(2, 2)?;
            pow(a[0], a[1], None)
        }
        "hypot" => {
            arity(2, 2)?;
            float(a[0].f().hypot(a[1].f()))
        }
        "factorial" => {
            arity(1, 1)?;
            factorial(a[0])
        }
        "gcd" => {
            arity(1, usize::MAX)?;
            let g = ints()?.iter().fold(0u128, |g, x| gcd_u(g, x.unsigned_abs()));
            exact(i128::try_from(g).ok(), || g as f64)
        }
        "lcm" => {
            arity(1, usize::MAX)?;
            let v = ints()?;
            let mut l: u128 = 1;
            for (k, x) in v.iter().enumerate() {
                let x = x.unsigned_abs();
                if x == 0 {
                    return Ok(Num::Int(0));
                }
                let step = l / gcd_u(l, x);
                match step.checked_mul(x).filter(|r| i128::try_from(*r).is_ok()) {
                    Some(r) => l = r,
                    None if k + 1 == v.len() => return float(step as f64 * x as f64),
                    None => bail!("lcm() result is too large to compute"),
                }
            }
            Ok(Num::Int(l as i128))
        }
        _ => bail!("unknown function '{name}'; available functions: {}", FUNCTIONS.join(", ")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(s: &str) -> String {
        evaluate(s).unwrap_or_else(|e| panic!("{s}: {e}"))
    }

    fn err(s: &str) -> String {
        match evaluate(s) {
            Ok(v) => panic!("{s} should fail, got {v}"),
            Err(e) => e.to_string(),
        }
    }

    #[test]
    fn precedence_and_associativity() {
        assert_eq!(ev("1 + 2 * 3"), "7");
        assert_eq!(ev("(1 + 2) * 3"), "9");
        assert_eq!(ev("10 - 4 - 3"), "3");
        assert_eq!(ev("2^3^2"), "512");
        assert_eq!(ev("2**3**2"), "512");
        assert_eq!(ev("(2^3)^2"), "64");
        assert_eq!(ev("-2^2"), "-4");
        assert_eq!(ev("(-2)^2"), "4");
        assert_eq!(ev("2^-1"), "0.5");
        assert_eq!(ev("-3!"), "-6");
        assert_eq!(ev("3!^2"), "36");
        assert_eq!(ev("+5 - -5"), "10");
        assert_eq!(ev("2 * 3 % 4"), "2");
        assert_eq!(ev("7 % 3"), "1");
        assert_eq!(ev("-7 % 3"), "2");
        assert_eq!(ev("7.5 % 2"), "1.5");
        assert_eq!(ev("2 × 3 ÷ 4 − 1"), "0.5");
        assert_eq!(ev("1 + 1 ="), "2");
    }

    #[test]
    fn exact_integers() {
        assert_eq!(ev("2^100"), "1267650600228229401496703205376");
        assert_eq!(ev("25!"), "15511210043330985984000000");
        assert_eq!(ev("factorial(20)"), "2432902008176640000");
        assert_eq!(ev("(2^126 - 1) * 2 + 1"), i128::MAX.to_string());
        assert_eq!(ev("2^64 / 2^32"), "4294967296");
        assert_eq!(ev("1_000_000 * 3"), "3000000");
        assert_eq!(ev("1.5e6"), "1500000");
        assert_eq!(ev("1.5e6 + 1"), "1500001");
        assert_eq!(ev("123456789012345678 * 1000"), "123456789012345678000");
        assert_eq!(ev("gcd(12, 18)"), "6");
        assert_eq!(ev("gcd(12, 18, 8)"), "2");
        assert_eq!(ev("lcm(4, 6)"), "12");
        assert_eq!(ev("lcm(2, 3, 4)"), "12");
        assert_eq!(ev("sqrt(10^30)"), "1000000000000000");
        assert_eq!(ev("abs(-3)"), "3");
        assert_eq!(ev("1^(10^20)"), "1");
        assert_eq!(ev("6/3"), "2");
        // Overflow falls back to floating point.
        assert_eq!(ev("2^127"), "1.7014118346e38");
        assert_eq!(ev("2^200"), "1.60693804426e60");
        assert_eq!(ev("50!"), "3.04140932017e64");
        assert_eq!(ev("99999999999999999999 * 99999999999999999999"), "1e40");
    }

    #[test]
    fn floats_and_functions() {
        assert_eq!(ev("7/2"), "3.5");
        assert_eq!(ev("1/3"), "0.333333333333");
        assert_eq!(ev("2/3"), "0.666666666667");
        assert_eq!(ev("0.1 + 0.2"), "0.3");
        assert_eq!(ev("1e-7"), "1e-7");
        assert_eq!(ev("1.5e-3"), "0.0015");
        assert_eq!(ev("1e20 / 3"), "3.33333333333e19");
        assert_eq!(ev("-1/8"), "-0.125");
        assert_eq!(ev(".5 * 4"), "2");
        assert_eq!(ev("sqrt(2)"), "1.41421356237");
        assert_eq!(ev("sqrt(16)"), "4");
        assert_eq!(ev("cbrt(27)"), "3");
        assert_eq!(ev("pi"), "3.14159265359");
        assert_eq!(ev("tau / 2 - pi"), "0");
        assert_eq!(ev("ln(e)"), "1");
        assert_eq!(ev("log(1000)"), "3");
        assert_eq!(ev("log(8, 2)"), "3");
        assert_eq!(ev("log2(1024)"), "10");
        assert_eq!(ev("sin(pi)"), "0");
        assert_eq!(ev("cos(0)"), "1");
        assert_eq!(ev("atan2(1, 1) * 4"), "3.14159265359");
        assert_eq!(ev("asin(1) * 2"), "3.14159265359");
        assert_eq!(ev("floor(-2.5)"), "-3");
        assert_eq!(ev("ceil(2.1)"), "3");
        assert_eq!(ev("trunc(-2.7)"), "-2");
        assert_eq!(ev("round(2.5)"), "3");
        assert_eq!(ev("round(3.14159, 2)"), "3.14");
        assert_eq!(ev("round(1234, -2)"), "1200");
        assert_eq!(ev("max(1, 5, 3)"), "5");
        assert_eq!(ev("min(2, -1.5)"), "-1.5");
        assert_eq!(ev("pow(2, 10)"), "1024");
        assert_eq!(ev("hypot(3, 4)"), "5");
        assert_eq!(ev("exp(0)"), "1");
        assert_eq!(ev("tanh(0)"), "0");
        assert_eq!(ev("2 ^ 0.5"), "1.41421356237");
        assert_eq!(ev("1e12"), "1000000000000");
        assert_eq!(ev("1.23456789e-5"), "0.0000123456789");
        assert_eq!(ev("PI * 2"), "6.28318530718");
    }

    #[test]
    fn errors_are_specific() {
        assert_eq!(err(""), "empty expression");
        assert_eq!(err("1 + 2)"), "unexpected ')' at position 6");
        assert_eq!(err("(1 + 2"), "missing ')' for the '(' at position 1");
        assert_eq!(err("1 +"), "unexpected end of expression (expected a number, a name or '(')");
        assert!(err("1/0").contains("division by zero"), "{}", err("1/0"));
        assert!(err("1 / (2 - 2)").contains("division by zero"));
        assert!(err("5 % 0").contains("modulo by zero"));
        assert!(err("0^-1").contains("division by zero"));
        let e = err("sqr(4)");
        assert!(e.starts_with("unknown function 'sqr' at position 1") && e.contains("sqrt"), "{e}");
        assert!(err("x + 1").contains("unknown name 'x' at position 1"));
        assert!(err("2pi").contains("unexpected 'pi' at position 2"));
        assert!(err("sqrt").contains("sqrt is a function"));
        assert!(err("sqrt(-1)").contains("negative"));
        assert!(err("ln(0)").contains("positive"));
        assert!(err("asin(2)").contains("between -1 and 1"));
        assert!(err("2.5!").contains("non-negative integer"));
        assert!(err("171!").contains("too large"));
        assert!(err("10^400").contains("too large"));
        assert!(err("1e400").contains("too large"));
        assert!(err("(-8)^(1/3)").contains("not a real number"));
        assert_eq!(err("sqrt(1, 2)"), "sqrt() takes 1 argument, got 2");
        assert_eq!(err("log(1, 2, 3)"), "log() takes 1 or 2 arguments, got 3");
        assert_eq!(err("max()"), "max() takes at least 1 argument, got 0");
        assert!(err("gcd(1.5, 2)").contains("needs integers"));
        assert!(err("2 $ 3").contains("unexpected character '$' at position 3"));
        assert!(err(&"1+".repeat(600)).contains("too long"));
    }

    #[test]
    fn nesting_is_bounded() {
        let ok = format!("{}1{}", "(".repeat(60), ")".repeat(60));
        assert_eq!(ev(&ok), "1");
        let deep = format!("{}1{}", "(".repeat(100), ")".repeat(100));
        assert!(err(&deep).contains("nested too deeply"));
        assert!(err(&"-".repeat(200)).contains("nested too deeply"));
        assert!(err(&format!("{}2", "2^".repeat(100))).contains("nested too deeply"));
    }
}
