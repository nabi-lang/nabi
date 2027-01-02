//! Instruction selection, branches and labels.

#[allow(clippy::wildcard_imports)]
use crate::isa::x64::*;

impl Em<'_> {
    /// Whether the next label branch is rel8 (`relax::relax`).
    pub(crate) fn short(&self) -> bool {
        self.plan
            .as_ref()
            .is_some_and(|p| p.get(self.sites.len()) == Some(&true))
    }

    pub(crate) fn branched(&mut self, start: usize, at: usize, l: Label, short: bool) {
        self.sites.push((start, (self.a.pos() - start) as u8, l));
        self.fixes.push((at, l, short));
    }

    pub(crate) fn jmp(&mut self, l: Label) {
        self.flush(None);
        let (start, short) = (self.a.pos(), self.short());
        let at = if short {
            self.a.jmp8(None)
        } else {
            self.a.jmp(None)
        };
        self.branched(start, at, l, short);
    }

    pub(crate) fn jcc(&mut self, cc: Cond, l: Label) {
        self.flush(None);
        let (start, short) = (self.a.pos(), self.short());
        let at = if short {
            self.a.jcc8(cc, None)
        } else {
            self.a.jcc(cc, None)
        };
        self.branched(start, at, l, short);
    }

    /// A forward `jcc` to a not yet known spot: its rel32's position.
    pub(crate) fn jcc_fwd(&mut self, cc: Cond) -> usize {
        self.a.jcc(cc, None)
    }

    pub(crate) fn jmp_fwd(&mut self) -> usize {
        self.a.jmp(None)
    }

    /// Point the rel32 at `at` here.
    pub(crate) fn here(&mut self, at: usize) {
        let to = self.a.pos();
        self.a.patch_rel32(at, to);
    }

    /// `setcc al; movzx eax, al`.
    pub(crate) fn setcc(&mut self, cc: Cond) {
        self.a.setcc(cc, Gpr(RAX));
        self.a.movzx(Sz::D, Gpr(RAX), Sz::B, Rm::r(RAX));
    }

    pub(crate) fn inst(&mut self, i: &Inst, next: Option<&Inst>) {
        match i {
            Inst::Label(l) => {
                self.flush(None);
                if self.heads.get(*l as usize) == Some(&true) {
                    let at = self.start as usize + self.a.pos();
                    self.a.nops(at.next_multiple_of(16) - at);
                }
                self.labels[*l as usize] = Some(self.a.pos());
                self.held.clear();
            }
            Inst::Jmp(l) => {
                if !matches!(next, Some(Inst::Label(n)) if n == l) {
                    self.jmp(*l);
                }
            }
            Inst::Br { c, t, f } => {
                if let V::I(v) = c {
                    self.jmp(if *v & 0xff != 0 { *t } else { *f });
                    return;
                }
                let cc = if let Some(cc) = self.flags.take() {
                    // The comparison just before: its flags.
                    cc
                } else if let V::M(m @ Mem::Ind(..)) = c {
                    // Where it is (a poll's flag).
                    let rm = self.mem(*m, R10);
                    self.rd(*m, 1);
                    self.a.alu_mi8(Alu::Cmp, rm, 0);
                    Cond::NE
                } else {
                    let r = self.reg(*c, K::I8, false, &[]);
                    self.a.test_rr(Sz::D, Gpr(r), Gpr(r));
                    Cond::NE
                };
                if self.opt && matches!(next, Some(Inst::Label(n)) if n == t) {
                    // `t` next: the inverse to `f`.
                    self.jcc(cc.inv(), *f);
                    return;
                }
                self.jcc(cc, *t);
                if !matches!(next, Some(Inst::Label(n)) if n == f) {
                    self.jmp(*f);
                }
            }
            Inst::Switch { v, to } => {
                // `to[v] - table` from the table right after.
                let r = self.reg(*v, K::I32, false, &[]);
                self.flush(None);
                self.a.mov(Sz::D, Gpr(R10), Rm::r(r));
                if let Some(table) = self.again {
                    self.a.jump_through(Gpr(R10), Gpr(R11), table);
                    return;
                }
                let table = self.a.jump_table(Gpr(R10), Gpr(R11));
                self.table = table;
                for l in to {
                    self.entries.push((self.a.entry(table), table, *l));
                }
            }
            Inst::Mov { k, dst, src } => match self.ra.get(*dst) {
                // Straight into the register (kept zero-extended).
                Some(a) if a.fp => self.load_fp(a.reg, *src, *k),
                Some(a) => self.load(a.reg, *src, *k, false),
                // A constant into a frame word (stack-map sites, root
                // clears): one `mov m, imm32`.
                None if matches!((src, dst), (V::I(c), Mem::Frame(s, o))
                    if matches!(k, K::I32 | K::I64) && i32::try_from(*c).is_ok()
                        && !self.waits.contains_key(&(*s, *o))) =>
                {
                    let V::I(c) = *src else { unreachable!() };
                    let rm = self.mem(*dst, R11);
                    self.wrote(*dst, k.size());
                    self.a.mov_mi(sz(*k), rm, c as i32);
                }
                None => match *src {
                    V::M(m) if self.ra.get(m).is_some_and(|a| a.fp) => {
                        let r = self.ra.get(m).expect("a register").reg;
                        self.store_fp(r, *dst, *k);
                    }
                    _ => {
                        let r = self.reg(*src, *k, false, &[]);
                        self.store(r, *dst, *k);
                    }
                },
            },
            Inst::Copy { dst, src, size } => {
                if self.opt
                    && let Some(e) = ext_load(i, next, &self.waits)
                {
                    self.folded = Some(e);
                    return;
                }
                if let Some(k) = scalar(*size) {
                    // One scalar's bytes: a move.
                    let f = if k == K::I64 { K::F64 } else { K::F32 };
                    match (self.ra.get(*dst), self.ra.get(*src)) {
                        (Some(a), _) if a.fp => self.load_fp(a.reg, V::M(*src), f),
                        (Some(a), _) => self.load(a.reg, V::M(*src), k, false),
                        (None, Some(a)) if a.fp => self.store_fp(a.reg, *dst, f),
                        _ => {
                            let r = self.reg(V::M(*src), k, false, &[]);
                            self.store(r, *dst, k);
                        }
                    }
                } else {
                    self.copy(*dst, *src, *size, false);
                }
            }
            Inst::Zero { dst, size } => self.copy(*dst, *dst, *size, true),
            Inst::Addr { dst, src } => {
                let r = self
                    .dst_r(*dst)
                    .unwrap_or_else(|| self.pick(self.pool, false, &[]));
                self.lea(r, *src);
                self.store(r, *dst, K::I64);
            }
            Inst::Sym { dst, sym, got } => {
                // COFF has no GOT: everything is in the image (a DLL's
                // functions through import thunks).
                let r = self
                    .dst_r(*dst)
                    .unwrap_or_else(|| self.pick(self.pool, false, &[]));
                self.w(r, false);
                if *got && !self.obj.coff {
                    let m = Addr::Rip(RelKind::X86GotLoad, *sym);
                    self.a.mov(Sz::Q, Gpr(r), Rm::M(m));
                } else {
                    self.a.lea(Gpr(r), Addr::Rip(RelKind::X86Pc32, *sym));
                }
                self.store(r, *dst, K::I64);
            }
            Inst::Tls { dst, sym } => {
                self.scratch();
                if self.obj.coff {
                    // The TEB's TLS array at `_tls_index`, plus the
                    // offset in the TLS section.
                    let index = self.obj.sym("_tls_index");
                    let m = Addr::Rip(RelKind::X86Pc32, index);
                    self.a.mov(Sz::D, Gpr(RAX), Rm::M(m));
                    let teb = Rm::M(Addr::Abs(Seg::Gs, 0x58));
                    self.a.mov(Sz::Q, Gpr(RCX), teb);
                    let slot = Addr::Bi(Gpr(RCX), Gpr(RAX), 3);
                    self.a.mov(Sz::Q, Gpr(RCX), Rm::M(slot));
                    let var = Addr::BdRel(Gpr(RCX), RelKind::X86SecRel, *sym);
                    self.a.lea(Gpr(RAX), var);
                } else if !self.obj.elf {
                    // Mach-O: the descriptor's getter takes it in rdi and
                    // returns the address in rax.
                    let m = Addr::Rip(RelKind::X86Tls, *sym);
                    self.a.mov(Sz::Q, Gpr(RDI), Rm::M(m));
                    self.a.mov(Sz::Q, Gpr(RAX), Rm::m(RDI, 0));
                    self.a.call_r(Gpr(RAX));
                } else if self.obj.dyn_tls {
                    // ELF general dynamic, as linkers relax it: the
                    // address from `__tls_get_addr`.
                    let get = self.obj.sym("__tls_get_addr");
                    self.a.tls_gd(*sym, get);
                } else {
                    // ELF initial exec: the offset from the thread pointer.
                    let m = Addr::Rip(RelKind::X86Tls, *sym);
                    self.a.mov(Sz::Q, Gpr(RAX), Rm::M(m));
                    let tp = Rm::M(Addr::Abs(Seg::Fs, 0));
                    self.a.mov(Sz::Q, Gpr(RCX), tp);
                    self.alu(Alu::Add, true, RAX, RCX);
                }
                self.store(RAX, *dst, K::I64);
            }
            Inst::Bin {
                op,
                k,
                signed,
                dst,
                a,
                b,
            } => {
                if self.opt {
                    if let Some(s) = crate::lir::scaled(i, next, &self.waits, 3) {
                        // The add that reads it scales the index.
                        self.scaled = Some(s);
                        return;
                    }
                    if let Some(Mem::Frame(t, _)) = indexed(i, next, &self.waits) {
                        let (x, y, sh) = match self.scaled {
                            Some((m, idx, sh)) if *a == V::M(m) => (*b, idx, sh as u8),
                            Some((_, idx, sh)) => (*a, idx, sh as u8),
                            None => (*a, *b, 0),
                        };
                        let r = |v: V| match v {
                            V::M(m) => self.ra.get(m).filter(|r| !r.fp).map(|r| r.reg),
                            V::I(_) => None,
                        };
                        if let (Some(x), Some(y)) = (r(x), r(y)) {
                            self.scaled = None;
                            self.at = Some((t, x, y, sh));
                            return;
                        }
                    }
                    if let Some((t, idx, sh)) = self.scaled.take() {
                        let other = if *a == V::M(t) { *b } else { *a };
                        let rn = self.reg(other, K::I64, false, &[]);
                        let rm = self.reg(idx, K::I64, false, &[rn]);
                        let rd = self
                            .dst_r(*dst)
                            .unwrap_or_else(|| self.pick(self.pool, false, &[rn, rm]));
                        self.lea_sib(rd, rn, rm, sh);
                        self.store(rd, *dst, K::I64);
                        return;
                    }
                }
                if self.opt && self.test(*op, *k, *signed, *dst, *a, *b, next) {
                    return;
                }
                if self.opt && self.div_pow2(*op, *k, *signed, *dst, *a, *b) {
                    return;
                }
                self.bin(*op, *k, *signed, *dst, *a, *b);
            }
            // Kept zero-extended, small operands show it in 32 bits: a borrow
            // is the subtraction's, a carry is above the type's top.
            Inst::Ovf {
                op: op @ (Bin::Add | Bin::Sub),
                k: k @ (K::I8 | K::I16),
                signed: false,
                dst,
                a,
                b,
                fail,
            } if self.opt => {
                let top = (1i32 << (8 * k.size())) - 1;
                let ra = self.reg(*a, *k, false, &[]);
                let rb = match b {
                    V::I(_) => None,
                    V::M(_) if b == a => Some(ra),
                    V::M(_) => Some(self.reg(*b, *k, false, &[ra])),
                };
                let rd = self
                    .dst_r(*dst)
                    .filter(|&d| Some(d) != rb || d == ra)
                    .unwrap_or_else(|| self.pick(self.pool, false, &[ra, rb.unwrap_or(ra)]));
                self.mov_rr(rd, ra);
                match (b, rb) {
                    (V::I(i), _) => {
                        self.alu_imm(alu(*op), Sz::D, Rm::r(rd), *i as i32 & top);
                    }
                    (_, Some(rb)) => self.alu(alu(*op), false, rd, rb),
                    _ => unreachable!("a register or a constant"),
                }
                if *op == Bin::Sub {
                    self.jcc(Cond::B, *fail);
                } else {
                    self.alu_imm(Alu::Cmp, Sz::D, Rm::r(rd), top);
                    self.jcc(Cond::A, *fail);
                }
                self.store_ext(rd, *dst, *k, Some(false));
            }
            // By a small constant: the other operand against the most it may
            // be, then a product known to fit.
            Inst::Ovf {
                op: Bin::Mul,
                k: k @ (K::I64 | K::I32),
                signed: false,
                dst,
                a: a @ V::M(_),
                b: V::I(c),
                fail,
            } if self.opt && (2..=i64::from(i32::MAX)).contains(c) => {
                let w = *k == K::I64;
                let most = if w { u64::MAX } else { u64::from(u32::MAX) } / *c as u64;
                let ra = self.reg(*a, *k, false, &[]);
                let rm = self.pick(self.pool, false, &[ra]);
                self.mov_imm(rm, most);
                self.alu(Alu::Cmp, w, ra, rm);
                self.jcc(Cond::A, *fail);
                let rd = self
                    .dst_r(*dst)
                    .unwrap_or_else(|| self.pick(self.pool, false, &[ra]));
                let lea = |m: &mut Self, d: u32, b: u32, s: u8| {
                    m.w(d, false);
                    m.a.lea(Gpr(d), Addr::Bi(Gpr(b), Gpr(b), s));
                };
                match *c {
                    3 | 5 | 9 if w => lea(self, rd, ra, (*c - 1).ilog2() as u8),
                    6 | 10 if w => {
                        lea(self, rd, ra, (*c / 2 - 1).ilog2() as u8);
                        self.alu(Alu::Add, true, rd, rd);
                    }
                    _ => {
                        self.bin_imm(Bin::Mul, *k, false, rd, ra, *c);
                    }
                }
                self.store_ext(rd, *dst, *k, (!w).then_some(false));
            }
            Inst::Ovf {
                op,
                k: k @ (K::I64 | K::I32),
                signed,
                dst,
                a,
                b,
                fail,
            } if self.opt
                && (matches!(op, Bin::Add | Bin::Sub) || (*op == Bin::Mul && *signed)) =>
            {
                // In place: the fail path, a panic, reads none of these.
                let w = *k == K::I64;
                let imm = match (op, b) {
                    (Bin::Add | Bin::Sub, V::I(i)) if w => i32::try_from(*i).ok(),
                    (Bin::Add | Bin::Sub, V::I(i)) => Some(*i as i32),
                    _ => None,
                };
                // 32-bit operations read only the low halves: unextended.
                let ra = self.reg(*a, *k, false, &[]);
                let rb = match imm {
                    Some(_) => None,
                    None if b == a => Some(ra),
                    None => Some(self.reg(*b, *k, false, &[ra])),
                };
                let rd = self
                    .dst_r(*dst)
                    .filter(|&d| Some(d) != rb || d == ra)
                    .unwrap_or_else(|| self.pick(self.pool, false, &[ra, rb.unwrap_or(ra)]));
                self.mov_rr(rd, ra);
                match (imm, rb) {
                    (Some(i), _) => self.alu_imm(alu(*op), Sz::dq(w), Rm::r(rd), i),
                    (None, Some(rb)) => match op {
                        Bin::Add | Bin::Sub => self.alu(alu(*op), w, rd, rb),
                        _ => self.a.imul(Sz::dq(w), Gpr(rd), Rm::r(rb)),
                    },
                    (None, None) => {}
                }
                let cc = if *signed || *op == Bin::Mul {
                    Cond::O
                } else {
                    Cond::B
                };
                self.jcc(cc, *fail);
                self.store_ext(rd, *dst, *k, (!w).then_some(false));
            }
            Inst::Ovf {
                op,
                k,
                signed,
                dst,
                a,
                b,
                fail,
            } => {
                let imm = match (k, op, b) {
                    (K::I64, Bin::Add | Bin::Sub, V::I(i)) => i32::try_from(*i).ok(),
                    (K::I32, Bin::Add | Bin::Sub, V::I(i)) => Some(*i as i32),
                    _ => None,
                };
                // `mul` reads its other operand where it is.
                let umul = *op == Bin::Mul && !*signed && matches!(k, K::I64 | K::I32);
                let rb = if umul {
                    self.reg(*b, *k, false, &[RAX, RDX])
                } else {
                    RCX
                };
                if imm.is_none() && !umul {
                    self.load(RCX, *b, *k, *signed);
                }
                self.load(RAX, *a, *k, *signed);
                self.scratch();
                match k {
                    K::I64 | K::I32 => {
                        let w = *k == K::I64;
                        let s = Sz::dq(w);
                        match op {
                            // add / sub rax, imm32
                            _ if imm.is_some() => {
                                let i = imm.unwrap_or(0);
                                self.alu_imm(alu(*op), s, Rm::r(RAX), i);
                            }
                            Bin::Add | Bin::Sub => self.alu(alu(*op), w, RAX, RCX),
                            _ if *signed => self.a.imul(s, Gpr(RAX), Rm::r(RCX)),
                            // mul rb: rdx:rax; OF / CF when the high half is used.
                            _ => self.a.un(enc::Un::Mul, s, Rm::r(rb)),
                        }
                        let cc = match (op, signed) {
                            (_, true) | (Bin::Mul, false) => Cond::O,
                            _ => Cond::B,
                        };
                        self.jcc(cc, *fail);
                    }
                    _ => {
                        // 8 / 16 bits in 32: the result must equal its
                        // own extension.
                        self.bin_int(*op, K::I32, *signed);
                        let from = if *k == K::I8 { Sz::B } else { Sz::W };
                        if *signed {
                            self.a.movsx(Sz::D, Gpr(RCX), from, Rm::r(RAX));
                        } else {
                            self.a.movzx(Sz::D, Gpr(RCX), from, Rm::r(RAX));
                        }
                        self.alu(Alu::Cmp, false, RAX, RCX);
                        self.jcc(Cond::NE, *fail);
                    }
                }
                self.store(RAX, *dst, *k);
            }
            Inst::Un { op, k, dst, a } => self.un(*op, *k, *dst, *a),
            Inst::Select {
                cc,
                k,
                signed,
                a,
                b,
                w,
                dst,
                t,
                f,
            } => {
                // All in registers first: a zero loads with `xor`.
                let rt = self.low(*t, *w, false, &[]);
                let (ra, rb) = {
                    let ra = self.low(*a, *k, *signed, &[rt]);
                    let imm = matches!(b, V::I(i) if i32::try_from(ext(*i, *k, *signed)).is_ok());
                    (ra, (!imm).then(|| self.low(*b, *k, *signed, &[rt, ra])))
                };
                let mut busy = vec![rt, ra];
                busy.extend(rb);
                let rd = self
                    .dst_r(*dst)
                    .filter(|d| !busy.contains(d))
                    // A fourth one: `r10`, which a store does not use.
                    .or_else(|| {
                        (self.pool.iter())
                            .any(|r| !busy.contains(r))
                            .then(|| self.pick(self.pool, false, &busy))
                    })
                    .unwrap_or(R10);
                self.load(rd, *f, *w, false);
                self.w(rd, false);
                let wide = !(self.opt && *k == K::I32);
                match (rb, b) {
                    (Some(rb), _) => self.alu(Alu::Cmp, wide, ra, rb),
                    (None, V::I(i)) => {
                        self.alu_imm(
                            Alu::Cmp,
                            Sz::dq(wide),
                            Rm::r(ra),
                            ext(*i, *k, *signed) as i32,
                        );
                    }
                    (None, V::M(_)) => unreachable!("in a register"),
                }
                self.a.cmov(cond(*cc, *signed), Sz::Q, Gpr(rd), Rm::r(rt));
                self.store_ext(rd, *dst, *w, Some(false));
            }
            Inst::Both { dst, a, b } => self.both(*dst, *a, *b),
            Inst::Fma { k, dst, a, b, c } => self.fma(*k, *dst, *a, *b, *c),
            Inst::Cmp {
                cc,
                k,
                signed,
                dst,
                a,
                b,
            } => {
                // An immediate first compares second, the predicate swapped.
                let (cc, a, b) = if self.opt && matches!((a, b), (V::I(_), V::M(_))) {
                    (&cc.swap(), b, a)
                } else {
                    (cc, a, b)
                };
                if k.is_float() {
                    let (x0, x1) = if self.opt {
                        let va = self.freg(*a, *k, &[]);
                        (va, self.freg(*b, *k, &[va]))
                    } else {
                        self.load_fp(XMM0, *a, *k);
                        self.load_fp(XMM1, *b, *k);
                        (XMM0, XMM1)
                    };
                    self.scratch();
                    let ucomi = Self::scalar(*k, Sse::Ucomiss, Sse::Ucomisd);
                    let ucomi = |s: &mut Self, x: u32, y: u32| {
                        s.a.sse(ucomi, Xmm(x), Xrm::X(Xmm(y)));
                    };
                    match cc {
                        Cc::Eq | Cc::Ne => {
                            ucomi(self, x0, x1);
                            let (c1, c2, comb) = if *cc == Cc::Eq {
                                (Cond::E, Cond::NP, Alu::And)
                            } else {
                                (Cond::NE, Cond::P, Alu::Or)
                            };
                            self.a.setcc(c1, Gpr(RAX));
                            self.a.setcc(c2, Gpr(RCX));
                            self.a.alu_rr(comb, Sz::B, Gpr(RAX), Gpr(RCX));
                            self.a.movzx(Sz::D, Gpr(RAX), Sz::B, Rm::r(RAX));
                        }
                        Cc::Lt | Cc::Le | Cc::Gt | Cc::Ge => {
                            if matches!(cc, Cc::Lt | Cc::Le) {
                                ucomi(self, x1, x0);
                            } else {
                                ucomi(self, x0, x1);
                            }
                            let c = if matches!(cc, Cc::Lt | Cc::Gt) {
                                Cond::A
                            } else {
                                Cond::AE
                            };
                            self.setcc(c);
                            if matches!(next, Some(Inst::Br { c: V::M(m), .. }) if m == dst) {
                                self.flags = Some(c);
                            }
                        }
                    }
                    self.store_ext(RAX, *dst, K::I8, Some(false));
                    return;
                }
                let tested = self.tested.take().is_some_and(|t| *a == V::M(t))
                    && *b == V::I(0)
                    && matches!(cc, Cc::Eq | Cc::Ne);
                // 32 bits compare as they are, fewer extended.
                let w = !(self.opt && *k == K::I32);
                let ra = if tested {
                    0
                } else {
                    self.low(*a, *k, *signed, &[])
                };
                match b {
                    // The `and` / `test` before set the flags.
                    _ if tested => {}
                    // cmp ra, simm32 (the immediate extended as `load` would)
                    V::I(i) if !w || i32::try_from(ext(*i, *k, *signed)).is_ok() => {
                        let i = ext(*i, *k, *signed) as i32;
                        self.alu_imm(Alu::Cmp, Sz::dq(w), Rm::r(ra), i);
                    }
                    _ => {
                        let rb = if b == a {
                            ra
                        } else {
                            self.low(*b, *k, *signed, &[ra])
                        };
                        self.alu(Alu::Cmp, w, ra, rb);
                    }
                }
                let c = cond(*cc, *signed);
                // A branch right after on it takes the flags; when it is
                // the only reader, nothing else is left to do.
                if matches!(next, Some(Inst::Br { c: V::M(m), .. }) if m == dst) {
                    self.flags = Some(c);
                    if let Mem::Frame(s, o) = dst
                        && self.waits.get(&(*s, *o)) == Some(&(1, 1))
                    {
                        return;
                    }
                }
                // Stores going out leave the flags alone.
                let rd = self
                    .dst_r(*dst)
                    .unwrap_or_else(|| self.pick(self.pool, false, &[]));
                self.w(rd, false);
                self.a.setcc(c, Gpr(rd));
                self.a.movzx(Sz::D, Gpr(rd), Sz::B, Rm::r(rd));
                self.store_ext(rd, *dst, K::I8, Some(false));
            }
            Inst::Conv {
                conv,
                from,
                to,
                dst,
                a,
            } => self.conv(*conv, *from, *to, *dst, *a),
            Inst::AtomicLoad { k, dst, ptr, .. } => {
                self.lea(R10, *ptr);
                self.scratch();
                self.sized_load(*k, RAX, Rm::m(R10, 0));
                self.store(RAX, *dst, *k);
            }
            Inst::AtomicStore { k, ptr, src, ord } => {
                self.load(RAX, *src, *k, false);
                self.lea(R10, *ptr);
                self.scratch();
                // x86 stores release as they are; only seq_cst needs xchg.
                if *ord == Order::SeqCst {
                    self.xchg(*k);
                } else {
                    self.a.mov_st(sz(*k), Rm::m(R10, 0), Gpr(RAX));
                }
            }
            Inst::AtomicRmw {
                op,
                k,
                dst,
                ptr,
                val,
                ..
            } => {
                self.load(RCX, *val, *k, false);
                self.lea(R10, *ptr);
                self.scratch();
                let at_r10 = Addr::Bd(Gpr(R10), 0);
                match op {
                    Rmw::Xchg => {
                        self.a.mov_st(Sz::Q, Rm::r(RAX), Gpr(RCX));
                        self.xchg(*k);
                    }
                    Rmw::Add | Rmw::Sub => {
                        if *op == Rmw::Sub {
                            self.a.un(enc::Un::Neg, Sz::Q, Rm::r(RCX));
                        }
                        self.a.lock();
                        self.a.xadd(sz(*k), at_r10, Gpr(RCX));
                        self.a.mov_st(Sz::Q, Rm::r(RAX), Gpr(RCX));
                    }
                    Rmw::And | Rmw::Or | Rmw::Xor => {
                        // A compare-and-swap loop: rax = old, rdx = new.
                        self.sized_load(*k, RAX, Rm::M(at_r10));
                        let top = self.a.pos();
                        self.a.mov_st(Sz::Q, Rm::r(RDX), Gpr(RAX));
                        let op = match op {
                            Rmw::And => Alu::And,
                            Rmw::Or => Alu::Or,
                            _ => Alu::Xor,
                        };
                        self.alu(op, true, RDX, RCX);
                        self.a.lock();
                        self.a.cmpxchg(sz(*k), at_r10, Gpr(RDX));
                        self.a.jcc(Cond::NE, Some(top));
                    }
                }
                self.store(RAX, *dst, *k);
            }
            Inst::Cas {
                k,
                dst,
                ptr,
                expected,
                new,
                ..
            } => {
                self.load(RAX, *expected, *k, false);
                self.load(RCX, *new, *k, false);
                self.lea(R10, *ptr);
                self.scratch();
                self.a.lock();
                self.a.cmpxchg(sz(*k), Addr::Bd(Gpr(R10), 0), Gpr(RCX));
                self.store(RAX, *dst, *k);
            }
            Inst::Call {
                callee,
                args,
                rets,
                sret,
                variadic,
                ..
            } => self.call(callee, args, rets, *sret, *variadic),
            Inst::Param { part, dst } => match part.loc {
                Loc::Int(r) => self.store(self.arg_reg(r), *dst, part.k),
                Loc::Fp(r) => self.store_fp(u32::from(r), *dst, part.k),
                Loc::Stack(o) => {
                    // rax: no parameter comes in it.
                    self.w(RAX, false);
                    self.a.mov(Sz::Q, Gpr(RAX), Rm::m(RBP, 16 + o as i32));
                    self.store(RAX, *dst, part.k);
                }
                Loc::Vec(r) => self.vec_store(u32::from(r), *dst),
                Loc::VecStack(o) => {
                    self.vec_get(XMM0, Addr::Bd(Gpr(RBP), 16 + o as i32));
                    self.vec_store(XMM0, *dst);
                }
                Loc::Sret => self.store(self.sret_reg(), *dst, K::I64),
                Loc::Area(o) => {
                    self.w(RAX, false);
                    self.a.lea(Gpr(RAX), Addr::Bd(Gpr(RBP), 16 + o as i32));
                    self.store(RAX, *dst, K::I64);
                }
            },
            Inst::Ret { vals } => {
                // x87 results: the last pushed first, so `st0` is the first.
                let x87 = [3, 2]
                    .into_iter()
                    .filter_map(|n| vals.iter().find(|(p, _)| p.loc == Loc::Fp(n)));
                for (p, v) in x87 {
                    let m = match v {
                        V::M(m) => {
                            // From memory: what a register holds goes there.
                            self.flush(None);
                            addr(self.mem(*m, R10))
                        }
                        V::I(bits) => {
                            self.mov_imm(RAX, *bits as u64);
                            self.a.mov_st(Sz::Q, Rm::m(RSP, -8), Gpr(RAX));
                            Addr::Bd(Gpr(RSP), -8)
                        }
                    };
                    self.a.fld(sz(p.k), m);
                }
                // Floats first: a float constant passes through rax.
                for (p, v) in vals {
                    if let Loc::Fp(r @ 0..2) = p.loc {
                        self.load_fp(u32::from(r), *v, p.k);
                    }
                    if let Loc::Vec(r) = p.loc {
                        self.vec_load(u32::from(r), v.vector_mem());
                    }
                }
                for (p, v) in vals {
                    if let Loc::Int(r) = p.loc {
                        self.load(RETS[r as usize], *v, p.k, p.signed);
                    }
                }
                // The frame dies.
                self.pending.clear();
                self.epilogue();
                self.held.clear();
            }
            Inst::VLoop(v) => self.vloop(v),
            Inst::V(x) => self.vx(x),
            Inst::Trap => {
                self.pending.clear();
                self.a.ud2();
            }
            Inst::Line(line, col, scope) => {
                let at = self.a.pos() as u32;
                self.lines.push((at, *line, *col, *scope));
            }
        }
    }
}

/// The condition `cc` is of integers compared.
const fn cond(cc: Cc, signed: bool) -> Cond {
    match (cc, signed) {
        (Cc::Eq, _) => Cond::E,
        (Cc::Ne, _) => Cond::NE,
        (Cc::Lt, true) => Cond::L,
        (Cc::Lt, false) => Cond::B,
        (Cc::Le, true) => Cond::LE,
        (Cc::Le, false) => Cond::BE,
        (Cc::Gt, true) => Cond::G,
        (Cc::Gt, false) => Cond::A,
        (Cc::Ge, true) => Cond::GE,
        (Cc::Ge, false) => Cond::AE,
    }
}
