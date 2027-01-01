//! Addresses made of another one and a constant, above `-O0`:
//! `self.pc` of a big `self` is read at `self + 10`. Loads and stores
//! take the constant as their own offset, so the sum is not computed.

#[allow(clippy::wildcard_imports)]
use crate::lower::*;
use nabic_ir_common::PrimOp;

/// Offsets every ISA's loads and stores take.
const MAX: i128 = 2048;
/// Those of x86-64, and of arm64 with one addition.
const FAR: i128 = 1 << 24;

/// What each such local is made of, and the statements computing those
/// only loads and stores read.
#[derive(Default)]
pub struct Sums {
    of: HashMap<LocalId, (LocalId, i32)>,
}

/// The sums of `f`; `dead` takes the statements no longer needed.
pub fn sums(
    f: &MirFunction,
    far: bool,
    addressed: &HashSet<LocalId>,
    dead: &mut HashSet<(usize, usize)>,
) -> Sums {
    let max = if far { FAR } else { MAX };
    let usize_ = MirTy::Prim(PrimTy::Usize);
    // Assigned once, or a parameter never assigned: its value holds
    // wherever one made of it does.
    let mut defs = vec![0u32; f.locals.len()];
    for p in f
        .params
        .iter()
        .chain(f.blocks.iter().flat_map(|b| &b.params))
    {
        defs[p.0 as usize] += 1;
    }
    for s in f.blocks.iter().flat_map(|b| &b.stmts) {
        if let Statement::Assign { target, .. } = s {
            defs[target.0 as usize] += 1;
        }
    }
    let once = |l: LocalId| defs[l.0 as usize] == 1 && !addressed.contains(&l);
    let mut of: HashMap<LocalId, (LocalId, i32)> = HashMap::default();
    let mut at = Vec::new();
    for (bi, b) in f.blocks.iter().enumerate() {
        for (i, s) in b.stmts.iter().enumerate() {
            let Statement::Assign {
                target,
                rvalue:
                    RValue::BinOp {
                        op: PrimOp::WrappingAdd,
                        op_ty,
                        lhs: Operand::Copy(x),
                        rhs: Operand::Const(c),
                    },
            } = s
            else {
                continue;
            };
            let n = match c {
                ConstVal::Int { value, .. } => *value,
                ConstVal::UInt { value, .. } => i128::try_from(*value).unwrap_or(max),
                _ => continue,
            };
            if *op_ty == usize_ && once(*target) && once(*x) && (0..max).contains(&n) {
                of.insert(*target, (*x, n as i32));
                at.push((*target, (bi, i)));
            }
        }
    }
    if of.is_empty() {
        return Sums::default();
    }
    // Sums of sums, while the offset fits.
    let flat: HashMap<LocalId, (LocalId, i32)> = of
        .keys()
        .map(|&l| {
            let (mut x, mut n) = of[&l];
            while let Some(&(y, m)) = of.get(&x) {
                if i128::from(n + m) >= max {
                    break;
                }
                (x, n) = (y, n + m);
            }
            (l, (x, n))
        })
        .collect();
    // Read by anything but a load, a store or a sum: computed still, and
    // what a sum computed is made of.
    let mut work: Vec<LocalId> = flat.values().map(|v| v.0).collect();
    for b in &f.blocks {
        for s in &b.stmts {
            let place = match s {
                Statement::Assign { target, .. } if of.contains_key(target) => continue,
                Statement::Assign {
                    rvalue: RValue::RawLoad { addr, .. },
                    ..
                } => Some(addr),
                // The value stored may be an address too.
                Statement::RawStore { addr, value, .. } if value != addr => Some(addr),
                _ => None,
            };
            nabic_mir::stmt_reads(s, &mut |l| {
                if place != Some(&Operand::Copy(l)) {
                    work.push(l);
                }
            });
        }
        nabic_mir::term_reads(&b.terminator, &mut |l| work.push(l));
    }
    let mut kept: HashSet<LocalId> = HashSet::default();
    while let Some(l) = work.pop() {
        if let Some((x, _)) = of.get(&l)
            && kept.insert(l)
        {
            work.push(*x);
        }
    }
    dead.extend(
        at.into_iter()
            .filter(|(l, _)| !kept.contains(l))
            .map(|a| a.1),
    );
    Sums { of: flat }
}

impl FnLower<'_, '_> {
    /// The memory at address `a`.
    pub(crate) fn at_addr(&mut self, a: &Operand) -> Mem {
        let (base, off) = match a {
            Operand::Copy(l) => match self.sums.of.get(l) {
                Some(&(x, n)) => (Operand::Copy(x), n),
                None => (a.clone(), 0),
            },
            Operand::Const(_) => (a.clone(), 0),
        };
        let (v, k) = self.scalar(&base, &MirTy::Prim(PrimTy::Usize));
        Mem::Ind(self.in_slot(v, k), off)
    }
}
