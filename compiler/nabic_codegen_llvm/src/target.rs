//! The LLVM target of a nabi target, and a unit through it to an object.

use crate::emit::{Gen, internal};
use crate::ir::{Ir, Machine, Setup};
use crate::sys;
use nabic_codegen_native::foreign::Unit;
use nabic_diagnostic::{NabiDiagnostic, SourceMap};
use nabic_mir::{ObjectFormat, Target};

/// The LLVM triple: clang's, with the OS version where it has one.
pub fn triple(t: &Target) -> String {
    let base = &t.c_target;
    let v = t.deployment_target();
    if v.is_empty() {
        return base.clone();
    }
    if t.abi == "sim" {
        return format!("{base}{v}-simulator");
    }
    format!("{base}{v}")
}

/// The ABI name LLVM needs where the triple leaves it open.
fn abi(t: &Target) -> &'static str {
    match t.arch.as_str() {
        "riscv64" => "lp64d",
        "riscv32" => "ilp32",
        _ => "",
    }
}

extern "C" fn fatal(why: *const std::ffi::c_char) {
    // SAFETY: LLVM passes a NUL-terminated message.
    let m = unsafe { std::ffi::CStr::from_ptr(why) }.to_string_lossy();
    eprintln!("nabic-codegen-llvm: LLVM: {m}");
    std::process::exit(70);
}

/// Initialize every target the component links, once.
pub fn init() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // SAFETY: LLVM's own initializers, run once before any use.
        unsafe {
            sys::LLVMInstallFatalErrorHandler(fatal);
            sys::LLVMInitializeX86TargetInfo();
            sys::LLVMInitializeX86Target();
            sys::LLVMInitializeX86TargetMC();
            sys::LLVMInitializeX86AsmPrinter();
            sys::LLVMInitializeAArch64TargetInfo();
            sys::LLVMInitializeAArch64Target();
            sys::LLVMInitializeAArch64TargetMC();
            sys::LLVMInitializeAArch64AsmPrinter();
            sys::LLVMInitializeARMTargetInfo();
            sys::LLVMInitializeARMTarget();
            sys::LLVMInitializeARMTargetMC();
            sys::LLVMInitializeARMAsmPrinter();
            sys::LLVMInitializeRISCVTargetInfo();
            sys::LLVMInitializeRISCVTarget();
            sys::LLVMInitializeRISCVTargetMC();
            sys::LLVMInitializeRISCVAsmPrinter();
            sys::LLVMInitializePowerPCTargetInfo();
            sys::LLVMInitializePowerPCTarget();
            sys::LLVMInitializePowerPCTargetMC();
            sys::LLVMInitializePowerPCAsmPrinter();
            sys::LLVMInitializeSystemZTargetInfo();
            sys::LLVMInitializeSystemZTarget();
            sys::LLVMInitializeSystemZTargetMC();
            sys::LLVMInitializeSystemZAsmPrinter();
            sys::LLVMInitializeWebAssemblyTargetInfo();
            sys::LLVMInitializeWebAssemblyTarget();
            sys::LLVMInitializeWebAssemblyTargetMC();
            sys::LLVMInitializeWebAssemblyAsmPrinter();
        }
    });
}

/// Compile `u`, lowered for target `t` at `-C opt-level=<opt>`, to an
/// object. With `NABIC_CODEGEN_LLVM_IR=<dir>` the IR goes to
/// `<dir>/<name>.ll` too.
pub fn object(
    t: &Target,
    unit: &Unit,
    name: &str,
    opt: &str,
    sources: &SourceMap,
) -> Result<Vec<u8>, NabiDiagnostic> {
    init();
    let triple = triple(t);
    let level = match opt {
        "0" => 0,
        "1" => 1,
        "3" => 3,
        _ => 2,
    };
    let pic = t.os != "none" && t.object_format != ObjectFormat::Wasm;
    let mach = Machine::new(&Setup {
        triple: &triple,
        cpu: &t.cpu,
        features: &t.features,
        abi: abi(t),
        // -O0 runs no IR pass, but the code generator allocates
        // registers and colors stack slots: unallocated, every value
        // spills to its own slot, and deep recursion (a big `match` at
        // -O0) overflows the stack the native frame fits in.
        level: level.max(1),
        pic,
    })
    .map_err(|e| internal(&e))?;
    let ir = Ir::new(name);
    mach.adopt(&ir, &triple);
    if pic {
        ir.flag(sys::FLAG_MIN, "PIC Level", 2);
    }
    let mut g = Gen::new(ir, t, unit);
    g.unit(opt)?;
    let ir = &g.ir;
    let dump = std::env::var_os("NABIC_CODEGEN_LLVM_IR").map(std::path::PathBuf::from);
    if let Some(d) = &dump {
        let _ = std::fs::write(d.join(format!("{name}.ll")), ir.print());
    }
    if let Some(why) = ir.verify() {
        return Err(internal(&format!("invalid IR: {why}")));
    }
    if level > 0 {
        // s and z: O2 over functions marked optsize/minsize (`Gen`).
        let p = format!("default<O{level}>");
        mach.optimize(ir, &p).map_err(|e| internal(&e))?;
        if let Some(d) = &dump {
            let _ = std::fs::write(d.join(format!("{name}.opt.ll")), ir.print());
        }
    }
    // The line table, from a copy compiled with the debug info.
    let table = if g.rows.is_empty() {
        None
    } else {
        let obj = mach.object_of_copy(ir).map_err(|e| internal(&e))?;
        crate::lines::table(&g, &obj, sources)
    };
    g.ir.strip_debug();
    if let Some(t) = table {
        g.lines(&t);
    }
    mach.object(&g.ir).map_err(|e| internal(&e))
}
