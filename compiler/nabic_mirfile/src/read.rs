//! Reading a unit's file back into what the native backend compiles.

use crate::{Error, MAGIC, MAJOR, MINOR, Options, Unit, kind, tags};
use nabic_codegen::units::{Core, Plan};
use nabic_core::leb::read_uleb;
use nabic_core::{HashMap, HashSet};
use nabic_diagnostic::{SourceMap, Span};
use nabic_hir::{Repr, StructId};
use nabic_ir_common::{
    Abi, BlockId, ConstVal, Echo, FnFacts, FunctionId, LocalId, SimdOp, Summary,
};
use nabic_mir::{
    BasicBlock, Bind, CData, DebugTy, DebugTypes, FnDbg, Inlined, Link, LocalDecl, MirFunction,
    MirModule, MirStaticDef, MirTy, Operand, RValue, Scope, Statement, Target, TargetSpec,
    Terminator, UnionKind,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

type Res<T> = Result<T, Error>;

fn bad<T>(what: impl Into<String>) -> Res<T> {
    Err(Error::Malformed(what.into()))
}

/// The unit in `file`.
pub fn read(file: &[u8]) -> Res<Unit> {
    if file.len() < 16 || &file[..4] != MAGIC {
        return Err(Error::Magic);
    }
    let le16 = |at: usize| u16::from_le_bytes([file[at], file[at + 1]]);
    let le32 = |at: usize| u32::from_le_bytes(file[at..at + 4].try_into().expect("4 bytes"));
    let le64 = |at: usize| u64::from_le_bytes(file[at..at + 8].try_into().expect("8 bytes"));
    let (major, minor) = (le16(4), le16(6));
    if (major, minor) != (MAJOR, MINOR) {
        return Err(Error::Version(major, minor));
    }
    let n = le32(12) as usize;
    if file.len() < 16 + 24 * n {
        return bad("the section table");
    }
    let mut sections: HashMap<u32, &[u8]> = HashMap::default();
    for i in 0..n {
        let e = 16 + 24 * i;
        let at = usize::try_from(le64(e + 8)).ok();
        let len = usize::try_from(le64(e + 16)).ok();
        let Some(s) = at
            .zip(len)
            .and_then(|(a, l)| file.get(a..a.checked_add(l)?))
        else {
            return bad(format!("section {i} lies outside the file"));
        };
        if sections.insert(le32(e), s).is_some() {
            return bad(format!("two sections of kind {}", le32(e)));
        }
    }
    let section = |k: u32, name: &str| match sections.get(&k) {
        Some(s) => Ok(*s),
        None => bad(format!("no {name} section")),
    };

    let mut r = R::new(section(kind::STRINGS, "strings")?);
    let n = r.n()?;
    let mut strings = Vec::with_capacity(n.min(1 << 16));
    for _ in 0..n {
        let len = r.n()?;
        let bytes = r.raw(len)?;
        let Ok(s) = std::str::from_utf8(bytes) else {
            return bad("a string that is not UTF-8");
        };
        strings.push(s.to_owned());
    }
    if strings.first().is_some_and(|s| !s.is_empty()) {
        return bad("string 0 is not empty");
    }
    let strings = Arc::new(strings);

    let mut r = R::new(section(kind::TYPES, "types")?);
    r.strings = Arc::clone(&strings);
    let n = r.n()?;
    for _ in 0..n {
        let t = r.type_record()?;
        // The layout: size, align, offsets, roots, barrier.
        r.u()?;
        r.u()?;
        for _ in 0..2 {
            let k = r.n()?;
            for _ in 0..k {
                r.u()?;
            }
        }
        r.b()?;
        Arc::make_mut(&mut r.types).push(t);
    }
    let types = Arc::new(std::mem::take(&mut r.types));
    let at = |k: u32, name: &str| -> Res<R<'_>> {
        let mut r = R::new(section(k, name)?);
        r.strings = Arc::clone(&strings);
        r.types = Arc::clone(&types);
        Ok(r)
    };

    // files
    let mut r = at(kind::FILES, "files")?;
    let mut sources = SourceMap::new();
    let n = r.n()?;
    for i in 0..n {
        let path = r.str()?;
        // `add` keeps one id for a path and text added twice.
        let id = sources.add(path, format!("{i}"));
        if id as usize != i + 1 {
            return bad("the files");
        }
    }

    // unit
    let mut r = at(kind::UNIT, "unit")?;
    let producer = r.str()?;
    let name = r.str()?;
    let key = r.str()?;
    let std = r.b()?;
    let Some(level) = tags::OPT_LEVELS.get(usize::from(r.byte()?)) else {
        return bad("the optimization level");
    };
    let flags = r.u()?;
    let options = Options {
        opt_level: (*level).to_owned(),
        overflow_checks: flags & 1 != 0,
        debug: flags & 2 != 0,
        load_barrier: flags & 4 != 0,
    };
    let float_reassoc = flags & 8 != 0;
    let heap_names = flags & 16 != 0;
    let placeholder = r.str()?;
    let packages = r.pairs()?;
    let sha256 = r.pairs()?;
    let lib = r.opt_str()?;
    let prebuilt = r.list(R::str)?;
    let type_offset = r.u32()?;
    let c = r.b()?;
    let remap = r.pairs()?;
    sources.set_remap(
        remap
            .into_iter()
            .map(|(from, to)| (PathBuf::from(from), to))
            .collect(),
    );
    let link = Link {
        packages,
        sha256,
        lib,
        prebuilt,
        type_offset,
        c,
        ..Link::default()
    };

    // target
    let mut r = at(kind::TARGET, "target")?;
    let target_name = r.str()?;
    for _ in 0..6 {
        r.str()?;
    }
    r.byte()?;
    for _ in 0..3 {
        r.u()?;
    }
    r.byte()?;
    r.byte()?;
    for _ in 0..3 {
        r.str()?;
    }
    r.byte()?;
    r.b()?;
    let text = r.str()?;
    let spec = TargetSpec::from_nabion(&text, "<nabi-mir target>", &target_name)
        .map_err(|e| Error::Malformed(format!("the target: {e}")))?;

    // structs
    let mut r = at(kind::STRUCTS, "structs")?;
    let mut struct_names = HashMap::default();
    let mut struct_keys = HashMap::default();
    let mut reprs = BTreeMap::new();
    let mut unions = BTreeMap::new();
    let mut debug = DebugTypes::default();
    let n = r.n()?;
    for _ in 0..n {
        let id = r.u32()?;
        if r.b()? {
            let name = r.str()?;
            let fields = r.list(R::str)?;
            struct_names.insert(id, (name, fields));
        }
        if let Some(k) = r.opt_str()? {
            struct_keys.insert(id, k);
        }
        if r.b()? {
            let c = r.b()?;
            let transparent = r.b()?;
            let packed = r.b()?;
            let align = r.u32()?;
            let int = if r.b()? { Some(r.prim()?) } else { None };
            let Some(&c_kind) = tags::CKINDS.get(usize::from(r.byte()?)) else {
                return bad("a C kind");
            };
            reprs.insert(
                id,
                Repr {
                    c,
                    transparent,
                    packed,
                    align,
                    int,
                    c_kind,
                },
            );
        }
        if r.b()? {
            unions.insert(id, r.list(R::ty)?);
        }
        if r.b()? {
            debug.fields.insert(id, r.list(R::dty)?);
        }
    }
    let target = Target {
        spec: Arc::new(spec),
        reprs: Arc::new(reprs),
        unions: Arc::new(unions),
    };

    // GC types
    let mut r = at(kind::GC_TYPES, "GC types")?;
    r.u()?;
    let gc_tables = r.list(|r| {
        r.str()?;
        r.list(R::u32)
    })?;
    let mut names = Vec::new();
    while r.b()? {
        names.push((r.ty()?, r.str()?));
    }
    let heap_names = heap_names.then_some(names);

    if let Some(s) = sections.get(&kind::DEBUG) {
        let mut r = R::new(s);
        r.strings = Arc::clone(&strings);
        r.types = Arc::clone(&types);
        debug.any = r.variants()?;
    }

    // statics
    let mut r = at(kind::STATICS, "statics")?;
    let mut lazy_statics = HashMap::default();
    let n = r.n()?;
    let mut statics = Vec::with_capacity(n.min(1 << 16));
    for _ in 0..n {
        let name = r.str()?;
        r.str()?;
        let ty = r.ty()?;
        let flags = r.u()?;
        let init = r.konst()?;
        if let Some(sym) = r.opt_str()? {
            lazy_statics.insert(name.clone(), sym);
        }
        let span = r.pos()?;
        statics.push(MirStaticDef {
            name,
            ty,
            init,
            is_mut: flags & 1 != 0,
            is_extern: flags & 2 != 0,
            dll_import: flags & 4 != 0,
            init_fn: None,
            c: (flags & 8 != 0).then(|| CData {
                global: flags & 32 != 0,
                tls: flags & 16 != 0,
                ..CData::default()
            }),
            span,
        });
    }

    // functions
    let mut r = at(kind::FUNCTIONS, "functions")?;
    r.statics = statics.iter().map(|s| s.name.clone()).collect();
    r.debug = options.debug;
    let mut core = Core {
        placeholder,
        unit_of: HashMap::default(),
        index: HashMap::default(),
        own: vec![Vec::new()],
        shared: HashSet::default(),
        renamed: HashSet::default(),
        quiet: Arc::default(),
        reentrant: Arc::default(),
        entered: Arc::default(),
        lazy_statics,
        refs: vec![Vec::new()],
        statics: vec![
            statics
                .iter()
                .map(|s| s.name.clone())
                .collect::<BTreeSet<_>>(),
        ],
    };
    let (mut quiet, mut reentrant, mut entered) =
        (HashSet::default(), HashSet::default(), HashSet::default());
    let n = r.n()?;
    let mut functions = Vec::with_capacity(n.min(1 << 16));
    for i in 0..n {
        let (f, defined, flags) = r.function(&mut debug)?;
        let id = f.id;
        for (bit, set) in [
            (2, &mut quiet),
            (4, &mut reentrant),
            (8, &mut entered),
            (16, &mut core.shared),
            (32, &mut core.renamed),
        ] {
            if flags & bit != 0 {
                set.insert(id);
            }
        }
        if core.index.insert(id, i).is_some() {
            return bad(format!("function {} twice", id.0));
        }
        if defined {
            core.unit_of.insert(id, 0);
            core.own[0].push(id);
        } else {
            core.refs[0].push(id);
        }
        functions.push(f);
    }
    core.quiet = Arc::new(quiet);
    core.reentrant = Arc::new(reentrant);
    core.entered = Arc::new(entered);
    let own = core.own[0].clone();
    let plan = Plan {
        units: vec![nabic_codegen::units::Unit {
            name: name.clone(),
            fns: own,
            glue: false,
            std,
            key,
        }],
        gc_tables,
        core: Arc::new(core),
    };
    let module = MirModule {
        functions,
        statics,
        struct_names,
        struct_keys,
        debug,
        target,
        link,
        float_reassoc,
        heap_names,
        ..MirModule::default()
    };
    Ok(Unit {
        producer,
        name,
        options,
        module,
        plan,
        sources,
    })
}

struct R<'a> {
    buf: &'a [u8],
    at: usize,
    strings: Arc<Vec<String>>,
    types: Arc<Vec<MirTy>>,
    statics: Vec<String>,
    debug: bool,
}

impl<'a> R<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self {
            buf,
            at: 0,
            strings: Arc::default(),
            types: Arc::default(),
            statics: Vec::new(),
            debug: false,
        }
    }

    fn u(&mut self) -> Res<u64> {
        match read_uleb(self.buf, &mut self.at) {
            Some(v) => Ok(v),
            None => bad(format!("a number at byte {}", self.at)),
        }
    }

    fn u32(&mut self) -> Res<u32> {
        let v = self.u()?;
        u32::try_from(v).or_else(|_| bad(format!("{v} past 32 bits")))
    }

    fn n(&mut self) -> Res<usize> {
        let v = self.u()?;
        match usize::try_from(v) {
            // Each element is at least a byte.
            Ok(n) if n <= self.buf.len() - self.at.min(self.buf.len()) => Ok(n),
            _ => bad(format!("a count of {v}")),
        }
    }

    fn byte(&mut self) -> Res<u8> {
        let Some(&b) = self.buf.get(self.at) else {
            return bad("the end of a section");
        };
        self.at += 1;
        Ok(b)
    }

    fn b(&mut self) -> Res<bool> {
        match self.byte()? {
            0 => Ok(false),
            1 => Ok(true),
            v => bad(format!("{v} for a boolean")),
        }
    }

    fn raw(&mut self, n: usize) -> Res<&'a [u8]> {
        let Some(s) = self
            .at
            .checked_add(n)
            .and_then(|e| self.buf.get(self.at..e))
        else {
            return bad("bytes past the end of a section");
        };
        self.at += n;
        Ok(s)
    }

    fn list<T>(&mut self, mut f: impl FnMut(&mut Self) -> Res<T>) -> Res<Vec<T>> {
        let n = self.n()?;
        let mut v = Vec::with_capacity(n.min(1 << 16));
        for _ in 0..n {
            v.push(f(self)?);
        }
        Ok(v)
    }

    fn str(&mut self) -> Res<String> {
        let i = self.u()?;
        match usize::try_from(i).ok().and_then(|i| self.strings.get(i)) {
            Some(s) => Ok(s.clone()),
            None => bad(format!("string {i}")),
        }
    }

    fn opt_str(&mut self) -> Res<Option<String>> {
        Ok(if self.b()? { Some(self.str()?) } else { None })
    }

    fn pairs(&mut self) -> Res<Vec<(String, String)>> {
        self.list(|r| Ok((r.str()?, r.str()?)))
    }

    fn pos(&mut self) -> Res<Span> {
        Ok(Span {
            file: self.u32()?,
            line: self.u32()?,
            col: self.u32()?,
            start: self.u32()?,
            end: self.u32()?,
        })
    }

    fn scope(&mut self) -> Res<Scope> {
        Ok(Scope {
            id: self.u32()?,
            parent: self.u32()?,
        })
    }

    fn local(&mut self) -> Res<LocalId> {
        Ok(LocalId(self.u32()?))
    }

    fn locals(&mut self) -> Res<Vec<LocalId>> {
        self.list(Self::local)
    }

    fn prim(&mut self) -> Res<nabic_ir_common::PrimTy> {
        match tags::PRIMS.get(usize::from(self.byte()?)) {
            Some(p) => Ok(*p),
            None => bad("a primitive type"),
        }
    }

    fn op(&mut self) -> Res<nabic_ir_common::PrimOp> {
        match tags::OPS.get(usize::from(self.byte()?)) {
            Some(p) => Ok(*p),
            None => bad("an operator"),
        }
    }

    fn tagged<T: Copy>(&mut self, all: &[T], what: &str) -> Res<T> {
        match all.get(usize::from(self.byte()?)) {
            Some(v) => Ok(*v),
            None => bad(what.to_owned()),
        }
    }

    fn ty(&mut self) -> Res<MirTy> {
        let i = self.u()?;
        match usize::try_from(i).ok().and_then(|i| self.types.get(i)) {
            Some(t) => Ok(t.clone()),
            None => bad(format!("type {i}")),
        }
    }

    fn tys(&mut self) -> Res<Vec<MirTy>> {
        self.list(Self::ty)
    }

    /// A type record's tag and operands, which name earlier records only.
    fn type_record(&mut self) -> Res<MirTy> {
        Ok(match self.byte()? {
            0 => MirTy::Unit,
            1 => MirTy::Prim(self.prim()?),
            2 => MirTy::Any,
            3 => MirTy::Tuple(self.tys()?),
            4 => {
                let id = StructId(self.u32()?);
                MirTy::Struct(id, self.tys()?)
            }
            5 => {
                let e = self.ty()?;
                MirTy::Array(Box::new(e), self.u32()?)
            }
            6 => {
                let ps = self.tys()?;
                MirTy::Fn(ps, Box::new(self.ty()?))
            }
            7 => MirTy::GcRef,
            8 => {
                let vs = self.list(|r| Ok((r.u32()?, r.ty()?)))?;
                let words = self.u32()?;
                let k = if self.b()? {
                    UnionKind::Plain
                } else {
                    UnionKind::Sum
                };
                MirTy::Union(vs, words, k)
            }
            t => return bad(format!("type tag {t}")),
        })
    }

    #[allow(clippy::cast_possible_wrap)]
    fn konst(&mut self) -> Res<ConstVal> {
        Ok(match self.byte()? {
            0 => ConstVal::Unit,
            1 => ConstVal::Bool(self.b()?),
            2 => {
                let value = self.wide()? as i128;
                ConstVal::Int {
                    value,
                    ty: self.prim()?,
                }
            }
            3 => {
                let value = self.wide()?;
                ConstVal::UInt {
                    value,
                    ty: self.prim()?,
                }
            }
            4 => {
                let bits = self.u()?;
                ConstVal::Float {
                    bits,
                    ty: self.prim()?,
                }
            }
            5 => ConstVal::Char(self.u32()?),
            6 => ConstVal::Str(self.str()?),
            7 => {
                let n = self.n()?;
                ConstVal::Bytes(self.raw(n)?.to_vec())
            }
            8 => ConstVal::None,
            t => return bad(format!("constant tag {t}")),
        })
    }

    fn wide(&mut self) -> Res<u128> {
        let lo = self.u()?;
        let hi = self.u()?;
        Ok(u128::from(hi) << 64 | u128::from(lo))
    }

    fn operand(&mut self) -> Res<Operand> {
        Ok(match self.byte()? {
            0 => Operand::Const(self.konst()?),
            1 => Operand::Copy(self.local()?),
            t => return bad(format!("operand tag {t}")),
        })
    }

    fn operands(&mut self) -> Res<Vec<Operand>> {
        self.list(Self::operand)
    }

    fn opt_operand(&mut self) -> Res<Option<Operand>> {
        Ok(if self.b()? {
            Some(self.operand()?)
        } else {
            None
        })
    }

    fn abi(&mut self) -> Res<Abi> {
        Ok(match self.byte()? {
            0 => Abi::Nabi,
            1 => Abi::C {
                variadic: self.b()?,
                system: self.b()?,
            },
            t => return bad(format!("ABI tag {t}")),
        })
    }

    fn simd(&mut self) -> Res<SimdOp> {
        Ok(match self.byte()? {
            0 => SimdOp::Bin(self.op()?),
            1 => SimdOp::Un(self.op()?),
            2 => SimdOp::Min,
            3 => SimdOp::Max,
            4 => SimdOp::Abs,
            5 => SimdOp::Select,
            6 => SimdOp::Load,
            7 => SimdOp::Store,
            8 => SimdOp::Splat,
            9 => SimdOp::Sum,
            10 => SimdOp::Any,
            11 => SimdOp::All,
            12 => SimdOp::Count,
            t => return bad(format!("vector operation tag {t}")),
        })
    }

    fn dty(&mut self) -> Res<DebugTy> {
        Ok(match self.byte()? {
            0 => DebugTy::Mir(self.ty()?),
            1 => {
                let name = self.str()?;
                let t = self.ty()?;
                DebugTy::Sum(name, t, self.variants()?)
            }
            2 => {
                let name = self.str()?;
                DebugTy::Buf(name, Box::new(self.dty()?))
            }
            3 => DebugTy::Any,
            4 => {
                let name = self.str()?;
                DebugTy::Boxed(name, Box::new(self.dty()?))
            }
            5 => DebugTy::Cell(Box::new(self.dty()?)),
            6 => {
                let name = self.str()?;
                let t = self.ty()?;
                DebugTy::Closure(name, t, Box::new(self.dty()?))
            }
            7 => DebugTy::At(Box::new(self.dty()?)),
            t => return bad(format!("debug type tag {t}")),
        })
    }

    fn variants(&mut self) -> Res<Vec<(u32, String, DebugTy)>> {
        self.list(|r| Ok((r.u32()?, r.str()?, r.dty()?)))
    }

    fn func(&mut self) -> Res<FunctionId> {
        Ok(FunctionId(self.u32()?))
    }

    fn statik(&mut self) -> Res<String> {
        let i = self.u()?;
        match usize::try_from(i).ok().and_then(|i| self.statics.get(i)) {
            Some(s) => Ok(s.clone()),
            None => bad(format!("static {i}")),
        }
    }

    /// A function record: the function, whether the unit defines it, its
    /// flags. Its `-g` local types go into `debug`.
    fn function(&mut self, debug: &mut DebugTypes) -> Res<(MirFunction, bool, u64)> {
        let id = self.func()?;
        let name = self.str()?;
        self.str()?;
        let defined = self.b()?;
        let flags = self.u()?;
        let linkage = self.tagged(&tags::LINKAGES, "a linkage")?;
        let role = self.tagged(&tags::ROLES, "a function role")?;
        let inline = self.tagged(&tags::INLINES, "an inline hint")?;
        let abi = self.abi()?;
        let export_name = self.opt_str()?;
        let link_name = self.opt_str()?;
        let wasm_import = if self.b()? {
            Some((self.str()?, self.str()?))
        } else {
            None
        };
        let mono_args = self.opt_str()?;
        let on_panic = if self.b()? { Some(self.konst()?) } else { None };
        let summary = Summary {
            flags: self.u32()?,
            keeps_none: self.u()?,
            returns: self.u()?,
            echo: Echo {
                field: self.u32()?,
                param: self.u32()?,
                changed: self.u()?,
            },
        };
        let simd = if self.b()? { Some(self.simd()?) } else { None };
        let facts = FnFacts {
            abi,
            linkage,
            export_name,
            wasm_import,
            link_name,
            role,
            mono_args,
            track_caller: flags & 64 != 0,
            no_safepoint: flags & 128 != 0,
            errno: flags & 256 != 0,
            leaf: flags & 512 != 0,
            on_panic,
            inline,
            summary,
            simd,
        };
        let span = self.pos()?;
        let params = self.locals()?;
        let param_tys = self.tys()?;
        let ret_ty = self.ty()?;
        let strips = self.list(R::u32)?;
        let mut f = MirFunction {
            id,
            def_id: None,
            name,
            params,
            locals: Vec::new(),
            blocks: Vec::new(),
            param_tys,
            ret_ty,
            span,
            facts,
            strips,
            handed: Vec::new(),
            pins: Vec::new(),
            dbg: FnDbg::default(),
        };
        if defined {
            self.body(&mut f, debug)?;
        }
        Ok((f, defined, flags))
    }

    fn body(&mut self, f: &mut MirFunction, debug: &mut DebugTypes) -> Res<()> {
        f.locals = self.list(|r| {
            Ok(LocalDecl {
                id: r.local()?,
                name: r.opt_str()?,
                ty: r.ty()?,
            })
        })?;
        f.pins = self.locals()?;
        f.blocks = self.list(Self::block)?;
        f.dbg.binds = self.list(|r| {
            Ok(Bind {
                local: r.local()?,
                value: r.opt_operand()?,
                parts: r.list(Self::opt_operand)?,
                line: r.u32()?,
                scope: r.scope()?,
            })
        })?;
        f.dbg.inlined = self.list(|r| {
            Ok(Inlined {
                scope: r.u32()?,
                parent: r.u32()?,
                name: r.str()?,
                decl: r.pos()?,
                call: r.pos()?,
                params: r.locals()?,
            })
        })?;
        f.dbg.decls = self.list(|r| Ok((r.local()?, r.u32()?, r.scope()?)))?;
        if self.debug {
            let n = self.n()?;
            for _ in 0..n {
                let l = self.local()?;
                debug.locals.insert((f.id, l), self.dty()?);
            }
        }
        Ok(())
    }

    fn block(&mut self) -> Res<BasicBlock> {
        let id = BlockId(self.u32()?);
        let params = self.locals()?;
        // The headers of the polled back edges leaving it: nabic's
        // backend finds them itself.
        self.list(Self::u32)?;
        let stmts = self.list(Self::stmt)?;
        let terminator = match self.byte()? {
            0 => Terminator::Goto {
                target: BlockId(self.u32()?),
                args: self.operands()?,
            },
            1 => Terminator::If {
                cond: self.operand()?,
                then_bb: BlockId(self.u32()?),
                then_args: self.operands()?,
                else_bb: BlockId(self.u32()?),
                else_args: self.operands()?,
            },
            2 => Terminator::Return(self.opt_operand()?),
            3 => Terminator::Unreachable,
            t => return bad(format!("terminator tag {t}")),
        };
        Ok(BasicBlock {
            id,
            params,
            stmts,
            terminator,
        })
    }

    fn stmt(&mut self) -> Res<Statement> {
        Ok(match self.byte()? {
            0 => Statement::Assign {
                target: self.local()?,
                rvalue: self.rvalue()?,
            },
            1 => Statement::ArrayWrite {
                array: self.local()?,
                offset: self.u32()?,
                index: self.operand()?,
                value: self.operand()?,
                elem_ty: self.ty()?,
                len: self.u32()?,
            },
            2 => Statement::StorageDead(self.local()?),
            3 => Statement::BufStore {
                buf: self.operand()?,
                index: self.operand()?,
                value: self.operand()?,
                elem_ty: self.ty()?,
            },
            4 => Statement::Loc(self.pos()?, self.scope()?),
            5 => Statement::RawStore {
                addr: self.operand()?,
                value: self.operand()?,
                ty: self.ty()?,
                volatile: self.b()?,
            },
            6 => Statement::HeapStore {
                ptr: self.operand()?,
                ty: self.ty()?,
                index: self.u32()?,
                value: self.operand()?,
            },
            7 => Statement::StaticStore {
                name: self.statik()?,
                value: self.operand()?,
                ty: self.ty()?,
            },
            t => return bad(format!("statement tag {t}")),
        })
    }

    fn rvalue(&mut self) -> Res<RValue> {
        Ok(match self.byte()? {
            0 => RValue::Use(self.operand()?),
            1 => RValue::BinOp {
                op: self.op()?,
                op_ty: self.ty()?,
                lhs: self.operand()?,
                rhs: self.operand()?,
            },
            2 => RValue::UnaryOp {
                op: self.op()?,
                op_ty: self.ty()?,
                operand: self.operand()?,
            },
            3 => RValue::Call {
                callee: self.func()?,
                args: self.operands()?,
                ret_ty: self.ty()?,
            },
            4 => RValue::StructInit {
                ty: self.ty()?,
                fields: self.operands()?,
            },
            5 => RValue::FieldRead {
                target: self.operand()?,
                index: self.u32()?,
                field_ty: self.ty()?,
            },
            6 => RValue::Cast {
                source: self.operand()?,
                from_ty: self.ty()?,
                to_ty: self.ty()?,
            },
            7 => RValue::Bitcast {
                source: self.operand()?,
                from_ty: self.ty()?,
                to_ty: self.ty()?,
            },
            8 => RValue::WithField {
                source: self.operand()?,
                struct_ty: self.ty()?,
                index: self.u32()?,
                value: self.operand()?,
            },
            9 => RValue::ArrayInit {
                elem_ty: self.ty()?,
                elements: self.operands()?,
            },
            10 => RValue::ArrayIndex {
                array: self.local()?,
                offset: self.u32()?,
                index: self.operand()?,
                elem_ty: self.ty()?,
                len: self.u32()?,
            },
            11 => RValue::FnAddr {
                callee: self.func()?,
                fn_ty: self.ty()?,
            },
            12 => RValue::StaticLoad {
                name: self.statik()?,
                ty: self.ty()?,
            },
            13 => RValue::HeapBox {
                value: self.operand()?,
                ty: self.ty()?,
            },
            14 => RValue::BufAlloc {
                elem_ty: self.ty()?,
                len: self.operand()?,
            },
            15 => RValue::RawLoad {
                addr: self.operand()?,
                ty: self.ty()?,
                volatile: self.b()?,
            },
            16 => RValue::AddrOf(self.local()?),
            17 => RValue::StaticAddr(self.statik()?),
            18 => RValue::SizeOf {
                ty: self.ty()?,
                align: self.b()?,
            },
            19 => RValue::BufLoad {
                buf: self.operand()?,
                index: self.operand()?,
                elem_ty: self.ty()?,
            },
            20 => {
                let op = self.tagged(&tags::ATOMICS, "an atomic operation")?;
                let buf = self.operand()?;
                let index = self.operand()?;
                let args = self.operands()?;
                let elem_ty = self.ty()?;
                let order = [
                    self.tagged(&tags::ORDERS, "a memory ordering")?,
                    self.tagged(&tags::ORDERS, "a memory ordering")?,
                ];
                RValue::BufAtomic {
                    op,
                    buf,
                    index,
                    args,
                    elem_ty,
                    order,
                }
            }
            21 => RValue::HeapLoad {
                ptr: self.operand()?,
                ty: self.ty()?,
            },
            22 => RValue::HeapAlloc { ty: self.ty()? },
            23 => RValue::HeapField {
                ptr: self.operand()?,
                ty: self.ty()?,
                index: self.u32()?,
            },
            25 => RValue::Select {
                cond: self.operand()?,
                ty: self.ty()?,
                then: self.operand()?,
                other: self.operand()?,
            },
            24 => RValue::CallIndirect {
                callee: self.operand()?,
                args: self.operands()?,
                arg_tys: self.tys()?,
                ret_ty: self.ty()?,
                abi: self.abi()?,
            },
            t => return bad(format!("rvalue tag {t}")),
        })
    }
}
