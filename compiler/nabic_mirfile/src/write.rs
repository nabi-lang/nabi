//! Writing a unit's file: each section into its own buffer, strings and
//! types numbered as first met, then the header and section table.

use crate::{Input, MAGIC, MAJOR, MINOR, kind, tags};
use nabic_codegen::mangle::Pkgs;
use nabic_codegen::units;
use nabic_core::HashMap;
use nabic_core::leb::uleb;
use nabic_diagnostic::Span;
use nabic_ir_common::{Abi, ConstVal, FunctionId, SimdOp};
use nabic_mir::{
    BasicBlock, DebugTy, MirFunction, MirModule, MirTy, Operand, RValue, Scope, Statement, Target,
    Terminator, UnionKind,
};
use std::collections::BTreeSet;

/// The file of unit `i.unit` of `i.plan`. An error is a unit nabic should
/// never hand over (a glue unit, a coroutine suspend point left).
pub fn write(i: &Input<'_>) -> Result<Vec<u8>, String> {
    let plan = i.plan;
    let unit = plan
        .units
        .get(i.unit)
        .ok_or_else(|| format!("no unit {}", i.unit))?;
    if unit.glue {
        return Err("the glue unit is always compiled by nabic".to_owned());
    }
    let m = i.module;
    let core = &plan.core;
    let mut pkgs = Pkgs {
        link: m.link.clone(),
        ..Pkgs::default()
    };
    core.unit_pkgs(&mut pkgs);
    pkgs.set_statics(&m.statics, m.target.os == "windows");
    pkgs.lazy_statics.clone_from(&core.lazy_statics);
    let view = core.view(m, i.unit);
    let mut w = W {
        t: &m.target,
        out: Vec::new(),
        strings: vec![String::new()],
        string_ix: HashMap::default(),
        types: Vec::new(),
        ntypes: 0,
        type_ix: HashMap::default(),
        fns: view.iter().map(|f| f.id).collect(),
        statics: m
            .statics
            .iter()
            .zip(0u64..)
            .map(|(s, n)| (s.name.clone(), n))
            .collect(),
        debug: i.options.debug,
    };
    w.string_ix.insert(String::new(), 0);
    let mut sections: Vec<(u32, Vec<u8>)> = Vec::new();

    // unit
    w.str(i.producer);
    w.str(&unit.name);
    w.str(&unit.key);
    w.b(unit.std);
    w.byte(opt_level(&i.options.opt_level)?);
    w.u(u64::from(i.options.overflow_checks)
        | u64::from(i.options.debug) << 1
        | u64::from(i.options.load_barrier) << 2
        | u64::from(m.float_reassoc) << 3
        | u64::from(m.heap_names.is_some()) << 4);
    w.str(&core.placeholder);
    let l = &m.link;
    w.pairs(&l.packages);
    w.pairs(&l.sha256);
    w.opt_str(l.lib.as_deref());
    w.n(l.prebuilt.len());
    for p in &l.prebuilt {
        w.str(p);
    }
    w.u(u64::from(l.type_offset));
    w.b(l.c);
    let remap: Vec<(String, String)> = i
        .sources
        .remap_rules()
        .iter()
        .map(|(from, to)| (from.to_string_lossy().into_owned(), to.clone()))
        .collect();
    w.pairs(&remap);
    sections.push((kind::UNIT, w.take()));

    // target
    let t = &m.target;
    for s in [
        &t.name, &t.arch, &t.os, &t.env, &t.abi, &t.vendor, &t.family,
    ] {
        w.str(s);
    }
    w.byte(u8::from(t.endian == "big"));
    w.u(u64::from(t.pointer_width));
    w.u(u64::from(t.wide_align));
    w.u(u64::from(t.max_atomic_width));
    w.byte(t.c_abi as u8);
    w.byte(t.object_format as u8);
    w.str(&t.cpu);
    w.str(&t.features);
    w.str(&t.c_symbol_prefix);
    w.byte(t.stack_probes as u8);
    w.b(t.threads);
    w.str(&t.to_nabion());
    sections.push((kind::TARGET, w.take()));

    // statics
    w.n(m.statics.len());
    for s in &m.statics {
        w.str(&s.name);
        w.str(&pkgs.static_sym(&s.name));
        w.ty(&s.ty);
        let c = s.c.as_ref();
        w.u(u64::from(s.is_mut)
            | u64::from(s.is_extern) << 1
            | u64::from(s.dll_import) << 2
            | u64::from(c.is_some()) << 3
            | u64::from(c.is_some_and(|c| c.tls)) << 4
            | u64::from(c.is_some_and(|c| c.global)) << 5);
        w.konst(&s.init);
        w.opt_str(core.lazy_statics.get(&s.name).map(String::as_str));
        w.pos(s.span);
    }
    sections.push((kind::STATICS, w.take()));

    // functions
    let renamed = &core.renamed;
    w.n(view.len());
    for f in &view {
        let defined = core.defines(i.unit, f.id);
        w.u(u64::from(f.id.0));
        w.str(&f.name);
        w.str(&units::symbol(f, &pkgs, renamed.contains(&f.id)));
        w.b(defined);
        let x = &f.facts;
        w.u(u64::from(x.takes_tls())
            | u64::from(core.quiet.contains(&f.id)) << 1
            | u64::from(core.reentrant.contains(&f.id)) << 2
            | u64::from(core.entered.contains(&f.id)) << 3
            | u64::from(core.shared.contains(&f.id)) << 4
            | u64::from(renamed.contains(&f.id)) << 5
            | u64::from(x.track_caller) << 6
            | u64::from(x.no_safepoint) << 7
            | u64::from(x.errno) << 8
            | u64::from(x.leaf) << 9);
        w.byte(tags::index(&tags::LINKAGES, &x.linkage));
        w.byte(tags::index(&tags::ROLES, &x.role));
        w.byte(tags::index(&tags::INLINES, &x.inline));
        w.abi(x.abi);
        w.opt_str(x.export_name.as_deref());
        w.opt_str(x.link_name.as_deref());
        w.b(x.wasm_import.is_some());
        if let Some((module, name)) = &x.wasm_import {
            w.str(module);
            w.str(name);
        }
        w.opt_str(x.mono_args.as_deref());
        w.b(x.on_panic.is_some());
        if let Some(c) = &x.on_panic {
            w.konst(c);
        }
        let s = &x.summary;
        w.u(u64::from(s.flags));
        w.u(s.keeps_none);
        w.u(s.returns);
        w.u(u64::from(s.echo.field));
        w.u(u64::from(s.echo.param));
        w.u(s.echo.changed);
        w.b(x.simd.is_some());
        if let Some(op) = x.simd {
            w.simd(op);
        }
        w.pos(f.span);
        w.locals(&f.params);
        w.n(f.param_tys.len());
        for p in &f.param_tys {
            w.ty(p);
        }
        w.ty(&f.ret_ty);
        w.n(f.strips.len());
        for &s in &f.strips {
            w.u(u64::from(s));
        }
        if defined {
            w.body(f, m, &core.quiet, &pkgs)?;
        }
    }
    sections.push((kind::FUNCTIONS, w.take()));

    // structs
    let mut ids: BTreeSet<u32> = BTreeSet::new();
    ids.extend(m.struct_names.keys());
    ids.extend(m.struct_keys.keys());
    ids.extend(t.reprs.keys());
    ids.extend(t.unions.keys());
    if w.debug {
        ids.extend(m.debug.fields.keys());
    }
    w.n(ids.len());
    for id in ids {
        w.u(u64::from(id));
        let names = m.struct_names.get(&id);
        w.b(names.is_some());
        if let Some((name, fields)) = names {
            w.str(name);
            w.n(fields.len());
            for f in fields {
                w.str(f);
            }
        }
        w.opt_str(m.struct_keys.get(&id).map(String::as_str));
        let repr = t.reprs.get(&id);
        w.b(repr.is_some());
        if let Some(r) = repr {
            w.b(r.c);
            w.b(r.transparent);
            w.b(r.packed);
            w.u(u64::from(r.align));
            w.b(r.int.is_some());
            if let Some(p) = r.int {
                w.byte(tags::index(&tags::PRIMS, &p));
            }
            w.byte(tags::index(&tags::CKINDS, &r.c_kind));
        }
        let members = t.unions.get(&id);
        w.b(members.is_some());
        if let Some(ms) = members {
            w.n(ms.len());
            for t in ms {
                w.ty(t);
            }
        }
        let fields = m.debug.fields.get(&id).filter(|_| w.debug);
        w.b(fields.is_some());
        if let Some(fs) = fields {
            w.n(fs.len());
            for d in fs {
                w.dty(d);
            }
        }
    }
    sections.push((kind::STRUCTS, w.take()));

    // GC types
    let base = nabic_mir::gc_abi::USER_TYPE_BASE + m.link.type_offset;
    w.u(u64::from(base));
    w.n(plan.gc_tables.len());
    for table in &plan.gc_tables {
        w.str(&units::gc_symbol(&core.placeholder, table));
        w.n(table.len());
        for &word in table {
            w.u(u64::from(word));
        }
    }
    for (t, name) in m.heap_names.iter().flatten() {
        w.b(true);
        w.ty(t);
        w.str(name);
    }
    w.b(false);
    sections.push((kind::GC_TYPES, w.take()));

    if w.debug {
        w.variants(&m.debug.any);
        sections.push((kind::DEBUG, w.take()));
    }

    let files = i.sources.files();
    w.n(files.len());
    for (path, _) in files {
        w.str(path);
    }
    sections.push((kind::FILES, w.take()));

    let mut types = Vec::new();
    uleb(&mut types, w.ntypes);
    types.append(&mut w.types);
    sections.push((kind::TYPES, types));
    let mut strings = Vec::new();
    uleb(&mut strings, w.strings.len() as u64);
    for s in &w.strings {
        uleb(&mut strings, s.len() as u64);
        strings.extend_from_slice(s.as_bytes());
    }
    sections.push((kind::STRINGS, strings));
    sections.sort_by_key(|s| s.0);
    Ok(file(&sections))
}

/// Header, section table, then the sections in kind order.
fn file(sections: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&MAJOR.to_le_bytes());
    out.extend_from_slice(&MINOR.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    let n = u32::try_from(sections.len()).expect("a few sections");
    out.extend_from_slice(&n.to_le_bytes());
    let mut at = 16 + 24 * sections.len() as u64;
    for (k, s) in sections {
        out.extend_from_slice(&k.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&at.to_le_bytes());
        out.extend_from_slice(&(s.len() as u64).to_le_bytes());
        at += s.len() as u64;
    }
    for (_, s) in sections {
        out.extend_from_slice(s);
    }
    out
}

fn opt_level(s: &str) -> Result<u8, String> {
    tags::OPT_LEVELS
        .iter()
        .position(|l| *l == s)
        .and_then(|i| u8::try_from(i).ok())
        .ok_or_else(|| format!("no optimization level `{s}`"))
}

struct W<'a> {
    t: &'a Target,
    /// The section being written.
    out: Vec<u8>,
    strings: Vec<String>,
    string_ix: HashMap<String, u64>,
    /// The type records so far, and each one's number by its tag and
    /// operands.
    types: Vec<u8>,
    ntypes: u64,
    type_ix: HashMap<Vec<u8>, u64>,
    /// The functions of the unit's view.
    fns: nabic_core::HashSet<FunctionId>,
    statics: HashMap<String, u64>,
    debug: bool,
}

impl W<'_> {
    fn take(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.out)
    }

    fn u(&mut self, v: u64) {
        uleb(&mut self.out, v);
    }

    fn n(&mut self, v: usize) {
        self.u(v as u64);
    }

    fn byte(&mut self, v: u8) {
        self.out.push(v);
    }

    fn b(&mut self, v: bool) {
        self.out.push(u8::from(v));
    }

    fn str(&mut self, s: &str) {
        let i = if let Some(&i) = self.string_ix.get(s) {
            i
        } else {
            let i = self.strings.len() as u64;
            self.strings.push(s.to_owned());
            self.string_ix.insert(s.to_owned(), i);
            i
        };
        self.u(i);
    }

    fn opt_str(&mut self, s: Option<&str>) {
        self.b(s.is_some());
        if let Some(s) = s {
            self.str(s);
        }
    }

    fn pairs(&mut self, ps: &[(String, String)]) {
        self.n(ps.len());
        for (a, b) in ps {
            self.str(a);
            self.str(b);
        }
    }

    fn pos(&mut self, s: Span) {
        for v in [s.file, s.line, s.col, s.start, s.end] {
            self.u(u64::from(v));
        }
    }

    fn scope(&mut self, s: Scope) {
        self.u(u64::from(s.id));
        self.u(u64::from(s.parent));
    }

    fn locals(&mut self, ls: &[nabic_ir_common::LocalId]) {
        self.n(ls.len());
        for l in ls {
            self.u(u64::from(l.0));
        }
    }

    fn func(&mut self, f: FunctionId) -> Result<(), String> {
        if !self.fns.contains(&f) {
            return Err(format!("function {} is not in the unit's view", f.0));
        }
        self.u(u64::from(f.0));
        Ok(())
    }

    fn statik(&mut self, name: &str) -> Result<(), String> {
        let i = *self
            .statics
            .get(name)
            .ok_or_else(|| format!("no static `{name}`"))?;
        self.u(i);
        Ok(())
    }

    fn ty(&mut self, t: &MirTy) {
        let i = self.intern(t);
        self.u(i);
    }

    /// The number of `t`'s record, written first if new: tag and
    /// operands, then its layout on the target.
    fn intern(&mut self, t: &MirTy) -> u64 {
        let mut rec = Vec::new();
        let list = |rec: &mut Vec<u8>, ix: &[u64]| {
            uleb(rec, ix.len() as u64);
            for &i in ix {
                uleb(rec, i);
            }
        };
        match t {
            MirTy::Unit => rec.push(0),
            MirTy::Prim(p) => rec.extend([1, tags::index(&tags::PRIMS, p)]),
            MirTy::Any => rec.push(2),
            MirTy::Tuple(ps) => {
                let ix: Vec<u64> = ps.iter().map(|p| self.intern(p)).collect();
                rec.push(3);
                list(&mut rec, &ix);
            }
            MirTy::Struct(id, ps) => {
                let ix: Vec<u64> = ps.iter().map(|p| self.intern(p)).collect();
                rec.push(4);
                uleb(&mut rec, u64::from(id.0));
                list(&mut rec, &ix);
            }
            MirTy::Array(e, n) => {
                let e = self.intern(e);
                rec.push(5);
                uleb(&mut rec, e);
                uleb(&mut rec, u64::from(*n));
            }
            MirTy::Fn(ps, r) => {
                let ix: Vec<u64> = ps.iter().map(|p| self.intern(p)).collect();
                let r = self.intern(r);
                rec.push(6);
                list(&mut rec, &ix);
                uleb(&mut rec, r);
            }
            MirTy::GcRef => rec.push(7),
            MirTy::Union(vs, words, k) => {
                let ix: Vec<(u32, u64)> =
                    vs.iter().map(|(tag, t)| (*tag, self.intern(t))).collect();
                rec.push(8);
                uleb(&mut rec, ix.len() as u64);
                for (tag, i) in ix {
                    uleb(&mut rec, u64::from(tag));
                    uleb(&mut rec, i);
                }
                uleb(&mut rec, u64::from(*words));
                rec.push(u8::from(*k == UnionKind::Plain));
            }
        }
        if let Some(&i) = self.type_ix.get(&rec) {
            return i;
        }
        let i = self.ntypes;
        self.ntypes += 1;
        self.types.extend_from_slice(&rec);
        self.type_ix.insert(rec, i);
        let (size, align) = self.t.size_align(t);
        uleb(&mut self.types, u64::from(size));
        uleb(&mut self.types, u64::from(align));
        for words in [self.t.field_offsets(t), self.t.root_offsets(t)] {
            uleb(&mut self.types, words.len() as u64);
            for w in words {
                uleb(&mut self.types, u64::from(w));
            }
        }
        self.types.push(u8::from(self.t.has_gc_ref(t)));
        i
    }

    fn konst(&mut self, c: &ConstVal) {
        match c {
            ConstVal::Unit => self.byte(0),
            ConstVal::Bool(v) => {
                self.byte(1);
                self.b(*v);
            }
            ConstVal::Int { value, ty } => {
                self.byte(2);
                self.wide(*value as u128);
                self.byte(tags::index(&tags::PRIMS, ty));
            }
            ConstVal::UInt { value, ty } => {
                self.byte(3);
                self.wide(*value);
                self.byte(tags::index(&tags::PRIMS, ty));
            }
            ConstVal::Float { bits, ty } => {
                self.byte(4);
                self.u(*bits);
                self.byte(tags::index(&tags::PRIMS, ty));
            }
            ConstVal::Char(c) => {
                self.byte(5);
                self.u(u64::from(*c));
            }
            ConstVal::Str(s) => {
                self.byte(6);
                self.str(s);
            }
            ConstVal::Bytes(b) => {
                self.byte(7);
                self.n(b.len());
                self.out.extend_from_slice(b);
            }
            ConstVal::None => self.byte(8),
        }
    }

    #[allow(clippy::cast_possible_truncation)]
    fn wide(&mut self, v: u128) {
        self.u(v as u64);
        self.u((v >> 64) as u64);
    }

    fn operand(&mut self, o: &Operand) {
        match o {
            Operand::Const(c) => {
                self.byte(0);
                self.konst(c);
            }
            Operand::Copy(l) => {
                self.byte(1);
                self.u(u64::from(l.0));
            }
        }
    }

    fn operands(&mut self, os: &[Operand]) {
        self.n(os.len());
        for o in os {
            self.operand(o);
        }
    }

    fn opt_operand(&mut self, o: Option<&Operand>) {
        self.b(o.is_some());
        if let Some(o) = o {
            self.operand(o);
        }
    }

    fn tys(&mut self, ts: &[MirTy]) {
        self.n(ts.len());
        for t in ts {
            self.ty(t);
        }
    }

    fn abi(&mut self, a: Abi) {
        match a {
            Abi::Nabi => self.byte(0),
            Abi::C { variadic, system } => {
                self.byte(1);
                self.b(variadic);
                self.b(system);
            }
        }
    }

    fn simd(&mut self, op: SimdOp) {
        let (tag, of) = match op {
            SimdOp::Bin(p) => (0, Some(p)),
            SimdOp::Un(p) => (1, Some(p)),
            SimdOp::Min => (2, None),
            SimdOp::Max => (3, None),
            SimdOp::Abs => (4, None),
            SimdOp::Select => (5, None),
            SimdOp::Load => (6, None),
            SimdOp::Store => (7, None),
            SimdOp::Splat => (8, None),
            SimdOp::Sum => (9, None),
            SimdOp::Any => (10, None),
            SimdOp::All => (11, None),
            SimdOp::Count => (12, None),
        };
        self.byte(tag);
        if let Some(p) = of {
            self.byte(tags::index(&tags::OPS, &p));
        }
    }

    fn dty(&mut self, d: &DebugTy) {
        match d {
            DebugTy::Mir(t) => {
                self.byte(0);
                self.ty(t);
            }
            DebugTy::Sum(name, t, vs) => {
                self.byte(1);
                self.str(name);
                self.ty(t);
                self.variants(vs);
            }
            DebugTy::Buf(name, e) => {
                self.byte(2);
                self.str(name);
                self.dty(e);
            }
            DebugTy::Any => self.byte(3),
            DebugTy::Boxed(name, t) => {
                self.byte(4);
                self.str(name);
                self.dty(t);
            }
            DebugTy::Cell(t) => {
                self.byte(5);
                self.dty(t);
            }
            DebugTy::Closure(name, t, env) => {
                self.byte(6);
                self.str(name);
                self.ty(t);
                self.dty(env);
            }
            DebugTy::At(t) => {
                self.byte(7);
                self.dty(t);
            }
        }
    }

    fn variants(&mut self, vs: &[(u32, String, DebugTy)]) {
        self.n(vs.len());
        for (tag, name, d) in vs {
            self.u(u64::from(*tag));
            self.str(name);
            self.dty(d);
        }
    }

    /// A defined function's locals, pins, blocks and (`-g`) debug record.
    fn body(
        &mut self,
        f: &MirFunction,
        m: &MirModule,
        quiet: &nabic_core::HashSet<FunctionId>,
        pkgs: &Pkgs,
    ) -> Result<(), String> {
        self.n(f.locals.len());
        for l in &f.locals {
            self.u(u64::from(l.id.0));
            self.opt_str(l.name.as_deref());
            self.ty(&l.ty);
        }
        self.locals(&f.pins);
        let polled = nabic_codegen::analysis::polled_back_edges(f, quiet, pkgs, self.t);
        self.n(f.blocks.len());
        for b in &f.blocks {
            let to: BTreeSet<u32> = polled.get(&b.id.0).into_iter().flatten().copied().collect();
            self.block(b, &to)?;
        }
        // What optimization left of named locals and inlined bodies: the
        // backtrace line table reads it without `-g` too.
        let d = &f.dbg;
        self.n(d.binds.len());
        for b in &d.binds {
            self.u(u64::from(b.local.0));
            self.opt_operand(b.value.as_ref());
            self.n(b.parts.len());
            for p in &b.parts {
                self.opt_operand(p.as_ref());
            }
            self.u(u64::from(b.line));
            self.scope(b.scope);
        }
        self.n(d.inlined.len());
        for x in &d.inlined {
            self.u(u64::from(x.scope));
            self.u(u64::from(x.parent));
            self.str(&x.name);
            self.pos(x.decl);
            self.pos(x.call);
            self.locals(&x.params);
        }
        self.n(d.decls.len());
        for (l, line, s) in &d.decls {
            self.u(u64::from(l.0));
            self.u(u64::from(*line));
            self.scope(*s);
        }
        if !self.debug {
            return Ok(());
        }
        let mut locals: Vec<_> = m
            .debug
            .locals
            .iter()
            .filter(|((g, _), _)| *g == f.id)
            .map(|((_, l), d)| (l.0, d))
            .collect();
        locals.sort_by_key(|(l, _)| *l);
        self.n(locals.len());
        for (l, d) in locals {
            self.u(u64::from(l));
            self.dty(d);
        }
        Ok(())
    }

    fn block(&mut self, b: &BasicBlock, polled: &BTreeSet<u32>) -> Result<(), String> {
        self.u(u64::from(b.id.0));
        self.locals(&b.params);
        self.n(polled.len());
        for &h in polled {
            self.u(u64::from(h));
        }
        self.n(b.stmts.len());
        for s in &b.stmts {
            self.stmt(s)?;
        }
        match &b.terminator {
            Terminator::Goto { target, args } => {
                self.byte(0);
                self.u(u64::from(target.0));
                self.operands(args);
            }
            Terminator::If {
                cond,
                then_bb,
                then_args,
                else_bb,
                else_args,
            } => {
                self.byte(1);
                self.operand(cond);
                self.u(u64::from(then_bb.0));
                self.operands(then_args);
                self.u(u64::from(else_bb.0));
                self.operands(else_args);
            }
            Terminator::Return(v) => {
                self.byte(2);
                self.opt_operand(v.as_ref());
            }
            Terminator::Unreachable => self.byte(3),
            Terminator::Suspend { .. } => {
                return Err("a coroutine suspend point reached codegen".to_owned());
            }
        }
        Ok(())
    }

    fn stmt(&mut self, s: &Statement) -> Result<(), String> {
        match s {
            Statement::Assign { target, rvalue } => {
                self.byte(0);
                self.u(u64::from(target.0));
                self.rvalue(rvalue)?;
            }
            Statement::ArrayWrite {
                array,
                offset,
                index,
                value,
                elem_ty,
                len,
            } => {
                self.byte(1);
                self.u(u64::from(array.0));
                self.u(u64::from(*offset));
                self.operand(index);
                self.operand(value);
                self.ty(elem_ty);
                self.u(u64::from(*len));
            }
            Statement::StorageDead(l) => {
                self.byte(2);
                self.u(u64::from(l.0));
            }
            Statement::BufStore {
                buf,
                index,
                value,
                elem_ty,
            } => {
                self.byte(3);
                self.operand(buf);
                self.operand(index);
                self.operand(value);
                self.ty(elem_ty);
            }
            Statement::Loc(span, scope) => {
                self.byte(4);
                self.pos(*span);
                self.scope(*scope);
            }
            Statement::RawStore {
                addr,
                value,
                ty,
                volatile,
            } => {
                self.byte(5);
                self.operand(addr);
                self.operand(value);
                self.ty(ty);
                self.b(*volatile);
            }
            Statement::HeapStore {
                ptr,
                ty,
                index,
                value,
            } => {
                self.byte(6);
                self.operand(ptr);
                self.ty(ty);
                self.u(u64::from(*index));
                self.operand(value);
            }
            Statement::StaticStore { name, value, ty } => {
                self.byte(7);
                self.statik(name)?;
                self.operand(value);
                self.ty(ty);
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_lines)]
    fn rvalue(&mut self, r: &RValue) -> Result<(), String> {
        match r {
            RValue::Use(o) => {
                self.byte(0);
                self.operand(o);
            }
            RValue::BinOp {
                op,
                op_ty,
                lhs,
                rhs,
            } => {
                self.byte(1);
                self.byte(tags::index(&tags::OPS, op));
                self.ty(op_ty);
                self.operand(lhs);
                self.operand(rhs);
            }
            RValue::UnaryOp { op, op_ty, operand } => {
                self.byte(2);
                self.byte(tags::index(&tags::OPS, op));
                self.ty(op_ty);
                self.operand(operand);
            }
            RValue::Call {
                callee,
                args,
                ret_ty,
            } => {
                self.byte(3);
                self.func(*callee)?;
                self.operands(args);
                self.ty(ret_ty);
            }
            RValue::StructInit { ty, fields } => {
                self.byte(4);
                self.ty(ty);
                self.operands(fields);
            }
            RValue::FieldRead {
                target,
                index,
                field_ty,
            } => {
                self.byte(5);
                self.operand(target);
                self.u(u64::from(*index));
                self.ty(field_ty);
            }
            RValue::Cast {
                source,
                from_ty,
                to_ty,
            } => {
                self.byte(6);
                self.operand(source);
                self.ty(from_ty);
                self.ty(to_ty);
            }
            RValue::Bitcast {
                source,
                from_ty,
                to_ty,
            } => {
                self.byte(7);
                self.operand(source);
                self.ty(from_ty);
                self.ty(to_ty);
            }
            RValue::Select {
                cond,
                ty,
                then,
                other,
            } => {
                self.byte(25);
                self.operand(cond);
                self.ty(ty);
                self.operand(then);
                self.operand(other);
            }
            RValue::WithField {
                source,
                struct_ty,
                index,
                value,
            } => {
                self.byte(8);
                self.operand(source);
                self.ty(struct_ty);
                self.u(u64::from(*index));
                self.operand(value);
            }
            RValue::ArrayInit { elem_ty, elements } => {
                self.byte(9);
                self.ty(elem_ty);
                self.operands(elements);
            }
            RValue::ArrayIndex {
                array,
                offset,
                index,
                elem_ty,
                len,
            } => {
                self.byte(10);
                self.u(u64::from(array.0));
                self.u(u64::from(*offset));
                self.operand(index);
                self.ty(elem_ty);
                self.u(u64::from(*len));
            }
            RValue::FnAddr { callee, fn_ty } => {
                self.byte(11);
                self.func(*callee)?;
                self.ty(fn_ty);
            }
            RValue::StaticLoad { name, ty } => {
                self.byte(12);
                self.statik(name)?;
                self.ty(ty);
            }
            RValue::HeapBox { value, ty } => {
                self.byte(13);
                self.operand(value);
                self.ty(ty);
            }
            RValue::BufAlloc { elem_ty, len } => {
                self.byte(14);
                self.ty(elem_ty);
                self.operand(len);
            }
            RValue::RawLoad { addr, ty, volatile } => {
                self.byte(15);
                self.operand(addr);
                self.ty(ty);
                self.b(*volatile);
            }
            RValue::AddrOf(l) => {
                self.byte(16);
                self.u(u64::from(l.0));
            }
            RValue::StaticAddr(name) => {
                self.byte(17);
                self.statik(name)?;
            }
            RValue::SizeOf { ty, align } => {
                self.byte(18);
                self.ty(ty);
                self.b(*align);
            }
            RValue::BufLoad {
                buf,
                index,
                elem_ty,
            } => {
                self.byte(19);
                self.operand(buf);
                self.operand(index);
                self.ty(elem_ty);
            }
            RValue::BufAtomic {
                op,
                buf,
                index,
                args,
                elem_ty,
                order,
            } => {
                self.byte(20);
                self.byte(tag_of(&tags::ATOMICS, op)?);
                self.operand(buf);
                self.operand(index);
                self.operands(args);
                self.ty(elem_ty);
                self.byte(tag_of(&tags::ORDERS, order[0])?);
                self.byte(tag_of(&tags::ORDERS, order[1])?);
            }
            RValue::HeapLoad { ptr, ty } => {
                self.byte(21);
                self.operand(ptr);
                self.ty(ty);
            }
            RValue::HeapAlloc { ty } => {
                self.byte(22);
                self.ty(ty);
            }
            RValue::HeapField { ptr, ty, index } => {
                self.byte(23);
                self.operand(ptr);
                self.ty(ty);
                self.u(u64::from(*index));
            }
            RValue::CallIndirect {
                callee,
                args,
                arg_tys,
                ret_ty,
                abi,
            } => {
                self.byte(24);
                self.operand(callee);
                self.operands(args);
                self.tys(arg_tys);
                self.ty(ret_ty);
                self.abi(*abi);
            }
        }
        Ok(())
    }
}

fn tag_of(names: &[&str], name: &str) -> Result<u8, String> {
    names
        .iter()
        .position(|n| *n == name)
        .and_then(|i| u8::try_from(i).ok())
        .ok_or_else(|| format!("unknown atomic operation or ordering `{name}`"))
}
