//! `nabi debug`: a Debug Adapter Protocol server on stdio for programs
//! built with debug info. It does not debug by itself: it starts the
//! system's debug adapter, lldb-dap (lldb-vscode before LLVM 18) or else
//! gdb's own (`gdb -i dap`, gdb 14 and later), and passes the protocol
//! through, adding what Nabi needs:
//!
//! - `launch` of a `.nabi` file or a package directory builds it first
//!   (`nabi build`, debug profile) and debugs the executable;
//! - the toolchain's formatters (`library/lldb`, `library/gdb`) are loaded,
//!   so `str`, the collections, sums and `T | none` show as Nabi values;
//! - one exception filter, `panic`: a breakpoint on the runtime's
//!   `nabi_debug_panic`, reported as an exception stop with the panic's
//!   message (`exceptionInfo` too);
//! - stack frames: Nabi symbols demangled, the runtime's frames
//!   deemphasized.

mod proxy;

use crate::Global;
use nabic_diagnostic::Json;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The debugger behind the adapter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Lldb,
    Gdb,
}

impl Kind {
    fn parse(s: &str) -> Result<Self, String> {
        match s {
            "lldb" => Ok(Self::Lldb),
            "gdb" => Ok(Self::Gdb),
            _ => Err(format!(
                "`--debugger` takes lldb or gdb, not `{s}`: e.g. `--debugger lldb`"
            )),
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Lldb => "lldb",
            Self::Gdb => "gdb",
        }
    }
}

/// A debug adapter to start.
pub(crate) struct Backend {
    pub(crate) kind: Kind,
    program: PathBuf,
    /// The lldb formatters' `command script import` line.
    pub(crate) lldb_init: Option<String>,
    /// The gdb pretty-printers' script.
    gdb_init: Option<PathBuf>,
}

impl Backend {
    fn new(kind: Kind, program: PathBuf) -> Self {
        let sys = nabic_interface::sysroot();
        Self {
            kind,
            program,
            lldb_init: sys
                .lldb
                .ok()
                .map(|p| format!("command script import '{}'", p.display())),
            gdb_init: sys.gdb.ok(),
        }
    }

    /// The adapter's command line.
    pub(crate) fn command(&self) -> Command {
        let mut c = Command::new(&self.program);
        if self.kind == Kind::Gdb {
            c.args(["--quiet", "-iex", "set breakpoint pending on"]);
            if let Some(p) = &self.gdb_init {
                c.arg("-iex").arg(format!("source {}", p.display()));
            }
            c.arg("--interpreter=dap");
        }
        c
    }
}

/// `nabi debug [--debugger lldb|gdb] [--adapter <path>] [--check]`.
pub(crate) fn cmd_debug(_g: &Global, args: &[String]) -> Result<i32, String> {
    let (mut want, mut adapter, mut check) = (None, None, false);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let (name, inline) = match a.split_once('=') {
            Some((n, v)) if n.starts_with("--") => (n, Some(v.to_owned())),
            _ => (a.as_str(), None),
        };
        let mut value = || {
            inline
                .clone()
                .or_else(|| it.next().cloned())
                .ok_or_else(|| format!("`{name}` needs a value"))
        };
        match name {
            "--debugger" => want = Some(Kind::parse(&value()?)?),
            "--adapter" => adapter = Some(PathBuf::from(value()?)),
            "--check" => check = true,
            // Editors pass it; stdio is the only transport.
            "--stdio" => {}
            f if f.starts_with('-') => return Err(format!("unknown option `{f}`")),
            f => {
                return Err(format!(
                    "unexpected argument `{f}`: `nabi debug` takes no program; the editor's \
                     launch configuration names it (`\"program\": \"{f}\"`)"
                ));
            }
        }
    }
    let backend = find(want, adapter)?;
    if check {
        println!("{} {}", backend.kind.name(), backend.program.display());
        return Ok(0);
    }
    Ok(proxy::serve(&backend))
}

/// The adapter to run: `adapter` (its kind `want`, else guessed from its
/// name), else lldb-dap, else a gdb with DAP.
fn find(want: Option<Kind>, adapter: Option<PathBuf>) -> Result<Backend, String> {
    if let Some(p) = adapter {
        let named_gdb = p
            .file_name()
            .is_some_and(|n| n.to_string_lossy().contains("gdb"));
        let kind = want.unwrap_or(if named_gdb { Kind::Gdb } else { Kind::Lldb });
        return Ok(Backend::new(kind, p));
    }
    if want != Some(Kind::Gdb) {
        if let Some(p) = lldb_dap() {
            return Ok(Backend::new(Kind::Lldb, p));
        }
    }
    if want != Some(Kind::Lldb) {
        if let Some(p) = gdb_dap() {
            return Ok(Backend::new(Kind::Gdb, p));
        }
    }
    let what = match want {
        Some(Kind::Lldb) => "no lldb-dap (or lldb-vscode) on PATH",
        Some(Kind::Gdb) => "no gdb 14 or later on PATH",
        None => "no lldb-dap (or lldb-vscode) and no gdb 14 or later on PATH",
    };
    let hint = if cfg!(target_os = "macos") {
        "install the Xcode command line tools (`xcode-select --install`), or LLVM"
    } else if cfg!(windows) {
        "install LLVM (it has lldb-dap), or debug with Visual Studio and the visualizers \
         `nabic --print natvis` names"
    } else {
        "install lldb (lldb-dap) or gdb 14+ from the system's packages"
    };
    Err(format!(
        "{what}: {hint}, or name the adapter with `--adapter <path>`"
    ))
}

/// lldb-dap: on PATH (also versioned, `lldb-dap-19`), else Xcode's.
fn lldb_dap() -> Option<PathBuf> {
    let mut names = vec!["lldb-dap".to_owned(), "lldb-vscode".to_owned()];
    for v in (14..=40).rev() {
        names.push(format!("lldb-dap-{v}"));
        names.push(format!("lldb-vscode-{v}"));
    }
    if let Some(p) = names.iter().find_map(|n| on_path(n)) {
        return Some(p);
    }
    if !cfg!(target_os = "macos") {
        return None;
    }
    let out = Command::new("xcrun")
        .args(["-f", "lldb-dap"])
        .output()
        .ok()?;
    let p = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
    (out.status.success() && p.is_file()).then_some(p)
}

/// A gdb on PATH that speaks DAP (14 and later).
fn gdb_dap() -> Option<PathBuf> {
    let p = on_path("gdb")?;
    let out = Command::new(&p).arg("--version").output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let major = text
        .lines()
        .next()?
        .split_whitespace()
        .last()?
        .split('.')
        .next()?
        .parse::<u32>()
        .ok()?;
    (major >= 14).then_some(p)
}

/// `name` (`name.exe` on Windows) in a PATH directory.
fn on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    std::env::split_paths(&path)
        .filter(|d| !d.as_os_str().is_empty())
        .map(|d| d.join(&file))
        .find(|p| p.is_file())
}

/// Rewrite a `launch` / `attach` request's arguments for `backend`:
/// build a source program, load the formatters. Messages for the debug
/// console go to `say`.
pub(crate) fn prepare(
    backend: &Backend,
    command: &str,
    args: &mut Json,
    say: &mut dyn FnMut(&str),
) -> Result<(), String> {
    if !matches!(args, Json::Obj(_)) {
        *args = Json::Obj(Vec::new());
    }
    let build_args: Vec<String> = match take(args, "buildArgs") {
        Json::Arr(a) => a
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect(),
        _ => Vec::new(),
    };
    take(args, "debugger");
    let cwd = args
        .get("cwd")
        .as_str()
        .map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_default();
    if command == "launch" {
        let Some(program) = args.get("program").as_str().map(PathBuf::from) else {
            return Err(
                "the launch configuration has no `program`: name an executable, a .nabi file \
                 or a package directory"
                    .to_owned(),
            );
        };
        let program = cwd.join(program);
        let program = if is_source(&program) {
            build(&program, &build_args, say)?
        } else {
            program
        };
        set(args, "program", Json::str(program.display().to_string()));
        if backend.kind == Kind::Gdb && args.get("cwd").as_str().is_none() {
            set(args, "cwd", Json::str(cwd.display().to_string()));
        }
    }
    if backend.kind == Kind::Lldb {
        let mut init: Vec<Json> = backend
            .lldb_init
            .iter()
            .map(|l| Json::str(l.clone()))
            .collect();
        if init.is_empty() {
            say(
                "nabi debug: the lldb formatters are missing (`nabic --print lldbinit`); \
                 values show unformatted\n",
            );
        }
        if let Json::Arr(user) = take(args, "initCommands") {
            init.extend(user);
        }
        set(args, "initCommands", Json::Arr(init));
        // Structs without a formatter show their fields, `{x:1, y:2}`.
        if matches!(args.get("enableAutoVariableSummaries"), Json::Null) {
            set(args, "enableAutoVariableSummaries", Json::Bool(true));
        }
    }
    Ok(())
}

/// A `.nabi` file or a package directory, not an executable.
fn is_source(p: &Path) -> bool {
    p.is_dir() || p.extension().is_some_and(|x| x == "nabi")
}

/// Build the program at `src` with `nabi build` (debug profile) and
/// `extra`; its executable.
fn build(src: &Path, extra: &[String], say: &mut dyn FnMut(&str)) -> Result<PathBuf, String> {
    let pkg = nabic_interface::discover(src)?;
    if pkg.lib && pkg.library.is_none() && !pkg.anonymous {
        return Err(format!(
            "`{}` is a library (src/lib.nabi): it has no program to debug; add src/main.nabi, or \
             launch a test or example that uses it",
            src.display()
        ));
    }
    let name = format!("{}{}", pkg.name, std::env::consts::EXE_SUFFIX);
    let exe = if pkg.anonymous {
        pkg.dir.join(name)
    } else {
        pkg.target_dir().join("debug").join(name)
    };
    // lldb-dap waits forever on a relative `./main`.
    let exe = std::path::absolute(&exe).map_err(|e| format!("{}: {e}", exe.display()))?;
    let me = std::env::current_exe().map_err(|e| format!("cannot find this nabi: {e}"))?;
    say(&format!("nabi debug: building {}\n", src.display()));
    let out = Command::new(&me)
        .args(["build", "--color=never"])
        .arg(src)
        .arg("-o")
        .arg(&exe)
        .args(extra)
        .output()
        .map_err(|e| format!("cannot run {}: {e}", me.display()))?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    say(&text);
    if !out.status.success() {
        return Err(format!(
            "`nabi build {}` failed (its errors are in the debug console)",
            src.display()
        ));
    }
    Ok(exe)
}

/// Member `key` of object `j` set to `v`.
pub(crate) fn set(j: &mut Json, key: &str, v: Json) {
    if let Json::Obj(fields) = j {
        match fields.iter_mut().find(|(k, _)| k == key) {
            Some(f) => f.1 = v,
            None => fields.push((key.to_owned(), v)),
        }
    }
}

/// Member `key` of object `j`, removed; `Null` if none.
pub(crate) fn take(j: &mut Json, key: &str) -> Json {
    match j {
        Json::Obj(fields) => match fields.iter().position(|(k, _)| k == key) {
            Some(i) => fields.remove(i).1,
            None => Json::Null,
        },
        _ => Json::Null,
    }
}

/// Member `key` of object `j`, to change.
pub(crate) fn member<'a>(j: &'a mut Json, key: &str) -> Option<&'a mut Json> {
    match j {
        Json::Obj(fields) => fields.iter_mut().find(|(k, _)| k == key).map(|f| &mut f.1),
        _ => None,
    }
}

/// A whole non-negative number.
pub(crate) fn uint(j: &Json) -> Option<u64> {
    match j {
        Json::Num(n) if *n >= 0.0 && n.fract() == 0.0 => Some(*n as u64),
        _ => None,
    }
}
