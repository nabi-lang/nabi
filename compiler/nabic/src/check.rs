//! `check`, and the front end alone for `nabi lint`.

#[allow(clippy::wildcard_imports)]
use crate::*;

/// `nabic check` (codegen) / `nabi lint` (none); exit 1 on an error or a
/// `deny` lint. A package with both roots checks the library, then the
/// executable on top of it.
pub fn cmd_check(mut a: Args, codegen: bool) {
    // `check -`: the source is stdin, an anonymous package.
    let stdin = a.positional.first().is_some_and(|p| p == "-");
    let pkg = if stdin {
        Package::stdin()
    } else {
        discover_arg(&a)
    };
    prebuild(&mut a, Some(&pkg)).unwrap_or_else(|e| fail(&e));
    a.lint_levels.library = a.check_library;
    let started = started();
    let kept = (!stdin && !a.json && !pkg.anonymous).then(|| Checked::new(&a, &pkg, codegen));
    if let Some((n, warnings)) = kept.as_ref().and_then(Checked::get) {
        if !a.quiet {
            term::status("Fresh", &format!("{} ({})", pkg.name, pkg.dir.display()));
        }
        print_rendered(&warnings);
        report(&a, &pkg, 0, n);
        finished(&a, started);
        nabic_core::timing::exit(0);
    }
    progress(&a, "Checking", &pkg);
    let source = stdin.then(|| {
        let mut src = String::new();
        if let Err(e) = std::io::Read::read_to_string(&mut std::io::stdin(), &mut src) {
            fail(&format!("cannot read stdin: {e}"));
        }
        src
    });
    let (mut errors, mut warnings) = (0, 0);
    let (mut shown, mut files) = (String::new(), Vec::new());
    for target in pkg.library_target().into_iter().chain([pkg.clone()]) {
        if errors > 0 {
            break;
        }
        if let Some(lib) = target.library.as_ref() {
            a.externs.push((lib_name(&target), lib.clone()));
        }
        let mut session = session(&a, &target);
        let (result, diags) = nabic_tools::analysis::check(
            &mut session,
            source.as_deref(),
            &target.root,
            &a.lint_levels,
            codegen.then_some(&a.opts),
        );
        reused(&a, &result);
        for d in &diags {
            result.report(d);
            if kept.is_some() {
                shown += &result.render(d);
            }
        }
        files.extend(result.files.iter().cloned());
        let e = diags.iter().filter(|d| d.is_error()).count();
        errors += e;
        warnings += diags.len() - e;
    }
    if let Some(k) = kept.filter(|_| errors == 0) {
        k.put(warnings, &shown, &files);
    }
    report(&a, &pkg, errors, warnings);
    finished(&a, started);
    nabic_core::timing::exit(i32::from(errors > 0));
}

fn report(a: &Args, pkg: &Package, errors: usize, warnings: usize) {
    if !a.quiet && !a.json {
        term::status(
            "Checked",
            &format!("{}: {}", pkg.name, counts(errors, warnings)),
        );
    }
}

/// The record of a check without errors: an unchanged package is not
/// checked again, its warnings are shown again.
struct Checked {
    fp: nabic_interface::Fingerprint,
    /// How many warnings there were.
    count: PathBuf,
}

impl Checked {
    fn new(a: &Args, pkg: &Package, codegen: bool) -> Self {
        let what = if codegen { "check" } else { "lint" };
        let count =
            (out_dir(a, Some(pkg)).join("incremental")).join(format!("{}-{what}", pkg.name));
        let words = [format!("{what} {}", a.check_library)];
        let fp = fingerprint_with(a, pkg, &count, Vec::new(), &words, &[]);
        Self { fp, count }
    }

    fn get(&self) -> Option<(usize, String)> {
        let warnings = self.fp.fresh()?;
        let n = std::fs::read_to_string(&self.count).ok()?;
        Some((n.parse().ok()?, warnings))
    }

    fn put(&self, n: usize, warnings: &str, files: &[PathBuf]) {
        if let Some(d) = self.count.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        if std::fs::write(&self.count, n.to_string()).is_ok() {
            self.fp.save(files, warnings);
        }
    }
}
