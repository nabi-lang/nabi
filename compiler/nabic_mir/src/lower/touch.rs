//! Which fields of a big parameter a function reads and writes.
//!
//! `m.read(m.next())` hands `read` the `m` from before `next` ran: a copy,
//! unless what `next` writes is nothing `read` looks at.

#[allow(clippy::wildcard_imports)]
use crate::lower::*;
use big::{Pass, Path, Sig};

/// Places past which a function is taken to touch everything.
const MANY: usize = 24;

/// Fields to follow, from the parameter.
type Fields = Vec<u32>;

/// Some places in a value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Places {
    All,
    At(Vec<Fields>),
}

impl Default for Places {
    fn default() -> Self {
        Self::At(Vec::new())
    }
}

impl Places {
    fn add(&mut self, at: Fields) {
        let Self::At(v) = self else { return };
        if v.iter().any(|q| at.starts_with(q)) {
            return;
        }
        v.retain(|q| !q.starts_with(&at));
        v.push(at);
        if v.len() > MANY {
            *self = Self::All;
        }
    }

    fn add_under(&mut self, at: &[u32], all: &Self) {
        match all {
            Self::All => self.add(at.to_vec()),
            Self::At(v) => {
                for q in v {
                    self.add([at, q].concat());
                }
            }
        }
    }

    /// These places of the value at `at`.
    pub fn under(&self, at: &[u32]) -> Self {
        let mut out = Self::default();
        out.add_under(at, self);
        out
    }

    pub fn meets(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::At(v), _) | (_, Self::At(v)) if v.is_empty() => false,
            (Self::At(v), Self::At(w)) => v
                .iter()
                .any(|p| w.iter().any(|q| p.starts_with(q) || q.starts_with(p))),
            _ => true,
        }
    }
}

/// What a function does with one parameter.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Touch {
    pub reads: Places,
    pub writes: Places,
}

impl Touch {
    pub const fn all() -> Self {
        Self {
            reads: Places::All,
            writes: Places::All,
        }
    }
}

/// Parameter `.2` of `.1` is handed the place `.0`.
type Handed = (Fields, FunctionId, usize);

/// What some code does with a local: by itself, and through calls.
#[derive(Default)]
struct Scan {
    own: Touch,
    calls: Vec<Handed>,
}

impl Scan {
    fn total(&self, sigs: &HashMap<FunctionId, Sig>) -> Touch {
        let mut t = self.own.clone();
        for (at, callee, k) in &self.calls {
            let sig = &sigs[callee];
            t.reads.add_under(at, &sig.touch[*k].reads);
            if matches!(sig.pass[*k], Pass::Ref(_)) {
                t.writes.add_under(at, &sig.touch[*k].writes);
            }
        }
        t
    }
}

struct Scanner<'a> {
    local: LocalId,
    sigs: &'a HashMap<FunctionId, Sig>,
    out: Scan,
    /// Expressions already counted with one around them.
    seen: HashSet<*const HirExpr>,
    /// Packed results by local: the place each field goes back to.
    back: HashMap<LocalId, Vec<(u32, Path)>>,
}

impl Scanner<'_> {
    fn skip(&mut self, mut e: &HirExpr) {
        loop {
            self.seen.insert(e);
            match &e.kind {
                HirExprKind::FieldRead { target, .. } | HirExprKind::TupleField { target, .. } => {
                    e = target;
                }
                _ => return,
            }
        }
    }

    /// The places call `e` writes, by field of its packed result.
    fn outs(&self, e: &HirExpr) -> Option<(bool, Vec<(u32, Path)>)> {
        let HirExprKind::Call { callee, args } = &e.kind else {
            return None;
        };
        let sig = self.sigs.get(callee)?;
        let mut outs: Vec<(u32, Path)> = args
            .iter()
            .zip(&sig.pass)
            .filter_map(|(a, p)| match p {
                Pass::Ref(k) => Some((*k, big::out_path(a)?)),
                _ => None,
            })
            .collect();
        // Overlapping places are written from copies.
        let all = outs.clone();
        outs.retain(|(k, p)| !all.iter().any(|(j, q)| j != k && big::overlap(p, q)));
        Some((sig.one, outs))
    }

    /// Whether `value`, stored at `at`, is what a call left there.
    fn goes_back(&self, at: &Path, value: &HirExpr) -> bool {
        match &value.kind {
            HirExprKind::Call { .. } => self
                .outs(value)
                .is_some_and(|(one, outs)| one && outs.iter().any(|o| o.1 == *at)),
            HirExprKind::TupleField { target, index, .. } => match &target.kind {
                HirExprKind::Local(l) => self
                    .back
                    .get(l)
                    .is_some_and(|outs| outs.iter().any(|o| o.0 == *index && o.1 == *at)),
                _ => false,
            },
            HirExprKind::Local(l) => self.back.get(l).is_some_and(
                |outs| matches!(outs.as_slice(), [o] if o.0 == u32::MAX && o.1 == *at),
            ),
            _ => false,
        }
    }

    fn stmt(&mut self, s: &HirStmt) {
        match s {
            HirStmt::Let { local, init } => {
                if let Some((one, mut outs)) = self.outs(init) {
                    if one {
                        for o in &mut outs {
                            o.0 = u32::MAX;
                        }
                    }
                    self.back.insert(*local, outs);
                }
            }
            HirStmt::Assign { local, value } => {
                // The structs around the field written are not read.
                let (at, v) = big::written(*local, value);
                let mut w = value;
                while !std::ptr::eq(w, v) {
                    let HirExprKind::WithField { target, value, .. } = &w.kind else {
                        break;
                    };
                    if *local == self.local {
                        self.skip(target);
                    }
                    w = value;
                }
                if *local == self.local && !self.goes_back(&at, v) {
                    self.out.own.writes.add(at.1);
                }
                self.back.remove(local);
            }
            HirStmt::ArrayAssign {
                array_local, path, ..
            } if *array_local == self.local => self.out.own.writes.add(path.clone()),
            _ => {}
        }
    }

    fn expr(&mut self, e: &HirExpr) {
        if let HirExprKind::Block(b)
        | HirExprKind::While { body: b, .. }
        | HirExprKind::Loop { body: b, .. }
        | HirExprKind::If { then_block: b, .. } = &e.kind
        {
            b.stmts.iter().for_each(|s| self.stmt(s));
        }
        if self.seen.contains(&std::ptr::from_ref(e)) {
            return;
        }
        match &e.kind {
            HirExprKind::AddrOf { place } if big::root(place) == Some(self.local) => {
                self.out.own = Touch::all();
            }
            HirExprKind::Call { callee, args } => {
                let Some(sig) = self.sigs.get(callee) else {
                    return;
                };
                for (k, a) in args.iter().enumerate() {
                    if sig.pass[k] == Pass::Value {
                        continue;
                    }
                    if let Some((_, at)) = big::path(a).filter(|p| p.0 == self.local) {
                        self.out.calls.push((at, *callee, k));
                        self.skip(a);
                    }
                }
            }
            _ => {
                if let Some((_, at)) = big::path(e).filter(|p| p.0 == self.local) {
                    self.out.own.reads.add(at);
                    self.skip(e);
                }
            }
        }
    }
}

fn scanner(local: LocalId, sigs: &HashMap<FunctionId, Sig>) -> Scanner<'_> {
    Scanner {
        local,
        sigs,
        out: Scan::default(),
        seen: HashSet::default(),
        back: HashMap::default(),
    }
}

/// What evaluating `e` does with `local`.
pub fn of(e: &HirExpr, local: LocalId, sigs: &HashMap<FunctionId, Sig>) -> Touch {
    let mut s = scanner(local, sigs);
    nabic_hir::each_expr(e, &mut |e| s.expr(e));
    s.out.total(sigs)
}

/// Fill in what each function of `sigs` does with its big parameters.
pub fn fill(module: &HirModule, sigs: &mut HashMap<FunctionId, Sig>) {
    let mut scans: Vec<(FunctionId, usize, Scan)> = Vec::new();
    let stubs: HashSet<FunctionId> = module.unlowered.iter().copied().collect();
    for f in module.functions.iter().filter(|f| !stubs.contains(&f.id)) {
        let (Some(sig), Some(body)) = (sigs.get(&f.id), &f.body) else {
            continue;
        };
        for (k, p) in f.params.iter().enumerate() {
            if sig.pass[k] == Pass::Value {
                continue;
            }
            let mut s = scanner(p.local, sigs);
            body.stmts.iter().for_each(|x| s.stmt(x));
            nabic_hir::each_block(body, &mut |e| s.expr(e));
            // Written by value: a copy is made of it first.
            if sig.pass[k] == Pass::In && s.out.own.writes != Places::default() {
                s.out.own = Touch::all();
            }
            scans.push((f.id, k, s.out));
        }
    }
    for (id, k, _) in &scans {
        sigs.get_mut(id).expect("a scanned signature").touch[*k] = Touch::default();
    }
    loop {
        let mut again = false;
        for (id, k, s) in &scans {
            let t = s.total(sigs);
            let old = &mut sigs.get_mut(id).expect("a scanned signature").touch[*k];
            if *old != t {
                *old = t;
                again = true;
            }
        }
        if !again {
            return;
        }
    }
}
