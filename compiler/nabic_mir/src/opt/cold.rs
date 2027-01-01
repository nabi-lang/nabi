//! Ways that end in a panic, moved out. `panic(f"opcode {op}")` builds
//! its text on a way that never returns: a function that allocates
//! nowhere else would still make a GC frame each time it is entered, for
//! the collections of that way. Here those blocks go to a function of
//! their own, called as any function that never returns: it roots what it
//! is given, and the caller needs no frame.

use crate::opt::{held, index, preds, pure, succs};
use crate::{BasicBlock, LocalDecl, MirFunction, MirModule, MirTy, Operand, RValue, Statement};
use crate::{Terminator, back_edges, short_loops, stmt_reads, term_reads};
use nabic_core::{HashMap, HashSet};
use nabic_ir_common::{
    Abi, FnRole, FunctionId, Inline, Linkage, LocalId, MONO_MARK, PrimTy, Summary,
};

/// More values than this are not passed.
const MAX_ARGS: usize = 8;

/// Statements of one way at most, copied for each block leading there.
const MAX_SIZE: usize = 300;

/// What `s` may run a collection in, if anything.
enum Point {
    No,
    Yes,
    Call(FunctionId),
}

const fn point(s: &Statement) -> Point {
    match s {
        Statement::Assign { rvalue, .. } => match rvalue {
            RValue::Call { callee, .. } => Point::Call(*callee),
            RValue::CallIndirect { .. }
            | RValue::HeapBox { .. }
            | RValue::HeapAlloc { .. }
            | RValue::BufAlloc { .. } => Point::Yes,
            _ => Point::No,
        },
        _ => Point::No,
    }
}

/// The blocks of `f` every way from which ends without returning, in no
/// loop.
fn dead_ends(f: &MirFunction, idx: &HashMap<u32, usize>) -> Vec<bool> {
    let mut cold = vec![false; f.blocks.len()];
    loop {
        let mut changed = false;
        for (i, b) in f.blocks.iter().enumerate().rev() {
            let c = match &b.terminator {
                Terminator::Unreachable => true,
                Terminator::Return(_) => false,
                t => succs(t).iter().all(|s| cold[idx[&s.0]]),
            };
            if c && !cold[i] {
                cold[i] = true;
                changed = true;
            }
        }
        if !changed {
            return cold;
        }
    }
}

/// The functions no collection runs in but on a way `dead_ends` has.
fn quiet(m: &MirModule, cold: &[Vec<bool>]) -> HashSet<FunctionId> {
    let mut out: HashSet<FunctionId> = m
        .functions
        .iter()
        .filter(|f| f.facts.no_safepoint || f.facts.summary.has(Summary::QUIET))
        .map(|f| f.id)
        .collect();
    // What each other function calls, when nothing else speaks against it.
    let mut left: Vec<(FunctionId, Vec<FunctionId>)> = m
        .functions
        .iter()
        .zip(cold)
        .filter(|(f, _)| !f.blocks.is_empty() && !out.contains(&f.id))
        .filter_map(|(f, cold)| {
            let mut calls = Vec::new();
            for (b, _) in f.blocks.iter().zip(cold).filter(|(_, c)| !**c) {
                for s in &b.stmts {
                    match point(s) {
                        Point::No => {}
                        Point::Yes => return None,
                        Point::Call(g) => calls.push(g),
                    }
                }
            }
            let short = short_loops(f);
            let polls = back_edges(f)
                .values()
                .flatten()
                .any(|h| !short.contains_key(h));
            (!polls).then_some((f.id, calls))
        })
        .collect();
    loop {
        let n = left.len();
        left.retain(|(f, calls)| {
            let q = calls.iter().all(|g| out.contains(g));
            if q {
                out.insert(*f);
            }
            !q
        });
        if left.len() == n {
            return out;
        }
    }
}

/// One way out of a function: its blocks, the first one where it is
/// entered, and the values it reads from before.
struct Way {
    blocks: Vec<BasicBlock>,
    args: Vec<LocalId>,
}

/// The locals the blocks `way` (each before those it goes to) read but
/// do not set first.
fn reads(f: &MirFunction, idx: &HashMap<u32, usize>, way: &[usize]) -> Vec<LocalId> {
    let mut live: HashMap<usize, HashSet<LocalId>> = HashMap::default();
    for &i in way.iter().rev() {
        let b = &f.blocks[i];
        let mut l: HashSet<LocalId> = HashSet::default();
        for s in succs(&b.terminator) {
            let n = idx[&s.0];
            l.extend(live[&n].iter().filter(|x| !f.blocks[n].params.contains(x)));
        }
        term_reads(&b.terminator, &mut |x| {
            l.insert(x);
        });
        for s in b.stmts.iter().rev() {
            if let Statement::Assign { target, .. } = s {
                l.remove(target);
            }
            stmt_reads(s, &mut |x| {
                l.insert(x);
            });
        }
        live.insert(i, l);
    }
    let mut out: Vec<LocalId> = live[&way[0]].iter().copied().collect();
    out.sort_unstable();
    out
}

/// The blocks reached from `e`, each before those it goes to.
fn reached(f: &MirFunction, idx: &HashMap<u32, usize>, e: usize) -> Vec<usize> {
    fn go(
        f: &MirFunction,
        idx: &HashMap<u32, usize>,
        b: usize,
        seen: &mut HashSet<usize>,
        out: &mut Vec<usize>,
    ) {
        if seen.insert(b) {
            for s in succs(&f.blocks[b].terminator) {
                go(f, idx, idx[&s.0], seen, out);
            }
            out.push(b);
        }
    }
    let mut out = Vec::new();
    go(f, idx, e, &mut HashSet::default(), &mut out);
    out.reverse();
    out
}

fn is_word(f: &MirFunction, l: LocalId) -> bool {
    f.locals[l.0 as usize].ty == MirTy::Prim(PrimTy::Usize)
}

/// Move the reads of memory by address in `b`, and what the addresses
/// are made of, to its front. No call between takes an address, so none
/// writes what they read.
fn loads_first(f: &MirFunction, b: &mut BasicBlock, pw: u32) {
    let mut front = Vec::new();
    let mut rest: Vec<Statement> = Vec::new();
    // Set or read by `rest`.
    let mut later: HashSet<LocalId> = HashSet::default();
    let mut stored = false;
    for s in std::mem::take(&mut b.stmts) {
        let mut free = true;
        stmt_reads(&s, &mut |l| free &= !later.contains(&l));
        let moves = match &s {
            Statement::Assign { target, rvalue } => {
                !later.contains(target)
                    && match rvalue {
                        RValue::RawLoad { volatile, .. } => !volatile && !stored,
                        RValue::BinOp { .. } | RValue::Cast { .. } | RValue::Use(_) => {
                            is_word(f, *target) && pure(rvalue, pw)
                        }
                        _ => false,
                    }
            }
            _ => false,
        };
        if free && moves {
            front.push(s);
            continue;
        }
        stored |= matches!(s, Statement::RawStore { .. });
        if let Statement::Assign { target, .. } = &s {
            later.insert(*target);
        }
        stmt_reads(&s, &mut |l| {
            later.insert(l);
        });
        rest.push(s);
    }
    front.append(&mut rest);
    b.stmts = front;
}

/// Whether the addresses among `args` are only read through, and before
/// anything can collect: a caller that looks quiet roots nothing for what
/// lies there.
fn addresses_done(f: &MirFunction, w: &Way) -> bool {
    let mut words: HashSet<LocalId> = w.args.iter().copied().filter(|&l| is_word(f, l)).collect();
    if words.is_empty() {
        return true;
    }
    for (n, b) in w.blocks.iter().enumerate() {
        let mut ran = n > 0;
        for s in &b.stmts {
            let mut uses = false;
            stmt_reads(s, &mut |l| uses |= words.contains(&l));
            let ok = match s {
                _ if !uses => true,
                Statement::Assign { target, rvalue } => match rvalue {
                    RValue::RawLoad { .. } => !ran,
                    RValue::BinOp { .. } | RValue::Cast { .. } | RValue::Use(_) => {
                        if is_word(f, *target) {
                            words.insert(*target);
                        }
                        true
                    }
                    _ => false,
                },
                _ => false,
            };
            if !ok {
                return false;
            }
            ran |= !matches!(point(s), Point::No)
                || matches!(
                    s,
                    Statement::Assign {
                        rvalue: RValue::StaticLoad { .. } | RValue::StaticAddr(_),
                        ..
                    } | Statement::StaticStore { .. }
                );
        }
        let mut uses = false;
        term_reads(&b.terminator, &mut |l| uses |= words.contains(&l));
        if uses {
            return false;
        }
    }
    true
}

/// The ways out of `f` worth a function, by the block that leads there.
fn ways(f: &MirFunction, cold: &[bool], quiet: &HashSet<FunctionId>, pw: u32) -> Vec<(usize, Way)> {
    let idx = index(f);
    let before = preds(f, &idx);
    let held = held(f);
    let mut out = Vec::new();
    for e in 1..f.blocks.len() {
        if !cold[e] || before[e].iter().all(|&p| cold[p]) {
            continue;
        }
        let way = reached(f, &idx, e);
        // More than the call that ends it: that one needs no frame.
        let collects = way.iter().any(|&i| {
            let b = &f.blocks[i];
            let last = crate::noreturn_call(b);
            b.stmts.iter().enumerate().any(|(n, s)| match point(s) {
                Point::No => false,
                Point::Yes => true,
                Point::Call(g) => Some(n) != last && !quiet.contains(&g),
            })
        });
        let size: usize = way.iter().map(|&i| f.blocks[i].stmts.len() + 1).sum();
        if !collects || size > MAX_SIZE {
            continue;
        }
        let mut args = f.blocks[e].params.clone();
        args.extend(
            reads(f, &idx, &way)
                .into_iter()
                .filter(|l| !f.blocks[e].params.contains(l)),
        );
        let mut blocks: Vec<BasicBlock> = way.iter().map(|&i| f.blocks[i].clone()).collect();
        let mut uses_held = args.iter().any(|a| held.contains(a));
        for s in blocks.iter().flat_map(|b| &b.stmts) {
            stmt_reads(s, &mut |l| uses_held |= held.contains(&l));
            uses_held |= matches!(
                s,
                Statement::Assign {
                    rvalue: RValue::AddrOf(_),
                    ..
                }
            );
        }
        if uses_held || args.len() > MAX_ARGS {
            continue;
        }
        loads_first(f, &mut blocks[0], pw);
        let w = Way { blocks, args };
        if addresses_done(f, &w) {
            out.push((e, w));
        }
    }
    out
}

/// The function of way `w`, the `n`th of `f`.
fn outline(f: &MirFunction, w: Way, n: usize, id: FunctionId) -> MirFunction {
    let mut g = f.clone();
    g.id = id;
    let args = g.facts.mono_args.take().unwrap_or_default();
    let tag = format!("{args}|cold{n}");
    g.name = format!("{}{MONO_MARK}{tag}", f.path());
    g.facts.mono_args = Some(tag);
    g.facts.inline = Inline::Never;
    g.facts.track_caller = false;
    g.facts.summary = Summary {
        flags: Summary::COLD,
        ..Summary::default()
    };
    g.param_tys = w
        .args
        .iter()
        .map(|a| f.locals[a.0 as usize].ty.clone())
        .collect();
    g.params = w.args;
    g.ret_ty = MirTy::Unit;
    g.strips.clear();
    g.pins.clear();
    g.dbg.binds.clear();
    g.blocks = w.blocks;
    g.blocks[0].params.clear();
    // The locals of the rest take no room.
    let mut used: HashSet<LocalId> = g.params.iter().copied().collect();
    for b in &g.blocks {
        used.extend(&b.params);
        for s in &b.stmts {
            if let Statement::Assign { target, .. } = s {
                used.insert(*target);
            }
            stmt_reads(s, &mut |l| {
                used.insert(l);
            });
        }
        term_reads(&b.terminator, &mut |l| {
            used.insert(l);
        });
    }
    for b in &mut g.blocks {
        b.stmts
            .retain(|s| !matches!(s, Statement::StorageDead(l) if !used.contains(l)));
    }
    for (l, d) in (0..).map(LocalId).zip(&mut g.locals) {
        if !used.contains(&l) {
            d.ty = MirTy::Unit;
            d.name = None;
        }
    }
    g
}

/// Move the ways that never return out of the functions nothing else of
/// which needs a GC frame.
pub fn run(m: &mut MirModule) {
    if m.plugin.hot.is_some() {
        return;
    }
    let pw = m.target.pointer_width;
    let cold: Vec<Vec<bool>> = m
        .functions
        .iter()
        .map(|f| dead_ends(f, &index(f)))
        .collect();
    let quiet = quiet(m, &cold);
    let mut next = m.functions.iter().map(|f| f.id.0 + 1).max().unwrap_or(0);
    let mut made = Vec::new();
    for (f, cold) in m.functions.iter_mut().zip(&cold) {
        let plain = f.facts.linkage == Linkage::Defined
            && f.facts.abi == Abi::Nabi
            && f.facts.role == FnRole::Plain
            && f.pins.is_empty();
        if !plain || cold.first() != Some(&false) || !quiet.contains(&f.id) {
            continue;
        }
        for (n, (e, w)) in ways(f, cold, &quiet, pw).into_iter().enumerate() {
            let id = FunctionId(next);
            next += 1;
            let args = w.args.iter().map(|a| Operand::Copy(*a)).collect();
            made.push(outline(f, w, n, id));
            let target = LocalId(f.locals.len() as u32);
            f.locals.push(LocalDecl {
                id: target,
                name: None,
                ty: MirTy::Unit,
            });
            let b = &mut f.blocks[e];
            let at = b.stmts.iter().find(|s| matches!(s, Statement::Loc(..)));
            b.stmts = at.cloned().into_iter().collect();
            b.stmts.push(Statement::Assign {
                target,
                rvalue: RValue::Call {
                    callee: id,
                    args,
                    ret_ty: MirTy::Unit,
                },
            });
            b.terminator = Terminator::Unreachable;
        }
        if !made.is_empty() {
            drop_unreached(f);
        }
    }
    m.functions.append(&mut made);
}

/// Drop the blocks nothing leads to any more.
fn drop_unreached(f: &mut MirFunction) {
    let idx = index(f);
    let keep: HashSet<u32> = reached(f, &idx, 0)
        .into_iter()
        .map(|i| f.blocks[i].id.0)
        .collect();
    f.blocks.retain(|b| keep.contains(&b.id.0));
}
