//! A small safe layer over the LLVM C API: one context, module and
//! builder, and handles to what they make.
//!
//! A handle is only meaningful with the `Ir` that made it; the component
//! makes one `Ir` per unit and drops it last.

// Methods take the `Ir` that made their handles, used or not.
#![allow(clippy::unused_self, clippy::many_single_char_names)]

use crate::sys;
use std::ffi::{CStr, CString, c_char};
use std::ptr::null_mut;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct Ty(sys::TypeRef);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct Val(sys::ValueRef);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct Block(sys::BlockRef);

/// A function's debug info scope.
#[derive(Clone, Copy, Debug)]
pub struct Scope(sys::MetadataRef);

/// A module's line-table debug info, as it is built.
pub struct Di {
    b: sys::DIBuilderRef,
    file: sys::MetadataRef,
    ty: sys::MetadataRef,
}

/// An empty name: LLVM numbers the value.
const NONE: *const c_char = c"".as_ptr();

fn cstr(s: &str) -> CString {
    CString::new(s).expect("no NUL in an LLVM name")
}

/// A message LLVM allocated, freed.
fn take(m: *mut c_char) -> String {
    if m.is_null() {
        return String::new();
    }
    // SAFETY: LLVM hands a NUL-terminated string it allocated.
    let s = unsafe { CStr::from_ptr(m) }.to_string_lossy().into_owned();
    // SAFETY: freed once, by the allocator LLVM used.
    unsafe { sys::LLVMDisposeMessage(m) };
    s
}

/// What an atomic access orders (`LLVMAtomicOrdering`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Ordering {
    Monotonic = 2,
    Acquire = 4,
    Release = 5,
    AcqRel = 6,
    SeqCst = 7,
}

pub struct Ir {
    pub cx: sys::ContextRef,
    pub m: sys::ModuleRef,
    b: sys::BuilderRef,
}

impl Drop for Ir {
    fn drop(&mut self) {
        // SAFETY: made in `new`, freed once, the module before its context.
        unsafe {
            sys::LLVMDisposeBuilder(self.b);
            sys::LLVMDisposeModule(self.m);
            sys::LLVMContextDispose(self.cx);
        }
    }
}

impl Ir {
    pub fn new(name: &str) -> Self {
        let n = cstr(name);
        // SAFETY: plain constructors; the module and builder live in the
        // context, disposed of in `drop`.
        unsafe {
            let cx = sys::LLVMContextCreate();
            let m = sys::LLVMModuleCreateWithNameInContext(n.as_ptr(), cx);
            let b = sys::LLVMCreateBuilderInContext(cx);
            Self { cx, m, b }
        }
    }

    // Types.

    pub fn int(&self, bits: u32) -> Ty {
        // SAFETY: a type of this context.
        Ty(unsafe { sys::LLVMIntTypeInContext(self.cx, bits) })
    }

    pub fn f16(&self) -> Ty {
        // SAFETY: as `int`.
        Ty(unsafe { sys::LLVMHalfTypeInContext(self.cx) })
    }

    pub fn f32(&self) -> Ty {
        // SAFETY: as `int`.
        Ty(unsafe { sys::LLVMFloatTypeInContext(self.cx) })
    }

    pub fn f64(&self) -> Ty {
        // SAFETY: as `int`.
        Ty(unsafe { sys::LLVMDoubleTypeInContext(self.cx) })
    }

    pub fn void(&self) -> Ty {
        // SAFETY: as `int`.
        Ty(unsafe { sys::LLVMVoidTypeInContext(self.cx) })
    }

    pub fn ptr(&self) -> Ty {
        // SAFETY: as `int`.
        Ty(unsafe { sys::LLVMPointerTypeInContext(self.cx, 0) })
    }

    pub fn tuple(&self, elems: &[Ty], packed: bool) -> Ty {
        let es: Vec<sys::TypeRef> = elems.iter().map(|t| t.0).collect();
        // SAFETY: `es` outlives the call; the types are this context's.
        Ty(unsafe {
            sys::LLVMStructTypeInContext(self.cx, es.as_ptr(), es.len() as u32, i32::from(packed))
        })
    }

    pub fn array(&self, elem: Ty, n: u64) -> Ty {
        // SAFETY: a type of this context.
        Ty(unsafe { sys::LLVMArrayType2(elem.0, n) })
    }

    pub fn vector(&self, elem: Ty, n: u32) -> Ty {
        // SAFETY: as `array`.
        Ty(unsafe { sys::LLVMVectorType(elem.0, n) })
    }

    pub fn func(&self, ret: Ty, params: &[Ty], variadic: bool) -> Ty {
        let ps: Vec<sys::TypeRef> = params.iter().map(|t| t.0).collect();
        // SAFETY: as `tuple`.
        Ty(unsafe {
            sys::LLVMFunctionType(ret.0, ps.as_ptr(), ps.len() as u32, i32::from(variadic))
        })
    }

    // Constants.

    /// `v`'s low bits as type `t`: LLVM keeps bits past the width,
    /// which code generation then reads (an i8 -128 subtracted as 128).
    pub fn const_int(&self, t: Ty, v: u64) -> Val {
        // SAFETY: an integer type of this context.
        let bits = unsafe { sys::LLVMGetIntTypeWidth(t.0) };
        let v = if bits < 64 { v & ((1 << bits) - 1) } else { v };
        // SAFETY: as above.
        Val(unsafe { sys::LLVMConstInt(t.0, v, 0) })
    }

    pub fn null(&self, t: Ty) -> Val {
        // SAFETY: a type of this context.
        Val(unsafe { sys::LLVMConstNull(t.0) })
    }

    pub fn poison(&self, t: Ty) -> Val {
        // SAFETY: as `null`.
        Val(unsafe { sys::LLVMGetPoison(t.0) })
    }

    pub fn const_bytes(&self, b: &[u8]) -> Val {
        // SAFETY: `b` outlives the call; no NUL added.
        Val(unsafe { sys::LLVMConstStringInContext2(self.cx, b.as_ptr().cast(), b.len(), 1) })
    }

    pub fn const_tuple(&self, vals: &[Val], packed: bool) -> Val {
        let vs: Vec<sys::ValueRef> = vals.iter().map(|v| v.0).collect();
        // SAFETY: `vs` outlives the call; constants of this context.
        Val(unsafe {
            sys::LLVMConstStructInContext(self.cx, vs.as_ptr(), vs.len() as u32, i32::from(packed))
        })
    }

    /// `p + off` bytes, a constant.
    pub fn const_offset(&self, p: Val, off: i64) -> Val {
        if off == 0 {
            return p;
        }
        let i = self.const_int(self.int(64), off as u64);
        // SAFETY: a constant pointer and index of this context.
        Val(unsafe { sys::LLVMConstGEP2(self.int(8).0, p.0, &raw const i.0, 1) })
    }

    // Globals and functions.

    pub fn global(&self, t: Ty, name: &str) -> Val {
        let n = cstr(name);
        // SAFETY: a type of this context; LLVM copies the name.
        Val(unsafe { sys::LLVMAddGlobal(self.m, t.0, n.as_ptr()) })
    }

    pub fn alias(&self, t: Ty, to: Val, name: &str) -> Val {
        let n = cstr(name);
        // SAFETY: as `global`.
        Val(unsafe { sys::LLVMAddAlias2(self.m, t.0, 0, to.0, n.as_ptr()) })
    }

    pub fn function(&self, name: &str, t: Ty) -> Val {
        let n = cstr(name);
        // SAFETY: as `global`.
        Val(unsafe { sys::LLVMAddFunction(self.m, n.as_ptr(), t.0) })
    }

    pub fn set_init(&self, g: Val, v: Val) {
        // SAFETY: a global and a constant of its type.
        unsafe { sys::LLVMSetInitializer(g.0, v.0) }
    }

    pub fn set_constant(&self, g: Val) {
        // SAFETY: a global variable.
        unsafe { sys::LLVMSetGlobalConstant(g.0, 1) }
    }

    /// Keep `gs` as they are: no pass drops, merges or rewrites them
    /// (`llvm.compiler.used`).
    pub fn keep(&self, gs: &[Val]) {
        if gs.is_empty() {
            return;
        }
        let vs: Vec<sys::ValueRef> = gs.iter().map(|g| g.0).collect();
        let p = self.ptr();
        // SAFETY: `vs` outlives the call; globals of this module.
        let arr = Val(unsafe { sys::LLVMConstArray2(p.0, vs.as_ptr(), vs.len() as u64) });
        let g = self.global(self.array(p, vs.len() as u64), "llvm.compiler.used");
        self.set_init(g, arr);
        self.set_linkage(g, sys::APPENDING);
        self.set_section(g, "llvm.metadata");
    }

    /// Global `g`'s contents change before the program runs (the
    /// Objective-C runtime fixes selector references): never folded.
    pub fn set_external_init(&self, g: Val) {
        // SAFETY: a global variable.
        unsafe { sys::LLVMSetExternallyInitialized(g.0, 1) }
    }

    pub fn set_linkage(&self, g: Val, l: u32) {
        // SAFETY: a global value.
        unsafe { sys::LLVMSetLinkage(g.0, l) }
    }

    pub fn set_hidden(&self, g: Val) {
        // SAFETY: as `set_linkage`.
        unsafe { sys::LLVMSetVisibility(g.0, sys::HIDDEN) }
    }

    pub fn set_align(&self, v: Val, bytes: u32) {
        // SAFETY: a global, alloca, load or store.
        unsafe { sys::LLVMSetAlignment(v.0, bytes) }
    }

    pub fn set_section(&self, g: Val, s: &str) {
        let n = cstr(s);
        // SAFETY: as `set_linkage`; LLVM copies the name.
        unsafe { sys::LLVMSetSection(g.0, n.as_ptr()) }
    }

    pub fn set_tls(&self, g: Val) {
        // SAFETY: a global variable.
        unsafe { sys::LLVMSetThreadLocalMode(g.0, sys::GENERAL_DYNAMIC) }
    }

    pub fn set_comdat(&self, g: Val, name: &str, kind: u32) {
        let n = cstr(name);
        // SAFETY: as `set_section`.
        unsafe {
            let c = sys::LLVMGetOrInsertComdat(self.m, n.as_ptr());
            sys::LLVMSetComdatSelectionKind(c, kind);
            sys::LLVMSetComdat(g.0, c);
        }
    }

    pub fn set_call_conv(&self, f: Val, cc: u32) {
        // SAFETY: a function.
        unsafe { sys::LLVMSetFunctionCallConv(f.0, cc) }
    }

    pub fn param(&self, f: Val, i: u32) -> Val {
        // SAFETY: a function with more than `i` parameters.
        Val(unsafe { sys::LLVMGetParam(f.0, i) })
    }

    pub fn value_type(&self, g: Val) -> Ty {
        // SAFETY: a global value.
        Ty(unsafe { sys::LLVMGlobalGetValueType(g.0) })
    }

    fn kind(name: &str) -> u32 {
        // SAFETY: `name` outlives the call.
        let k = unsafe { sys::LLVMGetEnumAttributeKindForName(name.as_ptr().cast(), name.len()) };
        assert!(k != 0, "no LLVM attribute {name}");
        k
    }

    fn enum_attr(&self, name: &str, v: u64) -> sys::AttributeRef {
        // SAFETY: a kind LLVM knows.
        unsafe { sys::LLVMCreateEnumAttribute(self.cx, Self::kind(name), v) }
    }

    fn type_attr(&self, name: &str, t: Ty) -> sys::AttributeRef {
        // SAFETY: as `enum_attr`.
        unsafe { sys::LLVMCreateTypeAttribute(self.cx, Self::kind(name), t.0) }
    }

    fn str_attr(&self, k: &str, v: &str) -> sys::AttributeRef {
        // SAFETY: both outlive the call; LLVM copies them.
        unsafe {
            sys::LLVMCreateStringAttribute(
                self.cx,
                k.as_ptr().cast(),
                k.len() as u32,
                v.as_ptr().cast(),
                v.len() as u32,
            )
        }
    }

    /// Attribute `name` (`=v` for an integer one) at `at`: 0 the result,
    /// `i + 1` parameter `i`, `sys::FUNCTION_INDEX` the function.
    pub fn attr(&self, f: Val, at: u32, name: &str, v: u64) {
        // SAFETY: a function.
        unsafe { sys::LLVMAddAttributeAtIndex(f.0, at, self.enum_attr(name, v)) }
    }

    pub fn type_attr_at(&self, f: Val, at: u32, name: &str, t: Ty) {
        // SAFETY: as `attr`.
        unsafe { sys::LLVMAddAttributeAtIndex(f.0, at, self.type_attr(name, t)) }
    }

    pub fn str_attr_at(&self, f: Val, k: &str, v: &str) {
        // SAFETY: as `attr`.
        unsafe { sys::LLVMAddAttributeAtIndex(f.0, sys::FUNCTION_INDEX, self.str_attr(k, v)) }
    }

    pub fn call_attr(&self, c: Val, at: u32, name: &str, v: u64) {
        // SAFETY: a call.
        unsafe { sys::LLVMAddCallSiteAttribute(c.0, at, self.enum_attr(name, v)) }
    }

    pub fn call_type_attr(&self, c: Val, at: u32, name: &str, t: Ty) {
        // SAFETY: a call.
        unsafe { sys::LLVMAddCallSiteAttribute(c.0, at, self.type_attr(name, t)) }
    }

    /// The declaration of intrinsic `name` over `tys`.
    pub fn intrinsic(&self, name: &str, tys: &[Ty]) -> Val {
        // SAFETY: `name` outlives the call.
        let id = unsafe { sys::LLVMLookupIntrinsicID(name.as_ptr().cast(), name.len()) };
        assert!(id != 0, "no LLVM intrinsic {name}");
        let ts: Vec<sys::TypeRef> = tys.iter().map(|t| t.0).collect();
        // SAFETY: a known intrinsic; `ts` outlives the call.
        Val(unsafe { sys::LLVMGetIntrinsicDeclaration(self.m, id, ts.as_ptr(), ts.len()) })
    }

    /// Module flag `key` = `v`, merged with another module's by `how`
    /// (`sys::FLAG_*`). Written as `llvm.module.flags` operands, not by
    /// `LLVMAddModuleFlag`, which cannot say Max or Min.
    pub fn flag(&self, how: u32, key: &str, v: u32) {
        let how = self.const_int(self.int(32), u64::from(how));
        let v = self.const_int(self.int(32), u64::from(v));
        // SAFETY: constants and a string of this context; `ops` outlives
        // the call; LLVM copies the names.
        unsafe {
            let mut ops = [
                sys::LLVMValueAsMetadata(how.0),
                sys::LLVMMDStringInContext2(self.cx, key.as_ptr().cast(), key.len()),
                sys::LLVMValueAsMetadata(v.0),
            ];
            let node = sys::LLVMMDNodeInContext2(self.cx, ops.as_mut_ptr(), ops.len());
            let v = sys::LLVMMetadataAsValue(self.cx, node);
            sys::LLVMAddNamedMetadataOperand(self.m, c"llvm.module.flags".as_ptr(), v);
        }
    }

    /// Start line-table debug info: one file, one compile unit.
    pub fn di(&self) -> Di {
        self.flag(sys::FLAG_WARNING, "Debug Info Version", 3);
        self.flag(sys::FLAG_MAX, "Dwarf Version", 4);
        let (name, producer) = ("nabi", "nabic-codegen-llvm");
        // SAFETY: the builder is freed in `di_finish`; LLVM copies the
        // strings.
        unsafe {
            let b = sys::LLVMCreateDIBuilder(self.m);
            let file = sys::LLVMDIBuilderCreateFile(b, name.as_ptr().cast(), 4, NONE, 0);
            sys::LLVMDIBuilderCreateCompileUnit(
                b,
                sys::DWARF_C99,
                file,
                producer.as_ptr().cast(),
                producer.len(),
                0,
                NONE,
                0,
                0,
                NONE,
                0,
                sys::LINE_TABLES_ONLY,
                0,
                0,
                0,
                NONE,
                0,
                NONE,
                0,
            );
            let ty = sys::LLVMDIBuilderCreateSubroutineType(b, file, null_mut(), 0, 0);
            Di { b, file, ty }
        }
    }

    /// Function `f`'s scope, its entry at `line`.
    pub fn di_function(&self, di: &Di, f: Val, line: u32) -> Scope {
        // SAFETY: `f` is a function of this module.
        unsafe {
            let sp = sys::LLVMDIBuilderCreateFunction(
                di.b, di.file, NONE, 0, NONE, 0, di.file, line, di.ty, 1, 1, line, 0, 1,
            );
            sys::LLVMSetSubprogram(f.0, sp);
            Scope(sp)
        }
    }

    /// Instructions built from here on are at `line` of `s`.
    pub fn at_line(&self, s: Scope, line: u32) {
        // SAFETY: a scope of this module.
        unsafe {
            let l = sys::LLVMDIBuilderCreateDebugLocation(self.cx, line, 0, s.0, null_mut());
            sys::LLVMSetCurrentDebugLocation2(self.b, l);
        }
    }

    /// Instructions built from here on have no line.
    pub fn no_line(&self) {
        // SAFETY: a null location clears it.
        unsafe { sys::LLVMSetCurrentDebugLocation2(self.b, null_mut()) }
    }

    pub fn di_finish(&self, di: Di) {
        // SAFETY: made in `di`, freed once.
        unsafe {
            sys::LLVMDIBuilderFinalize(di.b);
            sys::LLVMDisposeDIBuilder(di.b);
        }
    }

    pub fn strip_debug(&self) {
        // SAFETY: the module is valid.
        unsafe { sys::LLVMStripModuleDebugInfo(self.m) };
    }

    /// Mark global `g` for the linker only, never the image (`!exclude`:
    /// ELF `SHF_EXCLUDE`, COFF `IMAGE_SCN_LNK_REMOVE`).
    pub fn exclude(&self, g: Val) {
        let k = "exclude";
        // SAFETY: an empty node of this context.
        unsafe {
            let kind = sys::LLVMGetMDKindIDInContext(self.cx, k.as_ptr().cast(), 7);
            let md = sys::LLVMMDNodeInContext2(self.cx, null_mut(), 0);
            sys::LLVMGlobalSetMetadata(g.0, kind, md);
        }
    }

    // Blocks and instructions.

    pub fn block(&self, f: Val) -> Block {
        // SAFETY: a function of this context.
        Block(unsafe { sys::LLVMAppendBasicBlockInContext(self.cx, f.0, NONE) })
    }

    pub fn at_end(&self, bb: Block) {
        // SAFETY: a block of this context.
        unsafe { sys::LLVMPositionBuilderAtEnd(self.b, bb.0) }
    }

    pub fn terminated(&self, bb: Block) -> bool {
        // SAFETY: as `at_end`.
        !unsafe { sys::LLVMGetBasicBlockTerminator(bb.0) }.is_null()
    }

    pub fn br(&self, to: Block) {
        // SAFETY: the builder is in a block; so is `to`.
        unsafe { sys::LLVMBuildBr(self.b, to.0) };
    }

    pub fn cond_br(&self, c: Val, t: Block, f: Block) {
        // SAFETY: as `br`; `c` an `i1`.
        unsafe { sys::LLVMBuildCondBr(self.b, c.0, t.0, f.0) };
    }

    pub fn ret(&self, v: Option<Val>) {
        // SAFETY: as `br`.
        unsafe {
            match v {
                Some(v) => sys::LLVMBuildRet(self.b, v.0),
                None => sys::LLVMBuildRetVoid(self.b),
            }
        };
    }

    pub fn unreachable(&self) {
        // SAFETY: as `br`.
        unsafe { sys::LLVMBuildUnreachable(self.b) };
    }

    pub fn alloca(&self, t: Ty, align: u32) -> Val {
        // SAFETY: as `br`.
        let a = Val(unsafe { sys::LLVMBuildAlloca(self.b, t.0, NONE) });
        self.set_align(a, align);
        a
    }

    pub fn load(&self, t: Ty, p: Val, align: u32) -> Val {
        // SAFETY: as `br`; `p` a pointer.
        let l = Val(unsafe { sys::LLVMBuildLoad2(self.b, t.0, p.0, NONE) });
        self.set_align(l, align);
        l
    }

    pub fn store(&self, v: Val, p: Val, align: u32) -> Val {
        // SAFETY: as `load`.
        let s = Val(unsafe { sys::LLVMBuildStore(self.b, v.0, p.0) });
        self.set_align(s, align);
        s
    }

    pub fn set_ordering(&self, v: Val, o: Ordering) {
        // SAFETY: a load or a store.
        unsafe { sys::LLVMSetOrdering(v.0, o as u32) }
    }

    /// `p + off` bytes.
    pub fn offset(&self, p: Val, off: i64) -> Val {
        if off == 0 {
            return p;
        }
        let i = self.const_int(self.int(64), off as u64);
        // SAFETY: as `load`.
        Val(unsafe { sys::LLVMBuildGEP2(self.b, self.int(8).0, p.0, &raw const i.0, 1, NONE) })
    }

    pub fn bin(&self, op: u32, a: Val, b: Val) -> Val {
        // SAFETY: as `br`; operands of one type.
        Val(unsafe { sys::LLVMBuildBinOp(self.b, op, a.0, b.0, NONE) })
    }

    pub fn fneg(&self, a: Val) -> Val {
        // SAFETY: as `br`.
        Val(unsafe { sys::LLVMBuildFNeg(self.b, a.0, NONE) })
    }

    /// `t` where the `i1` `c` is set, else `f`.
    pub fn select(&self, c: Val, t: Val, f: Val) -> Val {
        // SAFETY: as `bin`.
        Val(unsafe { sys::LLVMBuildSelect(self.b, c.0, t.0, f.0, NONE) })
    }

    pub fn icmp(&self, p: u32, a: Val, b: Val) -> Val {
        // SAFETY: as `bin`.
        Val(unsafe { sys::LLVMBuildICmp(self.b, p, a.0, b.0, NONE) })
    }

    pub fn fcmp(&self, p: u32, a: Val, b: Val) -> Val {
        // SAFETY: as `bin`.
        Val(unsafe { sys::LLVMBuildFCmp(self.b, p, a.0, b.0, NONE) })
    }

    pub fn cast(&self, op: u32, v: Val, t: Ty) -> Val {
        // SAFETY: as `br`.
        Val(unsafe { sys::LLVMBuildCast(self.b, op, v.0, t.0, NONE) })
    }

    pub fn call(&self, t: Ty, f: Val, args: &[Val]) -> Val {
        let a: Vec<sys::ValueRef> = args.iter().map(|v| v.0).collect();
        // SAFETY: as `br`; `a` outlives the call.
        Val(unsafe { sys::LLVMBuildCall2(self.b, t.0, f.0, a.as_ptr(), a.len() as u32, NONE) })
    }

    pub fn set_call_site_conv(&self, c: Val, cc: u32) {
        // SAFETY: a call.
        unsafe { sys::LLVMSetInstructionCallConv(c.0, cc) }
    }

    pub fn extract(&self, agg: Val, i: u32) -> Val {
        // SAFETY: as `br`.
        Val(unsafe { sys::LLVMBuildExtractValue(self.b, agg.0, i, NONE) })
    }

    pub fn insert(&self, agg: Val, v: Val, i: u32) -> Val {
        // SAFETY: as `br`.
        Val(unsafe { sys::LLVMBuildInsertValue(self.b, agg.0, v.0, i, NONE) })
    }

    pub fn rmw(&self, op: u32, p: Val, v: Val, o: Ordering) -> Val {
        // SAFETY: as `br`.
        Val(unsafe { sys::LLVMBuildAtomicRMW(self.b, op, p.0, v.0, o as u32, 0) })
    }

    pub fn cmpxchg(&self, p: Val, cmp: Val, new: Val, ok: Ordering, fail: Ordering) -> Val {
        // SAFETY: as `br`.
        Val(unsafe {
            sys::LLVMBuildAtomicCmpXchg(self.b, p.0, cmp.0, new.0, ok as u32, fail as u32, 0)
        })
    }

    pub fn memcpy(&self, d: Val, s: Val, n: u64, align: u32, overlap: bool) {
        let n = self.const_int(self.int(64), n);
        // SAFETY: as `br`.
        unsafe {
            if overlap {
                sys::LLVMBuildMemMove(self.b, d.0, align, s.0, align, n.0);
            } else {
                sys::LLVMBuildMemCpy(self.b, d.0, align, s.0, align, n.0);
            }
        }
    }

    pub fn memset(&self, d: Val, n: u64, align: u32) {
        let n = self.const_int(self.int(64), n);
        let z = self.const_int(self.int(8), 0);
        // SAFETY: as `br`.
        unsafe { sys::LLVMBuildMemSet(self.b, d.0, z.0, n.0, align) };
    }

    // The module.

    pub fn print(&self) -> String {
        // SAFETY: the module is valid.
        take(unsafe { sys::LLVMPrintModuleToString(self.m) })
    }

    /// The verifier's complaint, if any.
    pub fn verify(&self) -> Option<String> {
        let mut msg = null_mut();
        // SAFETY: as `print`; LLVM sets `msg`.
        let bad = unsafe { sys::LLVMVerifyModule(self.m, sys::RETURN_STATUS, &raw mut msg) };
        let m = take(msg);
        (bad != 0).then_some(m)
    }
}

/// A target machine for `triple`.
pub struct Machine(sys::MachineRef);

impl Drop for Machine {
    fn drop(&mut self) {
        // SAFETY: made in `new`, freed once.
        unsafe { sys::LLVMDisposeTargetMachine(self.0) }
    }
}

/// How `Machine::new` sets a machine up.
pub struct Setup<'a> {
    pub triple: &'a str,
    pub cpu: &'a str,
    pub features: &'a str,
    pub abi: &'a str,
    /// `LLVMCodeGenOptLevel`: 0 none .. 3 aggressive.
    pub level: u32,
    pub pic: bool,
}

impl Machine {
    pub fn new(s: &Setup<'_>) -> Result<Self, String> {
        let triple = cstr(s.triple);
        let mut t = null_mut();
        let mut err = null_mut();
        // SAFETY: the targets are initialized (`crate::init`); LLVM sets
        // `t` or `err`.
        if unsafe { sys::LLVMGetTargetFromTriple(triple.as_ptr(), &raw mut t, &raw mut err) } != 0 {
            return Err(take(err));
        }
        let (cpu, features, abi) = (cstr(s.cpu), cstr(s.features), cstr(s.abi));
        // SAFETY: the options live until the machine is made; LLVM copies
        // the strings.
        let m = unsafe {
            let o = sys::LLVMCreateTargetMachineOptions();
            sys::LLVMTargetMachineOptionsSetCPU(o, cpu.as_ptr());
            sys::LLVMTargetMachineOptionsSetFeatures(o, features.as_ptr());
            if !s.abi.is_empty() {
                sys::LLVMTargetMachineOptionsSetABI(o, abi.as_ptr());
            }
            sys::LLVMTargetMachineOptionsSetCodeGenOptLevel(o, s.level);
            let reloc = if s.pic {
                sys::RELOC_PIC
            } else {
                sys::RELOC_STATIC
            };
            sys::LLVMTargetMachineOptionsSetRelocMode(o, reloc);
            let m = sys::LLVMCreateTargetMachineWithOptions(t, triple.as_ptr(), o);
            sys::LLVMDisposeTargetMachineOptions(o);
            m
        };
        if m.is_null() {
            return Err(format!("LLVM makes no target machine for {}", s.triple));
        }
        Ok(Self(m))
    }

    /// Give `ir`'s module this machine's triple and data layout.
    pub fn adopt(&self, ir: &Ir, triple: &str) {
        let t = cstr(triple);
        // SAFETY: the data layout is copied into the module, then freed.
        unsafe {
            sys::LLVMSetTarget(ir.m, t.as_ptr());
            let dl = sys::LLVMCreateTargetDataLayout(self.0);
            sys::LLVMSetModuleDataLayout(ir.m, dl);
            sys::LLVMDisposeTargetData(dl);
        }
    }

    /// Run the pass pipeline `passes` (`default<O2>`) over `ir`.
    pub fn optimize(&self, ir: &Ir, passes: &str) -> Result<(), String> {
        let p = cstr(passes);
        // SAFETY: the options live through the run; an error is consumed.
        unsafe {
            let o = sys::LLVMCreatePassBuilderOptions();
            let e = sys::LLVMRunPasses(ir.m, p.as_ptr(), self.0, o);
            sys::LLVMDisposePassBuilderOptions(o);
            if e.is_null() {
                return Ok(());
            }
            let m = sys::LLVMGetErrorMessage(e);
            let s = CStr::from_ptr(m).to_string_lossy().into_owned();
            sys::LLVMDisposeErrorMessage(m);
            Err(s)
        }
    }

    /// `ir`'s module as an object file.
    pub fn object(&self, ir: &Ir) -> Result<Vec<u8>, String> {
        self.emit(ir.m)
    }

    /// A copy of `ir`'s module as an object file; the module itself is
    /// left as it was (code generation changes the IR it runs on).
    pub fn object_of_copy(&self, ir: &Ir) -> Result<Vec<u8>, String> {
        // SAFETY: the copy is in the same context and freed here.
        unsafe {
            let m = sys::LLVMCloneModule(ir.m);
            let out = self.emit(m);
            sys::LLVMDisposeModule(m);
            out
        }
    }

    fn emit(&self, m: sys::ModuleRef) -> Result<Vec<u8>, String> {
        let mut err = null_mut();
        let mut buf = null_mut();
        // SAFETY: LLVM sets `buf` or `err`; the buffer is copied, then freed.
        unsafe {
            if sys::LLVMTargetMachineEmitToMemoryBuffer(
                self.0,
                m,
                sys::OBJECT_FILE,
                &raw mut err,
                &raw mut buf,
            ) != 0
            {
                return Err(take(err));
            }
            let start = sys::LLVMGetBufferStart(buf).cast::<u8>();
            let out = std::slice::from_raw_parts(start, sys::LLVMGetBufferSize(buf)).to_vec();
            sys::LLVMDisposeMemoryBuffer(buf);
            Ok(out)
        }
    }
}
