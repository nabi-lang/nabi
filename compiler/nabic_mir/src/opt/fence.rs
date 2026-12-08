//! Hot builds above `-O0`: the functions of hot packages are opaque to
//! their callers. A later version may replace any of their bodies, so
//! nothing a caller is compiled to may rest on one: no inlining, no
//! summary (what it reads, writes, keeps or returns), no constant
//! table built into a copy, no self call made a loop.
//!
//! Each direct reference (`Call`, `FnAddr`) to such a function goes to
//! a bodiless stand-in while the passes run, and back after; the
//! summaries the passes gave the functions themselves are dropped.

use crate::{MirFunction, MirModule, RValue, Statement};
use nabic_core::HashMap;
use nabic_ir_common::{FunctionId, Linkage, Summary};

/// The functions fenced off: original id -> stand-in id, and their
/// summaries before the passes.
pub(crate) struct Fence {
    to: HashMap<FunctionId, FunctionId>,
    back: HashMap<FunctionId, FunctionId>,
    summaries: Vec<(FunctionId, Summary)>,
}

/// Fence off the hot functions of `m`; `None` when it is no hot build.
pub(crate) fn raise(m: &mut MirModule) -> Option<Fence> {
    let hot = m.plugin.hot.as_ref()?;
    let mut next = m
        .functions
        .iter()
        .map(|f| f.id.0)
        .filter(|&i| i != u32::MAX)
        .max()
        .map_or(0, |i| i + 1);
    let mut fence = Fence {
        to: HashMap::default(),
        back: HashMap::default(),
        summaries: Vec::new(),
    };
    let mut stand_ins = Vec::new();
    for f in m.functions.iter().filter(|f| hot.owns(f.path())) {
        fence.summaries.push((f.id, f.facts.summary));
        if f.blocks.is_empty() {
            continue;
        }
        let id = FunctionId(next);
        next += 1;
        fence.to.insert(f.id, id);
        fence.back.insert(id, f.id);
        stand_ins.push(stand_in(f, id));
    }
    m.functions.extend(stand_ins);
    retarget(m, &fence.to);
    Some(fence)
}

/// Undo `raise`: references go back to the functions, the stand-ins go.
pub(crate) fn lower(m: &mut MirModule, fence: &Fence) {
    retarget(m, &fence.back);
    m.functions.retain(|f| !fence.back.contains_key(&f.id));
    let old: HashMap<FunctionId, Summary> = fence.summaries.iter().copied().collect();
    for f in &mut m.functions {
        if let Some(s) = old.get(&f.id) {
            f.facts.summary = *s;
        }
    }
}

/// A declaration of `f` without body or facts, as an outside function.
fn stand_in(f: &MirFunction, id: FunctionId) -> MirFunction {
    let mut s = MirFunction {
        id,
        def_id: None,
        name: f.name.clone(),
        params: f.params.clone(),
        locals: Vec::new(),
        blocks: Vec::new(),
        param_tys: f.param_tys.clone(),
        ret_ty: f.ret_ty.clone(),
        span: f.span,
        facts: f.facts.clone(),
        strips: Vec::new(),
        pins: Vec::new(),
        dbg: crate::FnDbg::default(),
    };
    s.facts.linkage = Linkage::Extern;
    s.facts.summary = Summary::default();
    s.facts.inline = nabic_ir_common::Inline::Never;
    s.facts.no_safepoint = false;
    s
}

fn retarget(m: &mut MirModule, map: &HashMap<FunctionId, FunctionId>) {
    if map.is_empty() {
        return;
    }
    for f in &mut m.functions {
        for b in &mut f.blocks {
            for s in &mut b.stmts {
                if let Statement::Assign {
                    rvalue: RValue::Call { callee, .. } | RValue::FnAddr { callee, .. },
                    ..
                } = s
                {
                    if let Some(to) = map.get(callee) {
                        *callee = *to;
                    }
                }
            }
        }
    }
}
