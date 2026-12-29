//! Random well-typed programs without undefined behaviour, for the
//! differential fuzzer: every loop ends, every index is in range or a
//! defined panic, and the work a program does is bounded.

// Names as short as those they write, and f-strings in the text.
#![allow(
    clippy::many_single_char_names,
    clippy::literal_string_with_formatting_args
)]

use crate::common::Rng;
use std::fmt::Write as _;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ty {
    I8,
    I16,
    I32,
    I64,
    U8,
    U16,
    U32,
    U64,
    Usize,
    I128,
    U128,
    F32,
    F64,
    Bool,
}

const INTS: [Ty; 11] = [
    Ty::I8,
    Ty::I16,
    Ty::I32,
    Ty::I64,
    Ty::U8,
    Ty::U16,
    Ty::U32,
    Ty::U64,
    Ty::Usize,
    Ty::I128,
    Ty::U128,
];

impl Ty {
    const fn name(self) -> &'static str {
        match self {
            Self::I8 => "i8",
            Self::I16 => "i16",
            Self::I32 => "i32",
            Self::I64 => "i64",
            Self::U8 => "u8",
            Self::U16 => "u16",
            Self::U32 => "u32",
            Self::U64 => "u64",
            Self::Usize => "usize",
            Self::I128 => "i128",
            Self::U128 => "u128",
            Self::F32 => "f32",
            Self::F64 => "f64",
            Self::Bool => "bool",
        }
    }

    /// The width every target has; `usize` counts as 32 bits.
    const fn bits(self) -> u32 {
        match self {
            Self::I8 | Self::U8 => 8,
            Self::I16 | Self::U16 => 16,
            Self::I32 | Self::U32 | Self::Usize | Self::F32 => 32,
            Self::I64 | Self::U64 | Self::F64 => 64,
            Self::I128 | Self::U128 => 128,
            Self::Bool => 1,
        }
    }

    const fn signed(self) -> bool {
        matches!(
            self,
            Self::I8 | Self::I16 | Self::I32 | Self::I64 | Self::I128
        )
    }

    const fn float(self) -> bool {
        matches!(self, Self::F32 | Self::F64)
    }

    const fn int(self) -> bool {
        !self.float() && !matches!(self, Self::Bool)
    }
}

struct Helper {
    name: String,
    params: Vec<Ty>,
    ret: Ty,
    /// Takes a `List<i64>` first.
    list: bool,
    cost: u64,
}

struct Closure {
    name: String,
    param: Ty,
    ret: Ty,
    cost: u64,
}

struct Loop {
    label: String,
    /// `continue` reaches the step.
    steps: bool,
}

/// Lengths of the scopes' lists, to leave a block with.
type Mark = (usize, usize, usize, usize, usize);

struct Gen<'r> {
    rng: &'r mut Rng,
    depth: u32,
    /// Variables in scope: name, type, assignable (not a loop counter).
    vars: Vec<(String, Ty, bool)>,
    /// Lists in scope, each at least [`LEN`] long.
    lists: Vec<(String, Ty)>,
    structs: Vec<Vec<Ty>>,
    enums: Vec<Vec<Vec<Ty>>>,
    /// Struct and enum values in scope: name and which.
    svars: Vec<(String, usize)>,
    evars: Vec<(String, usize)>,
    closures: Vec<Closure>,
    helpers: Vec<Helper>,
    loops: Vec<Loop>,
    /// Text and dictionary variables exist (in `main`).
    main: bool,
    /// Writing straight-line code with short expressions.
    plain: bool,
    /// Inside a loop up to a list's length: no push.
    fixed: u32,
    /// How often the code being written runs, and the steps so far.
    times: u64,
    cost: u64,
    next: usize,
}

const LEN: usize = 12;
/// Steps a program may take.
const WORK: u64 = 2_000_000;

impl Gen<'_> {
    fn fresh(&mut self, p: &str) -> String {
        self.next += 1;
        format!("{p}_{}", self.next)
    }

    const fn mark(&self) -> Mark {
        (
            self.vars.len(),
            self.lists.len(),
            self.svars.len(),
            self.evars.len(),
            self.closures.len(),
        )
    }

    fn leave(&mut self, m: Mark) {
        self.vars.truncate(m.0);
        self.lists.truncate(m.1);
        self.svars.truncate(m.2);
        self.evars.truncate(m.3);
        self.closures.truncate(m.4);
    }

    const fn intty(&mut self) -> Ty {
        // The common counters more often.
        if self.rng.chance(50) {
            *self.rng.pick(&[Ty::I32, Ty::I64, Ty::Usize])
        } else {
            *self.rng.pick(&INTS)
        }
    }

    const fn ty(&mut self) -> Ty {
        match self.rng.below(10) {
            0 => Ty::F64,
            1 => Ty::F32,
            2 => Ty::Bool,
            _ => self.intty(),
        }
    }

    fn lit(&mut self, t: Ty) -> String {
        if t == Ty::Bool {
            return if self.rng.chance(50) { "true" } else { "false" }.to_owned();
        }
        if t.float() {
            let n = self.rng.range(-40, 40);
            let f = *self.rng.pick(&["0", "5", "25", "1"]);
            return format!("({n}.{f}{})", t.name());
        }
        let v: i64 = match self.rng.below(7) {
            0 => 0,
            1 => 1,
            2 => -1,
            3 => self.rng.range(-300, 300),
            // A bound of the type, or next to one.
            4 => {
                let top = 1i64.wrapping_shl(t.bits().min(64) - 1);
                top.wrapping_add(self.rng.range(-1, 1))
            }
            5 => self.rng.range(i64::from(i32::MIN), i64::from(i32::MAX)),
            _ => self.rng.next() as i64,
        };
        let v = match t {
            Ty::I8 => (v as i8).to_string(),
            Ty::I16 => (v as i16).to_string(),
            Ty::I32 => (v as i32).to_string(),
            Ty::U8 => (v as u8).to_string(),
            Ty::U16 => (v as u16).to_string(),
            Ty::U32 | Ty::Usize => (v as u32).to_string(),
            Ty::U64 => (v as u64).to_string(),
            Ty::U128 => (v as u128).to_string(),
            _ => v.to_string(),
        };
        if v.starts_with('-') {
            format!("({v}{})", t.name())
        } else {
            format!("{v}{}", t.name())
        }
    }

    fn var(&mut self, t: Ty, assignable: bool) -> Option<String> {
        let c: Vec<&String> = self
            .vars
            .iter()
            .filter(|v| v.1 == t && (v.2 || !assignable))
            .map(|v| &v.0)
            .collect();
        (!c.is_empty()).then(|| (*self.rng.pick(&c)).clone())
    }

    fn list(&mut self, t: Ty) -> Option<String> {
        let c: Vec<&String> = self
            .lists
            .iter()
            .filter(|l| l.1 == t)
            .map(|l| &l.0)
            .collect();
        (!c.is_empty()).then(|| (*self.rng.pick(&c)).clone())
    }

    /// A place of type `t` in a struct value: `s.f1`.
    fn field(&mut self, t: Ty) -> Option<String> {
        let c: Vec<String> = self
            .svars
            .iter()
            .flat_map(|(v, s)| {
                self.structs[*s]
                    .iter()
                    .enumerate()
                    .filter(|(_, f)| **f == t)
                    .map(move |(i, _)| format!("{v}.f{i}"))
            })
            .collect();
        (!c.is_empty()).then(|| self.rng.pick(&c).clone())
    }

    fn leaf(&mut self, t: Ty) -> String {
        if self.rng.chance(20)
            && let Some(f) = self.field(t)
        {
            return f;
        }
        match self.var(t, false) {
            Some(v) if self.rng.chance(75) => v,
            _ => self.lit(t),
        }
    }

    const fn affords(&self, cost: u64) -> bool {
        self.cost + self.times.saturating_mul(cost) < WORK
    }

    fn expr(&mut self, t: Ty) -> String {
        self.cost += self.times;
        let deepest = if self.plain { 0 } else { 4 };
        if self.depth > deepest || self.rng.chance(22) {
            return self.leaf(t);
        }
        self.depth += 1;
        let e = match self.rng.below(12) {
            0 => self.call(t),
            1 => format!(
                "(if {} {{ {} }} else {{ {} }})",
                self.cond(),
                self.expr(t),
                self.expr(t)
            ),
            2 => self.element(t),
            3 => self.library(t),
            _ if t == Ty::Bool => self.cond(),
            _ if t.float() => self.float(t),
            _ => self.integer(t),
        };
        self.depth -= 1;
        e
    }

    /// `e & mask`, at least zero.
    fn small(&mut self, t: Ty, mask: u32) -> String {
        format!("({} & {mask}{})", self.expr(t), t.name())
    }

    fn integer(&mut self, t: Ty) -> String {
        let n = t.name();
        match self.rng.below(21) {
            // Checked: may panic.
            0 => {
                let op = *self.rng.pick(&["+", "-", "*", "/", "%"]);
                // The compiler refuses a constant panic: hide one side.
                format!("(opaque({}) {op} opaque({}))", self.expr(t), self.expr(t))
            }
            // Checked, and cannot overflow.
            1..=3 => format!("({} + {})", self.small(t, 63), self.small(t, 63)),
            4 => format!("({} * {})", self.small(t, 7), self.small(t, 7)),
            5 => format!(
                "(({} & 63{n} | 64{n}) - {})",
                self.expr(t),
                self.small(t, 63)
            ),
            6..=9 => {
                let op = *self
                    .rng
                    .pick(&["wrapping_add", "wrapping_sub", "wrapping_mul"]);
                format!("{}.{op}({})", self.expr(t), self.expr(t))
            }
            10 => {
                let op = *self.rng.pick(&["/", "%"]);
                if self.rng.chance(50) {
                    let k = self.rng.range(2, 100);
                    format!("({} {op} {k}{n})", self.expr(t))
                } else {
                    format!("({} {op} ({} + 1{n}))", self.expr(t), self.small(t, 15))
                }
            }
            11 | 12 => {
                let op = *self.rng.pick(&["&", "|", "^"]);
                format!("({} {op} {})", self.expr(t), self.expr(t))
            }
            13 | 14 => {
                let op = *self.rng.pick(&["<<", ">>"]);
                let by = if self.rng.chance(50) {
                    let k = self.rng.below(t.bits() as usize);
                    format!("{k}{n}")
                } else {
                    self.small(t, t.bits() - 1)
                };
                format!("({} {op} {by})", self.expr(t))
            }
            15 | 16 => {
                let from = self.ty();
                if from == Ty::Bool {
                    format!("(if {} {{ 1{n} }} else {{ 0{n} }})", self.cond())
                } else {
                    format!("({} as {n})", self.expr(from))
                }
            }
            17 => {
                let op = *self
                    .rng
                    .pick(&["min", "max", "saturating_add", "saturating_sub"]);
                format!("{}.{op}({})", self.expr(t), self.expr(t))
            }
            18 => self.on_int(t),
            _ => {
                let v = self.expr(t);
                let a = self.rng.range(0, 3);
                let lo = self.rng.range(4, 50);
                let hi = lo + self.rng.range(0, 50);
                format!(
                    "(match {v} {{ {a}{n} => {}, {lo}{n}..={hi}{n} => {}, _ => {} }})",
                    self.expr(t),
                    self.expr(t),
                    self.expr(t)
                )
            }
        }
    }

    /// A `match` on an `int`, small or past 64 bits, or on a 128-bit
    /// integer, whose arms are ranges that follow each other.
    fn on_int(&mut self, t: Ty) -> String {
        const EDGES: [i128; 8] = [
            0,
            i64::MIN as i128,
            i64::MAX as i128,
            1 << 64,
            -(1 << 64),
            100_000_000_000_000_000_000,
            i128::MIN,
            i128::MAX,
        ];
        let wide = *self.rng.pick(&[None, None, Some(Ty::I128), Some(Ty::U128)]);
        let v = format!("int::from({})", self.expr(Ty::I64));
        let v = match self.rng.below(6) {
            0 => format!("({v} * 18446744073709551616)"),
            1 => format!("({v} + {v})"),
            2 => self.open_sum(&v),
            3 => self.int_range(&v),
            _ => v,
        };
        let mut cuts: Vec<i128> = (0..=self.rng.below(4))
            .map(|_| {
                let near = i128::from(self.rng.range(-3, 3));
                self.rng.pick(&EDGES).saturating_add(near)
            })
            .filter(|c| *c >= 0 || wide != Some(Ty::U128))
            .collect();
        if cuts.is_empty() {
            cuts.push(1);
        }
        let v = match wide {
            Some(w) if self.rng.chance(60) => {
                let near = self.small(w, 3);
                format!(
                    "({}{}).wrapping_add({near})",
                    self.rng.pick(&cuts),
                    w.name()
                )
            }
            Some(w) => self.expr(w),
            None => v,
        };
        cuts.sort_unstable();
        cuts.dedup();
        let mut pats = vec![format!("..{}", cuts[0])];
        let mut rest = wide.is_some();
        for (i, lo) in cuts.iter().enumerate() {
            let hi = cuts.get(i + 1);
            pats.push(match (self.rng.below(3), hi) {
                (0, _) => {
                    rest |= hi.is_none_or(|h| h - 1 != *lo);
                    lo.to_string()
                }
                (1, Some(hi)) => format!("{lo}..={}", hi - 1),
                (_, Some(hi)) => format!("{lo}..{hi}"),
                (_, None) => format!("{lo}.."),
            });
        }
        if self.rng.chance(30) {
            pats.remove(0);
            rest = true;
        }
        if rest {
            pats.push("_".to_owned());
        }
        let arms: Vec<String> = pats
            .iter()
            .map(|p| format!("{p} => {}", self.expr(t)))
            .collect();
        format!("(match {v} {{ {} }})", arms.join(", "))
    }

    /// `v` and the items of an `int` range, small, past 64 bits or
    /// across that edge.
    fn int_range(&mut self, v: &str) -> String {
        const EDGES: [i128; 4] = [0, i64::MIN as i128, i64::MAX as i128, 1 << 64];
        let (a, i, n) = (self.fresh("a"), self.fresh("i"), self.fresh("n"));
        let lo = *self.rng.pick(&EDGES) + i128::from(self.rng.range(-3, 3));
        let len = self.rng.range(-1, 6);
        let dots = *self.rng.pick(&["..", "..="]);
        let to = format!("{n} + int::from({len} + ({} & 1i64))", self.leaf(Ty::I64));
        let range = format!("{n}{dots}{to}");
        let (range, stop) = match self.rng.below(5) {
            0 => (format!("({range}).rev()"), String::new()),
            1 => (
                format!("({range}).step_by({})", self.rng.range(1, 3)),
                String::new(),
            ),
            2 => (format!("{n}.."), format!("if {i} >= {to} {{ break; }} ")),
            _ => (range, String::new()),
        };
        format!(
            "{{ let {n}: int = {lo}; let {a} = {v}; \
             for {i} in {range} {{ {stop}{a} = {a} * 3 + {i}; }} {a} }}"
        )
    }

    /// `v` added up from literals whose uses make them `int`.
    fn open_sum(&mut self, v: &str) -> String {
        let (a, i) = (self.fresh("a"), self.fresh("i"));
        let (from, by) = (self.rng.range(-3, 3), self.rng.range(1, 3));
        let (x, n) = (self.leaf(Ty::I64), self.rng.range(0, 5));
        format!(
            "{{ let {a} = {from}; let {i} = 0; while {i} < int::from({n}i64) \
             {{ {a} += int::from({x}); {i} += {by}; }} {a} * 3 - {v} }}"
        )
    }

    fn float(&mut self, t: Ty) -> String {
        match self.rng.below(8) {
            0..=4 => {
                let op = *self.rng.pick(&["+", "-", "*", "/"]);
                format!("({} {op} {})", self.expr(t), self.expr(t))
            }
            5 => {
                let op = *self.rng.pick(&["min", "max"]);
                format!("{}.{op}({})", self.expr(t), self.expr(t))
            }
            _ => {
                let from = *self
                    .rng
                    .pick(&[Ty::I32, Ty::I64, Ty::U64, Ty::U8, Ty::F32, Ty::F64]);
                format!("({} as {})", self.expr(from), t.name())
            }
        }
    }

    fn element(&mut self, t: Ty) -> String {
        let Some(l) = self.list(t) else {
            return self.leaf(t);
        };
        if self.rng.chance(5) {
            // May be out of range.
            let i = self.small(Ty::Usize, 15);
            return format!("{l}[{i}]");
        }
        let i = self.expr(Ty::Usize);
        format!("{l}[{i} % {l}.len()]")
    }

    /// A call of a helper or closure returning `t`.
    fn call(&mut self, t: Ty) -> String {
        let has = self.lists.iter().any(|l| l.1 == Ty::I64);
        let hs: Vec<usize> = (0..self.helpers.len())
            .filter(|&k| {
                let h = &self.helpers[k];
                h.ret == t && (has || !h.list) && self.affords(h.cost)
            })
            .collect();
        let cs: Vec<usize> = (0..self.closures.len())
            .filter(|&k| self.closures[k].ret == t && self.affords(self.closures[k].cost))
            .collect();
        if !cs.is_empty() && (hs.is_empty() || self.rng.chance(40)) {
            let k = *self.rng.pick(&cs);
            let (name, p) = (self.closures[k].name.clone(), self.closures[k].param);
            self.cost += self.times * self.closures[k].cost;
            return format!("{name}({})", self.expr(p));
        }
        if hs.is_empty() {
            return self.leaf(t);
        }
        let k = *self.rng.pick(&hs);
        self.cost += self.times * self.helpers[k].cost;
        let mut args = Vec::new();
        if self.helpers[k].list {
            args.push(self.list(Ty::I64).unwrap());
        }
        for p in self.helpers[k].params.clone() {
            args.push(self.expr(p));
        }
        format!("{}({})", self.helpers[k].name, args.join(", "))
    }

    /// The fixed functions of the prelude, enums and trait objects.
    fn library(&mut self, t: Ty) -> String {
        match self.rng.below(8) {
            7 if t == Ty::I64 => {
                let (c, k) = (self.cond(), self.expr(t));
                format!("either({c}, {k}).mix({})", self.expr(t))
            }
            0 => format!("opaque({})", self.expr(t)),
            1 => format!("pick({}, {}, {})", self.cond(), self.expr(t), self.expr(t)),
            2 if !self.evars.is_empty() => {
                let (v, k) = self.rng.pick(&self.evars).clone();
                self.on_enum(&v, k, t)
            }
            3 if t == Ty::I64 && !self.svars.is_empty() => {
                let v = self.rng.pick(&self.svars).0.clone();
                let f = *self.rng.pick(&["", "dynamic"]);
                let k = self.expr(t);
                if f.is_empty() {
                    format!("{v}.mix({k})")
                } else {
                    format!("dynamic({v}, {k})")
                }
            }
            4 if t == Ty::I64 => format!(
                "(match maybe({}, {}) {{ n: i64 => n, none => {} }})",
                self.cond(),
                self.expr(t),
                self.expr(t)
            ),
            5 if t == Ty::I64 => format!(
                "(try fails({}) catch _ {{ {} }})",
                self.expr(t),
                self.expr(t)
            ),
            6 if t == Ty::I64 && self.main => {
                format!(
                    "(match seen.get({}) {{ n: i64 => n, none => {} }})",
                    self.small(t, 15),
                    self.expr(t)
                )
            }
            _ => self.leaf(t),
        }
    }

    /// A `match` over every variant of `v`, of enum `k`.
    fn on_enum(&mut self, v: &str, k: usize, t: Ty) -> String {
        let mut arms = Vec::new();
        for (i, fields) in self.enums[k].clone().into_iter().enumerate() {
            let m = self.mark();
            let mut names = Vec::new();
            for f in fields {
                let n = self.fresh("m");
                self.vars.push((n.clone(), f, false));
                names.push(n);
            }
            let pat = if names.is_empty() {
                format!("E{k}::V{i}")
            } else {
                format!("E{k}::V{i}({})", names.join(", "))
            };
            arms.push(format!("{pat} => {}", self.expr(t)));
            self.leave(m);
        }
        format!("(match {v} {{ {} }})", arms.join(", "))
    }

    fn enum_value(&mut self, k: usize) -> String {
        let i = self.rng.below(self.enums[k].len());
        let args: Vec<String> = self.enums[k][i]
            .clone()
            .into_iter()
            .map(|f| self.expr(f))
            .collect();
        if args.is_empty() {
            format!("E{k}::V{i}")
        } else {
            format!("E{k}::V{i}({})", args.join(", "))
        }
    }

    fn struct_value(&mut self, k: usize) -> String {
        let fields: Vec<String> = self.structs[k]
            .clone()
            .into_iter()
            .enumerate()
            .map(|(i, f)| format!("f{i}: {}", self.expr(f)))
            .collect();
        format!("S{k} {{ {} }}", fields.join(", "))
    }

    fn cond(&mut self) -> String {
        self.cost += self.times;
        self.depth += 1;
        let c = match self.rng.below(7) {
            0 if self.depth < 4 => format!("({} && {})", self.cond(), self.cond()),
            1 if self.depth < 4 => format!("({} || {})", self.cond(), self.cond()),
            2 if self.depth < 4 => format!("!({})", self.cond()),
            3 => self.leaf(Ty::Bool),
            _ => {
                let t = if self.rng.chance(10) {
                    Ty::F64
                } else {
                    self.intty()
                };
                let op = *self.rng.pick(&["<", "<=", ">", ">=", "==", "!="]);
                format!("({} {op} {})", self.expr(t), self.expr(t))
            }
        };
        self.depth -= 1;
        c
    }

    fn block(&mut self, out: &mut String, indent: usize, n: usize) {
        let m = self.mark();
        for _ in 0..n {
            self.stmt(out, indent);
        }
        self.leave(m);
    }

    /// The body of a loop that runs at most `trips` times.
    fn body(&mut self, out: &mut String, indent: usize, trips: u64, n: usize) {
        let was = self.times;
        self.times = was.saturating_mul(trips.max(1));
        self.block(out, indent, n);
        self.times = was;
    }

    fn stmt(&mut self, out: &mut String, indent: usize) {
        let pad = " ".repeat(indent);
        let nest = indent < 16 && self.affords(400);
        let kind = if self.plain {
            *self.rng.pick(&[4, 6, 6, 6, 18])
        } else {
            self.rng.below(24)
        };
        match kind {
            0..=3 => {
                let t = self.ty();
                let e = self.expr(t);
                let v = self.fresh("v");
                let _ = writeln!(out, "{pad}let {v}: {} = {e};", t.name());
                self.vars.push((v, t, true));
            }
            4 | 5 => {
                let t = self.ty();
                let place = if self.rng.chance(40) {
                    self.field(t)
                } else {
                    self.var(t, true)
                };
                if let Some(v) = place {
                    let e = self.expr(t);
                    if e != v {
                        let _ = writeln!(out, "{pad}{v} = {e};");
                    }
                }
            }
            6 | 7 => {
                let t = self.intty();
                if let Some(v) = self.var(t, true) {
                    let e = if self.rng.chance(50) {
                        let op = *self.rng.pick(&["^=", "|=", "&="]);
                        format!("{op} {}", self.expr(t))
                    } else {
                        let op = *self
                            .rng
                            .pick(&["wrapping_add", "wrapping_sub", "wrapping_mul"]);
                        format!("= {v}.{op}({})", self.expr(t))
                    };
                    let _ = writeln!(out, "{pad}{v} {e};");
                }
            }
            8 | 9 if nest => {
                let c = self.cond();
                let _ = writeln!(out, "{pad}if {c} {{");
                let k = 1 + self.rng.below(3);
                self.block(out, indent + 4, k);
                if self.rng.chance(60) {
                    let _ = writeln!(out, "{pad}}} else {{");
                    let k = 1 + self.rng.below(2);
                    self.block(out, indent + 4, k);
                }
                let _ = writeln!(out, "{pad}}}");
            }
            10 | 11 if nest => self.range(out, indent),
            12 | 13 if nest => self.step(out, indent),
            14 | 15 if nest => self.walk(out, indent),
            16 if nest => self.grid(out, indent),
            17 if self.main && self.fixed == 0 && self.times < 1000 => {
                let t = *self.rng.pick(&INTS);
                if let Some(l) = self.list(t) {
                    let e = self.expr(t);
                    let _ = writeln!(out, "{pad}{l}.push({e});");
                }
            }
            18 => {
                let t = self.intty();
                if let Some(l) = self.list(t) {
                    let (i, e) = (self.expr(Ty::Usize), self.expr(t));
                    let _ = writeln!(out, "{pad}{l}[{i} % {l}.len()] = {e};");
                }
            }
            19 if self.main && self.times < 200 => {
                let t = self.ty();
                let e = self.expr(t);
                let v = self.fresh("t");
                let _ = writeln!(out, "{pad}let {v}: {} = {e};", t.name());
                if self.rng.chance(50) {
                    let _ = writeln!(out, "{pad}println(f\"{v} {{{v}}}\");");
                } else {
                    let _ = writeln!(out, "{pad}text = text + f\"{{{v}}},\";");
                }
            }
            20 if self.main => {
                let (k, e) = (self.small(Ty::I64, 15), self.expr(Ty::I64));
                let _ = writeln!(out, "{pad}seen[{k}] = {e};");
            }
            21 if !self.loops.is_empty() => {
                let k = self.rng.below(self.loops.len());
                let (label, steps) = (self.loops[k].label.clone(), self.loops[k].steps);
                let word = if steps && self.rng.chance(50) {
                    "continue"
                } else {
                    "break"
                };
                let c = self.cond();
                let _ = writeln!(out, "{pad}if {c} {{ {word} '{label}; }}");
            }
            22 => self.value(out, &pad),
            _ if !self.closures.is_empty() || indent > 8 => {}
            _ => self.closure(out, &pad),
        }
    }

    /// A struct, enum or pair.
    fn value(&mut self, out: &mut String, pad: &str) {
        match self.rng.below(3) {
            0 if !self.structs.is_empty() => {
                let k = self.rng.below(self.structs.len());
                let e = self.struct_value(k);
                let v = self.fresh("s");
                let _ = writeln!(out, "{pad}let {v} = {e};");
                self.svars.push((v, k));
            }
            1 if !self.enums.is_empty() => {
                let k = self.rng.below(self.enums.len());
                let e = self.enum_value(k);
                let v = self.fresh("e");
                let _ = writeln!(out, "{pad}let {v} = {e};");
                self.evars.push((v, k));
            }
            _ => {
                let (a, b) = (self.ty(), self.ty());
                let (x, y) = (self.expr(a), self.expr(b));
                let (p, q) = (self.fresh("a"), self.fresh("b"));
                let _ = writeln!(out, "{pad}let ({p}, {q}) = ({x}, {y});");
                self.vars.push((p, a, true));
                self.vars.push((q, b, true));
            }
        }
    }

    fn closure(&mut self, out: &mut String, pad: &str) {
        let (param, ret) = (self.ty(), self.ty());
        let (was, times) = (self.cost, self.times);
        self.times = 1;
        let m = self.mark();
        let p = self.fresh("x");
        self.vars.push((p.clone(), param, false));
        let e = self.expr(ret);
        self.leave(m);
        let cost = self.cost - was + 1;
        (self.cost, self.times) = (was, times);
        let name = self.fresh("f");
        let _ = writeln!(out, "{pad}let {name} = |{p}: {}| {e};", param.name());
        self.closures.push(Closure {
            name,
            param,
            ret,
            cost,
        });
    }

    /// `for` over a range, forward or back, closed or not.
    fn range(&mut self, out: &mut String, indent: usize) {
        let pad = " ".repeat(indent);
        let (t, i, l) = (self.intty(), self.fresh("i"), self.fresh("l"));
        let n = t.name();
        let from = if t.signed() {
            self.rng.range(-3, 3)
        } else {
            self.rng.range(0, 3)
        };
        let to = if self.rng.chance(50) {
            format!("{}{n}", self.rng.range(0, 12))
        } else {
            self.small(t, 15)
        };
        let dots = *self.rng.pick(&["..", "..="]);
        let range = format!("({from}{n}){dots}{to}");
        let range = if self.rng.chance(25) {
            format!("({range}).rev()")
        } else {
            range
        };
        let _ = writeln!(out, "{pad}'{l}: for {i} in {range} {{");
        let m = self.mark();
        self.vars.push((i, t, false));
        self.loops.push(Loop {
            label: l,
            steps: true,
        });
        let k = 1 + self.rng.below(4);
        self.body(out, indent + 4, 19, k);
        self.loops.pop();
        self.leave(m);
        let _ = writeln!(out, "{pad}}}");
    }

    /// A loop with its own counter, in the ways such a loop is written:
    /// the step before, between or after the work, the test first or
    /// last, in each spelling. The bound is at most 15 and the step moves
    /// towards it, so it ends even if the bound changes on the way.
    fn step(&mut self, out: &mut String, indent: usize) {
        let pad = " ".repeat(indent);
        let (t, i, l) = (self.intty(), self.fresh("c"), self.fresh("l"));
        let runs = self.fresh("n");
        let n = t.name();
        let down = t.signed() && self.rng.chance(30);
        let by = if self.rng.chance(70) {
            1
        } else {
            self.rng.range(2, 3)
        };
        let near = |g: &mut Self| {
            if g.plain
                && g.rng.chance(50)
                && let Some(v) = g.vars.iter().find(|v| v.1 == t && !v.2)
            {
                // `p` or `q`: at most 14.
                return if g.rng.chance(50) { &v.0 } else { "q" }.to_owned();
            }
            if g.rng.chance(50) {
                format!("{}{n}", g.rng.range(0, 12))
            } else {
                g.small(t, 15)
            }
        };
        let (from, mut to) = (near(self), near(self));
        let _ = writeln!(out, "{pad}let {i}: {n} = {from};\n{pad}let {runs} = 0i64;");
        if self.rng.chance(50) {
            let b = self.fresh("b");
            let _ = writeln!(out, "{pad}let {b}: {n} = {to};");
            to = b;
        }
        let (past, at, op) = if down {
            ("<", "<=", "-=")
        } else {
            (">", ">=", "+=")
        };
        let (within, below) = if down { (">=", ">") } else { ("<=", "<") };
        let test = match self.rng.below(6) {
            0 | 1 => format!("{i} {at} {to}"),
            2 => format!("{i} {past} {to}"),
            3 => format!("!({i} {below} {to})"),
            4 => format!("!({i} {within} {to})"),
            _ => format!("{to} {within} {i}"),
        };
        let stay = if self.rng.chance(70) {
            format!("{i} {below} {to}")
        } else {
            format!("{i} {within} {to}")
        };
        let inner = " ".repeat(indent + 4);
        let form = self.rng.below(3);
        if form == 0 {
            let _ = writeln!(out, "{pad}'{l}: while {stay} {{");
        } else {
            let _ = writeln!(out, "{pad}'{l}: loop {{");
        }
        let m = self.mark();
        self.vars.push((i.clone(), t, false));
        self.vars.push((runs.clone(), Ty::I64, false));
        self.loops.push(Loop {
            label: l.clone(),
            steps: false,
        });
        if form == 1 {
            let _ = writeln!(out, "{inner}if {test} {{ break '{l}; }}");
        }
        if self.rng.chance(50) {
            let _ = writeln!(out, "{inner}{runs} += 1i64;");
        }
        let k = self.rng.below(3);
        self.body(out, indent + 4, 20, k);
        let _ = writeln!(out, "{inner}{i} {op} {by}{n};");
        // From here `continue` is safe only where the test comes first.
        self.loops.last_mut().unwrap().steps = form != 2;
        let k = self.rng.below(2);
        self.body(out, indent + 4, 20, k);
        if form == 2 {
            let _ = writeln!(out, "{inner}if {test} {{ break '{l}; }}");
            self.loops.last_mut().unwrap().steps = true;
            let k = self.rng.below(2);
            self.body(out, indent + 4, 20, k);
        }
        self.loops.pop();
        self.leave(m);
        let _ = writeln!(out, "{pad}}}");
        self.vars.push((i, t, true));
        self.vars.push((runs, Ty::I64, true));
    }

    /// A loop over the indexes of a list, reading and writing near each.
    fn walk(&mut self, out: &mut String, indent: usize) {
        if self.lists.is_empty() {
            return;
        }
        let (l, t) = self.rng.pick(&self.lists).clone();
        let pad = " ".repeat(indent);
        let inner = " ".repeat(indent + 4);
        let (j, label, sum) = (self.fresh("j"), self.fresh("l"), self.fresh("sum"));
        let n = t.name();
        let _ = writeln!(out, "{pad}let {sum}: {n} = {};", self.expr(t));
        let (to, off) = match self.rng.below(4) {
            0 => (format!("{l}.len()"), 0),
            1 => (format!("{l}.len() - 2usize"), self.rng.below(3)),
            2 => (format!("{LEN}usize"), 0),
            _ => {
                let k = self.rng.below(LEN);
                (format!("{}usize", LEN - k), k)
            }
        };
        let counted = self.rng.chance(30);
        if counted {
            let _ = writeln!(out, "{pad}let {j} = 0usize;");
            let _ = writeln!(out, "{pad}'{label}: while {j} < {to} {{");
        } else {
            let _ = writeln!(out, "{pad}'{label}: for {j} in 0usize..{to} {{");
        }
        let at = if off == 0 {
            format!("{l}[{j}]")
        } else {
            format!("{l}[{j} + {off}usize]")
        };
        self.fixed += 1;
        let m = self.mark();
        self.vars.push((j.clone(), Ty::Usize, false));
        self.vars.push((sum.clone(), t, false));
        self.loops.push(Loop {
            label,
            steps: !counted,
        });
        // A list may have grown by a thousand elements.
        let trips = 64;
        if self.rng.chance(80) {
            let op = *self
                .rng
                .pick(&["wrapping_add", "wrapping_mul", "wrapping_sub"]);
            let _ = writeln!(out, "{inner}{sum} = {sum}.{op}({at});");
        }
        if self.rng.chance(40) {
            let e = self.expr(t);
            let _ = writeln!(out, "{inner}{l}[{j}] = {e};");
        }
        let k = self.rng.below(3);
        self.body(out, indent + 4, trips, k);
        if counted {
            let _ = writeln!(out, "{inner}{j} += 1usize;");
        }
        self.loops.pop();
        self.leave(m);
        self.fixed -= 1;
        let _ = writeln!(out, "{pad}}}");
        self.vars.push((sum, t, true));
    }

    /// Rows and columns over a flat list: `l[i * w + j]`.
    fn grid(&mut self, out: &mut String, indent: usize) {
        if self.lists.is_empty() {
            return;
        }
        let (l, t) = self.rng.pick(&self.lists).clone();
        let pad = " ".repeat(indent);
        let (i, j, sum) = (self.fresh("i"), self.fresh("j"), self.fresh("sum"));
        let (h, w) = *self.rng.pick(&[(2, 6), (3, 4), (4, 3), (6, 2), (1, 12)]);
        let _ = writeln!(out, "{pad}let {sum}: {} = {};", t.name(), self.lit(t));
        let _ = writeln!(out, "{pad}for {i} in 0usize..{h}usize {{");
        let _ = writeln!(out, "{pad}    for {j} in 0usize..{w}usize {{");
        self.fixed += 1;
        let m = self.mark();
        for v in [&i, &j] {
            self.vars.push((v.clone(), Ty::Usize, false));
        }
        self.vars.push((sum.clone(), t, false));
        let at = format!("{l}[{i} * {w}usize + {j}]");
        let _ = writeln!(out, "{pad}        {sum} = {sum}.wrapping_add({at});");
        if self.rng.chance(50) {
            let e = self.expr(t);
            let _ = writeln!(out, "{pad}        {at} = {e};");
        }
        self.leave(m);
        self.fixed -= 1;
        let _ = writeln!(out, "{pad}    }}\n{pad}}}");
        self.vars.push((sum, t, true));
    }

    fn helper(&mut self, out: &mut String) {
        let n = self.rng.below(4);
        let params: Vec<Ty> = (0..n).map(|_| self.ty()).collect();
        let ret = self.ty();
        let list = self.rng.chance(35);
        let name = format!("h{}", self.helpers.len());
        let mut decl: Vec<String> = Vec::new();
        self.leave((0, 0, 0, 0, 0));
        if list {
            decl.push("xs: List<i64>".to_owned());
            self.lists.push(("xs".to_owned(), Ty::I64));
        }
        for (i, &t) in params.iter().enumerate() {
            decl.push(format!("p{i}: {}", t.name()));
            // A parameter may be written, as any variable.
            self.vars.push((format!("p{i}"), t, false));
        }
        self.cost = 0;
        self.times = 1;
        self.main = false;
        if self.rng.chance(35) {
            out.push_str("#[inline(never)]\n");
        }
        let _ = writeln!(out, "fn {name}({}) -> {} {{", decl.join(", "), ret.name());
        for _ in 0..self.rng.below(6) {
            self.stmt(out, 4);
        }
        if self.rng.chance(20) {
            let (c, e) = (self.cond(), self.expr(ret));
            let _ = writeln!(out, "    if {c} {{ return {e}; }}");
        }
        let e = self.expr(ret);
        let _ = writeln!(out, "    {e}\n}}\n");
        self.helpers.push(Helper {
            name,
            params,
            ret,
            list,
            cost: self.cost + 1,
        });
    }

    /// A function that is one loop with straight-line work, the shape loop
    /// passes look for, and calls of it from `main` with known arguments.
    /// Most return one value, small enough to inline there.
    fn small_loop(&mut self, out: &mut String, calls: &mut String) {
        let name = self.fresh("w");
        self.leave((0, 0, 0, 0, 0));
        self.lists.push(("xs".to_owned(), Ty::I64));
        let t = self.intty();
        for p in ["p", "q"] {
            self.vars.push((p.to_owned(), t, false));
        }
        (self.main, self.plain, self.cost, self.times) = (false, true, 0, 1);
        let mut body = String::new();
        for _ in 0..self.rng.below(3) {
            let (t, v) = (self.intty(), self.fresh("v"));
            let e = self.lit(t);
            let _ = writeln!(body, "    let {v}: {} = {e};", t.name());
            self.vars.push((v, t, true));
        }
        match self.rng.below(6) {
            0 => self.range(&mut body, 4),
            1 => self.walk(&mut body, 4),
            2 => self.grid(&mut body, 4),
            _ => self.step(&mut body, 4),
        }
        self.plain = false;
        let n = t.name();
        let head = format!("fn {name}(xs: List<i64>, p: {n}, q: {n})");
        let returns = self.rng.chance(75);
        if returns {
            // The last ones are the loop's own.
            let k = self.vars.len() - 1 - self.rng.below(2);
            let (v, r, _) = &self.vars[k];
            let _ = writeln!(out, "{head} -> {} {{\n{body}    {v}\n}}\n", r.name());
        } else {
            let shown: Vec<String> = self.vars.iter().map(|v| format!("{{{}}}", v.0)).collect();
            let _ = writeln!(
                out,
                "{head} {{\n{body}    println(f\"{name} {}\");\n}}\n",
                shown.join(" ")
            );
        }
        for _ in 0..=self.rng.below(2) {
            let (p, q) = (self.rng.range(0, 14), self.rng.range(0, 14));
            let call = format!("{name}(xs0, {p}{n}, {q}{n})");
            let _ = if returns {
                writeln!(calls, "    println(\"{name}\", {call});")
            } else {
                writeln!(calls, "    {call};")
            };
        }
    }

    fn types(&mut self, out: &mut String) {
        for k in 0..=self.rng.below(2) {
            let fields: Vec<Ty> = (0..=self.rng.below(5)).map(|_| self.ty()).collect();
            let decl: Vec<String> = fields
                .iter()
                .enumerate()
                .map(|(i, f)| format!("f{i}: {};", f.name()))
                .collect();
            let _ = writeln!(out, "struct S{k} {{ {} }}", decl.join(" "));
            let read = fields.iter().position(|f| f.int()).map_or_else(
                || "k".to_owned(),
                |i| format!("(self.f{i} as i64).wrapping_mul(k)"),
            );
            let _ = writeln!(
                out,
                "impl Mix for S{k} {{ fn mix(self, k: i64) -> i64 {{ {read} ^ {k}i64 }} }}\n"
            );
            self.structs.push(fields);
        }
        for k in 0..self.rng.below(3) {
            let variants: Vec<Vec<Ty>> = (0..2 + self.rng.below(3))
                .map(|_| (0..self.rng.below(3)).map(|_| self.ty()).collect())
                .collect();
            let decl: Vec<String> = variants
                .iter()
                .enumerate()
                .map(|(i, v)| {
                    let f: Vec<&str> = v.iter().map(|t| t.name()).collect();
                    if f.is_empty() {
                        format!("V{i}")
                    } else {
                        format!("V{i}({})", f.join(", "))
                    }
                })
                .collect();
            let _ = writeln!(out, "enum E{k} {{ {} }}\n", decl.join(", "));
            self.enums.push(variants);
        }
    }
}

const PRELUDE: &str = "\
trait Mix { fn mix(self, k: i64) -> i64; }
#[inline(never)]
fn opaque<T>(x: T) -> T { x }
fn pick<T>(c: bool, x: T, y: T) -> T { if c { x } else { y } }
fn maybe(c: bool, x: i64) -> i64 | none { if c { x } else { none } }
fn fails(x: i64) throws -> i64 { if x & 3i64 == 0i64 { throw \"four\"; } x.wrapping_mul(3i64) }
fn dynamic(m: any Mix, k: i64) -> i64 { m.mix(k) }
struct Left { v: i64; }
struct Right { v: i64; w: u8; }
impl Mix for Left { fn mix(self, k: i64) -> i64 { self.v.wrapping_sub(k) } }
impl Mix for Right { fn mix(self, k: i64) -> i64 { self.v ^ k.wrapping_add(self.w as i64) } }
fn either(c: bool, v: i64) -> Left | Right { if c { Left { v: v } } else { Right { v: v, w: 7 } } }

";

/// A program of input `rng`.
pub fn program(rng: &mut Rng) -> String {
    let mut g = Gen {
        rng,
        depth: 0,
        vars: Vec::new(),
        lists: Vec::new(),
        structs: Vec::new(),
        enums: Vec::new(),
        svars: Vec::new(),
        evars: Vec::new(),
        closures: Vec::new(),
        helpers: Vec::new(),
        loops: Vec::new(),
        main: false,
        plain: false,
        fixed: 0,
        times: 1,
        cost: 0,
        next: 0,
    };
    let mut out = PRELUDE.to_owned();
    g.types(&mut out);
    for _ in 0..g.rng.below(6) {
        g.helper(&mut out);
    }
    let mut calls = String::new();
    for _ in 0..10 {
        g.small_loop(&mut out, &mut calls);
    }
    g.leave((0, 0, 0, 0, 0));
    g.main = true;
    g.cost = 0;
    out.push_str(
        "fn main() {\n    let text = \"\";\n    let seen: Dict<i64, i64> = Dict::new();\n",
    );
    let kinds = [Ty::I64, *g.rng.pick(&INTS)];
    for (k, t) in kinds.into_iter().enumerate() {
        let xs: Vec<String> = (0..LEN).map(|_| g.lit(t)).collect();
        let _ = writeln!(
            out,
            "    let xs{k}: List<{}> = [{}];",
            t.name(),
            xs.join(", ")
        );
        g.lists.push((format!("xs{k}"), t));
    }
    out.push_str(&calls);
    for _ in 0..4 + g.rng.below(8) {
        g.stmt(&mut out, 4);
    }
    for (v, _, _) in &g.vars {
        let _ = writeln!(out, "    println(f\"{v} {{{v}}}\");");
    }
    for (v, k) in &g.svars {
        for i in 0..g.structs[*k].len() {
            let _ = writeln!(out, "    println(f\"{v}.f{i} {{{v}.f{i}}}\");");
        }
    }
    out.push_str("    println(f\"{text} {xs0:?} {xs1:?}\");\n");
    out.push_str("    for k in 0i64..16i64 { println(seen.get(k)); }\n}\n");
    out
}
