//! HLSL leniency. WE compiles its shaders for Direct3D, whose compiler converts between scalar
//! and vector types on its own and links stages by semantic; GLSL wants both spelled out.
//!
//! Most rewrites need no types: where the code names the type it wants (a declaration, a
//! parameter, a condition), the value is wrapped in that type's constructor, which splats
//! scalars and drops extra components just like HLSL does.

use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::sync::LazyLock;

/// Functions the rewrites call, to go before the shader's code.
pub static HELPERS: LazyLock<String> = LazyLock::new(|| {
    // `%` on floats truncates, like C's fmod.
    let mut out = String::from(
        "float k_mod(float x, float y) { return x - y * trunc(x / y); }
float k_mod(float x, int y) { return k_mod(x, float(y)); }
float k_mod(int x, float y) { return k_mod(float(x), y); }
int k_mod(int x, int y) { return x % y; }
",
    );
    // `min` and `max` take a scalar on either side.
    for f in ["min", "max"] {
        for (s, v) in [("float", "vec"), ("int", "ivec")] {
            let _ = writeln!(out, "{s} k_{f}({s} a, {s} b) {{ return {f}(a, b); }}");
            for n in 2..=4 {
                let v = format!("{v}{n}");
                let _ = writeln!(
                    out,
                    "{v} k_{f}({v} a, {v} b) {{ return {f}(a, b); }}\n\
                     {v} k_{f}({v} a, {s} b) {{ return {f}(a, {v}(b)); }}\n\
                     {v} k_{f}({s} a, {v} b) {{ return {f}({v}(a), b); }}"
                );
            }
        }
    }
    out
});

/// Rewrites one stage's code.
pub fn fix(src: &str) -> String {
    let mut code = Code::parse(src);
    // Wraps that open at the same token nest in the order they're made: outermost rules first.
    code.signed();
    code.builtins();
    code.declarations();
    code.arguments();
    code.conditions();
    code.mixed_vectors();
    code.bool_arithmetic();
    code.remainders();
    code.print()
}

/// Fragment varyings as HLSL has them. They may read fewer components than the vertex shader
/// writes, where GLSL wants the same type: they take the vertex shader's type under another name,
/// and the old name reads it narrowed. And they may be assigned, where GLSL's are read-only:
/// those become globals, copied from the input when `main` starts.
pub fn varyings(vertex: &str, fragment: &str) -> String {
    let written: HashMap<&str, Ty> = vertex.lines().filter_map(varying).collect();
    let assigned = Code::parse(fragment).assigned();
    let mut copies = String::new();
    let mut depth = 0u32;
    let mut out = String::with_capacity(fragment.len());
    for line in fragment.lines() {
        match line.trim_start().strip_prefix('#').map(str::trim_start) {
            Some(d) if d.starts_with("if") => depth += 1,
            Some(d) if d.starts_with("endif") => depth = depth.saturating_sub(1),
            _ => {}
        }
        let Some((name, ty)) = varying(line) else {
            out += line;
            out.push('\n');
            continue;
        };
        let input = written
            .get(name)
            .filter(|w| w.n > ty.n)
            .copied()
            .unwrap_or(ty);
        let (input, ty) = (input.name(), ty.name());
        // shortcut: varyings declared under `#if` stay read-only; their copy would need the same `#if`.
        if assigned.contains(name) && depth == 0 {
            out += &format!("varying {input} k_{name};\n{ty} {name};");
            copies += &format!(" {name} = {ty}(k_{name});");
        } else if input != ty {
            out += &format!("varying {input} k_{name};\n#define {name} {ty}(k_{name})");
        } else {
            out += line;
        }
        out.push('\n');
    }
    if copies.is_empty() {
        return out;
    }
    let mut code = Code::parse(&out);
    let main = (1..code.toks.len()).find(|&i| {
        code.t(i - 1) == "void"
            && [code.t(i), code.t(i + 1), code.t(i + 2), code.t(i + 3)] == ["main", "(", ")", "{"]
    });
    match main {
        Some(i) if i + 4 < code.toks.len() => code.open[i + 4] += &copies,
        // Nowhere to copy them in: leave the shader as it was written.
        _ => return fragment.to_owned(),
    }
    code.print()
}

/// `varying lowp vec2 v_TexCoord;`
fn varying(line: &str) -> Option<(&str, Ty)> {
    let mut words = line
        .trim()
        .strip_prefix("varying ")?
        .split_whitespace()
        .filter(|w| !matches!(*w, "lowp" | "mediump" | "highp"));
    let ty = Ty::parse(words.next()?)?;
    let name = words.next()?.strip_suffix(';')?;
    Some((name, ty))
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Float,
    Int,
    Bool,
}

/// A scalar or vector type, `n` components wide.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Ty {
    kind: Kind,
    n: usize,
}

impl Ty {
    /// A type name, or WE's `CAST2`..`CAST4` (vector constructors).
    fn parse(word: &str) -> Option<Self> {
        let (kind, n) = match word {
            "float" => (Kind::Float, "1"),
            "int" => (Kind::Int, "1"),
            "bool" => (Kind::Bool, "1"),
            w => [
                ("vec", Kind::Float),
                ("float", Kind::Float),
                ("CAST", Kind::Float),
                ("ivec", Kind::Int),
                ("bvec", Kind::Bool),
            ]
            .into_iter()
            .find_map(|(prefix, kind)| Some((kind, w.strip_prefix(prefix)?)))?,
        };
        let n = n.parse().ok().filter(|n| (1..=4).contains(n))?;
        Some(Self { kind, n })
    }

    fn name(self) -> String {
        let (scalar, vector) = match self.kind {
            Kind::Float => ("float", "vec"),
            Kind::Int => ("int", "ivec"),
            Kind::Bool => ("bool", "bvec"),
        };
        match self.n {
            1 => scalar.to_owned(),
            n => format!("{vector}{n}"),
        }
    }

    /// The type of `.xy` and the like; `None` for anything else after the dot.
    fn swizzle(self, s: &str) -> Option<Self> {
        let sets = ["xyzw", "rgba"];
        let ok = sets.iter().any(|set| s.chars().all(|c| set.contains(c)));
        (ok && (1..=4).contains(&s.len())).then_some(Self { n: s.len(), ..self })
    }
}

/// A token, and the whitespace, comments and preprocessor lines before it.
struct Tok<'a> {
    lead: &'a str,
    text: &'a str,
}

struct Code<'a> {
    toks: Vec<Tok<'a>>,
    /// What follows the last token.
    tail: &'a str,
    /// The matching bracket of each bracket.
    pair: Vec<Option<usize>>,
    /// Text inserted before each token: constructors that open a wrap, outermost first.
    open: Vec<String>,
    /// How many wraps close after each token.
    close: Vec<usize>,
}

impl<'a> Code<'a> {
    fn parse(src: &'a str) -> Self {
        let mut toks = Vec::new();
        let mut rest = src;
        loop {
            let lead = rest.len() - skip_trivia(rest, src).len();
            let (lead, after) = rest.split_at(lead);
            let len = token_len(after);
            if len == 0 {
                let n = toks.len();
                let mut code = Self {
                    toks,
                    tail: rest,
                    pair: vec![None; n],
                    open: vec![String::new(); n],
                    close: vec![0; n],
                };
                code.match_brackets();
                return code;
            }
            let (text, next) = after.split_at(len);
            toks.push(Tok { lead, text });
            rest = next;
        }
    }

    fn match_brackets(&mut self) {
        let mut stack = Vec::new();
        for i in 0..self.toks.len() {
            match self.t(i) {
                "(" | "[" | "{" => stack.push(i),
                ")" | "]" | "}" => {
                    if let Some(open) = stack.pop() {
                        self.pair[open] = Some(i);
                        self.pair[i] = Some(open);
                    }
                }
                _ => {}
            }
        }
    }

    fn print(&self) -> String {
        let mut out = String::new();
        for (i, t) in self.toks.iter().enumerate() {
            out += t.lead;
            out += &self.open[i];
            out += t.text;
            out.extend(std::iter::repeat_n(')', self.close[i]));
        }
        out + self.tail
    }

    /// Token `i`'s text, or nothing past the end.
    fn t(&self, i: usize) -> &'a str {
        self.toks.get(i).map_or("", |t| t.text)
    }

    /// Wraps tokens `first..=last` in a call to `f`.
    fn wrap(&mut self, first: usize, last: usize, f: &str) {
        self.open[first] += f;
        self.open[first].push('(');
        self.close[last] += 1;
    }

    /// The last token of the expression starting at `start`, which runs to a `,`, `;` or closing
    /// bracket outside brackets; `None` when empty.
    fn expr_end(&self, start: usize) -> Option<usize> {
        let mut i = start;
        while i < self.toks.len() {
            match self.t(i) {
                "(" | "[" | "{" => i = self.pair[i]? + 1,
                ")" | "]" | "}" | "," | ";" => break,
                _ => i += 1,
            }
        }
        (i > start).then(|| i - 1)
    }

    /// The expression `x`, `x.yz`, `f(..)`, `a[i]` or `(..)` starting at `i`: its last token, and
    /// its type when that shows.
    fn postfix(&self, i: usize, vars: &HashMap<&str, Option<Ty>>) -> Option<(usize, Option<Ty>)> {
        let w = self.t(i);
        let (mut end, mut ty) = match w {
            "(" => (self.pair[i]?, None),
            w if is_number(w) => (
                i,
                Some(Ty {
                    kind: Kind::Float,
                    n: 1,
                }),
            ),
            w if is_ident(w) && self.t(i + 1) == "(" => (self.pair[i + 1]?, Ty::parse(w)),
            w if is_ident(w) => (i, vars.get(w).copied().flatten()),
            _ => return None,
        };
        loop {
            match self.t(end + 1) {
                "." if is_ident(self.t(end + 2)) => {
                    ty = ty.and_then(|t| t.swizzle(self.t(end + 2)));
                    end += 2;
                }
                "[" => {
                    ty = None;
                    end = self.pair[end + 1]?;
                }
                _ => return Some((end, ty)),
            }
        }
    }

    /// The first token of the postfix expression that ends at `end`.
    fn postfix_start(&self, mut i: usize) -> usize {
        loop {
            if matches!(self.t(i), ")" | "]") {
                i = self.pair[i].unwrap_or(i);
                let base = i.checked_sub(1).map(|p| self.t(p));
                if !base.is_some_and(|b| is_ident(b) && b != "return") {
                    return i;
                }
                i -= 1;
            }
            match i.checked_sub(2) {
                Some(p) if self.t(p + 1) == "." => i = p,
                _ => return i,
            }
        }
    }

    /// Declared types by name, `None` where a name is declared with different types.
    fn vars(&self) -> HashMap<&'a str, Option<Ty>> {
        let mut vars = HashMap::new();
        for i in 0..self.toks.len() {
            let (ty, name) = (self.t(i), self.t(i + 1));
            let Some(ty) = Ty::parse(ty).filter(|_| !ty.starts_with("CAST")) else {
                continue;
            };
            if is_ident(name) && self.t(i + 2) != "(" {
                vars.entry(name)
                    .and_modify(|t: &mut Option<Ty>| *t = t.filter(|t| *t == ty))
                    .or_insert(Some(ty));
            }
        }
        vars
    }

    /// GLSL won't mix `int` and `uint` where HLSL converts; all of them become `int`.
    fn signed(&mut self) {
        for t in &mut self.toks {
            t.text = match t.text {
                "uint" => "int",
                "uvec2" => "ivec2",
                "uvec3" => "ivec3",
                "uvec4" => "ivec4",
                text => text,
            };
        }
    }

    /// Calls `min` and `max` through `k_min` and `k_max`, which take a scalar on either side
    /// (see [`HELPERS`]), unless the shader defines its own.
    fn builtins(&mut self) {
        for (f, k) in [("min", "k_min"), ("max", "k_max")] {
            let calls: Vec<usize> = (0..self.toks.len())
                .filter(|&i| self.t(i) == f && self.t(i + 1) == "(")
                .collect();
            let defined = calls.iter().any(|&i| {
                i.checked_sub(1)
                    .is_some_and(|p| is_ident(self.t(p)) && self.t(p) != "return")
            });
            if !defined {
                for i in calls {
                    self.toks[i].text = k;
                }
            }
        }
    }

    /// Names assigned somewhere: `a = `, `a.x += `, `a[i]++`, `--a`.
    fn assigned(&self) -> HashSet<&'a str> {
        let vars = HashMap::new();
        let mut out = HashSet::new();
        for i in 0..self.toks.len() {
            let name = self.t(i);
            let prev = i.checked_sub(1).map_or("", |p| self.t(p));
            if !is_ident(name) || prev == "." {
                continue;
            }
            let Some((end, _)) = self.postfix(i, &vars) else {
                continue;
            };
            let next = self.t(end + 1);
            if is_assignment(next) || matches!(next, "++" | "--") || matches!(prev, "++" | "--") {
                out.insert(name);
            }
        }
        out
    }

    /// `vec3 c = x;` converts `x` to the declared type.
    fn declarations(&mut self) {
        for i in 0..self.toks.len() {
            let start = i == 0 || matches!(self.t(i - 1), ";" | "{" | "}" | "(");
            if !start {
                continue;
            }
            let mut j = i;
            while matches!(self.t(j), "const" | "lowp" | "mediump" | "highp") {
                j += 1;
            }
            let ty = self.t(j);
            if Ty::parse(ty).is_none() || ty.starts_with("CAST") {
                continue;
            }
            j += 1;
            // Each declarator: `a`, `a = x` or `a[2] = x`, comma separated.
            while is_ident(self.t(j)) {
                j += 1;
                let array = self.t(j) == "[";
                if array {
                    let Some(close) = self.pair[j] else { break };
                    j = close + 1;
                }
                if self.t(j) == "=" {
                    let Some(end) = self.expr_end(j + 1) else {
                        break;
                    };
                    if !array {
                        self.wrap(j + 1, end, ty);
                    }
                    j = end + 1;
                }
                if self.t(j) != "," {
                    break;
                }
                j += 1;
            }
        }
    }

    /// Calls to the shader's own functions convert each argument to its parameter's type.
    fn arguments(&mut self) {
        let sigs = self.signatures();
        for i in 0..self.toks.len() {
            let Some(params) = sigs.get(self.t(i)) else {
                continue;
            };
            // A word before the name makes it a definition: `float f(..)`.
            let prev = i.checked_sub(1).map(|p| self.t(p));
            if self.t(i + 1) != "(" || prev.is_some_and(|p| is_ident(p) && p != "return") {
                continue;
            }
            let args = self.split(i + 1);
            if args.len() != params.len() {
                continue;
            }
            for ((first, last), ty) in args.into_iter().zip(params) {
                if let Some(ty) = ty {
                    self.wrap(first, last, ty);
                }
            }
        }
    }

    /// Functions defined or declared once, by name, with the type of each parameter that takes
    /// a converted value (not `out`, arrays or structs). Overloads are left alone.
    fn signatures(&self) -> HashMap<&'a str, Vec<Option<&'a str>>> {
        let mut found: HashMap<&str, Option<Vec<Option<&str>>>> = HashMap::new();
        let mut depth = 0i32;
        for i in 0..self.toks.len() {
            match self.t(i) {
                "{" => depth += 1,
                "}" => depth -= 1,
                _ => {}
            }
            let (name, open) = (self.t(i + 1), i + 2);
            if depth != 0 || !is_ident(self.t(i)) || !is_ident(name) || self.t(open) != "(" {
                continue;
            }
            let Some(close) = self.pair[open] else {
                continue;
            };
            if !matches!(self.t(close + 1), "{" | ";") {
                continue;
            }
            let params: Vec<Option<&str>> = self
                .split(open)
                .into_iter()
                .filter(|&(a, b)| !(a == b && self.t(a) == "void"))
                .map(|(a, b)| {
                    let words: Vec<&str> = (a..=b).map(|k| self.t(k)).collect();
                    let by_value = words.iter().all(|w| !matches!(*w, "out" | "inout" | "["));
                    let ty = words
                        .into_iter()
                        .find(|w| !matches!(*w, "in" | "const" | "lowp" | "mediump" | "highp"))?;
                    (by_value && Ty::parse(ty).is_some()).then_some(ty)
                })
                .collect();
            found
                .entry(name)
                .and_modify(|p| {
                    if p.as_ref() != Some(&params) {
                        *p = None;
                    }
                })
                .or_insert(Some(params));
        }
        found
            .into_iter()
            .filter_map(|(name, p)| Some((name, p?)))
            .collect()
    }

    /// The comma-separated parts inside the brackets that open at `open`, first and last token.
    fn split(&self, open: usize) -> Vec<(usize, usize)> {
        let mut parts = Vec::new();
        let mut i = open + 1;
        while let Some(end) = self.expr_end(i) {
            parts.push((i, end));
            if self.t(end + 1) != "," {
                break;
            }
            i = end + 2;
        }
        parts
    }

    /// `c ? a : b` takes any scalar `c` in HLSL; GLSL wants a bool.
    fn conditions(&mut self) {
        for q in 0..self.toks.len() {
            if self.t(q) != "?" {
                continue;
            }
            let mut s = q;
            while let Some(p) = s.checked_sub(1) {
                match self.t(p) {
                    "(" | "[" | "{" | "}" | "," | ";" | "?" | ":" | "return" => break,
                    t if is_assignment(t) => break,
                    ")" | "]" => s = self.pair[p].unwrap_or(p),
                    _ => s = p,
                }
            }
            if s < q {
                self.wrap(s, q - 1, "bool");
            }
        }
    }

    /// `v3 - v2` drops the wider operand's extra components in HLSL. Only for operands whose
    /// types show (variables, constructors, swizzles) and that are the operator's whole operands.
    fn mixed_vectors(&mut self) {
        let vars = self.vars();
        for k in 1..self.toks.len() {
            let additive = match self.t(k) {
                "+" | "-" => true,
                "*" | "/" => false,
                _ => continue,
            };
            let first = self.postfix_start(k - 1);
            let Some((k1, Some(left))) = self.postfix(first, &vars) else {
                continue;
            };
            let Some((last, Some(right))) = self.postfix(k + 1, &vars) else {
                continue;
            };
            let before = first.checked_sub(1).map_or(";", |p| self.t(p));
            let after = self.t(last + 1);
            let whole_left = opens_expression(before) || (!additive && matches!(before, "+" | "-"));
            let whole_right = !(additive && matches!(after, "*" | "/" | "%"));
            if k1 != k - 1 || !whole_left || !whole_right {
                continue;
            }
            if left.n == 1 || right.n == 1 || left.n == right.n {
                continue;
            }
            match left.n > right.n {
                true => self.wrap(first, k - 1, &right.name()),
                false => self.wrap(k + 1, last, &left.name()),
            }
        }
    }

    /// Bools take part in arithmetic in HLSL. As ints, GLSL converts them on to floats itself.
    fn bool_arithmetic(&mut self) {
        let vars = self.vars();
        let arithmetic = |t: &str| matches!(t, "+" | "-" | "*" | "/" | "+=" | "-=" | "*=" | "/=");
        // An operand between two operators is seen twice.
        let mut done = HashSet::new();
        for k in 0..self.toks.len() {
            if !arithmetic(self.t(k)) {
                continue;
            }
            let mut operands = vec![];
            if let Some(last) = k.checked_sub(1) {
                operands.push(self.postfix_start(last));
            }
            operands.push(k + 1);
            for first in operands {
                if let Some((last, Some(ty))) = self.postfix(first, &vars)
                    && ty.kind == Kind::Bool
                    && (first == k + 1 || last + 1 == k)
                    && done.insert(first)
                {
                    self.wrap(
                        first,
                        last,
                        &Ty {
                            kind: Kind::Int,
                            ..ty
                        }
                        .name(),
                    );
                }
            }
        }
    }

    /// `a % b` takes floats in HLSL: it becomes `k_mod(a, b)` (see the prelude).
    fn remainders(&mut self) {
        let vars = HashMap::new();
        for k in 1..self.toks.len() {
            if self.t(k) != "%" {
                continue;
            }
            let first = self.postfix_start(k - 1);
            // shortcut: `a * b % c` and `a % b % c` stay as they are; split them if a shader needs it.
            let before = first.checked_sub(1).map_or(";", |p| self.t(p));
            if matches!(before, "*" | "/" | "%" | ".") {
                continue;
            }
            let unary = matches!(self.t(k + 1), "-" | "+") as usize;
            let Some((last, _)) = self.postfix(k + 1 + unary, &vars) else {
                continue;
            };
            self.open[first] += "k_mod(";
            self.toks[k].text = ",";
            self.close[last] += 1;
        }
    }
}

fn is_ident(w: &str) -> bool {
    w.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
}

fn is_number(w: &str) -> bool {
    w.starts_with(|c: char| c.is_ascii_digit()) || (w.starts_with('.') && w.len() > 1)
}

fn is_assignment(t: &str) -> bool {
    t == "=" || (t.len() == 2 && t.ends_with('=') && !matches!(t, "==" | "!=" | "<=" | ">="))
}

/// Tokens after which an expression starts, or that bind looser than arithmetic.
fn opens_expression(t: &str) -> bool {
    is_assignment(t)
        || matches!(
            t,
            "(" | "["
                | "{"
                | "}"
                | ","
                | ";"
                | "?"
                | ":"
                | "return"
                | "=="
                | "!="
                | "<"
                | ">"
                | "<="
                | ">="
                | "&&"
                | "||"
        )
}

/// `rest` past whitespace, comments and preprocessor lines. `src` is the whole text, to tell
/// whether a `#` starts its line.
fn skip_trivia<'s>(mut rest: &'s str, src: &str) -> &'s str {
    loop {
        let trimmed = rest.trim_start();
        let before = src[..src.len() - trimmed.len()].trim_end_matches([' ', '\t']);
        let at_line_start = before.is_empty() || before.ends_with('\n');
        rest = if let Some(c) = trimmed.strip_prefix("//") {
            c.find('\n').map_or("", |n| &c[n..])
        } else if let Some(c) = trimmed.strip_prefix("/*") {
            c.find("*/").map_or("", |n| &c[n + 2..])
        } else if trimmed.starts_with('#') && at_line_start {
            // Up to the end of the line, and its `\` continuations.
            let mut end = 0;
            loop {
                match trimmed[end..].find('\n') {
                    Some(n) if trimmed[..end + n].trim_end().ends_with('\\') => end += n + 1,
                    Some(n) => break &trimmed[end + n..],
                    None => break "",
                }
            }
        } else {
            return trimmed;
        };
    }
}

/// Length of the token at the start of `s`: a word, a number, or an operator.
fn token_len(s: &str) -> usize {
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let Some(c) = s.chars().next() else { return 0 };
    if c.is_ascii_digit() || (c == '.' && s[1..].starts_with(|d: char| d.is_ascii_digit())) {
        // `1.5e-3`: the sign belongs to the exponent.
        let mut len = 0;
        let b = s.as_bytes();
        while len < b.len() {
            let ch = b[len] as char;
            let exp_sign = matches!(ch, '+' | '-') && len > 0 && matches!(b[len - 1], b'e' | b'E');
            if !(word(ch) || ch == '.' || exp_sign) {
                break;
            }
            len += 1;
        }
        return len;
    }
    if word(c) {
        return s.find(|c| !word(c)).unwrap_or(s.len());
    }
    const PAIRS: [&str; 19] = [
        "==", "!=", "<=", ">=", "&&", "||", "^^", "++", "--", "+=", "-=", "*=", "/=", "%=", "<<",
        ">>", "|=", "&=", "^=",
    ];
    match PAIRS.iter().find(|p| s.starts_with(*p)) {
        Some(p) => p.len(),
        None => c.len_utf8(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[track_caller]
    fn check(src: &str, want: &str) {
        assert_eq!(fix(src), want);
    }

    #[test]
    fn declarations_convert() {
        check(
            "vec3 a = texSample2D(t, uv); float2 n = (frac(x));",
            "vec3 a = vec3(texSample2D(t, uv)); float2 n = float2((frac(x)));",
        );
        check(
            "for (int i = -n; i < m; i++) {}",
            "for (int i = int(-n); i < m; i++) {}",
        );
        check(
            "const float a = 1.0, b, c[2] = x;",
            "const float a = float(1.0), b, c[2] = x;",
        );
        // Not declarations: uniforms, parameters, assignments.
        let same = "uniform float u = 1.0; void f(float a, vec2 b) { a = b; }";
        check(same, same);
    }

    #[test]
    fn arguments_convert() {
        check(
            "float pick(vec3 a, inout vec3 b) { return 0.0; }\nvoid main() { float c = pick(x, y); }",
            "float pick(vec3 a, inout vec3 b) { return 0.0; }\nvoid main() { float c = float(pick(vec3(x), y)); }",
        );
        // Overloads are left alone.
        let same = "float m(float a) {}\nvec2 m(vec2 a) {}\nvoid main() { m(x); }";
        check(same, same);
    }

    #[test]
    fn conditions_become_bool() {
        check(
            "x = LINEAR ? pow(a, b) : a; y = f(c && d ? 1 : 2);",
            "x = bool(LINEAR) ? pow(a, b) : a; y = f(bool(c && d) ? 1 : 2);",
        );
    }

    #[test]
    fn remainders_take_floats() {
        check(
            "uint b = f % R; uint c = (b + 1) % R; d = a * b % c;",
            "int b = int(k_mod(f , R)); int c = int(k_mod((b + 1) , R)); d = a * b % c;",
        );
    }

    #[test]
    fn mixed_vectors_truncate() {
        check(
            "varying vec3 v; uniform float o; void main() { l = length(v - CAST2(o)); m = v.xy * v; n = a + v * CAST2(o); }",
            "varying vec3 v; uniform float o; void main() { l = length(vec2(v) - CAST2(o)); m = v.xy * vec2(v); n = a + vec2(v) * CAST2(o); }",
        );
        // `a * v - w`: the left operand of `-` is a product, whose type doesn't show.
        let same = "vec3 v; vec2 w; void main() { x = a * v - w; }";
        check(same, same);
    }

    #[test]
    fn trivia_is_kept() {
        let src =
            "#define X(a) a = b ? c : d\n// float a = b;\n/* int c = d; */ x;\n#if A\n#endif\n";
        check(src, src);
    }

    #[test]
    fn builtins_take_scalars() {
        check(
            "a = max(v, 0.0) - min(0.0, v);",
            "a = k_max(v, 0.0) - k_min(0.0, v);",
        );
        // A shader's own `max` stays, and takes converted arguments like its other functions.
        check(
            "float max(float a, float b) {}\nvoid main() { max(x, y); }",
            "float max(float a, float b) {}\nvoid main() { max(float(x), float(y)); }",
        );
    }

    #[test]
    fn bools_count() {
        check(
            "bool l = x < 0.5; bvec2 m; float b = 2.0; b *= l; c = b * m.x - 1.0;",
            "bool l = bool(x < 0.5); bvec2 m; float b = float(2.0); b *= int(l); c = b * int(m.x) - 1.0;",
        );
    }

    #[test]
    fn varyings_match() {
        let vert = "varying vec4 v_TexCoord;\nvarying vec2 v_Other;\nvarying vec2 v_Flip;\n";
        let frag = "varying vec2 v_TexCoord;\nvarying vec2 v_Other;\nvarying vec2 v_Flip;\n\
                    void main() {\n\tv_Flip = v_Flip.yx;\n}\n";
        assert_eq!(
            varyings(vert, frag),
            "varying vec4 k_v_TexCoord;\n#define v_TexCoord vec2(k_v_TexCoord)\n\
             varying vec2 v_Other;\n\
             varying vec2 k_v_Flip;\nvec2 v_Flip;\n\
             void main() {\n\t v_Flip = vec2(k_v_Flip);v_Flip = v_Flip.yx;\n}\n"
        );
    }
}
