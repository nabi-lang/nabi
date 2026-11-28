//! The C build step: a package's `c.sources` compiled by nabicc, Nabi's
//! own C compiler, into objects nabic links in (`--native-object`).
//! Nothing runs a system C compiler. Only sources whose inputs changed
//! compile again.

use crate::manifest::CSources;
use nabic_target::TargetSpec;
use std::path::{Path, PathBuf};
use std::process::Command;

/// What one package's C build needs.
pub struct Unit<'a> {
    /// The package (the error names it).
    pub package: &'a str,
    /// The manifest's directory: `c` paths are relative to it.
    pub dir: &'a Path,
    pub c: &'a CSources,
    /// Header directories of its `Dep::system` libraries, after `c.include`.
    pub include: &'a [PathBuf],
    pub target: &'a TargetSpec,
    /// `-O<level>` of the build (`0`..`3`, `s`).
    pub opt: &'a str,
    /// Where its objects go (`target/<profile>/c/<package>/`).
    pub out: &'a Path,
    pub quiet: bool,
}

/// Whether `obj` was built with `key` and is newer than every file its
/// make rule `dep` lists.
fn fresh(obj: &Path, dep: &Path, stamp: &Path, key: &str) -> bool {
    let Ok(built) = std::fs::metadata(obj).and_then(|m| m.modified()) else {
        return false;
    };
    if std::fs::read_to_string(stamp).ok().as_deref() != Some(key) {
        return false;
    }
    let Ok(rule) = std::fs::read_to_string(dep) else {
        return false;
    };
    let Some(inputs) = rule_inputs(&rule) else {
        return false;
    };
    inputs.iter().all(|f| {
        std::fs::metadata(f)
            .and_then(|m| m.modified())
            .is_ok_and(|t| t <= built)
    })
}

/// The prerequisites of make rule `rule` (`obj: a b \` lines). The rule's
/// `:` is the one before a blank or the line's end, so a Windows drive
/// (`C:\..`) is part of a path; `\ ` is a space inside one.
fn rule_inputs(rule: &str) -> Option<Vec<String>> {
    let rule = rule.replace("\\\r\n", " ").replace("\\\n", " ");
    let b = rule.as_bytes();
    let colon =
        (0..b.len()).find(|&i| b[i] == b':' && b.get(i + 1).is_none_or(u8::is_ascii_whitespace))?;
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut chars = rule[colon + 1..].chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&' ') => {
                cur.push(' ');
                chars.next();
            }
            c if c.is_whitespace() => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    Some(out)
}

/// The objects of `u`'s C sources, compiled when changed.
pub fn compile(u: &Unit<'_>) -> Result<Vec<PathBuf>, String> {
    let c = u.c;
    std::fs::create_dir_all(u.out).map_err(|e| format!("{}: {e}", u.out.display()))?;
    let nabicc = crate::toolchain::tool_for("nabicc")?;
    let mut args: Vec<String> = vec![
        "-c".to_owned(),
        format!("--target={}", u.target.name),
        format!("-O{}", u.opt),
    ];
    if u.opt == "0" {
        args.push("-g".to_owned());
    }
    if let Some(s) = &c.std {
        args.push(format!("-std={s}"));
    }
    for i in &c.include {
        args.push(format!("-I{}", u.dir.join(i).display()));
    }
    for i in u.include {
        args.push(format!("-I{}", i.display()));
    }
    for (k, v) in &c.define {
        args.push(format!("-D{k}={v}"));
    }
    args.extend(c.flags.iter().cloned());
    let key = args.join("\n");
    let mut objects = Vec::new();
    let mut jobs = Vec::new();
    for s in &c.sources {
        let src = u.dir.join(s);
        if !src.is_file() {
            return Err(format!(
                "{}: no such C source (named in `c.sources` of package `{}`)",
                src.display(),
                u.package
            ));
        }
        let stem: String = s
            .chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || ch == '.' {
                    ch
                } else {
                    '_'
                }
            })
            .collect();
        let obj = u.out.join(format!("{stem}.o"));
        let dep = u.out.join(format!("{stem}.d"));
        let stamp = u.out.join(format!("{stem}.flags"));
        if !fresh(&obj, &dep, &stamp, &key) {
            jobs.push((src, obj.clone(), dep, stamp));
        }
        objects.push(obj);
    }
    let verbose = !u.quiet && crate::VERBOSE.load(std::sync::atomic::Ordering::Relaxed);
    if !jobs.is_empty() && !u.quiet {
        eprintln!("   Compiling {} C source(s) of {}", jobs.len(), u.package);
    } else if verbose {
        eprintln!(
            "       Fresh {} C source(s) of {}",
            objects.len(),
            u.package
        );
    }
    if verbose {
        for (src, obj, dep, _) in &jobs {
            let mut line = vec![nabicc.display().to_string()];
            line.extend(args.iter().cloned());
            line.extend([
                src.display().to_string(),
                "-o".to_owned(),
                obj.display().to_string(),
                "-MD".to_owned(),
                "-MF".to_owned(),
                dep.display().to_string(),
            ]);
            eprintln!("     Running `{}`", line.join(" "));
        }
    }
    // Side by side, one nabicc each.
    let children: Vec<_> = jobs
        .iter()
        .map(|(src, obj, dep, _)| {
            Command::new(&nabicc)
                .args(&args)
                .arg(src)
                .arg("-o")
                .arg(obj)
                .arg("-MD")
                .arg("-MF")
                .arg(dep)
                .env("__NABI_CLI", "nabi")
                .spawn()
                .map_err(|e| format!("cannot run {}: {e}", nabicc.display()))
        })
        .collect::<Result<_, _>>()?;
    let mut failed = false;
    for (mut ch, (_, _, _, stamp)) in children.into_iter().zip(&jobs) {
        let ok = ch.wait().is_ok_and(|s| s.success());
        if ok {
            std::fs::write(stamp, &key).map_err(|e| format!("{}: {e}", stamp.display()))?;
        }
        failed |= !ok;
    }
    if failed {
        return Err(format!(
            "the C sources of package `{}` did not compile",
            u.package
        ));
    }
    Ok(objects)
}

#[cfg(test)]
mod tests {
    use super::rule_inputs;

    #[test]
    fn rule_inputs_keep_drives_and_spaces() {
        let rule = "C:\\t\\app\\c_add.c.o: \\\r\n  C:\\t\\app\\c/add.c \\\n  /x/my\\ h.h\n";
        assert_eq!(
            rule_inputs(rule).unwrap(),
            ["C:\\t\\app\\c/add.c", "/x/my h.h"]
        );
        assert_eq!(rule_inputs("a.o: a.c b.h\n").unwrap(), ["a.c", "b.h"]);
        assert!(rule_inputs("no rule").is_none());
    }
}
