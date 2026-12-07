//! `tls`: the standard library's X.509 / DER / PEM parsers and its TLS
//! record and handshake readers (`library/std/src/net/tls*`), which are
//! Nabi code. `tls.nabi` is built once at `-O2`; each input runs it in a
//! process of its own: a panic, a signal or a hang is the crash.
//!
//! The first byte of an input picks the parser (see `tls.nabi`); the
//! seeds are the certificates and keys of the `std_302_5_tls_*` and
//! `std_221_*` cases, and a `ClientHello` and a server flight the driver
//! captures from a real handshake, in TLS 1.3 and in 1.2.

use crate::common::{NABIC, output_within, scratch, setup, workspace};
use crate::fuzz::bytes::{note, shape};
use crate::fuzz::mask;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

const DRIVER: &str = include_str!("tls.nabi");
/// Each exchange waits at most 2 s for its peer; a run past this hangs.
const LIMIT: Duration = Duration::from_secs(8);

/// `const NAME: str = "..";` of `src`.
fn constant(src: &str, name: &str) -> String {
    let head = format!("const {name}: str = \"");
    let at = src.find(&head).unwrap_or_else(|| panic!("no {name}"));
    let end = at + src[at..].find("\";\n").unwrap() + 3;
    src[at..end].to_owned()
}

/// The built driver.
fn driver() -> &'static PathBuf {
    static EXE: OnceLock<PathBuf> = OnceLock::new();
    EXE.get_or_init(|| {
        let env = setup();
        let dir = scratch("fuzz-tls");
        let hostile =
            std::fs::read_to_string(workspace().join("tests/cases/std_302_5_tls_hostile.nabi"))
                .unwrap();
        let mut src: String = ["CA", "GOOD", "KEY"]
            .iter()
            .map(|n| constant(&hostile, n) + "\n")
            .collect();
        src.push_str(DRIVER);
        std::fs::write(dir.join("driver.nabi"), src).unwrap();
        let exe = dir.join("driver");
        let mut c = Command::new(NABIC);
        c.current_dir(&dir)
            .args(["-q", "--color=never", "build", "driver.nabi", "-O2"])
            .arg("--bootstrap")
            .arg(&env.bootstrap)
            .arg("--bootstrap")
            .arg(env.workspace.join("library/std/src/lib.nabi"))
            .arg("--bootstrap")
            .arg(env.workspace.join("library/bare/src/lib.nabi"))
            .arg("--nabir")
            .arg(&env.nabir)
            .arg("--target-dir")
            .arg(dir.join("target"))
            .arg("-o")
            .arg(&exe);
        let b = output_within(&mut c, Duration::from_secs(1800)).unwrap();
        assert!(
            b.status.success(),
            "tls driver does not build:\n{}",
            String::from_utf8_lossy(&b.stderr)
        );
        exe
    })
}

/// The crash signature of a driver run's stderr and status.
fn signature(code: Option<i32>, stderr: &str) -> Option<String> {
    if let Some(at) = stderr.find("' panicked at ") {
        let rest = &stderr[at + "' panicked at ".len()..];
        let file = rest.split(':').next().unwrap_or("");
        let msg = rest.lines().nth(1).unwrap_or("");
        return Some(format!("panic {file}: {}", mask(msg)));
    }
    match code {
        Some(0) => None,
        Some(c) => Some(format!("exit {c}")),
        None => Some("signal".into()),
    }
}

pub fn tls(data: &[u8]) -> Result<(), String> {
    static N: AtomicUsize = AtomicUsize::new(0);
    let exe = driver();
    let file = exe.with_file_name(format!("in-{}", N.fetch_add(1, Ordering::Relaxed)));
    std::fs::write(&file, data).map_err(|e| format!("scratch: {e}"))?;
    let r = output_within(Command::new(exe).arg(&file), LIMIT);
    let _ = std::fs::remove_file(&file);
    let out = r.map_err(|_| "timeout".to_owned())?;
    // How the parser or the handshake ended (the driver's one line).
    if let Some(l) = String::from_utf8_lossy(&out.stdout).lines().next() {
        note(&shape(l));
    }
    signature(out.status.code(), &String::from_utf8_lossy(&out.stderr)).map_or(Ok(()), Err)
}

/// The base64 of a PEM body (quoted in a case: `\n` escapes too).
fn base64(text: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let (mut acc, mut bits) = (0u32, 0);
    for c in text.replace("\\n", "").bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => continue,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    out
}

/// Each PEM block of `src`: its text and its DER.
fn pem_blocks(src: &str) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    let mut rest = src;
    while let Some(at) = rest.find("-----BEGIN ") {
        let body = &rest[at..];
        let Some(head_end) = body[11..].find("-----").map(|i| i + 16) else {
            break;
        };
        let Some(end) = body.find("-----END ") else {
            break;
        };
        let Some(tail) = body[end + 9..].find("-----").map(|i| end + 9 + i + 5) else {
            break;
        };
        out.push((
            body[..tail].replace("\\n", "\n"),
            base64(&body[head_end..end]),
        ));
        rest = &body[tail..];
    }
    out
}

fn tagged(tag: u8, b: &[u8]) -> Vec<u8> {
    let mut v = vec![tag];
    v.extend_from_slice(b);
    v
}

pub fn tls_seeds() -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let dir = workspace().join("tests/cases");
    let mut names: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| Some(e.ok()?.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("std_302_5_tls") || n.starts_with("std_221_"))
        })
        .collect();
    names.sort();
    for p in names {
        let Ok(src) = std::fs::read_to_string(&p) else {
            continue;
        };
        for (pem, der) in pem_blocks(&src) {
            out.push(tagged(0, &der));
            out.push(tagged(1, pem.as_bytes()));
        }
    }
    let cap =
        output_within(Command::new(driver()).arg("capture"), LIMIT).expect("tls driver capture");
    let text = String::from_utf8_lossy(&cap.stdout);
    for (tag, line) in [2u8, 3, 4, 5].into_iter().zip(text.lines()) {
        out.push(tagged(tag, &crate::fuzz::bytes::from_hex(line)));
    }
    assert!(out.len() > 4, "tls: no seeds");
    println!("tls: {} seeds", out.len());
    out
}
