//! The part of LLVM's C API the component calls (`llvm-c/*.h` of the
//! version `llvm-version` pins).

#![allow(non_camel_case_types, clippy::upper_case_acronyms)]

use std::ffi::c_char;

macro_rules! opaque {
    ($($name:ident),*) => {
        $(
            #[repr(C)]
            pub struct $name {
                _p: [u8; 0],
            }
        )*
    };
}

opaque!(
    Context,
    Module,
    Type,
    Value,
    BasicBlock,
    Builder,
    Attribute,
    Comdat,
    Target,
    TargetMachine,
    TargetMachineOptions,
    TargetData,
    MemoryBuffer,
    PassBuilderOptions,
    Error,
    Metadata,
    DIBuilder,
    Binary,
    SectionIterator
);

pub type ContextRef = *mut Context;
pub type ModuleRef = *mut Module;
pub type TypeRef = *mut Type;
pub type ValueRef = *mut Value;
pub type BlockRef = *mut BasicBlock;
pub type BuilderRef = *mut Builder;
pub type AttributeRef = *mut Attribute;
pub type ComdatRef = *mut Comdat;
pub type TargetRef = *mut Target;
pub type MachineRef = *mut TargetMachine;
pub type MachineOptionsRef = *mut TargetMachineOptions;
pub type DataRef = *mut TargetData;
pub type BufferRef = *mut MemoryBuffer;
pub type PassOptionsRef = *mut PassBuilderOptions;
pub type ErrorRef = *mut Error;
pub type MetadataRef = *mut Metadata;
pub type DIBuilderRef = *mut DIBuilder;
pub type BinaryRef = *mut Binary;
pub type SectionsRef = *mut SectionIterator;
pub type Bool = i32;

// `LLVMOpcode`.
pub const ADD: u32 = 8;
pub const FADD: u32 = 9;
pub const SUB: u32 = 10;
pub const FSUB: u32 = 11;
pub const MUL: u32 = 12;
pub const FMUL: u32 = 13;
pub const UDIV: u32 = 14;
pub const SDIV: u32 = 15;
pub const FDIV: u32 = 16;
pub const UREM: u32 = 17;
pub const SREM: u32 = 18;
pub const FREM: u32 = 19;
pub const SHL: u32 = 20;
pub const LSHR: u32 = 21;
pub const ASHR: u32 = 22;
pub const AND: u32 = 23;
pub const OR: u32 = 24;
pub const XOR: u32 = 25;
pub const TRUNC: u32 = 30;
pub const ZEXT: u32 = 31;
pub const SEXT: u32 = 32;
pub const UITOFP: u32 = 35;
pub const SITOFP: u32 = 36;
pub const FPTRUNC: u32 = 37;
pub const FPEXT: u32 = 38;
pub const BITCAST: u32 = 41;

// `LLVMLinkage`.
pub const EXTERNAL: u32 = 0;
pub const WEAK_ANY: u32 = 5;
pub const INTERNAL: u32 = 8;
pub const PRIVATE: u32 = 9;
pub const APPENDING: u32 = 7;
pub const EXTERNAL_WEAK: u32 = 12;

// `LLVMVisibility`.
pub const HIDDEN: u32 = 1;

// `LLVMThreadLocalMode`.
pub const GENERAL_DYNAMIC: u32 = 1;

// `LLVMIntPredicate`, `LLVMRealPredicate`.
pub const INT_EQ: u32 = 32;
pub const REAL_OEQ: u32 = 1;
pub const REAL_UNE: u32 = 14;

// `LLVMAtomicRMWBinOp`.
pub const RMW_XCHG: u32 = 0;
pub const RMW_ADD: u32 = 1;
pub const RMW_SUB: u32 = 2;
pub const RMW_AND: u32 = 3;
pub const RMW_OR: u32 = 5;
pub const RMW_XOR: u32 = 6;

// `LLVMComdatSelectionKind`.
pub const COMDAT_ANY: u32 = 0;
pub const COMDAT_NODUPLICATES: u32 = 3;

// `LLVMCodeGenOptLevel`, `LLVMRelocMode`, `LLVMCodeGenFileType`.
pub const RELOC_STATIC: u32 = 1;
pub const RELOC_PIC: u32 = 2;
pub const OBJECT_FILE: u32 = 1;

// `Module::ModFlagBehavior`, as `llvm.module.flags` spells it: the C
// API's `LLVMModuleFlagBehavior` has neither Max nor Min, and maps a
// value past AppendUnique through a switch with no such case.
pub const FLAG_WARNING: u32 = 2;
pub const FLAG_MAX: u32 = 7;
pub const FLAG_MIN: u32 = 8;

/// `LLVMAttributeFunctionIndex`.
pub const FUNCTION_INDEX: u32 = u32::MAX;

// `CallingConv::ID`.
pub const X86_STDCALL: u32 = 64;

/// `LLVMVerifierFailureAction`: return the message.
pub const RETURN_STATUS: u32 = 2;

unsafe extern "C" {
    pub fn LLVMContextCreate() -> ContextRef;
    pub fn LLVMContextDispose(c: ContextRef);
    pub fn LLVMModuleCreateWithNameInContext(id: *const c_char, c: ContextRef) -> ModuleRef;
    pub fn LLVMDisposeModule(m: ModuleRef);
    pub fn LLVMSetTarget(m: ModuleRef, triple: *const c_char);
    pub fn LLVMSetModuleDataLayout(m: ModuleRef, dl: DataRef);
    pub fn LLVMAddNamedMetadataOperand(m: ModuleRef, name: *const c_char, v: ValueRef);
    pub fn LLVMValueAsMetadata(v: ValueRef) -> MetadataRef;
    pub fn LLVMMetadataAsValue(c: ContextRef, md: MetadataRef) -> ValueRef;
    pub fn LLVMMDStringInContext2(c: ContextRef, s: *const c_char, len: usize) -> MetadataRef;
    pub fn LLVMPrintModuleToString(m: ModuleRef) -> *mut c_char;
    pub fn LLVMDisposeMessage(m: *mut c_char);
    pub fn LLVMVerifyModule(m: ModuleRef, action: u32, out: *mut *mut c_char) -> Bool;

    pub fn LLVMIntTypeInContext(c: ContextRef, bits: u32) -> TypeRef;
    pub fn LLVMGetIntTypeWidth(t: TypeRef) -> u32;
    pub fn LLVMFloatTypeInContext(c: ContextRef) -> TypeRef;
    pub fn LLVMDoubleTypeInContext(c: ContextRef) -> TypeRef;
    pub fn LLVMHalfTypeInContext(c: ContextRef) -> TypeRef;
    pub fn LLVMVoidTypeInContext(c: ContextRef) -> TypeRef;
    pub fn LLVMPointerTypeInContext(c: ContextRef, space: u32) -> TypeRef;
    pub fn LLVMStructTypeInContext(
        c: ContextRef,
        elems: *const TypeRef,
        n: u32,
        packed: Bool,
    ) -> TypeRef;
    pub fn LLVMArrayType2(elem: TypeRef, n: u64) -> TypeRef;
    pub fn LLVMVectorType(elem: TypeRef, n: u32) -> TypeRef;
    pub fn LLVMFunctionType(ret: TypeRef, params: *const TypeRef, n: u32, va: Bool) -> TypeRef;

    pub fn LLVMConstInt(t: TypeRef, n: u64, sign: Bool) -> ValueRef;
    pub fn LLVMConstNull(t: TypeRef) -> ValueRef;
    pub fn LLVMGetPoison(t: TypeRef) -> ValueRef;
    pub fn LLVMConstStructInContext(
        c: ContextRef,
        vals: *const ValueRef,
        n: u32,
        packed: Bool,
    ) -> ValueRef;
    pub fn LLVMConstStringInContext2(
        c: ContextRef,
        s: *const c_char,
        len: usize,
        no_nul: Bool,
    ) -> ValueRef;
    pub fn LLVMConstGEP2(t: TypeRef, v: ValueRef, idx: *const ValueRef, n: u32) -> ValueRef;

    pub fn LLVMAddGlobal(m: ModuleRef, t: TypeRef, name: *const c_char) -> ValueRef;
    pub fn LLVMSetInitializer(g: ValueRef, v: ValueRef);
    pub fn LLVMSetGlobalConstant(g: ValueRef, c: Bool);
    pub fn LLVMSetLinkage(g: ValueRef, l: u32);
    pub fn LLVMSetVisibility(g: ValueRef, v: u32);
    pub fn LLVMSetAlignment(v: ValueRef, bytes: u32);
    pub fn LLVMSetSection(g: ValueRef, s: *const c_char);
    pub fn LLVMSetThreadLocalMode(g: ValueRef, m: u32);
    pub fn LLVMAddAlias2(
        m: ModuleRef,
        t: TypeRef,
        space: u32,
        aliasee: ValueRef,
        name: *const c_char,
    ) -> ValueRef;
    pub fn LLVMAddFunction(m: ModuleRef, name: *const c_char, t: TypeRef) -> ValueRef;
    pub fn LLVMSetFunctionCallConv(f: ValueRef, cc: u32);
    pub fn LLVMGetParam(f: ValueRef, i: u32) -> ValueRef;
    pub fn LLVMAddAttributeAtIndex(f: ValueRef, i: u32, a: AttributeRef);
    pub fn LLVMAddCallSiteAttribute(c: ValueRef, i: u32, a: AttributeRef);
    pub fn LLVMCreateEnumAttribute(c: ContextRef, kind: u32, val: u64) -> AttributeRef;
    pub fn LLVMCreateStringAttribute(
        c: ContextRef,
        k: *const c_char,
        kl: u32,
        v: *const c_char,
        vl: u32,
    ) -> AttributeRef;
    pub fn LLVMCreateTypeAttribute(c: ContextRef, kind: u32, t: TypeRef) -> AttributeRef;
    pub fn LLVMGetEnumAttributeKindForName(name: *const c_char, len: usize) -> u32;
    pub fn LLVMGetOrInsertComdat(m: ModuleRef, name: *const c_char) -> ComdatRef;
    pub fn LLVMSetComdat(v: ValueRef, c: ComdatRef);
    pub fn LLVMSetComdatSelectionKind(c: ComdatRef, k: u32);

    pub fn LLVMAppendBasicBlockInContext(
        c: ContextRef,
        f: ValueRef,
        name: *const c_char,
    ) -> BlockRef;
    pub fn LLVMCreateBuilderInContext(c: ContextRef) -> BuilderRef;
    pub fn LLVMDisposeBuilder(b: BuilderRef);
    pub fn LLVMPositionBuilderAtEnd(b: BuilderRef, bb: BlockRef);
    pub fn LLVMGetBasicBlockTerminator(bb: BlockRef) -> ValueRef;
    pub fn LLVMBuildBr(b: BuilderRef, to: BlockRef) -> ValueRef;
    pub fn LLVMBuildCondBr(b: BuilderRef, c: ValueRef, t: BlockRef, f: BlockRef) -> ValueRef;
    pub fn LLVMBuildRet(b: BuilderRef, v: ValueRef) -> ValueRef;
    pub fn LLVMBuildRetVoid(b: BuilderRef) -> ValueRef;
    pub fn LLVMBuildUnreachable(b: BuilderRef) -> ValueRef;
    pub fn LLVMBuildAlloca(b: BuilderRef, t: TypeRef, name: *const c_char) -> ValueRef;
    pub fn LLVMBuildLoad2(b: BuilderRef, t: TypeRef, p: ValueRef, name: *const c_char) -> ValueRef;
    pub fn LLVMBuildStore(b: BuilderRef, v: ValueRef, p: ValueRef) -> ValueRef;
    pub fn LLVMSetOrdering(v: ValueRef, o: u32);
    pub fn LLVMBuildGEP2(
        b: BuilderRef,
        t: TypeRef,
        p: ValueRef,
        idx: *const ValueRef,
        n: u32,
        name: *const c_char,
    ) -> ValueRef;
    pub fn LLVMBuildBinOp(
        b: BuilderRef,
        op: u32,
        l: ValueRef,
        r: ValueRef,
        name: *const c_char,
    ) -> ValueRef;
    pub fn LLVMBuildFNeg(b: BuilderRef, v: ValueRef, name: *const c_char) -> ValueRef;
    pub fn LLVMBuildSelect(
        b: BuilderRef,
        c: ValueRef,
        t: ValueRef,
        f: ValueRef,
        name: *const c_char,
    ) -> ValueRef;
    pub fn LLVMBuildICmp(
        b: BuilderRef,
        op: u32,
        l: ValueRef,
        r: ValueRef,
        name: *const c_char,
    ) -> ValueRef;
    pub fn LLVMBuildFCmp(
        b: BuilderRef,
        op: u32,
        l: ValueRef,
        r: ValueRef,
        name: *const c_char,
    ) -> ValueRef;
    pub fn LLVMBuildCast(
        b: BuilderRef,
        op: u32,
        v: ValueRef,
        t: TypeRef,
        name: *const c_char,
    ) -> ValueRef;
    pub fn LLVMBuildCall2(
        b: BuilderRef,
        t: TypeRef,
        f: ValueRef,
        args: *const ValueRef,
        n: u32,
        name: *const c_char,
    ) -> ValueRef;
    pub fn LLVMSetInstructionCallConv(c: ValueRef, cc: u32);
    pub fn LLVMBuildExtractValue(
        b: BuilderRef,
        v: ValueRef,
        i: u32,
        name: *const c_char,
    ) -> ValueRef;
    pub fn LLVMBuildInsertValue(
        b: BuilderRef,
        agg: ValueRef,
        v: ValueRef,
        i: u32,
        name: *const c_char,
    ) -> ValueRef;
    pub fn LLVMBuildAtomicRMW(
        b: BuilderRef,
        op: u32,
        p: ValueRef,
        v: ValueRef,
        o: u32,
        single: Bool,
    ) -> ValueRef;
    pub fn LLVMBuildAtomicCmpXchg(
        b: BuilderRef,
        p: ValueRef,
        cmp: ValueRef,
        new: ValueRef,
        ok: u32,
        fail: u32,
        single: Bool,
    ) -> ValueRef;
    pub fn LLVMBuildMemCpy(
        b: BuilderRef,
        d: ValueRef,
        da: u32,
        s: ValueRef,
        sa: u32,
        n: ValueRef,
    ) -> ValueRef;
    pub fn LLVMBuildMemMove(
        b: BuilderRef,
        d: ValueRef,
        da: u32,
        s: ValueRef,
        sa: u32,
        n: ValueRef,
    ) -> ValueRef;
    pub fn LLVMBuildMemSet(
        b: BuilderRef,
        p: ValueRef,
        v: ValueRef,
        n: ValueRef,
        a: u32,
    ) -> ValueRef;
    pub fn LLVMLookupIntrinsicID(name: *const c_char, len: usize) -> u32;
    pub fn LLVMGetIntrinsicDeclaration(
        m: ModuleRef,
        id: u32,
        tys: *const TypeRef,
        n: usize,
    ) -> ValueRef;
    pub fn LLVMGlobalGetValueType(g: ValueRef) -> TypeRef;

    pub fn LLVMGetTargetFromTriple(
        triple: *const c_char,
        t: *mut TargetRef,
        err: *mut *mut c_char,
    ) -> Bool;
    pub fn LLVMCreateTargetMachineOptions() -> MachineOptionsRef;
    pub fn LLVMDisposeTargetMachineOptions(o: MachineOptionsRef);
    pub fn LLVMTargetMachineOptionsSetCPU(o: MachineOptionsRef, cpu: *const c_char);
    pub fn LLVMTargetMachineOptionsSetFeatures(o: MachineOptionsRef, f: *const c_char);
    pub fn LLVMTargetMachineOptionsSetABI(o: MachineOptionsRef, abi: *const c_char);
    pub fn LLVMTargetMachineOptionsSetCodeGenOptLevel(o: MachineOptionsRef, l: u32);
    pub fn LLVMTargetMachineOptionsSetRelocMode(o: MachineOptionsRef, r: u32);
    pub fn LLVMCreateTargetMachineWithOptions(
        t: TargetRef,
        triple: *const c_char,
        o: MachineOptionsRef,
    ) -> MachineRef;
    pub fn LLVMDisposeTargetMachine(m: MachineRef);
    pub fn LLVMCreateTargetDataLayout(m: MachineRef) -> DataRef;
    pub fn LLVMDisposeTargetData(d: DataRef);
    pub fn LLVMTargetMachineEmitToMemoryBuffer(
        m: MachineRef,
        module: ModuleRef,
        kind: u32,
        err: *mut *mut c_char,
        out: *mut BufferRef,
    ) -> Bool;
    pub fn LLVMGetBufferStart(b: BufferRef) -> *const c_char;
    pub fn LLVMGetBufferSize(b: BufferRef) -> usize;
    pub fn LLVMDisposeMemoryBuffer(b: BufferRef);
    pub fn LLVMRunPasses(
        m: ModuleRef,
        passes: *const c_char,
        tm: MachineRef,
        o: PassOptionsRef,
    ) -> ErrorRef;
    pub fn LLVMCreatePassBuilderOptions() -> PassOptionsRef;
    pub fn LLVMDisposePassBuilderOptions(o: PassOptionsRef);
    pub fn LLVMGetErrorMessage(e: ErrorRef) -> *mut c_char;
    pub fn LLVMDisposeErrorMessage(m: *mut c_char);
    pub fn LLVMInstallFatalErrorHandler(h: extern "C" fn(*const c_char));

    pub fn LLVMCloneModule(m: ModuleRef) -> ModuleRef;
    pub fn LLVMStripModuleDebugInfo(m: ModuleRef) -> Bool;
    pub fn LLVMGetMDKindIDInContext(c: ContextRef, name: *const c_char, len: u32) -> u32;
    pub fn LLVMMDNodeInContext2(c: ContextRef, mds: *mut MetadataRef, n: usize) -> MetadataRef;
    pub fn LLVMGlobalSetMetadata(g: ValueRef, kind: u32, md: MetadataRef);
    pub fn LLVMSetExternallyInitialized(g: ValueRef, on: Bool);
    pub fn LLVMConstArray2(t: TypeRef, vals: *const ValueRef, n: u64) -> ValueRef;

    pub fn LLVMCreateDIBuilder(m: ModuleRef) -> DIBuilderRef;
    pub fn LLVMDisposeDIBuilder(b: DIBuilderRef);
    pub fn LLVMDIBuilderFinalize(b: DIBuilderRef);
    pub fn LLVMDIBuilderCreateFile(
        b: DIBuilderRef,
        name: *const c_char,
        name_len: usize,
        dir: *const c_char,
        dir_len: usize,
    ) -> MetadataRef;
    pub fn LLVMDIBuilderCreateCompileUnit(
        b: DIBuilderRef,
        lang: u32,
        file: MetadataRef,
        producer: *const c_char,
        producer_len: usize,
        optimized: Bool,
        flags: *const c_char,
        flags_len: usize,
        runtime_ver: u32,
        split: *const c_char,
        split_len: usize,
        kind: u32,
        dwo_id: u32,
        split_inlining: Bool,
        for_profiling: Bool,
        sysroot: *const c_char,
        sysroot_len: usize,
        sdk: *const c_char,
        sdk_len: usize,
    ) -> MetadataRef;
    pub fn LLVMDIBuilderCreateSubroutineType(
        b: DIBuilderRef,
        file: MetadataRef,
        params: *mut MetadataRef,
        n: u32,
        flags: u32,
    ) -> MetadataRef;
    pub fn LLVMDIBuilderCreateFunction(
        b: DIBuilderRef,
        scope: MetadataRef,
        name: *const c_char,
        name_len: usize,
        linkage: *const c_char,
        linkage_len: usize,
        file: MetadataRef,
        line: u32,
        ty: MetadataRef,
        local: Bool,
        definition: Bool,
        scope_line: u32,
        flags: u32,
        optimized: Bool,
    ) -> MetadataRef;
    pub fn LLVMSetSubprogram(f: ValueRef, sp: MetadataRef);
    pub fn LLVMDIBuilderCreateDebugLocation(
        c: ContextRef,
        line: u32,
        col: u32,
        scope: MetadataRef,
        inlined_at: MetadataRef,
    ) -> MetadataRef;
    pub fn LLVMSetCurrentDebugLocation2(b: BuilderRef, loc: MetadataRef);

    pub fn LLVMCreateMemoryBufferWithMemoryRange(
        data: *const c_char,
        len: usize,
        name: *const c_char,
        nul: Bool,
    ) -> BufferRef;
    pub fn LLVMCreateBinary(b: BufferRef, c: ContextRef, err: *mut *mut c_char) -> BinaryRef;
    pub fn LLVMDisposeBinary(b: BinaryRef);
    pub fn LLVMObjectFileCopySectionIterator(b: BinaryRef) -> SectionsRef;
    pub fn LLVMObjectFileIsSectionIteratorAtEnd(b: BinaryRef, s: SectionsRef) -> Bool;
    pub fn LLVMMoveToNextSection(s: SectionsRef);
    pub fn LLVMDisposeSectionIterator(s: SectionsRef);
    pub fn LLVMGetSectionName(s: SectionsRef) -> *const c_char;
    pub fn LLVMGetSectionSize(s: SectionsRef) -> u64;
    pub fn LLVMGetSectionContents(s: SectionsRef) -> *const c_char;
}

// `LLVMDWARFSourceLanguage`, `LLVMDWARFEmissionKind`.
pub const DWARF_C99: u32 = 11;
pub const LINE_TABLES_ONLY: u32 = 2;

// Each target LLVM is built with (`scripts/dist/llvm.sh`).
unsafe extern "C" {
    pub fn LLVMInitializeX86TargetInfo();
    pub fn LLVMInitializeX86Target();
    pub fn LLVMInitializeX86TargetMC();
    pub fn LLVMInitializeX86AsmPrinter();
    pub fn LLVMInitializeAArch64TargetInfo();
    pub fn LLVMInitializeAArch64Target();
    pub fn LLVMInitializeAArch64TargetMC();
    pub fn LLVMInitializeAArch64AsmPrinter();
    pub fn LLVMInitializeARMTargetInfo();
    pub fn LLVMInitializeARMTarget();
    pub fn LLVMInitializeARMTargetMC();
    pub fn LLVMInitializeARMAsmPrinter();
    pub fn LLVMInitializeRISCVTargetInfo();
    pub fn LLVMInitializeRISCVTarget();
    pub fn LLVMInitializeRISCVTargetMC();
    pub fn LLVMInitializeRISCVAsmPrinter();
    pub fn LLVMInitializePowerPCTargetInfo();
    pub fn LLVMInitializePowerPCTarget();
    pub fn LLVMInitializePowerPCTargetMC();
    pub fn LLVMInitializePowerPCAsmPrinter();
    pub fn LLVMInitializeSystemZTargetInfo();
    pub fn LLVMInitializeSystemZTarget();
    pub fn LLVMInitializeSystemZTargetMC();
    pub fn LLVMInitializeSystemZAsmPrinter();
    pub fn LLVMInitializeWebAssemblyTargetInfo();
    pub fn LLVMInitializeWebAssemblyTarget();
    pub fn LLVMInitializeWebAssemblyTargetMC();
    pub fn LLVMInitializeWebAssemblyAsmPrinter();
}
