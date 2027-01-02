//! Tables built of constants, above `-O0`: an array of structs, tuples,
//! strings and functions known at compile time, only ever indexed
//! (`OPS[op].run(..)`), is data of its own, not built on the stack each
//! time. Arrays of plain numbers and of `str`s are `read_only`'s.

#[allow(clippy::wildcard_imports)]
use crate::lower::*;

/// An array's bytes, with what addresses go in.
#[derive(Clone, Debug, Default)]
pub struct Image {
    pub bytes: Vec<u8>,
    pub refs: Vec<(u32, Ref)>,
}

#[derive(Clone, Debug)]
pub enum Ref {
    /// The bytes of a string literal.
    Str(String),
    Fn(FunctionId),
}

struct Maker<'a> {
    f: &'a MirFunction,
    t: &'a Target,
    /// What each local assigned once is assigned.
    defs: HashMap<LocalId, Option<&'a RValue>>,
    here: &'a dyn Fn(FunctionId) -> bool,
}

impl Maker<'_> {
    /// Write `o`, a `ty`, at `at`; whether it is known.
    fn put(&self, o: &Operand, ty: &MirTy, at: u32, out: &mut Image) -> bool {
        let size = self.t.size_align(ty).0;
        let pw = self.t.pointer_width / 8;
        match o {
            _ if size == 0 => true,
            // A variant without fields.
            Operand::Const(ConstVal::Unit) => matches!(ty, MirTy::Union(..)),
            Operand::Const(ConstVal::Str(s)) => {
                out.refs.push((at, Ref::Str(s.clone())));
                self.word(s.len() as u64, at + pw, out);
                true
            }
            Operand::Const(c) => {
                // A null reference.
                if *ty == MirTy::GcRef {
                    return matches!(
                        c,
                        ConstVal::Int { value: 0, .. } | ConstVal::UInt { value: 0, .. }
                    );
                }
                let Some(b) = const_bytes(std::slice::from_ref(o), ty, self.t) else {
                    return false;
                };
                out.bytes[at as usize..at as usize + b.len()].copy_from_slice(&b);
                true
            }
            Operand::Copy(l) => {
                let Some(Some(rv)) = self.defs.get(l) else {
                    return false;
                };
                self.build(rv, ty, at, out)
            }
        }
    }

    fn word(&self, n: u64, at: u32, out: &mut Image) {
        let pw = self.t.pointer_width as usize / 8;
        let b = if self.t.endian == "big" {
            n.to_be_bytes()[8 - pw..].to_vec()
        } else {
            n.to_le_bytes()[..pw].to_vec()
        };
        out.bytes[at as usize..at as usize + pw].copy_from_slice(&b);
    }

    fn build(&self, rv: &RValue, ty: &MirTy, at: u32, out: &mut Image) -> bool {
        match rv {
            RValue::Use(o) => self.put(o, ty, at, out),
            RValue::StructInit { ty: s, fields } if s == ty => {
                let (tys, offs) = (struct_fields(s), self.t.field_offsets(s));
                tys.len() == fields.len()
                    && fields
                        .iter()
                        .zip(tys)
                        .zip(offs)
                        .all(|((f, fty), off)| self.put(f, fty, at + off, out))
            }
            RValue::ArrayInit { elem_ty, elements } => {
                let size = self.t.size_align(elem_ty).0;
                elements
                    .iter()
                    .zip(0..)
                    .all(|(e, n)| self.put(e, elem_ty, at + n * size, out))
            }
            // A variant's fields, first in the union of them all.
            RValue::Bitcast {
                source,
                from_ty,
                to_ty: MirTy::Union(..),
            } => self.put(source, from_ty, at, out),
            RValue::FnAddr { callee, .. } if (self.here)(*callee) => {
                out.refs.push((at, Ref::Fn(*callee)));
                true
            }
            _ => false,
        }
    }
}

/// `f` without what builds such tables, and the tables by local; `None`
/// when it has none. `here`: whether a function is defined in this
/// object.
pub fn extract(
    f: &MirFunction,
    t: &Target,
    here: &dyn Fn(FunctionId) -> bool,
) -> Option<(MirFunction, HashMap<LocalId, Image>)> {
    let made = |b: &BasicBlock| {
        b.stmts.iter().any(|s| {
            matches!(s, Statement::Assign { rvalue: RValue::ArrayInit { elem_ty, elements }, .. }
                if !elements.is_empty() && !matches!(elem_ty, MirTy::Prim(_)))
        })
    };
    if !f.blocks.iter().any(made) {
        return None;
    }
    let mut defs: HashMap<LocalId, Option<&RValue>> = HashMap::default();
    for p in f
        .params
        .iter()
        .chain(f.blocks.iter().flat_map(|b| &b.params))
    {
        defs.insert(*p, None);
    }
    for s in f.blocks.iter().flat_map(|b| &b.stmts) {
        match s {
            Statement::Assign { target, rvalue } => {
                defs.entry(*target)
                    .and_modify(|d| *d = None)
                    .or_insert(Some(rvalue));
            }
            Statement::ArrayWrite { array, .. } => {
                defs.insert(*array, None);
            }
            _ => {}
        }
    }
    let whole = whole_reads(f);
    let m = Maker { f, t, defs, here };
    let mut images = HashMap::default();
    for (l, rv) in &m.defs {
        let Some(RValue::ArrayInit { elem_ty, elements }) = rv else {
            continue;
        };
        let ty = &m.f.locals[l.0 as usize].ty;
        if elements.is_empty() || matches!(elem_ty, MirTy::Prim(_)) || whole.contains(l) {
            continue;
        }
        let mut i = Image {
            bytes: vec![0; t.size_align(ty).0 as usize],
            refs: Vec::new(),
        };
        if m.build(rv.as_ref()?, ty, 0, &mut i) {
            images.insert(*l, i);
        }
    }
    if images.is_empty() {
        return None;
    }
    let mut g = f.clone();
    for s in g.blocks.iter_mut().flat_map(|b| &mut b.stmts) {
        if let Statement::Assign {
            target,
            rvalue: RValue::ArrayInit { elements, .. },
        } = s
            && images.contains_key(target)
        {
            elements.clear();
        }
    }
    strip(&mut g);
    Some((g, images))
}

/// Drop the values nothing reads any more, built with no effect.
fn strip(f: &mut MirFunction) {
    loop {
        let mut read = nabic_mir::addressed(f);
        for b in &f.blocks {
            for s in &b.stmts {
                nabic_mir::stmt_reads(s, &mut |l| {
                    read.insert(l);
                });
            }
            nabic_mir::term_reads(&b.terminator, &mut |l| {
                read.insert(l);
            });
        }
        let mut gone: HashSet<LocalId> = HashSet::default();
        for b in &mut f.blocks {
            b.stmts.retain(|s| match s {
                Statement::Assign {
                    target,
                    rvalue:
                        RValue::StructInit { .. } | RValue::FnAddr { .. } | RValue::Bitcast { .. },
                } if !read.contains(target) => {
                    gone.insert(*target);
                    false
                }
                _ => true,
            });
        }
        if gone.is_empty() {
            return;
        }
        for b in &mut f.blocks {
            b.stmts
                .retain(|s| !matches!(s, Statement::StorageDead(l) if gone.contains(l)));
        }
    }
}
