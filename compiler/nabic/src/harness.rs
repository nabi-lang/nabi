//! The `test` and `bench` harness builds, which `nabi` runs.

#[allow(clippy::wildcard_imports)]
use crate::*;
use nabic_core::codec::Codec;
use nabic_harness::test::{Case, Settled};
use std::fmt::Write as _;

/// `[path] [filter]`: a lone argument that isn't an existing path is the
/// filter.
pub fn path_and_filter(a: &Args) -> (&str, Option<&str>) {
    match a.positional.as_slice() {
        [] => (".", None),
        [p] if Path::new(p).exists() => (p.as_str(), None),
        [f] => (".", Some(f.as_str())),
        [p, f] => (p.as_str(), Some(f.as_str())),
        _ => usage_error(&format!("usage: nabic {} [path] [filter]", a.cmd)),
    }
}

/// `nabic test` / `nabic bench [path] [filter]` (`-O2` unless given): build
/// the harness and write the manifest `nabi` runs (`--emit-harness`).
pub fn cmd_harness(mut a: Args, mode: Mode) {
    if mode == Mode::Bench && !a.opt_set {
        "2".clone_into(&mut a.opts.opt_level);
        set_profile_options(&mut a);
    }
    let (path, filter) = path_and_filter(&a);
    let filter = filter.map(str::to_owned);
    let pkg = discover_at(&a, path);
    prebuild(&mut a, Some(&pkg)).unwrap_or_else(|e| fail(&e));
    // `nabic` builds the harness; the `nabi` runner runs it. A
    // package with both roots builds the library's first, the
    // executable's second. Each goes into the target directory so it
    // survives this process, and its path and cases go to the manifest.
    // Doc tests come last, on the library: `--doc` only those, `--no-doc`
    // none.
    let mut harnesses: Vec<(PathBuf, Vec<Case>)> = Vec::new();
    let lib = if pkg.lib {
        Some(pkg.clone())
    } else {
        pkg.library_target()
    };
    let mut lib_files = Vec::new();
    if a.doc_tests != Some(true) {
        for target in pkg.library_target().into_iter().chain([pkg.clone()]) {
            mount_library(&mut a, &target);
            let (exe, cases, files) = build_harness(&a, &target, mode);
            if target.lib {
                lib_files = files;
            }
            harnesses.push((exe, cases));
        }
    }
    if mode == Mode::Test
        && a.doc_tests != Some(false)
        && let Some(lib) = lib.filter(|_| !pkg.anonymous)
    {
        if lib_files.is_empty() {
            lib_files = nabic_interface::source_files(&lib.dir.join("src"));
        }
        harnesses.extend(crate::doctest::build(&mut a, &lib, &lib_files));
    }
    let out = out_dir(&a, Some(&pkg));
    write_harness_manifest(&a, mode, filter.as_deref(), &out, &harnesses);
}

/// Build `pkg`'s test or bench harness into the target directory; its
/// executable, the cases in it and the source files it read.
pub fn build_harness(a: &Args, pkg: &Package, mode: Mode) -> (PathBuf, Vec<Case>, Vec<PathBuf>) {
    let kind = if mode == Mode::Bench { "bench" } else { "test" };
    let unit = format!("{}-{kind}", unit_name(pkg));
    let dir = out_dir(a, Some(pkg)).join("harness");
    if let Err(e) = std::fs::create_dir_all(&dir) {
        fail(&format!("{}: {e}", dir.display()));
    }
    let exe = dir.join(exe_file(a, &unit));
    let kept = Kept::new(a, pkg, &exe, &exe, Some(mode));
    if let Some((warnings, cases, files)) = kept.get() {
        if !a.quiet {
            term::status("Fresh", &format!("{} ({})", pkg.name, pkg.dir.display()));
        }
        print_rendered(&warnings);
        return (exe, cases, files);
    }
    kept.clear();
    let (mut result, warnings, started) = compile(a, pkg, mode);
    let t = Instant::now();
    let ((), more) =
        nabic_interface::capture_warnings(|| link_exe(a, pkg, &mut result, &exe, &unit));
    stage(a, "codegen + link", t);
    finished(a, started);
    if a.coverage {
        write_covmap(&exe, &result.coverage);
    }
    let cases: Vec<Case> = result
        .tests
        .iter()
        .map(|t| Case {
            name: t.name.clone(),
            ignore: t.ignore.clone(),
            panics: t.panics.clone(),
            inputs: t.inputs,
            ..Case::default()
        })
        .collect();
    kept.put(&(warnings + &more), &cases, &result.files);
    (exe, cases, result.files)
}

/// A harness built before: its record beside the executable, and with it
/// the cases and the source files, so an unchanged one is not compiled.
pub struct Kept {
    fp: nabic_interface::Fingerprint,
    list: PathBuf,
    /// A code generator component is asked each time: what it makes may
    /// depend on more than its file.
    always: bool,
}

impl Kept {
    /// The harness at `exe` of `pkg`'s tests or benchmarks (`None`: of its
    /// doc tests), its record and list named after `at`.
    pub fn new(a: &Args, pkg: &Package, exe: &Path, at: &Path, mode: Option<Mode>) -> Self {
        let mut list = at.as_os_str().to_owned();
        list.push(".cases");
        let list = PathBuf::from(list);
        let mut also = vec![list.clone()];
        if a.coverage {
            also.push(covmap(exe));
        }
        // The package's `tests/` or `benches/` beside its `src/`: a file
        // that comes or goes is a change.
        let more = match mode {
            _ if pkg.anonymous => Vec::new(),
            Some(Mode::Bench) => vec![pkg.dir.join("benches")],
            Some(_) => vec![pkg.dir.join("tests")],
            None => vec![pkg.dir.join("README.md")],
        };
        let words = [format!("harness {}", a.coverage)];
        Self {
            fp: fingerprint_with(a, pkg, exe, also, &words, &more).kept_in(at.with_file_name(
                format!(
                    ".{}.fp",
                    at.file_name().unwrap_or_default().to_string_lossy()
                ),
            )),
            list,
            always: a.opts.external_backend(),
        }
    }

    /// The warnings, cases and source files of the harness, up to date.
    pub fn get(&self) -> Option<(String, Vec<Case>, Vec<PathBuf>)> {
        let warnings = self.fp.fresh().filter(|_| !self.always)?;
        let data = std::fs::read(&self.list).ok()?;
        let mut d = nabic_core::codec::Dec::new(&data);
        let mut cases = Vec::new();
        for _ in 0..d.u()? {
            cases.push(Case {
                name: Codec::dec(&mut d)?,
                call: Codec::dec(&mut d)?,
                inputs: Codec::dec(&mut d)?,
                ignore: Codec::dec(&mut d)?,
                panics: Codec::dec(&mut d)?,
                outcome: match d.u()? {
                    0 => None,
                    1 => Some(Settled::Passed),
                    _ => Some(Settled::Ignored(Codec::dec(&mut d)?)),
                },
            });
        }
        let files: Vec<String> = Codec::dec(&mut d)?;
        d.done().then(|| {
            (
                warnings,
                cases,
                files.into_iter().map(PathBuf::from).collect(),
            )
        })
    }

    /// Before building: a failed build leaves no record.
    pub fn clear(&self) {
        self.fp.clear();
    }

    /// Keep what was built; a failed case is built, and told, again.
    pub fn put(&self, warnings: &str, cases: &[Case], files: &[PathBuf]) {
        let failed = |c: &Case| matches!(c.outcome, Some(Settled::Failed(_)));
        let names: Option<Vec<String>> = files
            .iter()
            .map(|f| f.to_str().map(str::to_owned))
            .collect();
        let Some(names) = names.filter(|_| !cases.iter().any(failed)) else {
            return self.fp.clear();
        };
        let mut e = nabic_core::codec::Enc::new(false);
        e.u(cases.len() as u64);
        for c in cases {
            c.name.enc(&mut e);
            c.call.enc(&mut e);
            c.inputs.enc(&mut e);
            c.ignore.enc(&mut e);
            c.panics.enc(&mut e);
            match &c.outcome {
                None => e.u(0),
                Some(Settled::Ignored(why)) => {
                    e.u(2);
                    why.enc(&mut e);
                }
                Some(_) => e.u(1),
            }
        }
        names.enc(&mut e);
        if std::fs::write(&self.list, &e.buf).is_ok() {
            self.fp.save(files, warnings);
        } else {
            self.fp.clear();
        }
    }
}

/// Where `exe`'s coverage map is: beside it, `.covmap` added.
fn covmap(exe: &Path) -> PathBuf {
    let mut p = exe.as_os_str().to_owned();
    p.push(".covmap");
    PathBuf::from(p)
}

/// Write `exe`'s coverage map: `nabicov 1`, a `file <path>` line per
/// source file, then a `line <file> <line>` per counter, by index (the
/// file by its place in the list). None when nothing was counted.
fn write_covmap(exe: &Path, lines: &[(String, u32)]) {
    let path = covmap(exe);
    if lines.is_empty() {
        let _ = std::fs::remove_file(&path);
        return;
    }
    let mut files: Vec<&str> = Vec::new();
    let mut body = String::new();
    for (file, line) in lines {
        let i = files.iter().position(|f| f == file).unwrap_or_else(|| {
            files.push(file);
            files.len() - 1
        });
        let _ = writeln!(body, "line {i} {line}");
    }
    let mut m = String::from("nabicov 1\n");
    for f in &files {
        let _ = writeln!(m, "file {f}");
    }
    m.push_str(&body);
    if let Err(e) = std::fs::write(&path, m) {
        fail(&format!("{}: {e}", path.display()));
    }
}

/// Write the harness manifest `nabi` runs.
///
/// Its kind and filter, the output directory (`outdir`, where `nabi bench`
/// keeps baselines), the runner a non-host target's executables need
/// (`runner` words, or `norunner` and why none was found), then each
/// executable with its coverage map (`covmap`, under `--coverage`) and
/// its cases. Without `--emit-harness`, name the built executables for a
/// human instead.
pub fn write_harness_manifest(
    a: &Args,
    mode: Mode,
    filter: Option<&str>,
    out: &Path,
    harnesses: &[(PathBuf, Vec<Case>)],
) {
    let Some(path) = a.emit_harness.as_ref() else {
        if !a.quiet {
            for (exe, _) in harnesses.iter().filter(|(e, _)| !e.as_os_str().is_empty()) {
                term::status("Built", &exe.display().to_string());
            }
            eprintln!(
                "{} run the harness with `nabi {}`",
                term::label(Stream::Stderr, Role::Note),
                a.cmd
            );
        }
        return;
    };
    // `nabic_harness::VERSION`; a newer runner reads older formats.
    let mut m = String::from("version 2\n");
    m.push_str(if mode == Mode::Bench {
        "kind bench\n"
    } else {
        "kind test\n"
    });
    // The filter is raw to end of line, so it may hold spaces.
    if let Some(f) = filter {
        let _ = writeln!(m, "filter {f}");
    }
    // Absolute, as the executables; an older runner skips the line.
    let out = std::path::absolute(out).unwrap_or_else(|_| out.to_path_buf());
    let _ = writeln!(m, "outdir {}", out.display());
    // One line per word: a word may hold spaces.
    match runner(a.spec()) {
        Ok(words) => {
            for w in words {
                let _ = writeln!(m, "runner {}", w.to_string_lossy());
            }
        }
        Err(e) => {
            let _ = writeln!(m, "norunner {}", e.replace('\n', " "));
        }
    }
    for (exe, cases) in harnesses {
        // Absolute, so the runner finds it from any working directory;
        // empty when every case is settled.
        if exe.as_os_str().is_empty() {
            m.push_str("exe\n");
        } else {
            let exe = std::path::absolute(exe).unwrap_or_else(|_| exe.clone());
            let _ = writeln!(m, "exe {}", exe.display());
            let map = covmap(&exe);
            if a.coverage && map.is_file() {
                let _ = writeln!(m, "covmap {}", map.display());
            }
        }
        for c in cases {
            let _ = writeln!(m, "case {}", c.name);
            // One line each: `\` and newlines escaped.
            let one_line = |s: &str| s.replace('\\', "\\\\").replace('\n', "\\n");
            if let Some(call) = &c.call {
                let _ = writeln!(m, "call {call}");
            }
            if c.inputs {
                m.push_str("inputs\n");
            }
            if let Some(why) = &c.ignore {
                let _ = writeln!(m, "ignore {}", one_line(why));
            }
            if let Some(text) = &c.panics {
                let _ = writeln!(m, "panic {}", one_line(text));
            }
            match &c.outcome {
                Some(Settled::Passed) => m.push_str("outcome ok\n"),
                Some(Settled::Failed(why)) => {
                    let _ = writeln!(m, "outcome failed {}", one_line(why));
                }
                Some(Settled::Ignored(why)) => {
                    let _ = writeln!(m, "outcome ignored {}", one_line(why));
                }
                None => {}
            }
        }
    }
    if let Err(e) = std::fs::write(path, m) {
        fail(&format!("{}: {e}", path.display()));
    }
}
