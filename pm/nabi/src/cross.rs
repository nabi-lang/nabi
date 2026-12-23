//! `nabi test --cross-check=<backend>`: the test harness built by nabic's
//! own code generator and by `<backend>` (`-C codegen-backend`), the
//! second under `<target>/cross-<backend>/` so neither build's units,
//! caches or executables meet the other's, then every case run from both
//! and compared (`nabic_harness::cross`).

#[allow(clippy::wildcard_imports)]
use crate::*;
use nabic_harness::RunOptions;
use nabic_harness::cross::NATIVE;

/// Build and cross-check the tests; the exit code.
pub(crate) fn harness(
    g: &Global,
    pre: &[String],
    post: &[String],
    opts: &RunOptions,
    backend: &str,
) -> Result<i32, String> {
    if let Some(flag) = picks_backend(post) {
        return Err(format!(
            "give at most one of `--cross-check` and `{flag}`: it builds with {NATIVE} and \
             with `{backend}` itself"
        ));
    }
    let mut inv = invocation(g, "test", pre, post, None)?;
    if let Some(why) = nabic_interface::component::missing(backend) {
        return Err(why);
    }
    // Right after the command, before `--`.
    let at = g.color.iter().count() + pre.len() + 1;
    let base = inv.args.clone();
    let builds = [
        vec!["-C".to_owned(), format!("codegen-backend={NATIVE}")],
        vec![
            "-C".to_owned(),
            format!("codegen-backend={backend}"),
            format!("--target-subdir=cross-{backend}"),
        ],
    ];
    let tmp = TempEntry::dir("nabi-harness-").map_err(|e| e.to_string())?;
    let mut texts = Vec::new();
    for (i, extra) in builds.into_iter().enumerate() {
        inv.args.clone_from(&base);
        inv.args.splice(at..at, extra);
        let (mut c, nabic) = command_of("test", &inv)?;
        let manifest = tmp.path().join(format!("manifest-{i}"));
        c.arg("--emit-harness").arg(&manifest);
        let status = c
            .status()
            .map_err(|e| format!("cannot run {}: {e}", nabic.display()))?;
        if !status.success() {
            return Ok(status.code().unwrap_or(1));
        }
        // No manifest means there was nothing to run (e.g. `--emit`).
        let Ok(text) = std::fs::read_to_string(&manifest) else {
            return Ok(0);
        };
        nabic_harness::check_version(&text)?;
        texts.push(text);
    }
    // nabi builds the plugins once, into the native build's directory.
    let out = texts[0]
        .lines()
        .find_map(|l| l.strip_prefix("outdir "))
        .map(PathBuf::from);
    plugins_beside_harness(&texts[0], &inv.plugins, post, None)?;
    plugins_beside_harness(&texts[1], &inv.plugins, post, out.as_deref())?;
    Ok(nabic_harness::cross::run(
        &texts[0],
        &texts[1],
        backend,
        opts,
        &mut std::io::stdout().lock(),
    ))
}

/// The `-C codegen-backend` in `post` (up to `--`), as written.
fn picks_backend(post: &[String]) -> Option<String> {
    let mut it = post.iter().take_while(|a| *a != "--").peekable();
    let picks = |v: &str| v.starts_with("codegen-backend");
    while let Some(a) = it.next() {
        match a.as_str() {
            "-C" | "--codegen" => {
                if let Some(v) = it.peek().filter(|v| picks(v)) {
                    return Some(format!("{a} {v}"));
                }
            }
            _ if a.strip_prefix("--codegen=").is_some_and(picks) => return Some(a.clone()),
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::picks_backend;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn backend_flags() {
        let p = |a: &[&str]| picks_backend(&args(a));
        assert_eq!(
            p(&["-C", "codegen-backend=llvm"]).as_deref(),
            Some("-C codegen-backend=llvm")
        );
        assert_eq!(
            p(&["--codegen=codegen-backend=x"]).as_deref(),
            Some("--codegen=codegen-backend=x")
        );
        assert_eq!(p(&["-C", "overflow-checks=no", "-O2"]), None);
        assert_eq!(p(&["--", "-C", "codegen-backend=llvm"]), None);
    }
}
