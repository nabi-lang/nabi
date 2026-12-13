//! The JS glue of a JS-hosted wasm32 program (`wasm32-unknown-unknown`):
//! the packages' `js` modules, copied to `js/<name>.mjs` beside it, and
//! `<stem>.glue.mjs`, which imports them for `nabi.mjs`:
//!
//! ```js
//! import * as m0 from "./js/canvas.mjs";
//! export default { "canvas": m0 };
//! ```
//!
//! `load(wasm, { glue })` registers each as import module `<name>`; the
//! `nabi.mjs` command line finds the file beside the module itself.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// `<stem>.glue.mjs` of program `out`.
#[must_use]
pub fn index(out: &Path) -> PathBuf {
    let stem = out.file_stem().unwrap_or_default().to_string_lossy();
    out.with_file_name(format!("{stem}.glue.mjs"))
}

/// Copy `modules` (import module name, file) beside `out` and write its
/// index; without modules, remove an index an earlier build left.
///
/// # Errors
/// A file cannot be read or written.
pub fn write(modules: &[(String, PathBuf)], out: &Path) -> Result<(), String> {
    let at = index(out);
    if modules.is_empty() {
        return match std::fs::remove_file(&at) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(format!("cannot remove {}: {e}", at.display()))
            }
            _ => Ok(()),
        };
    }
    let dir = out.parent().unwrap_or_else(|| Path::new(".")).join("js");
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let mut text = format!(
        "// The JS glue of {}, for nabi.mjs: `load(wasm, {{ glue }})`.\n",
        out.file_name().unwrap_or_default().to_string_lossy()
    );
    let mut table = String::new();
    for (i, (name, file)) in modules.iter().enumerate() {
        let to = dir.join(format!("{name}.mjs"));
        std::fs::copy(file, &to)
            .map_err(|e| format!("cannot copy {} to {}: {e}", file.display(), to.display()))?;
        let _ = writeln!(text, "import * as m{i} from \"./js/{name}.mjs\";");
        let _ = write!(table, "{}\"{name}\": m{i}", if i > 0 { ", " } else { "" });
    }
    let _ = writeln!(text, "export default {{ {table} }};");
    std::fs::write(&at, text).map_err(|e| format!("cannot write {}: {e}", at.display()))
}

#[cfg(test)]
mod tests {
    #[test]
    fn copies_and_indexes() {
        let dir = nabic_core::tmp::test_dir("glue-write");
        let src = dir.join("pkg");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("canvas.mjs"), "export function f() {}\n").unwrap();
        std::fs::write(src.join("audio-out.mjs"), "export function g() {}\n").unwrap();
        let out = dir.join("app.wasm");
        let modules = vec![
            ("canvas".to_owned(), src.join("canvas.mjs")),
            ("audio-out".to_owned(), src.join("audio-out.mjs")),
        ];
        super::write(&modules, &out).unwrap();
        let text = std::fs::read_to_string(dir.join("app.glue.mjs")).unwrap();
        assert!(
            text.contains("import * as m0 from \"./js/canvas.mjs\";"),
            "{text}"
        );
        assert!(
            text.contains("import * as m1 from \"./js/audio-out.mjs\";"),
            "{text}"
        );
        assert!(
            text.contains("export default { \"canvas\": m0, \"audio-out\": m1 };"),
            "{text}"
        );
        assert!(dir.join("js/audio-out.mjs").is_file());
        // A build without modules takes the index away.
        super::write(&[], &out).unwrap();
        assert!(!dir.join("app.glue.mjs").exists());
        super::write(&[], &out).unwrap();
    }
}
