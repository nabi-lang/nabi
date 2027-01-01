//! Field updates of a struct that lives in memory. Scalar replacement
//! writes `x.f = v` as a build of the whole struct, `t = S { x.0, v, x.2 };
//! x = t`, so that `x` can be split into its fields. One whose array field
//! is indexed in place (`x.regs[i]`) is not: it would be copied out, built
//! and copied back for each update. Such a build becomes a store of the
//! fields that change, `x = x with .1 = v`.

use crate::liveness::{stmt_uses, term_uses};
use crate::{MirFunction, MirTy, Operand, RValue, Statement};
use nabic_core::HashSet;
use nabic_ir_common::LocalId;

pub fn run(f: &mut MirFunction) {
    // Reached through a pointer, a field may change between its read and
    // the build.
    let mut stays: HashSet<LocalId> = f.pins.iter().copied().collect();
    for b in &f.blocks {
        stays.extend(&b.params);
        stays.extend(b.stmts.iter().filter_map(|s| match s {
            Statement::Assign {
                rvalue: RValue::AddrOf(l),
                ..
            } => Some(*l),
            _ => None,
        }));
    }
    let whole: Vec<bool> = {
        let memory = crate::addressed(f);
        let one = |(i, l): (usize, &crate::LocalDecl)| {
            let id = LocalId(u32::try_from(i).expect("a local"));
            matches!(l.ty, MirTy::Struct(..)) && memory.contains(&id) && !stays.contains(&id)
        };
        f.locals.iter().enumerate().map(one).collect()
    };
    if !whole.contains(&true) {
        return;
    }
    let once = crate::liveness::block_local(f);
    let mut uses = vec![0u32; f.locals.len()];
    for b in &f.blocks {
        let stmts = b.stmts.iter().flat_map(|s| stmt_uses(s).0);
        for u in stmts.chain(term_uses(&b.terminator)) {
            uses[u.0 as usize] += 1;
        }
    }
    let mut dead: HashSet<LocalId> = HashSet::default();
    for b in &mut f.blocks {
        let mut at = 0;
        while at < b.stmts.len() {
            let Some((x, build)) =
                built(&b.stmts, at, &once, &uses).filter(|b| whole[b.0.0 as usize])
            else {
                at += 1;
                continue;
            };
            let Statement::Assign {
                target,
                rvalue: RValue::StructInit { ty, fields },
            } = &b.stmts[build]
            else {
                unreachable!("a build")
            };
            // What `x` holds from here to the store.
            let from = b.stmts[..at].iter().rposition(|s| writes(s, x));
            let from = from.map_or(0, |i| i + 1);
            let own = |k: u32, o: &Operand| {
                let Operand::Copy(a) = o else { return false };
                once[a.0 as usize]
                    && b.stmts[from..at].iter().any(|s| {
                        matches!(s, Statement::Assign {
                            target,
                            rvalue: RValue::FieldRead { target: Operand::Copy(of), index, .. },
                        } if target == a && *of == x && *index == k)
                    })
            };
            let (kept, new): (Vec<_>, Vec<_>) = (0u32..).zip(fields).partition(|(k, o)| own(*k, o));
            if new.is_empty() || new.len() > kept.len() {
                at += 1;
                continue;
            }
            for (_, o) in kept {
                if let Operand::Copy(a) = o {
                    uses[a.0 as usize] -= 1;
                    if uses[a.0 as usize] == 0 {
                        dead.insert(*a);
                    }
                }
            }
            if *target != x {
                dead.insert(*target);
            }
            let stores: Vec<Statement> = new
                .into_iter()
                .map(|(index, value)| Statement::Assign {
                    target: x,
                    rvalue: RValue::WithField {
                        source: Operand::Copy(x),
                        struct_ty: ty.clone(),
                        index,
                        value: value.clone(),
                    },
                })
                .collect();
            let n = stores.len();
            b.stmts.splice(at..=at, stores);
            at += n;
        }
    }
    if dead.is_empty() {
        return;
    }
    for b in &mut f.blocks {
        b.stmts.retain(|s| {
            !matches!(s, Statement::Assign { target: l, .. } | Statement::StorageDead(l)
                if dead.contains(l))
        });
    }
}

/// The local statement `at` assigns a struct build to, and where that
/// build is: there, or in a temporary only `at` reads.
fn built(stmts: &[Statement], at: usize, once: &[bool], uses: &[u32]) -> Option<(LocalId, usize)> {
    match &stmts[at] {
        Statement::Assign {
            target,
            rvalue: RValue::StructInit { .. },
        } => Some((*target, at)),
        Statement::Assign {
            target,
            rvalue: RValue::Use(Operand::Copy(t)),
        } if once[t.0 as usize] && uses[t.0 as usize] == 1 => {
            let i = stmts[..at].iter().rposition(|s| writes(s, *t))?;
            let init = matches!(
                &stmts[i],
                Statement::Assign {
                    rvalue: RValue::StructInit { .. },
                    ..
                }
            );
            init.then_some((*target, i))
        }
        _ => None,
    }
}

fn writes(s: &Statement, x: LocalId) -> bool {
    matches!(s, Statement::Assign { target: l, .. } | Statement::ArrayWrite { array: l, .. }
        | Statement::StorageDead(l) if *l == x)
}
