//! Sparse indexes: an index served over HTTP file by file.
//!
//! One is named `sparse+https://<host>/<path>`. Its files are those of a
//! git index at the same paths below that URL (`config.nabion`,
//! `ge/om/geom`, `native/..`), fetched only when read:
//!
//! ```text
//! $NABI_HOME/cache/registry/sparse/<name>-<hash of url>/<file>         a file as last served
//! $NABI_HOME/cache/registry/sparse/<name>-<hash of url>/.meta/<file>   its `Fetched { etag, last_modified }`
//! ```
//!
//! A file is fetched again with `If-None-Match` / `If-Modified-Since`
//! from what was cached; a 304 keeps it, a 404 or 410 removes it.

use nabi_toolchain::net::{curl_flags, https_or_local};
use nabic_nabion::{Doc, Value};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

/// The prefix of a sparse index's URL.
pub const SCHEME: &str = "sparse+";

/// Where the files of index `remote` are fetched from (no trailing `/`),
/// when it is a sparse one.
pub fn base(remote: &str) -> Option<&str> {
    remote.strip_prefix(SCHEME).map(|b| b.trim_end_matches('/'))
}

/// Cached file `rel` of the index in `dir`, if any.
pub fn read(dir: &Path, rel: &str) -> Result<Option<String>, String> {
    let file = dir.join(rel);
    match std::fs::read_to_string(&file) {
        Ok(t) => Ok(Some(t)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", file.display())),
    }
}

/// Every cached file of the index in `dir`, `/`-separated.
pub fn files(dir: &Path) -> Vec<String> {
    fn walk(dir: &Path, rel: &str, out: &mut Vec<String>) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let r = if rel.is_empty() {
                name
            } else {
                format!("{rel}/{name}")
            };
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                walk(&e.path(), &r, out);
            } else {
                out.push(r);
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, "", &mut out);
    out.sort();
    out
}

/// The validators cached with a file.
#[derive(Default)]
struct Fetched {
    etag: Option<String>,
    last_modified: Option<String>,
}

fn meta_file(dir: &Path, rel: &str) -> PathBuf {
    dir.join(".meta").join(rel)
}

fn read_meta(dir: &Path, rel: &str) -> Fetched {
    let Ok(text) = std::fs::read_to_string(meta_file(dir, rel)) else {
        return Fetched::default();
    };
    let Ok(doc) = Doc::parse(&text, "meta") else {
        return Fetched::default();
    };
    let Ok(r) = doc.root().record("Fetched") else {
        return Fetched::default();
    };
    let field = |k: &str| r.opt(k).and_then(|v| v.string().ok());
    Fetched {
        etag: field("etag"),
        last_modified: field("last_modified"),
    }
}

fn write_meta(dir: &Path, rel: &str, f: &Fetched) -> Result<(), String> {
    let path = meta_file(dir, rel);
    let fields = [("etag", &f.etag), ("last_modified", &f.last_modified)]
        .into_iter()
        .filter_map(|(k, v)| Some((k, Value::str(v.as_deref()?))))
        .collect();
    let line = nabic_nabion::to_line(&Value::record(Some("Fetched"), fields)) + "\n";
    put(&path, line.as_bytes())
}

/// Write `bytes` to `path` through a temporary file beside it.
fn put(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = temp(path.parent().unwrap_or(path));
    std::fs::write(&tmp, bytes).map_err(|e| format!("{}: {e}", tmp.display()))?;
    place(&tmp, path)
}

/// A fresh temporary path in `dir`, which is created.
fn temp(dir: &Path) -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let _ = std::fs::create_dir_all(dir);
    dir.join(format!(
        ".tmp-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ))
}

fn place(tmp: &Path, path: &Path) -> Result<(), String> {
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p).map_err(|e| format!("{}: {e}", p.display()))?;
    }
    std::fs::rename(tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(tmp);
        format!("{}: {e}", path.display())
    })
}

/// Fetch file `rel` of the index at `base` into `dir`, conditionally on
/// what is cached; its text, or `None` when the index has no such file.
/// `url` is the index as named (`base` may be its mirror's).
pub fn get(dir: &Path, base: &str, rel: &str, url: &str) -> Result<Option<String>, String> {
    let from = format!("{base}/{rel}");
    let failed = |why: String| {
        let via = if base
            == url
                .strip_prefix(SCHEME)
                .unwrap_or(url)
                .trim_end_matches('/')
        {
            String::new()
        } else {
            format!(" from its mirror {base} (sources.nabion)")
        };
        format!("cannot fetch {url}{via}: {why}")
    };
    if !https_or_local(base) {
        return Err(failed(format!(
            "a sparse index is `sparse+https://..`, not `{SCHEME}{base}`"
        )));
    }
    let cached = dir.join(rel);
    let have = if cached.is_file() {
        read_meta(dir, rel)
    } else {
        Fetched::default()
    };
    let tmp = temp(dir);
    let mut cmd = Command::new("curl");
    cmd.args(["-sS", "-L"])
        .args(curl_flags(base))
        .args(["-D", "-", "-w", "%{http_code}", "-o"])
        .arg(&tmp);
    if let Some(t) = &have.etag {
        cmd.args(["-H", &format!("If-None-Match: {t}")]);
    }
    if let Some(t) = &have.last_modified {
        cmd.args(["-H", &format!("If-Modified-Since: {t}")]);
    }
    let out = cmd
        .arg(&from)
        .output()
        .map_err(|e| format!("cannot run `curl` (is it installed?): {e}"))?;
    let done = |r| {
        let _ = std::fs::remove_file(&tmp);
        r
    };
    if !out.status.success() {
        return done(Err(failed(format!(
            "{}\n(cannot reach the host; with a cached index, `--offline` works without it)",
            String::from_utf8_lossy(&out.stderr).trim()
        ))));
    }
    let all = String::from_utf8_lossy(&out.stdout);
    let (head, code) = all.rsplit_once('\n').unwrap_or(("", &all));
    let code: u16 = code.trim().parse().unwrap_or(0);
    match code {
        200 => {
            let bytes = std::fs::read(&tmp).unwrap_or_default();
            let Ok(text) = String::from_utf8(bytes) else {
                return done(Err(failed(format!("{from} is not UTF-8 text"))));
            };
            let _ = std::fs::remove_file(meta_file(dir, rel));
            place(&tmp, &cached)?;
            write_meta(dir, rel, &validators(head))?;
            Ok(Some(text))
        }
        304 if cached.is_file() => done(read(dir, rel)),
        404 | 410 => {
            let _ = std::fs::remove_file(&cached);
            let _ = std::fs::remove_file(meta_file(dir, rel));
            done(Ok(None))
        }
        _ => done(Err(failed(format!("{from}: HTTP status {code}")))),
    }
}

/// `ETag` and `Last-Modified` of the last response in `head` (after
/// redirects).
fn validators(head: &str) -> Fetched {
    let last = head
        .lines()
        .rev()
        .position(|l| l.starts_with("HTTP/"))
        .map_or(0, |i| head.lines().count() - 1 - i);
    let mut f = Fetched::default();
    for l in head.lines().skip(last) {
        let Some((k, v)) = l.split_once(':') else {
            continue;
        };
        let v = v.trim();
        if v.is_empty() {
            continue;
        }
        match k.trim().to_ascii_lowercase().as_str() {
            "etag" => f.etag = Some(v.to_owned()),
            "last-modified" => f.last_modified = Some(v.to_owned()),
            _ => {}
        }
    }
    f
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    /// A loopback server for `/ix/a` (`ETag: "v1"`, a 304 to a request
    /// that has it) and a 404 for others; each request's path and
    /// `If-None-Match` go to the log.
    fn serve(log: Arc<Mutex<Vec<String>>>) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let mut conn = conn.unwrap();
                let mut reader = BufReader::new(conn.try_clone().unwrap());
                let mut start = String::new();
                reader.read_line(&mut start).unwrap();
                let mut tag = String::new();
                loop {
                    let mut h = String::new();
                    reader.read_line(&mut h).unwrap();
                    let Some((k, v)) = h.trim_end().split_once(": ") else {
                        break;
                    };
                    if k.eq_ignore_ascii_case("if-none-match") {
                        v.clone_into(&mut tag);
                    }
                }
                let path = start.split(' ').nth(1).unwrap_or("").to_owned();
                log.lock().unwrap().push(format!("{path} [{tag}]"));
                let (code, body) = match (path.as_str(), tag.as_str()) {
                    ("/ix/a", "\"v1\"") => (304, ""),
                    ("/ix/a", _) => (200, "one\n"),
                    _ => (404, ""),
                };
                let _ = write!(
                    conn,
                    "HTTP/1.1 {code} X\r\nETag: \"v1\"\r\nContent-Length: {}\r\n\
                     Connection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        port
    }

    #[test]
    fn conditional_get() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let base = format!("http://127.0.0.1:{}/ix", serve(log.clone()));
        let url = format!("{SCHEME}{base}");
        let dir = std::env::temp_dir().join(format!("nabi-sparse-get-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            get(&dir, &base, "a", &url).unwrap().as_deref(),
            Some("one\n")
        );
        assert_eq!(read_meta(&dir, "a").etag.as_deref(), Some("\"v1\""));
        // Again: with the ETag, a 304, the cached text.
        assert_eq!(
            get(&dir, &base, "a", &url).unwrap().as_deref(),
            Some("one\n")
        );
        // Gone from the index: gone from the cache.
        std::fs::write(dir.join("b"), "old\n").unwrap();
        assert_eq!(get(&dir, &base, "b", &url).unwrap(), None);
        assert!(!dir.join("b").exists());
        assert_eq!(
            *log.lock().unwrap(),
            ["/ix/a []", "/ix/a [\"v1\"]", "/ix/b []"]
        );
        assert_eq!(files(&dir), ["a"]);
        let e = get(
            &dir,
            "http://example.com/ix",
            "a",
            "sparse+http://example.com/ix",
        );
        assert!(
            e.unwrap_err()
                .contains("a sparse index is `sparse+https://..`")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn base_of() {
        assert_eq!(
            base("sparse+https://x.org/index/"),
            Some("https://x.org/index")
        );
        assert_eq!(base("https://github.com/o/index"), None);
    }

    #[test]
    fn validators_of_last_response() {
        let head = "HTTP/1.1 301 Moved\r\nETag: \"old\"\r\nLocation: /b\r\n\r\nHTTP/1.1 200 OK\r\n\
                    ETag: \"abc\"\r\nLast-Modified: Tue, 01 Dec 2026 00:00:00 GMT\r\n\r\n";
        let f = validators(head);
        assert_eq!(f.etag.as_deref(), Some("\"abc\""));
        assert_eq!(
            f.last_modified.as_deref(),
            Some("Tue, 01 Dec 2026 00:00:00 GMT")
        );
        assert!(validators("HTTP/1.1 200 OK\r\n\r\n").etag.is_none());
    }

    #[test]
    fn meta_round_trip() {
        let dir = std::env::temp_dir().join(format!("nabi-sparse-meta-{}", std::process::id()));
        let f = Fetched {
            etag: Some("W/\"a\\b\"".to_owned()),
            last_modified: None,
        };
        write_meta(&dir, "ge/om/geom", &f).unwrap();
        let back = read_meta(&dir, "ge/om/geom");
        assert_eq!(back.etag, f.etag);
        assert!(back.last_modified.is_none());
        std::fs::write(dir.join("config.nabion"), "Config {}\n").unwrap();
        assert_eq!(files(&dir), vec!["config.nabion".to_owned()]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
