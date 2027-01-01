//! Values of one block under names of their own. Copies of a loop (its
//! version without checks, its unrolled iterations) assign the locals the
//! original does: one set and read within a block has several writers
//! then, and what looks for "assigned once, read once" passes it by. Each
//! such value gets a new local.
//!
//! Named locals keep theirs, which a debugger shows, unless asked for:
//! in a loop written out at `-O3` one has as many values as copies.

use crate::{LocalDecl, MirFunction, Statement};
use nabic_core::HashMap;
use nabic_ir_common::LocalId;

pub fn run(f: &mut MirFunction, named: bool) {
    let mut defs = vec![0u32; f.locals.len()];
    for p in &f.params {
        defs[p.0 as usize] += 1;
    }
    for b in &f.blocks {
        for p in &b.params {
            defs[p.0 as usize] += 1;
        }
        for s in &b.stmts {
            if let Statement::Assign { target, .. } = s {
                defs[target.0 as usize] += 1;
            }
        }
    }
    let many =
        |l: LocalId| defs[l.0 as usize] > 1 && (named || f.locals[l.0 as usize].name.is_none());
    if !(0..f.locals.len()).any(|i| many(LocalId(u32::try_from(i).expect("a local")))) {
        return;
    }
    let deaths = crate::deaths(f, many);
    let (blocks, locals) = (&mut f.blocks, &mut f.locals);
    for (b, ends) in blocks.iter_mut().zip(&deaths.after_stmt) {
        // The open values: the local, its new name.
        let mut now: HashMap<LocalId, LocalId> = HashMap::default();
        for i in 0..b.stmts.len() {
            if !now.is_empty() {
                crate::opt::rename_reads(&mut b.stmts[i], |l| now.get(&l).copied());
            }
            let old = match &b.stmts[i] {
                Statement::Assign { target, .. } => Some(*target),
                Statement::ArrayWrite { array: l, .. } | Statement::StorageDead(l) => {
                    if let Some(n) = now.get(l).copied() {
                        match &mut b.stmts[i] {
                            Statement::ArrayWrite { array: l, .. } | Statement::StorageDead(l) => {
                                *l = n;
                            }
                            _ => {}
                        }
                    }
                    None
                }
                _ => None,
            };
            if let Some(l) = old {
                now.remove(&l);
                if let Some(n) = closed(&b.stmts, ends, i, l).then(|| fresh(locals, l)) {
                    let Statement::Assign { target, .. } = &mut b.stmts[i] else {
                        unreachable!("an assignment");
                    };
                    *target = n;
                    now.insert(l, n);
                }
            }
            for l in &ends[i] {
                now.remove(l);
            }
        }
    }
}

/// Whether the value statement `i` assigns `l` dies in this block, before
/// `l` is assigned again. (`l` untracked never dies.)
fn closed(stmts: &[Statement], ends: &[Vec<LocalId>], i: usize, l: LocalId) -> bool {
    (i..stmts.len())
        .take_while(|&k| {
            k == i
                || !matches!(&stmts[k], Statement::Assign { target, .. } if *target == l)
                || ends[k].contains(&l)
        })
        .any(|k| ends[k].contains(&l))
}

fn fresh(locals: &mut Vec<LocalDecl>, like: LocalId) -> LocalId {
    let id = LocalId(u32::try_from(locals.len()).expect("a local"));
    locals.push(LocalDecl {
        id,
        name: None,
        ty: locals[like.0 as usize].ty.clone(),
    });
    id
}
