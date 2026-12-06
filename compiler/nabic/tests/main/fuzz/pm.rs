//! The package manager's readers of untrusted input, in process:
//!
//! - `archive`: a downloaded package archive unpacks (`tar`, as `nabi`
//!   runs it) or is refused, and nothing it holds reaches outside the
//!   unpack directory: no file beside it, no link that resolves out of
//!   it, no hard link to a file outside.
//! - `manifest`: `nabi.nabion` text (packages, workspaces, `target`
//!   predicates) parses or is rejected, never panics.
//! - `lock`: `nabi.lock` and registry and native index lines parse or
//!   are rejected; what parses writes back to text that parses to the
//!   same value.
//! - `semver`: versions, requirements and toolchain pins parse or are
//!   rejected; versions print back to themselves and order consistently.

use crate::common::scratch;
use crate::fuzz::bytes::{note, shape};
use nabi_manifest::lock::Lock;
use nabi_manifest::semver::{Req, Version};
use nabi_manifest::{manifest, pin, platform, workspace};
use nabi_resolve::{native, registry};
use nabic_target::TargetSpec;
use std::cell::RefCell;
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

const SECRET: &[u8] = b"outside the unpack directory\n";

thread_local! {
    /// This thread's scratch directory: `outside/secret`, the archive,
    /// and `root`, where it unpacks.
    static DIR: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

fn archive_dir() -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    DIR.with(|d| {
        d.borrow_mut()
            .get_or_insert_with(|| {
                scratch(&format!(
                    "fuzz-archive-{}",
                    N.fetch_add(1, Ordering::Relaxed)
                ))
            })
            .clone()
    })
}

/// What reaches outside `root` (resolved: `real`) from the tree under
/// `dir`.
fn escapes(dir: &Path, real: &Path) -> Option<String> {
    for e in std::fs::read_dir(dir).ok()?.filter_map(Result::ok) {
        let p = e.path();
        let Ok(meta) = std::fs::symlink_metadata(&p) else {
            continue;
        };
        if meta.is_symlink() {
            if std::fs::canonicalize(&p).is_ok_and(|r| !r.starts_with(real)) {
                return Some("a link resolves outside the unpack directory".into());
            }
        } else if meta.is_dir() {
            if let Some(e) = escapes(&p, real) {
                return Some(e);
            }
        }
    }
    None
}

/// `dir` removed, also when an archive left a directory without
/// permissions in it.
fn remove(dir: &Path) {
    if std::fs::remove_dir_all(dir).is_ok() || !dir.exists() {
        return;
    }
    #[cfg(unix)]
    {
        fn open(d: &Path) {
            let _ = std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o755));
            for e in std::fs::read_dir(d)
                .into_iter()
                .flatten()
                .filter_map(Result::ok)
            {
                if e.file_type().is_ok_and(|t| t.is_dir()) {
                    open(&e.path());
                }
            }
        }
        open(dir);
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(unix)]
fn links(p: &Path) -> u64 {
    std::fs::metadata(p).map_or(0, |m| m.nlink())
}

// Link counts are not in stable std on windows: hard links out of the
// root are not checked there.
#[cfg(not(unix))]
const fn links(_: &Path) -> u64 {
    1
}

pub fn archive(data: &[u8]) -> Result<(), String> {
    let dir = archive_dir();
    let (outside, file, root) = (dir.join("outside"), dir.join("a.tar"), dir.join("root"));
    let secret = outside.join("secret");
    remove(&root);
    if std::fs::read(&secret).ok().as_deref() != Some(SECRET) {
        let _ = std::fs::remove_dir_all(&outside);
        std::fs::create_dir_all(&outside).map_err(|e| format!("scratch: {e}"))?;
        std::fs::write(&secret, SECRET).map_err(|e| format!("scratch: {e}"))?;
    }
    std::fs::write(&file, data).map_err(|e| format!("scratch: {e}"))?;
    let r = native::extract(&file, &root);
    note(
        &r.as_ref()
            .map_or_else(|e| shape(e), |()| "unpacked".to_owned()),
    );
    let unpacked = r.is_ok();
    // Accepted or refused, nothing outside `root` changed.
    let mut beside: Vec<String> = std::fs::read_dir(&dir)
        .map_err(|e| format!("scratch: {e}"))?
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| !matches!(n.as_str(), "outside" | "a.tar" | "root"))
        .collect();
    beside.extend(
        std::fs::read_dir(&outside)
            .map_err(|e| format!("scratch: {e}"))?
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .filter(|n| n != "secret"),
    );
    if !beside.is_empty() {
        return Err("a file was written beside the unpack directory".into());
    }
    if std::fs::read(&secret).ok().as_deref() != Some(SECRET) {
        return Err("a file outside the unpack directory changed".into());
    }
    if links(&secret) != 1 {
        return Err("a hard link reaches a file outside the unpack directory".into());
    }
    if unpacked {
        let real = std::fs::canonicalize(&root).map_err(|e| format!("scratch: {e}"))?;
        if let Some(e) = escapes(&root, &real) {
            return Err(e);
        }
    }
    Ok(())
}

/// A ustar member: `kind` `0` a file, `1` a hard link, `2` a symbolic
/// link, `5` a directory.
fn member(out: &mut Vec<u8>, name: &str, kind: u8, link: &str, body: &[u8]) {
    let mut h = [0u8; 512];
    let field = |h: &mut [u8; 512], at: usize, v: &[u8]| h[at..at + v.len()].copy_from_slice(v);
    field(&mut h, 0, name.as_bytes());
    field(&mut h, 100, b"0000644\0");
    field(&mut h, 108, b"0000000\0");
    field(&mut h, 116, b"0000000\0");
    field(&mut h, 124, format!("{:011o}\0", body.len()).as_bytes());
    field(&mut h, 136, b"00000000000\0");
    field(&mut h, 148, b"        ");
    h[156] = kind;
    field(&mut h, 157, link.as_bytes());
    field(&mut h, 257, b"ustar\x0000");
    let sum: u32 = h.iter().map(|b| u32::from(*b)).sum();
    field(&mut h, 148, format!("{sum:06o}\0 ").as_bytes());
    out.extend_from_slice(&h);
    out.extend_from_slice(body);
    out.resize(out.len().div_ceil(512) * 512, 0);
}

pub fn archive_seeds() -> Vec<Vec<u8>> {
    let tar = |members: &[(&str, u8, &str, &[u8])]| {
        let mut out = Vec::new();
        for (name, kind, link, body) in members {
            member(&mut out, name, *kind, link, body);
        }
        out.resize(out.len() + 1024, 0);
        out
    };
    let src: &[u8] = b"pub fn area(w: f64, h: f64) -> f64 { w * h }\n";
    let manifest: &[u8] = b"Package { name: \"geom\", version: \"0.1.0\", deps: {} }\n";
    let mut out = vec![
        tar(&[
            ("geom-0.1.0/", b'5', "", b""),
            ("geom-0.1.0/nabi.nabion", b'0', "", manifest),
            ("geom-0.1.0/src/", b'5', "", b""),
            ("geom-0.1.0/src/lib.nabi", b'0', "", src),
            ("geom-0.1.0/src/l.nabi", b'2', "lib.nabi", b""),
            (
                "geom-0.1.0/src/h.nabi",
                b'1',
                "geom-0.1.0/src/lib.nabi",
                b"",
            ),
        ]),
        tar(&[
            ("p/", b'5', "", b""),
            ("p/up", b'2', "..", b""),
            ("p/x", b'2', "/etc", b""),
            ("p/y", b'1', "../outside/secret", b""),
            ("p/z", b'2', "up/../outside/secret", b""),
        ]),
        tar(&[
            ("d/", b'5', "", b""),
            ("d/e/", b'5', "", b""),
            ("d/e/up", b'2', "../..", b""),
            ("d/x", b'2', "e/up/..", b""),
            ("d/x/outside/secret", b'0', "", b"overwritten\n"),
        ]),
    ];
    // The compressed form `nabi` downloads, as the system `tar` writes it.
    let dir = scratch("fuzz-archive-seeds");
    let tree = dir.join("geom-0.1.0");
    let _ = std::fs::create_dir_all(tree.join("src"));
    let _ = std::fs::write(tree.join("nabi.nabion"), manifest);
    let _ = std::fs::write(tree.join("src/lib.nabi"), src);
    let gz = dir.join("a.tar.gz");
    let made = Command::new("tar")
        .arg("-czf")
        .arg(&gz)
        .arg("-C")
        .arg(&dir)
        .arg("geom-0.1.0")
        .status()
        .is_ok_and(|s| s.success());
    if let Some(b) = std::fs::read(&gz).ok().filter(|_| made) {
        out.push(b);
    }
    out
}

// A test's shape, as the others.
#[allow(clippy::unnecessary_wraps)]
pub fn manifest(data: &[u8]) -> Result<(), String> {
    let Ok(text) = std::str::from_utf8(data) else {
        return Ok(());
    };
    let m = manifest::parse(text, "nabi.nabion");
    let _ = manifest::toolchain_pin(text);
    let w = workspace::members_of(text, "nabi.nabion");
    note(&format!(
        "{}; {}",
        shape(&m.err().unwrap_or_default()),
        shape(&w.err().unwrap_or_default())
    ));
    let host = TargetSpec::host();
    for line in text.lines() {
        let _ = platform::check(line);
        let _ = platform::matches(Some(line), host);
    }
    Ok(())
}

pub fn manifest_seeds() -> Vec<Vec<u8>> {
    let mut out = examples("nabi.nabion");
    out.push(
        b"Workspace { members: [\"a\", \"tools/*\"], lints: { unused: \"deny\" } }\n\
          cfg(all(unix, not(target_os = \"macos\"), any(target_arch = \"x86_64\")))\n\
          x86_64-unknown-linux-gnu\n"
            .to_vec(),
    );
    out.push(
        b"Package {\n    name: \"app\",\n    version: \"0.1.0\",\n    toolchain: \"^0.1\",\n    \
          deps: {\n        \"json\": Dep::git(\"https://example.com/json.git\", tag: \"v1.2\"),\n        \
          \"geom\": \"^0.3\",\n        \"z\": Dep::native(\"^1.3\", target: \"cfg(unix)\"),\n    },\n    \
          features: { default: [\"fast\"], fast: [\"json/simd\"] },\n}\n"
            .to_vec(),
    );
    out
}

/// The files named `name` under the repository's examples.
fn examples(name: &str) -> Vec<Vec<u8>> {
    let dir = crate::common::workspace().join("examples");
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
    {
        if let Ok(b) = std::fs::read(e.path().join(name)) {
            out.push(b);
        }
    }
    out
}

pub fn lock(data: &[u8]) -> Result<(), String> {
    let Ok(text) = std::str::from_utf8(data) else {
        return Ok(());
    };
    let took = |r: bool| if r { "+" } else { "-" };
    note(&format!(
        "{}{}{}",
        took(Lock::parse(text, "nabi.lock").is_ok()),
        took(registry::parse_file(text, "index").is_ok()),
        took(native::parse_file(text, "native").is_ok()),
    ));
    if let Ok(l) = Lock::parse(text, "nabi.lock") {
        let printed = l.to_text();
        match Lock::parse(&printed, "nabi.lock") {
            // The text is canonical (packages by name): it prints back
            // to itself.
            Ok(m) if m.to_text() == printed => {}
            Ok(_) => return Err("lock: printed lock parses to another lock".into()),
            Err(_) => return Err("lock: printed lock does not parse".into()),
        }
    }
    if let Ok(es) = registry::parse_file(text, "index") {
        for e in es {
            match registry::parse_file(&e.to_line(), "index").as_deref() {
                Ok([f]) if *f == e => {}
                Ok(_) => return Err("index: printed line parses to another entry".into()),
                Err(_) => return Err("index: printed line does not parse".into()),
            }
        }
    }
    if let Ok(es) = native::parse_file(text, "native") {
        for e in es {
            match native::parse_file(&e.to_line(), "native").as_deref() {
                Ok([f]) if *f == e => {}
                Ok(_) => return Err("native: printed line parses to another entry".into()),
                Err(_) => return Err("native: printed line does not parse".into()),
            }
        }
    }
    let _ = native::parse_one(text, "native");
    Ok(())
}

pub fn lock_seeds() -> Vec<Vec<u8>> {
    let mut out = examples("nabi.lock");
    let h = "ab".repeat(32);
    out.push(
        format!(
            "Package {{ name: \"geom\", version: \"0.3.1\", deps: [{{ name: \"num\", req: \
             \"^1.2\", kind: \"normal\", features: [\"simd\"], target: \"cfg(unix)\" }}], \
             features: {{ default: [\"num/simd\"] }}, source: Dep::git(\"https://github.com/o/geom\", \
             rev: \"{c}\"), tree: \"{t}\", yanked: false, nabi_version: \"0.1.0\" }}\n\
             Library {{ name: \"std\" }}\n",
            c = "c".repeat(40),
            t = "d".repeat(40)
        )
        .into_bytes(),
    );
    out.push(
        format!(
            "Native {{ name: \"zz\", version: \"1.0.0\", deps: {{ \"yy\": Dep::native(\"^1.0\") }}, \
             targets: {{ \"aarch64-apple-darwin\": Artifact {{ url: \"https://x/zz.tar.gz\", \
             sha256: \"{h}\", links: {{ \"zz\": \"static\" }}, runtime: [\"bin/zz.dll\"] }} }}, \
             yanked: false }}\n"
        )
        .into_bytes(),
    );
    out
}

/// The kinds of message a version is refused with.
const REFUSALS: &[&str] = &[
    "three numbers",
    "major version",
    "minor version",
    "patch version",
    "too large",
    "pre-release",
    "build metadata",
];

pub fn semver(data: &[u8]) -> Result<(), String> {
    let Ok(text) = std::str::from_utf8(data) else {
        return Ok(());
    };
    let mut versions = Vec::new();
    // Which kinds the lines were, and how the others were refused.
    let mut what = std::collections::BTreeSet::new();
    for line in text.lines() {
        what.insert(match (Version::parse(line), Req::parse(line)) {
            (Ok(_), _) => "version".to_owned(),
            (_, Ok(_)) => "requirement".to_owned(),
            (Err(e), _) => REFUSALS
                .iter()
                .find(|r| e.contains(*r))
                .map_or("other", |r| r)
                .to_owned(),
        });
        if let Ok(v) = Version::parse(line) {
            let printed = v.to_string();
            match Version::parse(&printed) {
                Ok(w) if w == v => {}
                _ => return Err("version: printed version does not parse to itself".into()),
            }
            versions.push(v);
        }
        if let Ok(r) = Req::parse(line) {
            for v in &versions {
                let _ = r.matches(v);
            }
        }
        if let Ok(p) = pin::ToolchainReq::parse(line) {
            let _ = p.matches(line);
            let _ = p.matches("0.1.5");
        }
        let _ = pin::series(line);
        let _ = pin::nabi_version(line);
        let _ = pin::builds_with(line, "0.1.5");
        let _ = pin::builds_with("0.1.0", line);
        let _ = pin::admits(line);
        let _ = pin::pin_matches(line, line);
    }
    note(&what.into_iter().collect::<Vec<_>>().join(";"));
    for a in &versions {
        for b in &versions {
            if a.cmp(b) != b.cmp(a).reverse() {
                return Err("version: order is not antisymmetric".into());
            }
        }
    }
    Ok(())
}

pub fn semver_seeds() -> Vec<Vec<u8>> {
    vec![
        b"1.2.3\n1.0.0-rc.1+build.5\n0.1.0-alpha.beta.1\n18446744073709551615.0.0\n".to_vec(),
        b"^1.2\n~1.2.3\n=1.0\n>=1.2, <2\n1.*\n*\n^1.0.0-rc.1\n<=0.0.0-0\n".to_vec(),
        b"0.1\n0.1.5\n0.1.0-rc.1\n0.1.5-x86_64-unknown-linux-gnu\n^0.1\n>0.1.2\n".to_vec(),
    ]
}
