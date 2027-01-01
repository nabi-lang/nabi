//! TLS interop with OpenSSL.

#[allow(clippy::wildcard_imports)]
use crate::cli::*;

/// OpenSSL 3 for the TLS interop test (`NABI_OPENSSL`, `openssl` on
/// `PATH`, Homebrew's) and its minor version.
pub(crate) fn openssl3() -> Option<(PathBuf, u32)> {
    let mut cands = std::env::var_os("NABI_OPENSSL")
        .map(PathBuf::from)
        .into_iter()
        .chain([
            "openssl".into(),
            "/opt/homebrew/opt/openssl@3/bin/openssl".into(),
            "/usr/local/opt/openssl@3/bin/openssl".into(),
        ]);
    cands.find_map(|p| {
        let out = Command::new(&p).arg("version").output().ok()?;
        let v = text(&out.stdout);
        let minor = v
            .strip_prefix("OpenSSL 3.")?
            .split('.')
            .next()?
            .parse()
            .ok()?;
        Some((p, minor))
    })
}

#[track_caller]
pub(crate) fn ossl(o: &Path, dir: &Path, args: &[&str]) {
    let out = Command::new(o)
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "openssl {args:?}: {}",
        text(&out.stderr)
    );
}

/// A CA (P-256) and leaves under it: `name.pem` / `name.key`, for
/// localhost except `other` (other.test).
pub(crate) fn interop_certs(o: &Path, dir: &Path) {
    let ec = ["-algorithm", "EC", "-pkeyopt", "ec_paramgen_curve:P-256"];
    ossl(
        o,
        dir,
        &[&["genpkey"][..], &ec, &["-out", "ca.key"]].concat(),
    );
    ossl(
        o,
        dir,
        &[
            "req",
            "-x509",
            "-new",
            "-key",
            "ca.key",
            "-subj",
            "/CN=interop CA",
            "-days",
            "30",
            "-out",
            "ca.pem",
            "-addext",
            "basicConstraints=critical,CA:TRUE",
            "-addext",
            "keyUsage=critical,keyCertSign",
        ],
    );
    let leaves: [(&str, &[&str], &str, &[&str]); 6] = [
        ("p256", &ec, "serverAuth", &["-days", "30"]),
        (
            "rsa",
            &["-algorithm", "RSA", "-pkeyopt", "rsa_keygen_bits:2048"],
            "serverAuth",
            &["-days", "30"],
        ),
        ("other", &ec, "serverAuth", &["-days", "30"]),
        (
            "ed25519",
            &["-algorithm", "ED25519"],
            "serverAuth",
            &["-days", "30"],
        ),
        ("client", &ec, "clientAuth", &["-days", "30"]),
        (
            "expired",
            &ec,
            "serverAuth",
            &[
                "-not_before",
                "20200101000000Z",
                "-not_after",
                "20210101000000Z",
            ],
        ),
    ];
    for (name, alg, eku, validity) in leaves {
        let (key, csr, cert) = (
            format!("{name}.key"),
            format!("{name}.csr"),
            format!("{name}.pem"),
        );
        ossl(o, dir, &[&["genpkey"][..], alg, &["-out", &key]].concat());
        ossl(
            o,
            dir,
            &[
                "req",
                "-new",
                "-key",
                &key,
                "-subj",
                &format!("/CN={name}"),
                "-out",
                &csr,
            ],
        );
        let host = if name == "other" {
            "other.test"
        } else {
            "localhost"
        };
        let ext = format!(
            "basicConstraints=CA:FALSE\nsubjectAltName=DNS:{host}\nextendedKeyUsage={eku}\nkeyUsage=critical,digitalSignature\n"
        );
        put(dir.join("ext"), ext).unwrap();
        let x509 = [
            "x509", "-req", "-in", &csr, "-CA", "ca.pem", "-CAkey", "ca.key", "-extfile", "ext",
            "-out", &cert,
        ];
        ossl(o, dir, &[&x509[..], validity].concat());
    }
}

/// `-tls1_3` unless `args` name the versions (`-tls1_2`, `-no_tls1_1`, ..).
fn version_args(args: &str) -> &'static [&'static str] {
    if args
        .split_whitespace()
        .any(|a| a.starts_with("-tls1_") || a.starts_with("-no_tls1_"))
    {
        &[]
    } else {
        &["-tls1_3"]
    }
}

/// The type and body of each extension of a `ClientHello` record, at their
/// offsets in `rec`.
fn hello_extensions(rec: &[u8]) -> Vec<(u16, std::ops::Range<usize>)> {
    // record (5), handshake header (4), version (2), random (32)
    let mut i = 5 + 4 + 2 + 32;
    i += 1 + usize::from(rec[i]);
    i += 2 + usize::from(u16::from_be_bytes([rec[i], rec[i + 1]]));
    i += 1 + usize::from(rec[i]);
    let end = i + 2 + usize::from(u16::from_be_bytes([rec[i], rec[i + 1]]));
    i += 2;
    let mut out = Vec::new();
    while i + 4 <= end {
        let ty = u16::from_be_bytes([rec[i], rec[i + 1]]);
        let n = usize::from(u16::from_be_bytes([rec[i + 2], rec[i + 3]]));
        out.push((ty, i + 4..i + 4 + n));
        i += 4 + n;
    }
    out
}

/// A one-connection TCP proxy to `port` that rewrites TLS 1.3 (0x0304)
/// to TLS 1.1 (0x0302) in the `ClientHello`'s `supported_versions`, so a
/// server that would pick 1.3 picks 1.2 and must set the downgrade
/// sentinel. Returns the port it listens on.
pub(crate) fn downgrade_proxy(port: u16) -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let me = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let (mut c, _) = l.accept().unwrap();
        let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let mut rec = vec![0u8; 5];
        c.read_exact(&mut rec).unwrap();
        let n = usize::from(u16::from_be_bytes([rec[3], rec[4]]));
        rec.resize(5 + n, 0);
        c.read_exact(&mut rec[5..]).unwrap();
        for (ty, body) in hello_extensions(&rec) {
            if ty == 0x002b {
                for v in rec[body.start + 1..body.end].as_chunks_mut::<2>().0 {
                    if *v == [3, 4] {
                        v[1] = 2;
                    }
                }
            }
        }
        s.write_all(&rec).unwrap();
        let (mut c2, mut s2) = (c.try_clone().unwrap(), s.try_clone().unwrap());
        let up = std::thread::spawn(move || {
            let _ = std::io::copy(&mut c2, &mut s2);
            let _ = s2.shutdown(std::net::Shutdown::Write);
        });
        let _ = std::io::copy(&mut s, &mut c);
        let _ = c.shutdown(std::net::Shutdown::Write);
        let _ = up.join();
    });
    me
}

/// nabi's client against `openssl s_server -rev` with `server` arguments
/// (`-tls1_3` unless they name versions): the client's report. With
/// `downgrade`, through [`downgrade_proxy`].
pub(crate) fn vs_s_server(
    o: &Path,
    probe: &Path,
    dir: &Path,
    server: &str,
    client: &str,
    downgrade: bool,
) -> String {
    let mut srv = Command::new(o)
        .current_dir(dir)
        .args([
            "s_server",
            "-accept",
            // Its own choice: a port picked here could be taken meanwhile.
            "127.0.0.1:0",
            "-rev",
            "-cert",
            "p256.pem",
            "-key",
            "p256.key",
        ])
        .args(version_args(server))
        .args(server.split_whitespace())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(srv.stdout.take().unwrap()).lines();
    // `ACCEPT 127.0.0.1:PORT`
    let port = lines.by_ref().map_while(Result::ok).find_map(|l| {
        let at = l.strip_prefix("ACCEPT ")?;
        at.rsplit(':').next()?.trim().parse::<u16>().ok()
    });
    let port = port.expect("`openssl s_server` listens");
    std::thread::spawn(move || lines.for_each(drop));
    let port = if downgrade {
        downgrade_proxy(port)
    } else {
        port
    };
    let out = Command::new(probe)
        .current_dir(dir)
        .args(["client", &port.to_string(), "localhost", "ca.pem"])
        .args(client.split_whitespace())
        .output()
        .unwrap();
    let _ = srv.kill();
    let _ = srv.wait();
    text(&out.stdout)
}

/// `openssl s_client` (`args`, once per `conns`, resuming after the
/// first; `-tls1_3` and `-servername localhost` unless `args` name their
/// own) against nabi's server: per connection what `s_client` saw, then
/// the server's report. With `downgrade`, through [`downgrade_proxy`]
/// (one connection).
pub(crate) fn vs_s_client(
    o: &Path,
    probe: &Path,
    dir: &Path,
    server: &str,
    args: &str,
    conns: usize,
    downgrade: bool,
) -> (Vec<String>, String) {
    let mut srv = Command::new(probe)
        .current_dir(dir)
        .args(["server", "p256.pem", "p256.key", &format!("conns={conns}")])
        .args(server.split_whitespace())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut first = String::new();
    BufReader::new(srv.stderr.take().unwrap())
        .read_line(&mut first)
        .unwrap();
    let mut port: u16 = first
        .trim()
        .strip_prefix("listening ")
        .unwrap()
        .parse()
        .unwrap();
    if downgrade {
        port = downgrade_proxy(port);
    }
    let sni: &[&str] = if args.contains("-servername") {
        &[]
    } else {
        &["-servername", "localhost"]
    };
    let mut seen = Vec::new();
    for i in 0..conns {
        let mut c = Command::new(o)
            .current_dir(dir)
            .args(["s_client", "-connect", &format!("127.0.0.1:{port}")])
            .args(version_args(args))
            .args(sni)
            .args([
                "-CAfile",
                "ca.pem",
                "-verify_return_error",
                "-ign_eof",
                "-sess_out",
                "sess.pem",
            ])
            .args(if i > 0 {
                &["-sess_in", "sess.pem"][..]
            } else {
                &[]
            })
            .args(args.split_whitespace())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        c.stdin.take().unwrap().write_all(b"ping\nbye\n").unwrap();
        let out = c.wait_with_output().unwrap();
        let all = text(&out.stdout) + &text(&out.stderr);
        let facts: Vec<&str> = [
            "echo:ping",
            "Reused,",
            "Negotiated TLS1.3 group: X25519MLKEM768",
            "ECDH, prime256v1, 256 bits",
            "ECDH, secp384r1, 384 bits",
            "TLSv1.2, Cipher is ECDHE-ECDSA-AES128-GCM-SHA256",
            "TLSv1.2, Cipher is ECDHE-ECDSA-AES256-GCM-SHA384",
            "TLSv1.2, Cipher is ECDHE-ECDSA-CHACHA20-POLY1305",
            "TLSv1.2, Cipher is ECDHE-RSA-AES128-GCM-SHA256",
            "TLSv1.2, Cipher is ECDHE-RSA-AES256-GCM-SHA384",
            "TLSv1.2, Cipher is ECDHE-RSA-CHACHA20-POLY1305",
            "subject=CN=other",
            "inappropriate fallback",
        ]
        .into_iter()
        .filter(|k| all.contains(k))
        .collect();
        seen.push(format!(
            "exit {} {}",
            out.status.code().unwrap_or(-1),
            facts.join(" | ")
        ));
    }
    let mut report = String::new();
    srv.stdout
        .take()
        .unwrap()
        .read_to_string(&mut report)
        .unwrap();
    let _ = srv.wait();
    (seen, report)
}

/// `net::tls` against OpenSSL 3 on loopback, both directions. Skipped
/// without OpenSSL 3.
#[test]
fn tls_interop_openssl() {
    let env = setup();
    let Some((o, minor)) = openssl3().filter(|_| crate::common::test_target().is_none()) else {
        let _ = writeln!(
            std::io::stderr(),
            "\n!!!!!!!! SKIPPED tls_interop_openssl: no OpenSSL 3 (set NABI_OPENSSL) !!!!!!!!\n"
        );
        return;
    };
    if minor < 2 {
        let _ = writeln!(
            std::io::stderr(),
            "\n!!!!!!!! SKIPPED tls_interop_openssl: OpenSSL 3.2+ needed (x509 -not_before / -not_after); found 3.{minor} (set NABI_OPENSSL) !!!!!!!!\n"
        );
        return;
    }
    let hybrid = minor >= 5;
    let dir = scratch("tls_interop");
    interop_certs(&o, &dir);
    let probe = dir.join(exe_name("probe"));
    let src = workspace().join("tests/tlsinterop.nabi");
    assert_exit(&crate::common::nabic_build(&env, &src, &probe).unwrap(), 0);

    let ok = "conn 0: resumed false early false reply gnip\n";
    let group = if hybrid { "X25519MLKEM768" } else { "X25519" };
    let cells: [(&str, String, &str); 8] = [
        // What PostgreSQL 17 and older have: the server asks for its
        // curve with a HelloRetryRequest.
        ("p256 only", "-groups P-256".into(), "pq=0"),
        ("p384 only", "-groups P-384".into(), ""),
        (
            "aes128 x25519",
            "-ciphersuites TLS_AES_128_GCM_SHA256 -groups X25519".into(),
            "suite=aes128 pq=0",
        ),
        (
            "aes256",
            format!("-ciphersuites TLS_AES_256_GCM_SHA384 -groups {group}"),
            "suite=aes256",
        ),
        (
            "chacha20",
            "-ciphersuites TLS_CHACHA20_POLY1305_SHA256".into(),
            "suite=chacha",
        ),
        (
            "ed25519 server",
            "-cert ed25519.pem -key ed25519.key".into(),
            "",
        ),
        ("stateless HRR", "-stateless".into(), ""),
        (
            "client certificate",
            "-Verify 1 -CAfile ca.pem -verify_return_error".into(),
            "cert=client.pem key=client.key",
        ),
    ];
    for (what, server, client) in &cells {
        assert_eq!(
            vs_s_server(&o, &probe, &dir, server, client, false),
            ok,
            "{what}"
        );
    }
    assert_eq!(
        vs_s_server(&o, &probe, &dir, "-naccept 2", "conns=2", false),
        format!("{ok}conn 1: resumed true early false reply gnip\n"),
        "resumption"
    );
    assert_eq!(
        vs_s_server(
            &o,
            &probe,
            &dir,
            "-cert expired.pem -key expired.key",
            "",
            false
        ),
        "conn 0: error Certificate alert 45\n",
        "expired"
    );

    let echo = "exit 0 echo:ping";
    for suite in [
        "TLS_AES_128_GCM_SHA256",
        "TLS_AES_256_GCM_SHA384",
        "TLS_CHACHA20_POLY1305_SHA256",
    ] {
        let (seen, report) = vs_s_client(
            &o,
            &probe,
            &dir,
            "",
            &format!("-ciphersuites {suite} -groups X25519"),
            1,
            false,
        );
        assert_eq!(seen, [echo], "{suite}");
        assert_eq!(
            report, "srv 0: resumed false early  peer certs 0\n",
            "{suite}"
        );
    }
    for (groups, used) in [
        ("P-256", " | ECDH, prime256v1, 256 bits"),
        ("P-384", " | ECDH, secp384r1, 384 bits"),
        // The client's first choice, but the server's order counts.
        ("P-256:X25519", ""),
    ] {
        let (seen, _) = vs_s_client(&o, &probe, &dir, "", &format!("-groups {groups}"), 1, false);
        assert_eq!(seen, [format!("{echo}{used}")], "{groups}");
    }
    if hybrid {
        // s_client's first share is X25519's; the server asks for the hybrid.
        let (seen, _) = vs_s_client(
            &o,
            &probe,
            &dir,
            "",
            "-groups X25519:X25519MLKEM768",
            1,
            false,
        );
        assert_eq!(
            seen,
            [format!("{echo} | Negotiated TLS1.3 group: X25519MLKEM768")],
            "HelloRetryRequest"
        );
    }
    let (seen, report) = vs_s_client(&o, &probe, &dir, "", "", 2, false);
    assert!(
        seen[1].starts_with(&format!("{echo} | Reused,")),
        "resumption {seen:?}"
    );
    assert!(
        report.ends_with("srv 1: resumed true early  peer certs 0\n"),
        "{report}"
    );
    let (seen, report) = vs_s_client(
        &o,
        &probe,
        &dir,
        "croots=ca.pem",
        "-cert client.pem -key client.key",
        1,
        false,
    );
    assert!(seen[0].starts_with(echo), "client certificate {seen:?}");
    // s_client may send the CA after the leaf.
    assert!(
        report.starts_with("srv 0: resumed false early  peer certs ")
            && !report.contains("certs 0"),
        "{report}"
    );
    tls12_interop(&o, &probe, &dir);
}

/// The TLS 1.2 cells of [`tls_interop_openssl`].
fn tls12_interop(o: &Path, probe: &Path, dir: &Path) {
    let rsa = "-cert rsa.pem -key rsa.key";
    for (suite, ossl_suite, cert) in [
        ("e128", "ECDHE-ECDSA-AES128-GCM-SHA256", ""),
        ("e256", "ECDHE-ECDSA-AES256-GCM-SHA384", ""),
        ("echacha", "ECDHE-ECDSA-CHACHA20-POLY1305", ""),
        ("r128", "ECDHE-RSA-AES128-GCM-SHA256", rsa),
        ("r256", "ECDHE-RSA-AES256-GCM-SHA384", rsa),
        ("rchacha", "ECDHE-RSA-CHACHA20-POLY1305", rsa),
    ] {
        let want = format!(
            "conn 0: resumed false early false reply gnip Tls12 {}\n",
            suite_name(suite)
        );
        let got = vs_s_server(
            o,
            probe,
            dir,
            &format!("-tls1_2 -cipher {ossl_suite} {cert}"),
            &format!("v=12 suite={suite}"),
            false,
        );
        assert_eq!(got, want, "1.2 client {suite}");
        let extra = if cert.is_empty() { "" } else { "extra=rsa" };
        let (seen, report) = vs_s_client(
            o,
            probe,
            dir,
            &format!("v=12 suite={suite} {extra}"),
            &format!("-tls1_2 -cipher {ossl_suite}"),
            1,
            false,
        );
        assert_eq!(
            seen,
            [format!(
                "exit 0 echo:ping | TLSv1.2, Cipher is {ossl_suite}"
            )],
            "1.2 server {suite}"
        );
        assert_eq!(
            report, "srv 0: resumed false early  peer certs 0\n",
            "1.2 server {suite}"
        );
    }

    for (group, used) in [
        ("P-256", "ECDH, prime256v1, 256 bits"),
        ("P-384", "ECDH, secp384r1, 384 bits"),
    ] {
        let got = vs_s_server(
            o,
            probe,
            dir,
            &format!("-tls1_2 -groups {group}"),
            "v=12",
            false,
        );
        assert_eq!(
            got, "conn 0: resumed false early false reply gnip Tls12 EcdheEcdsaAes128GcmSha256\n",
            "1.2 client {group}"
        );
        // RSA: the curve of an EC certificate must be among the groups too.
        let (seen, _) = vs_s_client(
            o,
            probe,
            dir,
            "v=12 suite=r128 extra=rsa",
            &format!("-tls1_2 -groups {group}"),
            1,
            false,
        );
        assert_eq!(
            seen,
            [format!(
                "exit 0 echo:ping | {used} | TLSv1.2, Cipher is ECDHE-RSA-AES128-GCM-SHA256"
            )],
            "1.2 server {group}"
        );
    }

    // One side allows both versions, the other one of them.
    assert_eq!(
        vs_s_server(o, probe, dir, "-tls1_2", "v=both", false),
        "conn 0: resumed false early false reply gnip Tls12 EcdheEcdsaAes128GcmSha256\n",
        "both versions client, 1.2 server"
    );
    assert_eq!(
        vs_s_server(o, probe, dir, "-no_tls1_1", "v=both", false),
        "conn 0: resumed false early false reply gnip Tls13 Aes128GcmSha256\n",
        "both versions client, 1.3 server"
    );
    let (seen, _) = vs_s_client(o, probe, dir, "v=both", "-tls1_2", 1, false);
    assert_eq!(
        seen,
        ["exit 0 echo:ping | TLSv1.2, Cipher is ECDHE-ECDSA-AES128-GCM-SHA256"],
        "1.2 client, both versions server"
    );

    // A client certificate over 1.2, both ways.
    assert_eq!(
        vs_s_server(
            o,
            probe,
            dir,
            "-tls1_2 -Verify 1 -CAfile ca.pem -verify_return_error",
            "v=12 cert=client.pem key=client.key",
            false,
        ),
        "conn 0: resumed false early false reply gnip Tls12 EcdheEcdsaAes128GcmSha256\n",
        "1.2 client certificate"
    );
    let (seen, report) = vs_s_client(
        o,
        probe,
        dir,
        "v=12 croots=ca.pem",
        "-tls1_2 -cert client.pem -key client.key",
        1,
        false,
    );
    assert!(seen[0].starts_with("exit 0 echo:ping"), "{seen:?}");
    assert!(
        report.starts_with("srv 0: resumed false early  peer certs ")
            && !report.contains("certs 0"),
        "{report}"
    );

    // SNI picks the certificate, in either version.
    for v in ["-tls1_2", "-tls1_3"] {
        let (seen, _) = vs_s_client(
            o,
            probe,
            dir,
            "v=both extra=other",
            &format!("{v} -servername other.test -verify_hostname other.test"),
            1,
            false,
        );
        assert!(
            seen[0].starts_with("exit 0 echo:ping") && seen[0].contains("subject=CN=other"),
            "SNI {v}: {seen:?}"
        );
    }

    // No extended master secret: refused both ways.
    assert_eq!(
        vs_s_server(o, probe, dir, "-tls1_2 -no_ems", "v=12", false),
        "conn 0: error Protocol alert 40\n",
        "s_server without EMS"
    );
    let (seen, report) = vs_s_client(o, probe, dir, "v=12", "-tls1_2 -no_ems", 1, false);
    assert!(
        !seen[0].starts_with("exit 0"),
        "s_client without EMS: {seen:?}"
    );
    assert!(
        report.starts_with("srv 0: error Protocol alert 40"),
        "{report}"
    );

    // The downgrade sentinel: a 1.3-capable server that ends up on 1.2
    // marks its random, and a 1.3-capable client refuses it.
    assert_eq!(
        vs_s_server(o, probe, dir, "-no_tls1_1", "v=both", true),
        "conn 0: error Protocol alert 47\n",
        "nabi client sees the sentinel"
    );
    let (seen, report) = vs_s_client(o, probe, dir, "v=both", "-no_tls1_1", 1, true);
    assert!(
        !seen[0].starts_with("exit 0") && seen[0].contains("inappropriate fallback"),
        "s_client sees the sentinel: {seen:?}"
    );
    assert!(report.starts_with("srv 0: error PeerAlert"), "{report}");
}

/// The `CipherSuite` name of a tlsinterop `suite=`.
fn suite_name(s: &str) -> &'static str {
    match s {
        "e128" => "EcdheEcdsaAes128GcmSha256",
        "e256" => "EcdheEcdsaAes256GcmSha384",
        "echacha" => "EcdheEcdsaChaCha20Poly1305Sha256",
        "r128" => "EcdheRsaAes128GcmSha256",
        "r256" => "EcdheRsaAes256GcmSha384",
        _ => "EcdheRsaChaCha20Poly1305Sha256",
    }
}
