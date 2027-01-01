//! The library's collected stage serialized, so a build of
//! the same library skips collecting it. Borrows into the items are
//! written as (item, member) positions and re-borrowed on read.

use crate::lower::collect::{Collected, Intrinsic};
use crate::lower::{AstEnumDef, AstStructDef, Expr, FnDef, Item, Program, Ty};
use crate::lower::{
    ClosureSink, Impl, Impls, InstanceWarns, MethodOrFn, MethodTarget, ShapeHandler, SomeType,
    TypeDefs, TypeNames,
};
use nabic_ast::{ExternItem, ImplItem, TraitDef, TraitItem};
use nabic_core::HashMap;
use nabic_core::codec::{Codec, Dec, Enc, Keep};
use nabic_core::{codec_enum, codec_struct};
use std::borrow::Cow;

/// The library's stage of a compile (`HirInput::library`).
pub struct LibraryStage {
    pub(crate) c: Collected<'static>,
    pub(crate) lib: &'static Program,
    pub(crate) type_names: [Vec<String>; 2],
}

impl std::fmt::Debug for LibraryStage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LibraryStage").finish_non_exhaustive()
    }
}

impl LibraryStage {
    /// The library's items (spans by this compile's file ids).
    #[must_use]
    pub const fn items(&self) -> &'static Program {
        self.lib
    }

    /// Write the stage; `false` if it borrows something outside the
    /// library's items. Bodies are read back lazily (`Dec::keep`).
    #[must_use]
    pub fn enc(&self, e: &mut Enc) -> bool {
        e.lazy = true;
        let at = Locs::of(self.lib);
        let impls = &self.c.t.impls;
        enc_groups(&self.lib.items, ITEM_GROUPS, e, Codec::enc);
        enc_groups(&impls.all, IMPL_GROUPS, e, Codec::enc);
        enc_blob(e, |b| {
            impls.by_target.enc(b);
            impls.by_trait.enc(b);
            impls.generic_of.enc(b);
            impls.generic_with.enc(b);
        });
        let mut methods: Vec<_> = self.c.t.generic_methods.iter().collect();
        methods.sort_by(|a, b| a.0.cmp(b.0));
        // As `((String, String), Vec<GenericMethod>)`.
        enc_groups(&methods, METHOD_GROUPS, e, |(k, v), e| {
            k.enc(e);
            v.enc(e);
        });
        self.type_names.enc(e);
        enc_collected(&self.c, &at, e).is_some()
    }

    /// Read a stage back; its items live for the process. Items, impls,
    /// generic methods and borrow-free tables decode in parallel.
    pub fn dec(d: &mut Dec<'_>) -> Option<Self> {
        let keep = d.keep.clone()?;
        let keep = &keep;
        let items = groups(d)?;
        let impls = groups(d)?;
        let index = d.bytes()?;
        let methods = groups(d)?;
        let type_names = Codec::dec(d)?;
        let (fns, infos, plain) = (d.bytes()?, d.bytes()?, d.bytes()?);
        let files = d.files;
        let (index_out, fns_out, infos_out, plain_out) = (slot(), slot(), slot(), slot());
        let items_out: Vec<_> = items.iter().map(|_| slot()).collect();
        let all_out: Vec<_> = impls.iter().map(|_| slot()).collect();
        let methods_out: Vec<_> = methods.iter().map(|_| slot()).collect();
        let mut jobs: Vec<Box<dyn Fn() + Sync + '_>> = vec![
            Box::new(|| put(&index_out, dec_blob::<ImplIndex>(index, files, keep))),
            Box::new(|| put(&fns_out, dec_blob(fns, files, keep))),
            Box::new(|| put(&infos_out, dec_blob(infos, files, keep))),
            Box::new(|| {
                let mut d = Dec::new(plain);
                d.files = files;
                d.keep = Some(keep.clone());
                put(&plain_out, dec_plain(&mut d).filter(|_| d.done()));
            }),
        ];
        dec_groups::<Item>(&mut jobs, &items, &items_out, files, keep);
        dec_groups(&mut jobs, &impls, &all_out, files, keep);
        dec_groups(&mut jobs, &methods, &methods_out, files, keep);
        nabic_core::pool::each(jobs.len(), nabic_core::jobs(), STACK, |i| jobs[i]());
        drop(jobs);
        let mut c = take(plain_out)?;
        c.t.fn_table = take(fns_out)?;
        c.t.method_info = take(infos_out)?;
        let items = take_all(items_out);
        let all = take_all(all_out);
        let index = take(index_out);
        let methods = take_all(methods_out);
        let lib: &'static Program = Box::leak(Box::new(Program {
            items: items?,
            ..Program::default()
        }));
        dec_borrows(lib, d, &mut c)?;
        let (by_target, by_trait, generic_of, generic_with) = index?;
        c.t.impls = Impls {
            all: all?,
            by_target,
            by_trait,
            generic_of,
            generic_with,
        };
        c.t.generic_methods = methods?.into_iter().collect();
        Some(Self { c, lib, type_names })
    }
}

type ImplIndex = (
    HashMap<MethodTarget, Vec<usize>>,
    HashMap<String, Vec<usize>>,
    HashMap<String, Vec<usize>>,
    HashMap<String, Vec<usize>>,
);

/// The stack of a decoding job: the parse jobs' (items nest as deep as
/// they parsed).
const STACK: usize = nabic_core::pool::STACK;

/// Where a decoding job leaves its value.
type Slot<T> = std::sync::Mutex<Option<T>>;

const fn slot<T>() -> Slot<T> {
    std::sync::Mutex::new(None)
}

fn put<T>(s: &Slot<T>, v: Option<T>) {
    *s.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = v;
}

fn take<T>(s: Slot<T>) -> Option<T> {
    s.into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// What `write` writes, as bytes of its own (decoded apart, `dec_blob`).
fn enc_blob(e: &mut Enc, write: impl FnOnce(&mut Enc)) {
    let mut b = Enc::new(e.spans);
    b.lazy = e.lazy;
    write(&mut b);
    merge_files(&b, e);
    e.bytes(&b.buf);
}

fn dec_blob<T: Codec>(bytes: &[u8], files: Option<&[u32]>, keep: &Keep) -> Option<T> {
    let mut d = Dec::new(bytes);
    d.files = files;
    d.keep = Some(keep.clone());
    let v = T::dec(&mut d)?;
    d.done().then_some(v)
}

fn merge_files(from: &Enc, e: &mut Enc) {
    for f in &from.files {
        if !e.files.contains(f) {
            e.files.push(*f);
        }
    }
}

/// Groups of about the same size, decoded in parallel: of the items,
/// of the impls, of the generic methods.
const ITEM_GROUPS: usize = 16;
const IMPL_GROUPS: usize = 8;
const METHOD_GROUPS: usize = 4;

/// `items` (each as `write` writes it) in `n` groups, each its item
/// count and bytes.
fn enc_groups<T>(items: &[T], n: usize, e: &mut Enc, write: impl Fn(&T, &mut Enc)) {
    // All in one buffer: each item's end and size, the groups slices of it.
    let mut all = Enc::new(e.spans);
    all.lazy = e.lazy;
    let ends: Vec<(usize, usize)> = items
        .iter()
        .map(|item| {
            let lazy = all.lazy_bytes;
            let start = all.buf.len();
            write(item, &mut all);
            let end = all.buf.len();
            // Sized by what a read decodes (not the lazy values).
            (end, end - start - (all.lazy_bytes - lazy))
        })
        .collect();
    merge_files(&all, e);
    let total: usize = ends.iter().map(|&(_, size)| size).sum();
    let per = total.div_ceil(n).max(1);
    // (items, end)
    let mut groups: Vec<(u64, usize)> = Vec::new();
    let mut size = 0;
    for &(end, s) in &ends {
        if groups.is_empty() || size >= per {
            groups.push((0, 0));
            size = 0;
        }
        let g = groups.last_mut().expect("a group");
        g.0 += 1;
        g.1 = end;
        size += s;
    }
    e.u(groups.len() as u64);
    let mut start = 0;
    for &(n, end) in &groups {
        e.u(n);
        e.bytes(&all.buf[start..end]);
        start = end;
    }
}

/// The groups `enc_groups` wrote: item count and bytes.
fn groups<'a>(d: &mut Dec<'a>) -> Option<Vec<(usize, &'a [u8])>> {
    let groups = usize::try_from(d.u()?).ok()?;
    (0..groups)
        .map(|_| Some((usize::try_from(d.u()?).ok()?, d.bytes()?)))
        .collect()
}

/// A job decoding each of `groups` into its slot of `out`.
fn dec_groups<'a, T: Codec + Send>(
    jobs: &mut Vec<Box<dyn Fn() + Sync + 'a>>,
    groups: &'a [(usize, &'a [u8])],
    out: &'a [Slot<Vec<T>>],
    files: Option<&'a [u32]>,
    keep: &'a Keep,
) {
    for (&(n, bytes), out) in groups.iter().zip(out) {
        jobs.push(Box::new(move || {
            let mut d = Dec::new(bytes);
            d.files = files;
            d.keep = Some(keep.clone());
            let items: Option<Vec<T>> = (0..n).map(|_| T::dec(&mut d)).collect();
            put(out, items.filter(|_| d.done()));
        }));
    }
}

/// The values of `slots`, in order.
fn take_all<T>(slots: Vec<Slot<Vec<T>>>) -> Option<Vec<T>> {
    let mut items = Vec::new();
    for s in slots {
        items.extend(take(s)?);
    }
    Some(items)
}

/// What a borrowed AST node is.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Kind {
    Fn,
    Struct,
    Union,
    Enum,
    Trait,
    Ty,
    Expr,
}

/// No member: the item itself.
const WHOLE: u32 = u32::MAX;

/// Where each borrowable node of a program is: (item, member).
struct Locs(HashMap<(Kind, usize), (u32, u32)>);

fn addr<T>(r: &T) -> usize {
    std::ptr::from_ref(r) as usize
}

impl Locs {
    fn of(p: &Program) -> Self {
        let mut m = HashMap::default();
        for (i, item) in (0u32..).zip(&p.items) {
            let mut put = |k: Kind, a: usize, j: u32| {
                m.insert((k, a), (i, j));
            };
            match item {
                Item::Fn(f) => put(Kind::Fn, addr(f), WHOLE),
                Item::Struct(s) => put(Kind::Struct, addr(s), WHOLE),
                Item::Union(u) => put(Kind::Union, addr(u), WHOLE),
                Item::Enum(e) => put(Kind::Enum, addr(e), WHOLE),
                Item::Trait(t) => {
                    put(Kind::Trait, addr(t), WHOLE);
                    for (j, ti) in (0u32..).zip(&t.items) {
                        if let TraitItem::Method(f) = ti {
                            put(Kind::Fn, addr(f), j);
                        }
                    }
                }
                Item::Impl(im) => {
                    for (j, ii) in (0u32..).zip(&im.items) {
                        if let ImplItem::Method(f) = ii {
                            put(Kind::Fn, addr(f), j);
                        }
                    }
                }
                Item::Static(s) => {
                    put(Kind::Ty, addr(&s.ty), WHOLE);
                    if let Some(v) = &s.value {
                        put(Kind::Expr, addr(v), WHOLE);
                    }
                }
                Item::Extern(b) => {
                    for (j, xi) in (0u32..).zip(&b.items) {
                        match xi {
                            ExternItem::Fn(f) => put(Kind::Fn, addr(f), j),
                            ExternItem::Static(s) => {
                                put(Kind::Ty, addr(&s.ty), j);
                                if let Some(v) = &s.value {
                                    put(Kind::Expr, addr(v), j);
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        Self(m)
    }

    fn enc<T>(&self, kind: Kind, r: &T, e: &mut Enc) -> Option<()> {
        let &(item, member) = self.0.get(&(kind, addr(r)))?;
        e.u(u64::from(item));
        e.u(u64::from(member));
        Some(())
    }
}

/// A node `Locs` put at (item, member) of `p`.
trait Located: Sized + 'static {
    fn find(item: &'static Item, member: u32) -> Option<&'static Self>;

    fn read(p: &'static Program, d: &mut Dec<'_>) -> Option<&'static Self> {
        let i = usize::try_from(d.u()?).ok()?;
        let j = u32::try_from(d.u()?).ok()?;
        Self::find(p.items.get(i)?, j)
    }
}

impl Located for FnDef {
    fn find(item: &'static Item, j: u32) -> Option<&'static Self> {
        let j_ = j as usize;
        match item {
            Item::Fn(f) if j == WHOLE => Some(f),
            Item::Trait(t) => match t.items.get(j_)? {
                TraitItem::Method(f) => Some(f),
                _ => None,
            },
            Item::Impl(im) => match im.items.get(j_)? {
                ImplItem::Method(f) => Some(f),
                _ => None,
            },
            Item::Extern(b) => match b.items.get(j_)? {
                ExternItem::Fn(f) => Some(f),
                ExternItem::Static(_) => None,
            },
            _ => None,
        }
    }
}

impl Located for AstStructDef {
    fn find(item: &'static Item, j: u32) -> Option<&'static Self> {
        match item {
            Item::Struct(s) if j == WHOLE => Some(s),
            _ => None,
        }
    }
}

impl Located for nabic_ast::UnionDef {
    fn find(item: &'static Item, j: u32) -> Option<&'static Self> {
        match item {
            Item::Union(u) if j == WHOLE => Some(u),
            _ => None,
        }
    }
}

impl Located for AstEnumDef {
    fn find(item: &'static Item, j: u32) -> Option<&'static Self> {
        match item {
            Item::Enum(e) if j == WHOLE => Some(e),
            _ => None,
        }
    }
}

impl Located for TraitDef {
    fn find(item: &'static Item, j: u32) -> Option<&'static Self> {
        match item {
            Item::Trait(t) if j == WHOLE => Some(t),
            _ => None,
        }
    }
}

/// A static's declaration at (item, member).
fn static_at(item: &'static Item, j: u32) -> Option<&'static nabic_ast::StaticDef> {
    match item {
        Item::Static(s) if j == WHOLE => Some(s),
        Item::Extern(b) => match b.items.get(j as usize)? {
            ExternItem::Static(s) => Some(s),
            ExternItem::Fn(_) => None,
        },
        _ => None,
    }
}

impl Located for Ty {
    fn find(item: &'static Item, j: u32) -> Option<&'static Self> {
        static_at(item, j).map(|s| &s.ty)
    }
}

impl Located for Expr {
    fn find(item: &'static Item, j: u32) -> Option<&'static Self> {
        static_at(item, j)?.value.as_ref()
    }
}

fn enc_refs<'a, K: Codec + Ord + 'a, T: 'a>(
    m: impl IntoIterator<Item = (&'a K, &'a &'a T)>,
    k: Kind,
    at: &Locs,
    e: &mut Enc,
) -> Option<()> {
    let mut v: Vec<(&K, &&T)> = m.into_iter().collect();
    v.sort_by(|a, b| a.0.cmp(b.0));
    e.u(v.len() as u64);
    for (key, r) in v {
        key.enc(e);
        at.enc(k, *r, e)?;
    }
    Some(())
}

fn dec_refs<K: Codec + Eq + std::hash::Hash, T: Located>(
    p: &'static Program,
    d: &mut Dec<'_>,
) -> Option<HashMap<K, &'static T>> {
    let n = d.u()?;
    let mut m = HashMap::default();
    for _ in 0..n {
        let key = K::dec(d)?;
        m.insert(key, T::read(p, d)?);
    }
    Some(m)
}

fn enc_list<T>(v: &[(impl Codec, &T)], k: Kind, at: &Locs, e: &mut Enc) -> Option<()> {
    e.u(v.len() as u64);
    for (id, r) in v {
        id.enc(e);
        at.enc(k, *r, e)?;
    }
    Some(())
}

fn dec_list<I: Codec, T: Located>(
    p: &'static Program,
    d: &mut Dec<'_>,
) -> Option<Vec<(I, &'static T)>> {
    let n = d.u()?;
    (0..n).map(|_| Some((I::dec(d)?, T::read(p, d)?))).collect()
}

/// Borrow-free data first as its own bytes (`dec_plain`, decoded in
/// parallel), then the borrows. Leaf indexes, `auto_memo`,
/// `bound_methods` / `bound_traits` and root flags restart per stage.
fn enc_collected(c: &Collected<'_>, at: &Locs, e: &mut Enc) -> Option<()> {
    let t = &c.t;
    enc_blob(e, |e| t.fn_table.enc(e));
    enc_blob(e, |e| t.method_info.enc(e));
    enc_blob(e, |e| enc_plain(c, e));
    enc_refs(&t.defs.generic_structs, Kind::Struct, at, e)?;
    enc_refs(&t.defs.generic_unions, Kind::Union, at, e)?;
    enc_refs(&t.defs.generic_enums, Kind::Enum, at, e)?;
    enc_refs(&t.generic_fns, Kind::Fn, at, e)?;
    e.u(t.decls.len() as u64);
    for d in &t.decls {
        match d {
            MethodOrFn::Fn(f) => {
                e.u(0);
                at.enc(Kind::Fn, *f, e)?;
            }
            MethodOrFn::Method {
                fn_def,
                self_ty,
                module,
                key,
                subst,
                default,
            } => {
                match fn_def {
                    Cow::Borrowed(f) => {
                        e.u(1);
                        at.enc(Kind::Fn, *f, e)?;
                    }
                    Cow::Owned(f) => {
                        e.u(2);
                        f.enc(e);
                    }
                }
                self_ty.enc(e);
                module.enc(e);
                key.enc(e);
                subst.enc(e);
                e.u(u64::from(*default));
            }
        }
    }
    enc_list(&c.enum_decls, Kind::Enum, at, e)?;
    enc_list(&c.struct_decls, Kind::Struct, at, e)?;
    e.u(c.static_asts.len() as u64);
    for (ty, module) in &c.static_asts {
        at.enc(Kind::Ty, *ty, e)?;
        module.enc(e);
    }
    enc_refs(&c.trait_defs, Kind::Trait, at, e)
}

/// The plain part but `fn_table` and `method_info` (bytes of their own).
fn enc_plain(c: &Collected<'_>, e: &mut Enc) {
    let t = &c.t;
    t.extern_fns.enc(e);
    t.method_table.enc(e);
    t.key_of.enc(e);
    t.infer_ret.enc(e);
    t.may_diverge.enc(e);
    let defs = &t.defs;
    defs.structs.enc(e);
    defs.struct_table.enc(e);
    defs.enums.enc(e);
    defs.enum_table.enc(e);
    defs.defaulted_leaves.enc(e);
    t.consts.enc(e);
    t.intrinsics.enc(e);
    t.generic_intrinsics.enc(e);
    t.extern_fn_ids.enc(e);
    t.nabi_externs.enc(e);
    t.c_variadic.enc(e);
    t.c_defs.enc(e);
    t.stdcall_fns.enc(e);
    t.sink.enc(e);
    t.item_visibility.enc(e);
    t.assoc_home.enc(e);
    t.field_vis.enc(e);
    t.unsafe_fns.enc(e);
    t.neg_auto.enc(e);
    t.trait_info.enc(e);
    t.statics.enc(e);
    t.mut_statics.enc(e);
    t.extern_statics.enc(e);
    t.literal_shapes.enc(e);
    t.names.enc(e);
    t.non_exhaustive.enc(e);
    t.sealed.enc(e);
    t.fn_marks.enc(e);
    t.marks.enc(e);
    c.early.enc(e);
    c.pre_diags.enc(e);
    c.reexports.enc(e);
    c.inherent_keys.enc(e);
    c.static_defs.enc(e);
    c.lib_decl.enc(e);
    c.link_names.enc(e);
    c.templated.enc(e);
    c.system_fns.enc(e);
    c.no_safepoint.enc(e);
    c.ffi.enc(e);
    c.wasm_imports.enc(e);
    c.extern_symbols.enc(e);
    c.exports.enc(e);
    c.prebuilt.enc(e);
    c.c_defs.enc(e);
    c.diverging.enc(e);
}

/// `enc_plain`'s part, the borrows left empty.
#[allow(clippy::cognitive_complexity)] // one line per field
fn dec_plain(d: &mut Dec<'_>) -> Option<Collected<'static>> {
    let mut c = Collected::empty();
    let t = &mut c.t;
    t.extern_fns = Codec::dec(d)?;
    t.method_table = Codec::dec(d)?;
    t.key_of = Codec::dec(d)?;
    t.infer_ret = Codec::dec(d)?;
    t.may_diverge = Codec::dec(d)?;
    t.defs = TypeDefs {
        structs: Codec::dec(d)?,
        struct_table: Codec::dec(d)?,
        enums: Codec::dec(d)?,
        enum_table: Codec::dec(d)?,
        generic_structs: HashMap::default(),
        generic_unions: HashMap::default(),
        generic_enums: HashMap::default(),
        defaulted_leaves: Codec::dec(d)?,
    };
    t.consts = Codec::dec(d)?;
    t.intrinsics = Codec::dec(d)?;
    t.generic_intrinsics = Codec::dec(d)?;
    t.extern_fn_ids = Codec::dec(d)?;
    t.nabi_externs = Codec::dec(d)?;
    t.c_variadic = Codec::dec(d)?;
    t.c_defs = Codec::dec(d)?;
    t.stdcall_fns = Codec::dec(d)?;
    t.sink = Codec::dec(d)?;
    t.item_visibility = Codec::dec(d)?;
    t.assoc_home = Codec::dec(d)?;
    t.field_vis = Codec::dec(d)?;
    t.unsafe_fns = Codec::dec(d)?;
    t.neg_auto = Codec::dec(d)?;
    t.trait_info = Codec::dec(d)?;
    t.statics = Codec::dec(d)?;
    t.mut_statics = Codec::dec(d)?;
    t.extern_statics = Codec::dec(d)?;
    t.literal_shapes = Codec::dec(d)?;
    t.names = Codec::dec(d)?;
    t.non_exhaustive = Codec::dec(d)?;
    t.sealed = Codec::dec(d)?;
    t.fn_marks = Codec::dec(d)?;
    t.marks = Codec::dec(d)?;
    c.early = Codec::dec(d)?;
    c.pre_diags = Codec::dec(d)?;
    c.reexports = Codec::dec(d)?;
    c.inherent_keys = Codec::dec(d)?;
    c.static_defs = Codec::dec(d)?;
    c.lib_decl = Codec::dec(d)?;
    c.link_names = Codec::dec(d)?;
    c.templated = Codec::dec(d)?;
    c.system_fns = Codec::dec(d)?;
    c.no_safepoint = Codec::dec(d)?;
    c.ffi = Codec::dec(d)?;
    c.wasm_imports = Codec::dec(d)?;
    c.extern_symbols = Codec::dec(d)?;
    c.exports = Codec::dec(d)?;
    c.prebuilt = Codec::dec(d)?;
    c.c_defs = Codec::dec(d)?;
    c.diverging = Codec::dec(d)?;
    Some(c)
}

/// The borrows `enc_collected` wrote after the plain part, into `c`.
fn dec_borrows(p: &'static Program, d: &mut Dec<'_>, c: &mut Collected<'static>) -> Option<()> {
    c.t.defs.generic_structs = dec_refs(p, d)?;
    c.t.defs.generic_unions = dec_refs(p, d)?;
    c.t.defs.generic_enums = dec_refs(p, d)?;
    c.t.generic_fns = dec_refs(p, d)?;
    let decls = d.u()?;
    c.t.decls = (0..decls)
        .map(|_| {
            let fn_def = match d.u()? {
                0 => return Some(MethodOrFn::Fn(FnDef::read(p, d)?)),
                1 => Cow::Borrowed(FnDef::read(p, d)?),
                2 => Cow::Owned(<FnDef as Codec>::dec(d)?),
                _ => return None,
            };
            Some(MethodOrFn::Method {
                fn_def,
                self_ty: Codec::dec(d)?,
                module: Codec::dec(d)?,
                key: Codec::dec(d)?,
                subst: Codec::dec(d)?,
                default: d.u()? != 0,
            })
        })
        .collect::<Option<_>>()?;
    c.enum_decls = dec_list(p, d)?;
    c.struct_decls = dec_list(p, d)?;
    let statics = d.u()?;
    c.static_asts = (0..statics)
        .map(|_| {
            let ty = Ty::read(p, d)?;
            let module = String::dec(d)?;
            Some((ty, module))
        })
        .collect::<Option<_>>()?;
    c.trait_defs = dec_refs(p, d)?;
    Some(())
}

// The leaf indexes are left out (rebuilt on the first lookup) and so is
// `uses`: the next stage takes the compile's own table.
impl Codec for TypeNames {
    fn enc(&self, e: &mut Enc) {
        self.names.enc(e);
        self.traits.enc(e);
        self.auto_traits.enc(e);
        self.unsafe_traits.enc(e);
        self.lang.enc(e);
        self.variants.enc(e);
        self.reexports.enc(e);
        self.visibility.enc(e);
        self.mod_vis.enc(e);
        self.visible.enc(e);
        self.diags.enc(e);
        self.generic_aliases.enc(e);
        self.plain_aliases.enc(e);
        self.alias_depth.enc(e);
        self.broken_aliases.enc(e);
        self.alias_uses.enc(e);
        self.unknown_spans.enc(e);
        self.bare_generics.enc(e);
        self.canon_memo.enc(e);
        self.consts.enc(e);
        self.value_reexports.enc(e);
        self.some_types.enc(e);
        self.some_concrete.enc(e);
        self.some_fields.enc(e);
    }
    fn dec(d: &mut Dec<'_>) -> Option<Self> {
        let mut n = Self::empty();
        n.names = Codec::dec(d)?;
        n.traits = Codec::dec(d)?;
        n.auto_traits = Codec::dec(d)?;
        n.unsafe_traits = Codec::dec(d)?;
        n.lang = Codec::dec(d)?;
        n.variants = Codec::dec(d)?;
        n.reexports = Codec::dec(d)?;
        n.visibility = Codec::dec(d)?;
        n.mod_vis = Codec::dec(d)?;
        n.visible = Codec::dec(d)?;
        n.diags = Codec::dec(d)?;
        n.generic_aliases = Codec::dec(d)?;
        n.plain_aliases = Codec::dec(d)?;
        n.alias_depth = Codec::dec(d)?;
        n.broken_aliases = Codec::dec(d)?;
        n.alias_uses = Codec::dec(d)?;
        n.unknown_spans = Codec::dec(d)?;
        n.bare_generics = Codec::dec(d)?;
        n.canon_memo = Codec::dec(d)?;
        n.consts = Codec::dec(d)?;
        n.value_reexports = Codec::dec(d)?;
        n.some_types = Codec::dec(d)?;
        n.some_concrete = Codec::dec(d)?;
        n.some_fields = Codec::dec(d)?;
        Some(n)
    }
}

codec_struct!(ClosureSink {
    extras,
    ref_out,
    next_id,
    mono_cache,
    mono_sigs,
    mono_depth,
    uninferred,
    unresolved,
    plain_evals,
    any_tags,
    any_dispatch,
    projecting,
    thunks,
    instances,
    instance_warns,
    diagnostics,
    infer_vars,
    infer_depth,
    infer_floor,
    fn_origin,
    track_caller,
    const_lowering,
    const_stack,
    inferred_ret,
    inferred_fns,
    bodies_done,
    sig_pass,
    call_sites,
    recursive_ret,
    tentative_ret,
    params,
    alias_names,
    failed,
    unit_ret_errs,
    opaque_called,
    opaque_check,
    opaque_params,
    some_view,
    some_params,
    default_lits,
    lit_open,
    implicit_depth,
    lit_vars,
    lit_types,
    open_insts,
    bodies,
    assumed,
    const_names,
    dropped_at,
});
codec_struct!(InstanceWarns { instances, warns });
codec_struct!(SomeType {
    bounds,
    definers,
    span
});
codec_struct!(Impl {
    trait_key,
    trait_args,
    assoc,
    gats,
    generics,
    where_clause,
    self_ty,
    module,
    methods,
    consts,
    concrete,
    header,
});
codec_struct!(Impls {
    all,
    by_target,
    by_trait,
    generic_of,
    generic_with
});
codec_struct!(ShapeHandler {
    shape,
    name,
    priority,
    span
});
codec_enum!(MethodTarget {
    Struct(x0),
    Enum(x0),
    Mangled(x0)
});
codec_enum!(Intrinsic {
    Prim(x0),
    Convert,
    BufNew,
    BufGet,
    BufSet,
    BufSame,
    BufErase,
    BufCast,
    PtrRead { volatile },
    PtrWrite { volatile },
    SizeOf,
    AlignOf,
    AddrOf,
    DropInPlace,
    Atomic(x0),
    AnyCast,
    MethodTable,
    Transfer,
    TransferNeeded,
    HandOver,
    TransferKeep,
    TransferPlain,
    NumKind,
    TransferFlat,
    BitsCast,
    TransferVisit,
    FieldTable,
    TypeName,
    Shown,
    TypeDesc,
    PluginGet,
    PluginSig,
});
