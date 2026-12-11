//! Where `include_str!` / `include_bytes!` may read.
//!
//! Unconfined (the default) a path is relative to the including file and
//! may name any file. Confined (`nabi doc --sandbox`, for packages nobody vetted) it
//! must stay inside the package of the including file: absolute paths
//! and paths that leave the package, by `..` or by a symbolic link, are
//! refused.

use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

static CONFINED: AtomicBool = AtomicBool::new(false);

/// Confine every later include of this process to its package.
pub fn confine(on: bool) {
    CONFINED.store(on, Ordering::Relaxed);
}

#[must_use]
pub fn confined() -> bool {
    CONFINED.load(Ordering::Relaxed)
}

/// The file an include in `file` names by the string literal body `lit`,
/// or why it may not be read.
pub fn resolve(file: &str, lit: &str) -> Result<PathBuf, String> {
    resolve_in(file, lit, confined())
}

fn resolve_in(file: &str, lit: &str, confined: bool) -> Result<PathBuf, String> {
    let path = crate::parser::include_path(file, lit);
    if !confined {
        return Ok(path);
    }
    let rel = nabic_lexer::escape::unescape(lit, nabic_lexer::escape::EscapeMode::Str)
        .unwrap_or_else(|_| lit.to_owned());
    let written = Path::new(&rel);
    if written.has_root() || written.is_absolute() || written.components().any(is_prefix) {
        return Err(format!(
            "cannot read \"{lit}\": `--sandbox` refuses absolute paths; name a file inside the \
             package, relative to this one (`include_str!(\"data/x.txt\")`)"
        ));
    }
    let here = Path::new(file).parent().unwrap_or_else(|| Path::new(""));
    let root = package_root(here);
    let outside = || {
        format!(
            "cannot read \"{lit}\": it is outside the package ({}), and `--sandbox` reads only \
             files inside it; move the file into the package and name it relative to this one",
            root.display()
        )
    };
    // By the text first: `..` may name a directory that does not exist.
    let abs = |p: &Path| std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    if !normal(&abs(&path)).starts_with(normal(&abs(&root))) {
        return Err(outside());
    }
    // Then by what is there: a link inside may point out.
    if let (Ok(real), Ok(real_root)) = (path.canonicalize(), root.canonicalize()) {
        if !real.starts_with(&real_root) {
            return Err(outside());
        }
    }
    Ok(path)
}

const fn is_prefix(c: Component<'_>) -> bool {
    matches!(c, Component::Prefix(_) | Component::RootDir)
}

/// `p` with `.` dropped and `..` taken back, by the text alone.
fn normal(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    out
}

/// The package directory `dir` is in: the nearest directory at or above
/// it with a `nabi.nabion`, or a `src/lib.nabi` / `src/main.nabi`; `dir`
/// itself when there is none (a lone script).
fn package_root(dir: &Path) -> PathBuf {
    let start = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    let start = std::path::absolute(start).unwrap_or_else(|_| start.to_path_buf());
    for d in start.ancestors() {
        if d.join("nabi.nabion").is_file()
            || d.join("src/lib.nabi").is_file()
            || d.join("src/main.nabi").is_file()
        {
            return d.to_path_buf();
        }
    }
    start
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confined_paths() {
        let dir = std::env::temp_dir().join(format!("nabic-include-{}", std::process::id()));
        let pkg = dir.join("pkg");
        std::fs::create_dir_all(pkg.join("src/data")).unwrap();
        std::fs::write(pkg.join("nabi.nabion"), "Package { name: \"pkg\" }\n").unwrap();
        std::fs::write(pkg.join("src/data/a.txt"), "a").unwrap();
        std::fs::write(pkg.join("README.md"), "r").unwrap();
        std::fs::write(dir.join("secret"), "s").unwrap();
        let file = pkg.join("src/lib.nabi").display().to_string();
        assert!(resolve_in(&file, "data/a.txt", true).is_ok());
        assert!(resolve_in(&file, "../README.md", true).is_ok());
        let e = resolve_in(&file, "../../secret", true).unwrap_err();
        assert!(e.contains("outside the package"), "{e}");
        let e = resolve_in(&file, "../../nowhere/x", true).unwrap_err();
        assert!(e.contains("outside the package"), "{e}");
        let abs = dir.join("secret").display().to_string();
        let e = resolve_in(&file, &abs, true).unwrap_err();
        assert!(e.contains("refuses absolute paths"), "{e}");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.join("secret"), pkg.join("src/link")).unwrap();
            let e = resolve_in(&file, "link", true).unwrap_err();
            assert!(e.contains("outside the package"), "{e}");
        }
        assert!(resolve_in(&file, "../../secret", false).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
