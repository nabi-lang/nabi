//! Downloads are https only, with TLS 1.2 or newer, as in install.sh:
//! plain http only to this machine (tests, a local server).

/// Whether `url` is plain http to a loopback host.
#[must_use]
pub fn loopback(url: &str) -> bool {
    ["http://127.0.0.1", "http://localhost", "http://[::1]"]
        .iter()
        .any(|h| {
            url.strip_prefix(h)
                .is_some_and(|r| r.is_empty() || r.starts_with([':', '/']))
        })
}

/// `https://`, or plain http to this machine.
#[must_use]
pub fn https_or_local(url: &str) -> bool {
    url.strip_prefix("https://").is_some_and(|r| !r.is_empty()) || loopback(url)
}

/// curl's flags for `url`: https only, also after a redirect, with TLS
/// 1.2 or newer; plain http as well for a loopback `url`.
#[must_use]
pub fn curl_flags(url: &str) -> [&'static str; 5] {
    let p = if loopback(url) {
        "=http,https"
    } else {
        "=https"
    };
    ["--proto", p, "--proto-redir", p, "--tlsv1.2"]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn https_only() {
        for u in [
            "https://github.com/nabi-lang/nabi/releases",
            "http://127.0.0.1:8080",
            "http://localhost",
            "http://localhost/x",
            "http://[::1]:9",
        ] {
            assert!(https_or_local(u), "{u}");
        }
        for u in [
            "https://",
            "http://github.com",
            "http://127.0.0.1.example.com",
            "http://localhost.example.com",
            "ftp://x",
            "file:///tmp",
            "releases",
        ] {
            assert!(!https_or_local(u), "{u}");
        }
        assert_eq!(
            curl_flags("https://x"),
            ["--proto", "=https", "--proto-redir", "=https", "--tlsv1.2"]
        );
        assert_eq!(curl_flags("http://127.0.0.1:1")[1], "=http,https");
    }
}
