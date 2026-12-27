//! The code generator: nabi's own backend (`nabic_codegen_native`), at
//! every `-O` level.

use crate::{BuildOptions, CompiledModule};
use nabic_diagnostic::{NabiDiagnostic, SourceMap};
use nabic_mir::Opt;

/// The object of `module`. A target without the backend is an error
/// (`nabic_codegen_native::unsupported`).
pub fn object(
    module: &CompiledModule,
    sources: &SourceMap,
    opts: &BuildOptions,
) -> Result<nabic_codegen_native::Output, NabiDiagnostic> {
    compile(&mir(module, opts), sources, opts)
}

/// The object of `mir` (`mir`'s result).
pub fn compile(
    mir: &nabic_mir::MirModule,
    sources: &SourceMap,
    opts: &BuildOptions,
) -> Result<nabic_codegen_native::Output, NabiDiagnostic> {
    external(opts)?;
    nabic_codegen_native::compile(mir, &options(opts), sources)
}

/// A separately installed code generator compiles codegen units
/// (`crate::units`); a build of one object (`--emit=obj`, a plugin) has
/// none to give it.
fn external(opts: &BuildOptions) -> Result<(), NabiDiagnostic> {
    if !opts.external_backend() {
        return Ok(());
    }
    Err(NabiDiagnostic::error(
        nabic_diagnostic::Code::INVALID_OPTION,
        nabic_diagnostic::Span::DUMMY,
        format!(
            "codegen backend `{}` compiles the codegen units of a program or library; \
             `--emit=obj`, `--emit=asm`, `--emit=listing`, plugins and hot-reload builds \
             are compiled by `native`",
            opts.codegen_backend
        ),
    )
    .with_help(if opts.codegen_mix {
        "drop `-C codegen-backend-mix`"
    } else {
        "drop `-C codegen-backend`, or write `-C codegen-backend=native`"
    }))
}

/// The MIR of `module` the backend compiles: optimized above `-O0`.
///
/// Optimized with what the prebuilt callees' summaries tell
/// (`CompiledModule::facts`), the same with `-g` or without. A REPL cell
/// is not (a later cell may redefine what it would inline).
#[must_use]
pub fn mir<'m>(
    module: &'m CompiledModule,
    opts: &BuildOptions,
) -> std::borrow::Cow<'m, nabic_mir::MirModule> {
    mir_with(module, None, opts, None)
}

/// Whether `opts` optimizes the MIR before codegen.
pub fn optimizes(opts: &BuildOptions) -> bool {
    matches!(opts.opt_level.as_str(), "1" | "2" | "3" | "s" | "z") && opts.repl.is_none()
}

/// `mir`, taking the results of unchanged bodies from `memo`; `own`: the
/// functions of `module`, taken out of it.
pub fn mir_with<'m>(
    module: &'m CompiledModule,
    own: Option<Vec<nabic_mir::MirFunction>>,
    opts: &BuildOptions,
    memo: Option<&dyn nabic_mir::Memo>,
) -> std::borrow::Cow<'m, nabic_mir::MirModule> {
    let opt = match opts.opt_level.as_str() {
        "1" => Opt::Speed(1),
        "2" => Opt::Speed(2),
        "3" => Opt::Speed(3),
        "s" | "z" => Opt::Size,
        _ => return std::borrow::Cow::Borrowed(&module.mir),
    };
    if opts.repl.is_some() {
        return std::borrow::Cow::Borrowed(&module.mir);
    }
    let mut m = module.mir.clone();
    if let Some(fs) = own {
        m.functions = fs;
    }
    m.float_reassoc = opts.float_reassoc;
    take_facts(&mut m, &module.facts);
    nabic_diagnostic::time("opt", || nabic_mir::optimize_with(&mut m, opt, memo));
    std::borrow::Cow::Owned(m)
}

/// Set `facts` (`CompiledModule::facts`) on `m`'s declarations.
fn take_facts(
    m: &mut nabic_mir::MirModule,
    facts: &[(nabic_ir_common::FunctionId, nabic_ir_common::Summary)],
) {
    if facts.is_empty() {
        return;
    }
    let at: nabic_core::HashMap<_, _> = facts.iter().copied().collect();
    for f in &mut m.functions {
        if let Some(s) = at.get(&f.id) {
            f.facts.summary = *s;
        }
    }
}

/// The backend's options of a build.
pub(crate) fn options(opts: &BuildOptions) -> nabic_codegen_native::Options {
    nabic_codegen_native::Options {
        opt_level: nabic_codegen_native::OptLevel::parse(&opts.opt_level).unwrap_or_default(),
        overflow_checks: opts.overflow_checks,
        load_barrier: opts.load_barrier,
        debug: opts.debug,
        repl: opts.repl.clone(),
        fresh_fns: None,
        asm: None,
    }
}

/// `module`'s code as text: the object as assembly source (`--emit=asm`,
/// `source`), else each function's listing (`--emit=listing`).
pub fn asm(
    module: &CompiledModule,
    sources: &SourceMap,
    opts: &BuildOptions,
    source: bool,
) -> Result<String, NabiDiagnostic> {
    let how = if source {
        nabic_codegen_native::Text::Source
    } else {
        nabic_codegen_native::Text::Listing
    };
    external(opts)?;
    if let Some(why) = nabic_codegen_native::unlisted(&module.mir, how) {
        return Err(NabiDiagnostic::error(
            nabic_diagnostic::Code::UNSUPPORTED,
            nabic_diagnostic::Span::DUMMY,
            why,
        ));
    }
    let o = nabic_codegen_native::compile(
        &mir(module, opts),
        &nabic_codegen_native::Options {
            asm: Some(how),
            ..options(opts)
        },
        sources,
    )?;
    Ok(o.asm.unwrap_or_default())
}

/// A REPL cell as an object, compiling only functions the session lacks.
pub fn cell_object(
    module: &CompiledModule,
    sources: &SourceMap,
    opts: &BuildOptions,
) -> Result<(Vec<u8>, nabic_codegen::CodegenOutput), NabiDiagnostic> {
    nabic_codegen_native::cell(&module.mir, &options(opts), sources)
}

/// Codegen for its errors alone, no code written (`nabic check`).
pub fn check(
    module: &CompiledModule,
    sources: &SourceMap,
    opts: &BuildOptions,
) -> Result<(), NabiDiagnostic> {
    nabic_diagnostic::time("codegen check", || {
        nabic_codegen_native::check(&module.mir, &options(opts), sources)
    })
}
