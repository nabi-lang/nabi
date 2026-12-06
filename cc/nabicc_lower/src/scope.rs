//! Heap memory a function frees itself: variable length arrays when
//! their block is left (its end, `break`, `continue`, `goto`, `return`),
//! `alloca` blocks when the function returns.

use crate::R;
use crate::body::{Fb, Var};
use nabic_ir_common::{PrimOp, PrimTy};
use nabic_mir::{MirTy, Operand, RValue, Statement, Terminator};
use nabicc_lex::Loc;
use nabicc_sema::{LabelId, TS, TStmt};
use std::collections::HashMap;

const W: MirTy = MirTy::Prim(PrimTy::Usize);

/// What `alloca` puts before each block: the previous block, padded to
/// keep 16-byte alignment.
const HEAD: i128 = 16;

/// Blocks enclosing a statement, outermost first: each its key and how
/// many variable length arrays it declares before the statement.
pub(crate) type Path = Vec<(usize, usize)>;

/// The key of block `ss`.
pub(crate) fn key(ss: &[TStmt]) -> usize {
    ss.as_ptr() as usize
}

/// The path of each label in body `ss`.
pub(crate) fn label_paths(ss: &[TStmt]) -> HashMap<LabelId, Path> {
    let mut out = HashMap::new();
    block(ss, &mut Vec::new(), &mut out);
    out
}

fn block(ss: &[TStmt], path: &mut Path, out: &mut HashMap<LabelId, Path>) {
    path.push((key(ss), 0));
    for s in ss {
        visit(s, path, out);
    }
    path.pop();
}

fn visit(s: &TStmt, path: &mut Path, out: &mut HashMap<LabelId, Path>) {
    match &s.kind {
        TS::VlaAlloc(..) => {
            if let Some(last) = path.last_mut() {
                last.1 += 1;
            }
        }
        TS::Label(l, s) => {
            out.insert(*l, path.clone());
            visit(s, path, out);
        }
        TS::Seq(ss) => {
            for s in ss {
                visit(s, path, out);
            }
        }
        TS::Block(ss) => block(ss, path, out),
        TS::If(_, a, b) => {
            visit(a, path, out);
            if let Some(b) = b {
                visit(b, path, out);
            }
        }
        TS::While(_, b) | TS::Do(b, _) | TS::Switch(_, b, ..) => visit(b, path, out),
        TS::For(i, _, _, b) => {
            if let Some(i) = i {
                visit(i, path, out);
            }
            visit(b, path, out);
        }
        _ => {}
    }
}

impl Fb<'_, '_> {
    fn libc(&mut self, name: &'static str, args: Vec<Operand>, ret: MirTy) -> Operand {
        let params = vec![W; args.len()];
        let f = self.lx.helper(name, params, ret.clone(), false);
        self.tmp(
            ret.clone(),
            RValue::Call {
                callee: f,
                args,
                ret_ty: ret,
            },
        )
    }

    fn get_var(&mut self, l: u32) -> Operand {
        let var = self.vars[l as usize];
        match var {
            Var::Reg(r) => Operand::Copy(r),
            Var::Mem(m) => {
                let a = self.tmp(W, RValue::AddrOf(m));
                self.tmp(
                    W,
                    RValue::RawLoad {
                        addr: a,
                        ty: W,
                        volatile: false,
                    },
                )
            }
        }
    }

    fn set_var(&mut self, l: u32, v: Operand) {
        let var = self.vars[l as usize];
        match var {
            Var::Reg(r) => self.push(Statement::Assign {
                target: r,
                rvalue: RValue::Use(v),
            }),
            Var::Mem(m) => {
                let a = self.tmp(W, RValue::AddrOf(m));
                self.push(Statement::RawStore {
                    addr: a,
                    value: v,
                    ty: W,
                    volatile: false,
                });
            }
        }
    }

    /// `l = malloc(size)`, freed when its block is left.
    pub(crate) fn vla_alloc(&mut self, l: u32, size: Operand) {
        let p = self.libc("malloc", vec![size], W);
        self.set_var(l, p);
        if let Some(s) = self.vscopes.last_mut() {
            s.1.push(l);
        }
    }

    /// Free the variable length arrays of open blocks `from..`, but the
    /// first `keep` of block `from`; innermost (latest) first.
    pub(crate) fn free_vlas(&mut self, from: usize, keep: usize) {
        let mut ls = Vec::new();
        for (i, (_, s)) in self.vscopes.iter().enumerate().skip(from).rev() {
            let k = if i == from { keep.min(s.len()) } else { 0 };
            ls.extend(s[k..].iter().rev().copied());
        }
        for l in ls {
            let p = self.get_var(l);
            self.libc("free", vec![p], MirTy::Unit);
        }
    }

    /// Leave the blocks a `goto` to label `l` leaves; refuse a jump into
    /// a variable length array's scope.
    pub(crate) fn goto_vlas(&mut self, l: LabelId, loc: Loc) -> R<()> {
        let Some(path) = self.label_paths.get(&l).cloned() else {
            return Ok(());
        };
        let common = path
            .iter()
            .zip(&self.vscopes)
            .take_while(|(t, c)| t.0 == c.0)
            .count();
        let past = common
            .checked_sub(1)
            .is_some_and(|i| path[i].1 > self.vscopes[i].1.len());
        if past || path[common..].iter().any(|t| t.1 > 0) {
            return Err(self.lx.err(
                loc,
                "this `goto` jumps into the scope of a variable length array, past its \
                 declaration; move the label before the declaration, or the array into a block \
                 of its own",
            ));
        }
        match common.checked_sub(1) {
            Some(i) => self.free_vlas(i, path[i].1),
            None => self.free_vlas(0, 0),
        }
        Ok(())
    }

    /// `alloca(n)`: a block on the function's chain.
    pub(crate) fn alloca(&mut self, n: Operand) -> Operand {
        let h = if let Some(h) = self.alloca_head {
            h
        } else {
            let h = self.local(W, None);
            self.alloca_head = Some(h);
            h
        };
        let total = self.bin(
            PrimOp::Add,
            PrimTy::Usize,
            n,
            Operand::Const(crate::expr::cval(HEAD, PrimTy::Usize)),
        );
        let q = self.libc("malloc", vec![total], W);
        self.push(Statement::RawStore {
            addr: q.clone(),
            value: Operand::Copy(h),
            ty: W,
            volatile: false,
        });
        self.push(Statement::Assign {
            target: h,
            rvalue: RValue::Use(q.clone()),
        });
        self.bin(
            PrimOp::Add,
            PrimTy::Usize,
            q,
            Operand::Const(crate::expr::cval(HEAD, PrimTy::Usize)),
        )
    }

    /// With `alloca` used: the chain empty at entry, and every return
    /// through one exit that frees it.
    pub(crate) fn finish_alloca(&mut self, entry: nabic_ir_common::BlockId) {
        let Some(h) = self.alloca_head else { return };
        let e = self.idx(entry);
        self.f.blocks[e].stmts.insert(
            0,
            Statement::Assign {
                target: h,
                rvalue: RValue::Use(Operand::Const(crate::expr::cval(0, PrimTy::Usize))),
            },
        );
        let ret_ty = self.f.ret_ty.clone();
        let ret = (ret_ty != MirTy::Unit).then(|| self.local(ret_ty, None));
        let (head, body, done) = (self.block(), self.block(), self.block());
        for i in std::mem::take(&mut self.returns) {
            let Terminator::Return(v) = self.f.blocks[i].terminator.clone() else {
                continue;
            };
            if let (Some(r), Some(v)) = (ret, v) {
                self.f.blocks[i].stmts.push(Statement::Assign {
                    target: r,
                    rvalue: RValue::Use(v),
                });
            }
            self.f.blocks[i].terminator = Terminator::Goto {
                target: head,
                args: Vec::new(),
            };
        }
        self.cur = Some(self.idx(head));
        let more = self.bin(
            PrimOp::Ne,
            PrimTy::Usize,
            Operand::Copy(h),
            Operand::Const(crate::expr::cval(0, PrimTy::Usize)),
        );
        self.branch(more, body, done);
        self.cur = Some(self.idx(body));
        let next = self.tmp(
            W,
            RValue::RawLoad {
                addr: Operand::Copy(h),
                ty: W,
                volatile: false,
            },
        );
        self.libc("free", vec![Operand::Copy(h)], MirTy::Unit);
        self.push(Statement::Assign {
            target: h,
            rvalue: RValue::Use(next),
        });
        self.goto(head);
        self.cur = Some(self.idx(done));
        self.term(Terminator::Return(ret.map(Operand::Copy)));
    }
}
