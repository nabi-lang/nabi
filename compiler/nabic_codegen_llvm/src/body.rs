//! One LIR function as LLVM IR: each slot an `alloca`, each instruction
//! its loads, operation and store; LLVM's passes take the slots apart.
//!
//! The shadow-stack frame holds the addresses of the rooted slots and
//! is itself linked from the thread, so LLVM keeps those slots in memory
//! and reloads them after every call, as the collector expects.

#![allow(clippy::many_single_char_names)]

use crate::abi::{self, Arg, Form, Sig, k_ty};
use crate::emit::{Gen, unsupported};
use crate::ir::{Block, Ordering, Scope, Ty, Val};
use crate::sys;
use nabic_codegen_native::foreign;
use nabic_codegen_native::lir::{
    Bin, Callee, Cc, Conv, Func, Inst, K, Loc, Mem, Order, Part, Rmw, Un, V,
};
use nabic_core::HashMap;
use nabic_diagnostic::NabiDiagnostic;

/// C functions that return twice: calls to them keep LLVM from carrying
/// values across the second return in registers.
const RETURNS_TWICE: &[&str] = &[
    "_setjmp",
    "setjmp",
    "_setjmpex",
    "sigsetjmp",
    "__sigsetjmp",
    "nabi_setjmp",
];

pub struct Body<'g, 'a> {
    g: &'g mut Gen<'a>,
    f: &'g Func,
    func: Val,
    sig: &'g Sig,
    slots: Vec<Val>,
    blocks: Vec<Option<Block>>,
    cur: Block,
    /// Each parameter part, by location and kind: its argument and its
    /// place among the argument's parts.
    params: HashMap<(Loc, K), (usize, usize)>,
    scope: Option<Scope>,
}

const fn int_pred(cc: Cc, signed: bool) -> u32 {
    let base = sys::INT_EQ;
    match (cc, signed) {
        (Cc::Eq, _) => base,
        (Cc::Ne, _) => base + 1,
        (Cc::Gt, false) => base + 2,
        (Cc::Ge, false) => base + 3,
        (Cc::Lt, false) => base + 4,
        (Cc::Le, false) => base + 5,
        (Cc::Gt, true) => base + 6,
        (Cc::Ge, true) => base + 7,
        (Cc::Lt, true) => base + 8,
        (Cc::Le, true) => base + 9,
    }
}

const fn real_pred(cc: Cc) -> u32 {
    match cc {
        Cc::Eq => sys::REAL_OEQ,
        Cc::Gt => 2,
        Cc::Ge => 3,
        Cc::Lt => 4,
        Cc::Le => 5,
        Cc::Ne => sys::REAL_UNE,
    }
}

const fn ordering(o: Order) -> Ordering {
    match o {
        Order::Relaxed => Ordering::Monotonic,
        Order::Acquire => Ordering::Acquire,
        Order::Release => Ordering::Release,
        Order::AcqRel => Ordering::AcqRel,
        Order::SeqCst => Ordering::SeqCst,
    }
}

/// A load's ordering of `o`: no release half.
const fn load_order(o: Order) -> Ordering {
    match o {
        Order::Relaxed | Order::Release => Ordering::Monotonic,
        Order::Acquire | Order::AcqRel => Ordering::Acquire,
        Order::SeqCst => Ordering::SeqCst,
    }
}

/// A store's ordering of `o`: no acquire half.
const fn store_order(o: Order) -> Ordering {
    match o {
        Order::Relaxed | Order::Acquire => Ordering::Monotonic,
        Order::Release | Order::AcqRel => Ordering::Release,
        Order::SeqCst => Ordering::SeqCst,
    }
}

/// A failed compare-exchange's ordering of `o`.
const fn fail_order(o: Order) -> Ordering {
    match o {
        Order::Relaxed | Order::Release => Ordering::Monotonic,
        Order::Acquire | Order::AcqRel => Ordering::Acquire,
        Order::SeqCst => Ordering::SeqCst,
    }
}

impl<'g, 'a> Body<'g, 'a> {
    pub fn new(g: &'g mut Gen<'a>, f: &'g Func, func: Val, sig: &'g Sig) -> Self {
        let entry = g.ir.block(func);
        let mut params = HashMap::default();
        for (i, a) in sig.args.iter().enumerate() {
            for (j, p) in a.parts.iter().enumerate() {
                params.entry((p.loc, p.k)).or_insert((i, j));
            }
        }
        Self {
            g,
            f,
            func,
            sig,
            slots: Vec::new(),
            blocks: vec![None; f.labels as usize],
            cur: entry,
            params,
            scope: None,
        }
    }

    fn word(&self) -> u32 {
        self.g.t.pointer_width / 8
    }

    fn i8(&self) -> Ty {
        self.g.ir.int(8)
    }

    fn label(&mut self, l: u32) -> Block {
        if let Some(b) = self.blocks[l as usize] {
            return b;
        }
        let b = self.g.ir.block(self.func);
        self.blocks[l as usize] = Some(b);
        b
    }

    /// Continue in a new block nothing jumps to (after a jump).
    fn dead(&mut self) {
        let b = self.g.ir.block(self.func);
        self.cur = b;
        self.g.ir.at_end(b);
    }

    /// The address of `m`.
    fn ptr(&self, m: Mem) -> Val {
        let ir = &self.g.ir;
        match m {
            Mem::Frame(s, o) => ir.offset(self.slots[s as usize], i64::from(o)),
            Mem::Ind(s, o) => {
                let a = self.frame_align(s, 0, self.word());
                let p = ir.load(ir.ptr(), self.slots[s as usize], a);
                ir.offset(p, i64::from(o))
            }
        }
    }

    /// The alignment an access of `size` bytes at `off` of slot `s` has.
    fn frame_align(&self, s: u32, off: u32, size: u32) -> u32 {
        let mut a = self.f.slots[s as usize].1.max(1);
        if off != 0 {
            a = a.min(1 << off.trailing_zeros());
        }
        a.min(size.next_power_of_two().max(1))
    }

    /// The alignment an access of `size` bytes at `m` may assume.
    fn align(&self, m: Mem, size: u32) -> u32 {
        match m {
            Mem::Frame(s, o) => self.frame_align(s, o, size),
            // Where unaligned access is cheap and allowed, assume none:
            // a packed field is as good as any.
            Mem::Ind(..) if self.g.unaligned => 1,
            Mem::Ind(..) => size.next_power_of_two().max(1),
        }
    }

    fn imm(&self, k: K, v: i64) -> Val {
        let ir = &self.g.ir;
        match k {
            K::F32 => ir.cast(
                sys::BITCAST,
                ir.const_int(ir.int(32), u64::from(v as u32)),
                ir.f32(),
            ),
            K::F64 => ir.cast(sys::BITCAST, ir.const_int(ir.int(64), v as u64), ir.f64()),
            _ => ir.const_int(k_ty(ir, k), v as u64),
        }
    }

    fn load_k(&self, k: K, m: Mem) -> Val {
        let p = self.ptr(m);
        let a = self.align(m, k.size());
        self.g.ir.load(k_ty(&self.g.ir, k), p, a)
    }

    fn val(&self, k: K, v: V) -> Val {
        match v {
            V::I(i) => self.imm(k, i),
            V::M(m) => self.load_k(k, m),
        }
    }

    fn store_k(&self, k: K, x: Val, m: Mem) {
        let p = self.ptr(m);
        let a = self.align(m, k.size());
        self.g.ir.store(x, p, a);
    }

    /// Store a pointer value into the word at `m`.
    fn store_ptr(&self, x: Val, m: Mem) {
        let p = self.ptr(m);
        let a = self.align(m, self.word());
        self.g.ir.store(x, p, a);
    }

    /// Load the pointer in the word at `m`.
    fn load_ptr(&self, m: Mem) -> Val {
        let p = self.ptr(m);
        let a = self.align(m, self.word());
        self.g.ir.load(self.g.ir.ptr(), p, a)
    }

    fn intrinsic(&self, name: &str, tys: &[Ty], args: &[Val]) -> Val {
        let ir = &self.g.ir;
        let f = ir.intrinsic(name, tys);
        ir.call(ir.value_type(f), f, args)
    }

    pub fn run(mut self) -> Result<(), NabiDiagnostic> {
        if self.g.di.is_some() {
            let id = self.g.row(None);
            let ir = &self.g.ir;
            let sp = ir.di_function(self.g.di.as_ref().expect("checked"), self.func, id);
            ir.at_line(sp, id);
            self.scope = Some(sp);
        }
        let ir = &self.g.ir;
        ir.at_end(self.cur);
        if self.f.opt {
            for &(size, align) in &self.f.slots {
                let t = ir.array(ir.int(8), u64::from(size.max(1)));
                self.slots.push(ir.alloca(t, align.max(1)));
            }
        } else {
            // -O0 runs no stack coloring: the slots share memory as the
            // native frame would, or a big `match` takes all its arms'.
            let (off, end) = foreign::frame(self.f, self.word());
            let align = self.f.slots.iter().map(|s| s.1).max().unwrap_or(1);
            let t = ir.array(ir.int(8), u64::from(end.max(1)));
            let base = ir.alloca(t, align.max(1));
            for o in off {
                self.slots.push(ir.offset(base, i64::from(o)));
            }
        }
        let start = ir.block(self.func);
        ir.br(start);
        self.cur = start;
        ir.at_end(start);
        if self.f.va_save != 0 {
            return Err(unsupported("C variadic function definitions"));
        }
        for i in &self.f.insts {
            self.inst(i)?;
        }
        if !self.g.ir.terminated(self.cur) {
            self.g.ir.unreachable();
        }
        self.g.ir.no_line();
        Ok(())
    }

    fn inst(&mut self, i: &Inst) -> Result<(), NabiDiagnostic> {
        match i {
            Inst::Label(l) => {
                let b = self.label(*l);
                if !self.g.ir.terminated(self.cur) {
                    self.g.ir.br(b);
                }
                self.cur = b;
                self.g.ir.at_end(b);
            }
            Inst::Jmp(l) => {
                let b = self.label(*l);
                self.g.ir.br(b);
                self.dead();
            }
            Inst::Br { c, t, f } => {
                let v = self.val(K::I8, *c);
                let ir = &self.g.ir;
                let c = ir.icmp(sys::INT_EQ + 1, v, ir.const_int(self.i8(), 0));
                let (t, f) = (self.label(*t), self.label(*f));
                self.g.ir.cond_br(c, t, f);
                self.dead();
            }
            Inst::Mov { k, dst, src } => {
                let x = self.val(*k, *src);
                self.store_k(*k, x, *dst);
            }
            Inst::Copy { dst, src, size } => self.copy(*dst, *src, *size),
            Inst::Zero { dst, size } => {
                let p = self.ptr(*dst);
                let a = self.align(*dst, 16);
                self.g.ir.memset(p, u64::from(*size), a);
            }
            Inst::Addr { dst, src } => {
                let p = self.ptr(*src);
                self.store_ptr(p, *dst);
            }
            Inst::Sym { dst, sym, .. } => {
                let p = self.g.sym(*sym);
                self.store_ptr(p, *dst);
            }
            Inst::Tls { dst, sym } => {
                let p = self.tls(*sym);
                self.store_ptr(p, *dst);
            }
            Inst::Bin {
                op,
                k,
                signed,
                dst,
                a,
                b,
            } => {
                let x = if matches!(op, Bin::FMin | Bin::FMax) && a == b {
                    self.quiet(*k, self.val(*k, *a))
                } else {
                    let (a, b) = (self.val(*k, *a), self.val(*k, *b));
                    self.bin(*op, *k, *signed, a, b)
                };
                self.store_k(*k, x, *dst);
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
                let ab = [self.val(*k, *a), self.val(*k, *b)];
                let name = match (op, signed) {
                    (Bin::Add, true) => "llvm.sadd.with.overflow",
                    (Bin::Add, false) => "llvm.uadd.with.overflow",
                    (Bin::Sub, true) => "llvm.ssub.with.overflow",
                    (Bin::Sub, false) => "llvm.usub.with.overflow",
                    (Bin::Mul, true) => "llvm.smul.with.overflow",
                    _ => "llvm.umul.with.overflow",
                };
                let t = k_ty(&self.g.ir, *k);
                let r = self.intrinsic(name, &[t], &ab);
                let ir = &self.g.ir;
                let (x, o) = (ir.extract(r, 0), ir.extract(r, 1));
                self.store_k(*k, x, *dst);
                let (bad, ok) = (self.label(*fail), self.g.ir.block(self.func));
                self.g.ir.cond_br(o, bad, ok);
                self.cur = ok;
                self.g.ir.at_end(ok);
            }
            Inst::Un { op, k, dst, a } => {
                let a = self.val(*k, *a);
                let x = self.un(*op, *k, a);
                self.store_k(*k, x, *dst);
            }
            Inst::Cmp {
                cc,
                k,
                signed,
                dst,
                a,
                b,
            } => {
                let (a, b) = (self.val(*k, *a), self.val(*k, *b));
                let ir = &self.g.ir;
                let c = if k.is_float() {
                    ir.fcmp(real_pred(*cc), a, b)
                } else {
                    ir.icmp(int_pred(*cc, *signed), a, b)
                };
                let x = ir.cast(sys::ZEXT, c, self.i8());
                self.store_k(K::I8, x, *dst);
            }
            Inst::Conv {
                conv,
                from,
                to,
                dst,
                a,
            } => {
                let a = self.val(*from, *a);
                let x = self.conv(*conv, *from, *to, a);
                self.store_k(*to, x, *dst);
            }
            Inst::Fma { k, dst, a, b, c } => {
                let abc = [self.val(*k, *a), self.val(*k, *b), self.val(*k, *c)];
                let t = k_ty(&self.g.ir, *k);
                let x = self.intrinsic("llvm.fma", &[t], &abc);
                self.store_k(*k, x, *dst);
            }
            Inst::AtomicLoad { k, dst, ptr, ord } => {
                let p = self.ptr(*ptr);
                let ir = &self.g.ir;
                let x = ir.load(k_ty(ir, *k), p, k.size());
                ir.set_ordering(x, load_order(*ord));
                self.store_k(*k, x, *dst);
            }
            Inst::AtomicStore { k, ptr, src, ord } => {
                let p = self.ptr(*ptr);
                let x = self.val(*k, *src);
                let ir = &self.g.ir;
                let s = ir.store(x, p, k.size());
                ir.set_ordering(s, store_order(*ord));
            }
            Inst::AtomicRmw {
                op,
                k,
                dst,
                ptr,
                val,
                ord,
            } => {
                let p = self.ptr(*ptr);
                let (_, x) = self.as_int(*k, self.val(*k, *val));
                let op = match op {
                    Rmw::Xchg => sys::RMW_XCHG,
                    Rmw::Add => sys::RMW_ADD,
                    Rmw::Sub => sys::RMW_SUB,
                    Rmw::And => sys::RMW_AND,
                    Rmw::Or => sys::RMW_OR,
                    Rmw::Xor => sys::RMW_XOR,
                };
                let old = self.g.ir.rmw(op, p, x, ordering(*ord));
                let old = self.int_back(*k, old);
                self.store_k(*k, old, *dst);
            }
            Inst::Cas {
                k,
                dst,
                ptr,
                expected,
                new,
                ord,
            } => {
                let p = self.ptr(*ptr);
                let (_, e) = self.as_int(*k, self.val(*k, *expected));
                let (_, n) = self.as_int(*k, self.val(*k, *new));
                let ir = &self.g.ir;
                let r = ir.cmpxchg(p, e, n, ordering(*ord), fail_order(*ord));
                let old = ir.extract(r, 0);
                let old = self.int_back(*k, old);
                self.store_k(*k, old, *dst);
            }
            Inst::Call {
                callee,
                args,
                rets,
                sret,
                pop,
                shape,
                ..
            } => {
                let Some(shape) = shape else {
                    return Err(crate::emit::internal("a call without its signature"));
                };
                let Some(locs) = foreign::place(self.g.t, shape) else {
                    return Err(unsupported("this target's calling convention"));
                };
                let sig = abi::sig(&self.g.ir, self.g.t, shape, &locs, *pop);
                self.call(callee, args, rets, *sret, &sig)?;
            }
            Inst::Param { part, dst } => self.param(*part, *dst)?,
            Inst::Ret { vals } => {
                let v = match &self.sig.ret {
                    Some(r) => {
                        let got: HashMap<(Loc, K), V> =
                            vals.iter().map(|(p, v)| ((p.loc, p.k), *v)).collect();
                        let vs: Vec<Option<V>> = r
                            .parts
                            .iter()
                            .map(|p| got.get(&(p.loc, p.k)).copied())
                            .collect();
                        Some(self.build(r, &vs))
                    }
                    None => None,
                };
                self.g.ir.ret(v);
                self.dead();
            }
            Inst::Trap => {
                let ir = &self.g.ir;
                let t = ir.intrinsic("llvm.trap", &[]);
                let c = ir.call(ir.value_type(t), t, &[]);
                ir.call_attr(c, sys::FUNCTION_INDEX, "nomerge", 0);
                ir.unreachable();
                self.dead();
            }
            &Inst::Line(line, col, scope) => {
                if let Some(sp) = self.scope {
                    let id = self.g.row(Some((line, col, scope)));
                    self.g.ir.at_line(sp, id);
                }
            }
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
                let (a, b) = (self.val(*k, *a), self.val(*k, *b));
                let (t, f) = (self.val(*w, *t), self.val(*w, *f));
                let ir = &self.g.ir;
                let x = ir.select(ir.icmp(int_pred(*cc, *signed), a, b), t, f);
                self.store_k(*w, x, *dst);
            }
            // The units nabic compiles itself have them.
            Inst::VLoop(_) | Inst::V(_) | Inst::Switch { .. } | Inst::Both { .. } => {
                return Err(crate::emit::internal("native LIR in a foreign unit"));
            }
        }
        Ok(())
    }

    fn copy(&self, dst: Mem, src: Mem, size: u32) {
        let (d, s) = (self.ptr(dst), self.ptr(src));
        let a = self.align(dst, 16).min(self.align(src, 16));
        let apart = matches!((dst, src), (Mem::Frame(x, _), Mem::Frame(y, _)) if x != y);
        self.g.ir.memcpy(d, s, u64::from(size), a, !apart);
    }

    /// An atomic operand of kind `k` as the integer of its size.
    fn as_int(&self, k: K, x: Val) -> (Ty, Val) {
        let ir = &self.g.ir;
        let t = ir.int(k.bits());
        if k.is_float() {
            (t, ir.cast(sys::BITCAST, x, t))
        } else {
            (t, x)
        }
    }

    fn int_back(&self, k: K, x: Val) -> Val {
        if k.is_float() {
            self.g.ir.cast(sys::BITCAST, x, k_ty(&self.g.ir, k))
        } else {
            x
        }
    }

    /// The float `a`, a signaling NaN made quiet: what the smaller of `a`
    /// and `a` asks for (`FnLower::float_op`). On the bits: LLVM takes
    /// `minnum(a, a)` for `a`, and any other operation that would only
    /// quiet it too.
    fn quiet(&self, k: K, a: Val) -> Val {
        let ir = &self.g.ir;
        let int = ir.int(k.bits());
        let nan = ir.cast(sys::ZEXT, ir.fcmp(sys::REAL_UNE, a, a), int);
        // The top bit of the fraction.
        let at = if k == K::F64 { 51 } else { 22 };
        let bit = ir.bin(sys::SHL, nan, ir.const_int(int, at));
        let bits = ir.bin(sys::OR, ir.cast(sys::BITCAST, a, int), bit);
        ir.cast(sys::BITCAST, bits, k_ty(ir, k))
    }

    fn bin(&self, op: Bin, k: K, signed: bool, a: Val, b: Val) -> Val {
        let ir = &self.g.ir;
        let float = k.is_float();
        let code = match op {
            Bin::Add if float => sys::FADD,
            Bin::Sub if float => sys::FSUB,
            Bin::Mul if float => sys::FMUL,
            Bin::Div if float => sys::FDIV,
            Bin::Rem if float => sys::FREM,
            Bin::Add => sys::ADD,
            Bin::Sub => sys::SUB,
            Bin::Mul => sys::MUL,
            Bin::Div if signed => sys::SDIV,
            Bin::Div => sys::UDIV,
            Bin::Rem if signed => sys::SREM,
            Bin::Rem => sys::UREM,
            Bin::And => sys::AND,
            Bin::Or => sys::OR,
            Bin::Xor => sys::XOR,
            Bin::Shl => sys::SHL,
            Bin::Shr if signed => sys::ASHR,
            Bin::Shr => sys::LSHR,
            Bin::Rotl => {
                let t = k_ty(ir, k);
                return self.intrinsic("llvm.fshl", &[t], &[a, a, b]);
            }
            Bin::MulHi => {
                let t = k_ty(ir, k);
                let w = ir.int(2 * k.bits());
                let ext = if signed { sys::SEXT } else { sys::ZEXT };
                let p = ir.bin(sys::MUL, ir.cast(ext, a, w), ir.cast(ext, b, w));
                let hi = ir.bin(sys::LSHR, p, ir.const_int(w, u64::from(k.bits())));
                return ir.cast(sys::TRUNC, hi, t);
            }
            Bin::FMin => return self.intrinsic("llvm.minnum", &[k_ty(ir, k)], &[a, b]),
            Bin::FMax => return self.intrinsic("llvm.maxnum", &[k_ty(ir, k)], &[a, b]),
            Bin::CopySign => return self.intrinsic("llvm.copysign", &[k_ty(ir, k)], &[a, b]),
        };
        ir.bin(code, a, b)
    }

    fn un(&self, op: Un, k: K, a: Val) -> Val {
        let ir = &self.g.ir;
        let t = k_ty(ir, k);
        let f = ir.const_int(ir.int(1), 0);
        match op {
            Un::Neg if k.is_float() => ir.fneg(a),
            Un::Neg => ir.bin(sys::SUB, ir.null(t), a),
            Un::Not => ir.bin(sys::XOR, a, ir.const_int(t, u64::MAX)),
            Un::Sqrt => self.intrinsic("llvm.sqrt", &[t], &[a]),
            Un::Popcnt => self.intrinsic("llvm.ctpop", &[t], &[a]),
            Un::Clz => self.intrinsic("llvm.ctlz", &[t], &[a, f]),
            Un::Ctz => self.intrinsic("llvm.cttz", &[t], &[a, f]),
            Un::Bswap => self.intrinsic("llvm.bswap", &[t], &[a]),
            Un::Floor => self.intrinsic("llvm.floor", &[t], &[a]),
            Un::Ceil => self.intrinsic("llvm.ceil", &[t], &[a]),
            Un::Round => self.intrinsic("llvm.round", &[t], &[a]),
            Un::Trunc => self.intrinsic("llvm.trunc", &[t], &[a]),
            Un::Abs => self.intrinsic("llvm.fabs", &[t], &[a]),
        }
    }

    fn conv(&self, conv: Conv, from: K, to: K, a: Val) -> Val {
        let ir = &self.g.ir;
        let tt = k_ty(ir, to);
        let resize = |a: Val, from_bits: u32, signed: bool| match from_bits.cmp(&to.bits()) {
            std::cmp::Ordering::Less => ir.cast(if signed { sys::SEXT } else { sys::ZEXT }, a, tt),
            std::cmp::Ordering::Greater => ir.cast(sys::TRUNC, a, tt),
            std::cmp::Ordering::Equal => a,
        };
        match conv {
            Conv::Int { signed } => resize(a, from.bits(), signed),
            Conv::ToBool => {
                let c = ir.icmp(sys::INT_EQ + 1, a, ir.null(k_ty(ir, from)));
                ir.cast(sys::ZEXT, c, tt)
            }
            Conv::IToF { signed } => ir.cast(if signed { sys::SITOFP } else { sys::UITOFP }, a, tt),
            Conv::FToI { signed, bits } => {
                let n = ir.int(bits);
                let name = if signed {
                    "llvm.fptosi.sat"
                } else {
                    "llvm.fptoui.sat"
                };
                let f = ir.intrinsic(name, &[n, k_ty(ir, from)]);
                let x = ir.call(ir.value_type(f), f, &[a]);
                resize(x, bits, signed)
            }
            Conv::FToF if from.bits() < to.bits() => ir.cast(sys::FPEXT, a, tt),
            Conv::FToF if from.bits() > to.bits() => ir.cast(sys::FPTRUNC, a, tt),
            Conv::FToF => a,
            Conv::Bits => ir.cast(sys::BITCAST, a, tt),
            Conv::Half if to == K::F32 || to == K::F64 => {
                let h = ir.cast(sys::BITCAST, a, ir.f16());
                ir.cast(sys::FPEXT, h, tt)
            }
            Conv::Half => {
                let h = ir.cast(sys::FPTRUNC, a, ir.f16());
                ir.cast(sys::BITCAST, h, tt)
            }
        }
    }

    /// The address of this thread's instance of `sym`.
    fn tls(&mut self, sym: u32) -> Val {
        let d = self.g.sym(sym);
        let ir = &self.g.ir;
        if self.g.macho {
            // A descriptor: its first word a function giving the
            // address, called with the descriptor.
            let f = ir.load(ir.ptr(), d, self.word());
            let t = ir.func(ir.ptr(), &[ir.ptr()], false);
            let c = ir.call(t, f, &[d]);
            ir.call_attr(c, sys::FUNCTION_INDEX, "nounwind", 0);
            return c;
        }
        let f = ir.intrinsic("llvm.threadlocal.address", &[ir.ptr()]);
        ir.call(ir.value_type(f), f, &[d])
    }

    /// The value of argument `a` from its parts' operands (`None`: not
    /// given, undefined).
    fn build(&self, a: &Arg, vs: &[Option<V>]) -> Val {
        let ir = &self.g.ir;
        let part = |j: usize| -> Val {
            let k = a.parts[j].k;
            vs[j].map_or_else(|| ir.poison(k_ty(ir, k)), |v| self.val(k, v))
        };
        let mem = |j: usize| vs[j].map(V::vector_mem);
        match a.form {
            Form::Scalar => part(0),
            Form::Array | Form::Struct => {
                let mut x = ir.poison(a.ty);
                for j in 0..a.parts.len() {
                    x = ir.insert(x, part(j), j as u32);
                }
                x
            }
            Form::Wide => {
                let w = ir.int(128);
                let (lo, hi) = if self.g.big { (1, 0) } else { (0, 1) };
                let lo = ir.cast(sys::ZEXT, part(lo), w);
                let hi = ir.cast(sys::ZEXT, part(hi), w);
                let hi = ir.bin(sys::SHL, hi, ir.const_int(w, 64));
                ir.bin(sys::OR, lo, hi)
            }
            Form::Vector => match mem(0) {
                Some(m) => ir.load(a.ty, self.ptr(m), self.align(m, 16)),
                None => ir.poison(a.ty),
            },
            Form::Byval { .. } | Form::Sret => match mem(0) {
                Some(m) => self.ptr(m),
                None => ir.null(ir.ptr()),
            },
        }
    }

    /// Store part `j` of `x`, a value of argument `a`, to `m`.
    fn split(&self, a: &Arg, x: Val, j: usize, m: Mem) {
        let ir = &self.g.ir;
        let k = a.parts[j].k;
        match a.form {
            Form::Scalar => self.store_k(k, x, m),
            Form::Array | Form::Struct => self.store_k(k, ir.extract(x, j as u32), m),
            Form::Wide => {
                let low = (j == 0) != self.g.big;
                let w = if low {
                    x
                } else {
                    ir.bin(sys::LSHR, x, ir.const_int(ir.int(128), 64))
                };
                self.store_k(k, ir.cast(sys::TRUNC, w, ir.int(64)), m);
            }
            Form::Vector => {
                ir.store(x, self.ptr(m), self.align(m, 16));
            }
            Form::Sret => self.store_ptr(x, m),
            Form::Byval { .. } => {
                let w = self.word();
                let at = ir.offset(x, i64::from(w * j as u32));
                let y = ir.load(k_ty(ir, k), at, w);
                self.store_k(k, y, m);
            }
        }
    }

    fn param(&self, part: Part, dst: Mem) -> Result<(), NabiDiagnostic> {
        if matches!(part.loc, Loc::Area(_)) {
            return Err(unsupported("C variadic function definitions"));
        }
        let Some(&(i, j)) = self.params.get(&(part.loc, part.k)) else {
            return Err(crate::emit::internal(&format!(
                "a parameter at {:?} its signature lacks",
                part.loc
            )));
        };
        let x = self.g.ir.param(self.func, i as u32);
        self.split(&self.sig.args[i], x, j, dst);
        Ok(())
    }

    fn call(
        &mut self,
        callee: &Callee,
        args: &[(Part, V)],
        rets: &[(Part, Mem)],
        sret: Option<Mem>,
        sig: &Sig,
    ) -> Result<(), NabiDiagnostic> {
        let mut vals = Vec::with_capacity(sig.args.len());
        let mut at = 0;
        for a in &sig.args {
            if matches!(a.form, Form::Sret) {
                vals.push(self.build(a, &[sret.map(V::M)]));
                continue;
            }
            let n = a.parts.len();
            let Some(given) = args.get(at..at + n) else {
                return Err(crate::emit::internal(
                    "a call with fewer arguments than its signature",
                ));
            };
            for (p, (q, _)) in a.parts.iter().zip(given) {
                if (p.loc, p.k) != (q.loc, q.k) {
                    return Err(crate::emit::internal(&format!(
                        "a call argument at {:?}, its signature at {:?}",
                        q.loc, p.loc
                    )));
                }
            }
            let vs: Vec<Option<V>> = given.iter().map(|(_, v)| Some(*v)).collect();
            vals.push(self.build(a, &vs));
            at += n;
        }
        if at != args.len() {
            return Err(crate::emit::internal(
                "a call with more arguments than its signature",
            ));
        }
        let (f, twice) = match callee {
            Callee::Sym(s) => {
                let name = &self.g.u.syms[*s as usize].name;
                (self.g.sym(*s), RETURNS_TWICE.contains(&name.as_str()))
            }
            Callee::Ptr(m) => (self.load_ptr(*m), false),
        };
        let ir = &self.g.ir;
        let c = ir.call(sig.fty, f, &vals);
        if sig.cc != 0 {
            ir.set_call_site_conv(c, sig.cc);
        }
        abi::attrs(sig, |at, name, t, v| match t {
            Some(t) => ir.call_type_attr(c, at, name, t),
            None => ir.call_attr(c, at, name, v),
        });
        if twice {
            ir.call_attr(c, sys::FUNCTION_INDEX, "returns_twice", 0);
        }
        // Each call keeps its own return address, so a backtrace shows
        // its line: two alike (the panics of two checks) never merge.
        ir.call_attr(c, sys::FUNCTION_INDEX, "nomerge", 0);
        if let Some(r) = &sig.ret {
            for (p, m) in rets {
                let Some(j) = r.parts.iter().position(|q| (q.loc, q.k) == (p.loc, p.k)) else {
                    return Err(crate::emit::internal("a call result its signature lacks"));
                };
                self.split(r, c, j, *m);
            }
        } else if !rets.is_empty() {
            return Err(crate::emit::internal("call results with no result"));
        }
        Ok(())
    }
}
