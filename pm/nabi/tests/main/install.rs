//! `install.sh`.

#[allow(clippy::wildcard_imports)]
use crate::*;

/// `sh install.sh` in `root` for a user whose home is `user` and login
/// shell `shell`, with no XDG or zsh directories set.
#[cfg(unix)]
pub(crate) fn install_sh(root: &Path, user: &Path, shell: &str) -> Command {
    fs::create_dir_all(user).unwrap();
    let mut c = Command::new("sh");
    c.arg(workspace().join("install.sh"))
        .current_dir(root)
        .env("HOME", user)
        .env("SHELL", shell)
        .env_remove("NABI_HOME")
        .env_remove("NABI_NO_MODIFY_PATH")
        .env_remove("NABI_DIST")
        .env_remove("NABI_NO_INDEX_MIRROR")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("XDG_DATA_HOME")
        .env_remove("ZDOTDIR")
        .env_remove("CLICOLOR_FORCE");
    c
}

/// `root/nabi.tar.gz`: a fake toolchain `version`.
#[cfg(unix)]
pub(crate) fn fake_archive(root: &Path, version: &str) {
    let top = format!("nabi-{version}");
    fake_toolchain(&root.join("stage").join(&top), version);
    let tar = Command::new("tar")
        .current_dir(root.join("stage"))
        .args(["-czf", "../nabi.tar.gz", &top])
        .status()
        .unwrap();
    assert!(tar.success());
}

/// The line install.sh adds to a shell startup file.
#[cfg(unix)]
pub(crate) const PROFILE_LINE: &str = "[ -f \"$HOME/.nabi/env\" ] && . \"$HOME/.nabi/env\"";

/// install.sh writes `$NABI_HOME/env`, sources it (guarded) from the
/// startup files that exist and the login shell's, once, and installs
/// the completions; a second run changes nothing.
#[cfg(unix)]
#[test]
fn install_sh_sets_up_path() {
    let root = scratch("install-sh-path");
    let user = root.join("user");
    fake_archive(&root, "9.9.3");
    write(&user.join(".bashrc"), "alias ll='ls -l'");
    let install = || {
        install_sh(&root, &user, "/bin/zsh")
            .args(["--archive", "nabi.tar.gz"])
            .output()
            .unwrap()
    };
    let out = install();
    ok(&out);
    let err = text(&out.stderr);
    assert!(
        err.starts_with("   Installed nabi 9.9.3 to ~/.nabi\n"),
        "{err}"
    );
    assert!(
        err.contains("    Modified ~/.bashrc, ~/.zshenv (PATH)\n"),
        "{err}"
    );
    assert!(err.contains("A new shell finds nabi on PATH"), "{err}");
    assert!(err.contains("  . \"$HOME/.nabi/env\""), "{err}");
    assert!(
        err.contains("  source \"$HOME/.nabi/env.csh\"   (csh, tcsh)\n"),
        "{err}"
    );
    let bashrc = format!("alias ll='ls -l'\n{PROFILE_LINE}\n");
    assert_eq!(read(&user.join(".bashrc")), bashrc);
    assert_eq!(read(&user.join(".zshenv")), format!("{PROFILE_LINE}\n"));
    assert!(!user.join(".profile").exists());
    assert!(!user.join(".bash_profile").exists());
    assert!(!user.join(".config/fish").exists());
    assert!(!user.join(".tcshrc").exists() && !user.join(".cshrc").exists());
    let bash = read(&user.join(".local/share/bash-completion/completions/nabi"));
    assert!(bash.contains("complete -o bashdefault -o default -F _nabi nabi"));
    assert!(read(&user.join(".nabi/zsh/_nabi")).starts_with("#compdef nabi\n"));

    // Sourced twice, env puts the proxies on PATH once.
    let path = |shell: &str| {
        let out = Command::new(shell)
            .args([
                "-c",
                ". \"$HOME/.zshenv\"; . \"$HOME/.nabi/env\"; echo \"$PATH\"",
            ])
            .env("HOME", &user)
            .env("PATH", "/usr/bin:/bin")
            .output()
            .unwrap();
        ok(&out).trim().to_owned()
    };
    let want = format!("{}:/usr/bin:/bin", user.join(".nabi/bin").display());
    assert_eq!(path("sh"), want);
    if Command::new("zsh").arg("-fc").arg("true").status().is_ok() {
        assert_eq!(path("zsh"), want);
    }

    // Again: nothing to change, no line twice.
    let out = install();
    ok(&out);
    let err = text(&out.stderr);
    assert!(!err.contains("Modified"), "{err}");
    assert_eq!(read(&user.join(".bashrc")), bashrc);
    assert_eq!(read(&user.join(".zshenv")), format!("{PROFILE_LINE}\n"));

    // Without ~/.nabi the startup files still run.
    fs::remove_dir_all(user.join(".nabi")).unwrap();
    let out = Command::new("sh")
        .args([
            "-c",
            ". \"$HOME/.zshenv\"; . \"$HOME/.bashrc\"; echo started",
        ])
        .env("HOME", &user)
        .output()
        .unwrap();
    assert_eq!(ok(&out), "started\n");
}

/// A bash user with no startup files gets `~/.bashrc` and `~/.profile`
/// (never a new `~/.bash_profile`, which would hide `~/.profile`).
#[cfg(unix)]
#[test]
fn install_sh_bash_files() {
    let root = scratch("install-sh-bash");
    let user = root.join("user");
    fake_archive(&root, "9.9.4");
    let out = install_sh(&root, &user, "/usr/local/bin/bash")
        .args(["--archive", "nabi.tar.gz"])
        .output()
        .unwrap();
    ok(&out);
    let err = text(&out.stderr);
    assert!(
        err.contains("    Modified ~/.bashrc, ~/.profile (PATH)\n"),
        "{err}"
    );
    assert_eq!(read(&user.join(".profile")), format!("{PROFILE_LINE}\n"));
    assert!(!user.join(".bash_profile").exists());
    assert!(!user.join(".zshenv").exists());
}

/// fish: `conf.d/nabi.fish` (under `$XDG_CONFIG_HOME`) sources `env.fish`,
/// and the fish completions go beside it.
#[cfg(unix)]
#[test]
fn install_sh_fish_conf_d() {
    let root = scratch("install-sh-fish");
    let user = root.join("user");
    let xdg = root.join("xdg");
    fake_archive(&root, "9.9.5");
    let install = || {
        install_sh(&root, &user, "/opt/bin/fish")
            .args(["--archive", "nabi.tar.gz"])
            .env("XDG_CONFIG_HOME", &xdg)
            .output()
            .unwrap()
    };
    let out = install();
    ok(&out);
    let err = text(&out.stderr);
    let conf = xdg.join("fish/conf.d/nabi.fish");
    assert!(
        err.contains(&format!("    Modified {} (PATH)\n", conf.display())),
        "{err}"
    );
    assert_eq!(
        read(&conf),
        "test -f \"$HOME/.nabi/env.fish\"; and source \"$HOME/.nabi/env.fish\"\n"
    );
    let comp = read(&xdg.join("fish/completions/nabi.fish"));
    assert!(comp.contains("complete -c nabi "), "{comp}");
    // No sh startup file exists and fish is the login shell: none made.
    assert!(!user.join(".profile").exists());
    let out = install();
    assert!(!text(&out.stderr).contains("Modified"));
    if Command::new("fish").arg("--version").output().is_ok() {
        let out = Command::new("fish")
            .args(["--no-config", "-c"])
            .arg(format!(
                "set -gx PATH /usr/bin /bin; source {0}; source {0}; string join : $PATH",
                conf.display()
            ))
            .env("HOME", &user)
            .output()
            .unwrap();
        let want = format!("{}:/usr/bin:/bin\n", user.join(".nabi/bin").display());
        assert_eq!(ok(&out), want);
        let out = Command::new("fish")
            .args(["--no-config", "-n"])
            .arg(xdg.join("fish/completions/nabi.fish"))
            .output()
            .unwrap();
        ok(&out);
    }
}

/// The line install.sh adds to `~/.tcshrc` or `~/.cshrc`.
#[cfg(unix)]
const CSH_LINE: &str = "if ( -f \"$HOME/.nabi/env.csh\" ) source \"$HOME/.nabi/env.csh\"";

/// csh and tcsh: `env.csh` is sourced from `~/.tcshrc`, else `~/.cshrc`,
/// else a new file for a csh or tcsh login shell only; once.
#[cfg(unix)]
#[test]
fn install_sh_csh() {
    let root = scratch("install-sh-csh");
    fake_archive(&root, "9.9.8");
    let install = |user: &Path, shell: &str| {
        let out = install_sh(&root, user, shell)
            .args(["--archive", "nabi.tar.gz"])
            .output()
            .unwrap();
        ok(&out);
        text(&out.stderr)
    };

    // A tcsh login with no startup file: ~/.tcshrc, and no ~/.profile.
    let user = root.join("tcsh");
    let err = install(&user, "/bin/tcsh");
    assert!(err.contains("    Modified ~/.tcshrc (PATH)\n"), "{err}");
    assert_eq!(read(&user.join(".tcshrc")), format!("{CSH_LINE}\n"));
    assert!(!user.join(".profile").exists());
    assert!(!user.join(".cshrc").exists());
    let env = read(&user.join(".nabi/env.csh"));
    assert!(
        env.contains(
            "else if ( \":${PATH}:\" !~ *\":$HOME/.nabi/bin:\"* ) then\n    \
             setenv PATH \"$HOME/.nabi/bin:${PATH}\"\n"
        ),
        "{env}"
    );
    let err = install(&user, "/bin/tcsh");
    assert!(!err.contains("Modified"), "{err}");
    assert_eq!(read(&user.join(".tcshrc")), format!("{CSH_LINE}\n"));

    // csh reads only ~/.cshrc.
    let user = root.join("csh");
    install(&user, "/bin/csh");
    assert_eq!(read(&user.join(".cshrc")), format!("{CSH_LINE}\n"));
    assert!(!user.join(".tcshrc").exists());

    // An existing ~/.cshrc gets it, whatever the login shell; with both,
    // ~/.tcshrc (tcsh then skips ~/.cshrc).
    let user = root.join("zsh");
    write(&user.join(".cshrc"), "set prompt='%~ '");
    let err = install(&user, "/bin/zsh");
    assert!(
        err.contains("    Modified ~/.zshenv, ~/.cshrc (PATH)\n"),
        "{err}"
    );
    let cshrc = format!("set prompt='%~ '\n{CSH_LINE}\n");
    assert_eq!(read(&user.join(".cshrc")), cshrc);
    let user = root.join("both");
    write(&user.join(".cshrc"), "# c\n");
    write(&user.join(".tcshrc"), "# t\n");
    install(&user, "/bin/zsh");
    assert_eq!(read(&user.join(".tcshrc")), format!("# t\n{CSH_LINE}\n"));
    assert_eq!(read(&user.join(".cshrc")), "# c\n");

    // A real tcsh: sourced twice, the proxies are on PATH once; without
    // ~/.nabi the startup file still runs.
    let user = root.join("tcsh");
    if Command::new("tcsh").args(["-fc", "true"]).status().is_ok() {
        let run = |script: &str| {
            let out = Command::new("tcsh")
                .args(["-c", script])
                .env("HOME", &user)
                .env("PATH", "/usr/bin:/bin")
                .output()
                .unwrap();
            ok(&out)
        };
        let bin = user.join(".nabi/bin");
        assert_eq!(
            run("source $HOME/.nabi/env.csh; echo $PATH; which nabi"),
            format!("{0}:/usr/bin:/bin\n{0}/nabi\n", bin.display())
        );
        fs::remove_dir_all(user.join(".nabi")).unwrap();
        assert_eq!(run("echo started"), "started\n");
    }
}

/// Downloads are https only: a plain http `NABI_DIST` is refused before
/// anything is fetched, except from a loopback host (a test server).
#[cfg(unix)]
#[test]
fn install_sh_https_only() {
    let root = scratch("install-sh-https");
    let user = root.join("user");
    let install = |dist: &str| {
        install_sh(&root, &user, "/bin/sh")
            .args(["--version", "9.9.9"])
            .env("NABI_DIST", dist)
            .env("NABI_HOME", root.join("home"))
            .env("NO_COLOR", "1")
            .output()
            .unwrap()
    };
    for dist in [
        "http://example.com/releases",
        "ftp://example.com",
        "file:///tmp",
        "releases",
    ] {
        let out = install(dist);
        assert_eq!(out.status.code(), Some(1), "{dist}");
        let err = text(&out.stderr);
        assert_eq!(
            err,
            format!(
                "install.sh: error: NABI_DIST must be an https:// URL, not {dist}; set \
                 NABI_DIST=https://<host>/<path> (or unset it for the GitHub releases), or \
                 download the archive yourself and run: sh install.sh --archive <file>\n"
            )
        );
    }
    // Port 1 on loopback: past the check, then nothing listens.
    let out = install("http://127.0.0.1:1");
    assert_eq!(out.status.code(), Some(1));
    let err = text(&out.stderr);
    assert!(err.contains("Downloading nabi 9.9.9"), "{err}");
    assert!(err.contains("cannot download http://127.0.0.1:1/"), "{err}");
    assert!(!root.join("home").exists());
}

/// The `sources.nabion` an install from dist.nabi-lang.org writes.
#[cfg(unix)]
const MIRROR_SOURCES: &str = "Sources { replace: { \"https://github.com/nabi-lang/packages-index\": \
                              \"https://dist.nabi-lang.org/packages-index\" } }\n";

/// An install with `NABI_DIST` keeps it as `dist` in config.nabion (the
/// other fields kept), and for dist.nabi-lang.org writes sources.nabion
/// unless one exists or `--no-index-mirror` / `NABI_NO_INDEX_MIRROR=1`.
#[cfg(unix)]
#[test]
fn install_sh_mirror() {
    let root = scratch("install-sh-mirror");
    fake_archive(&root, "9.9.9");
    let install = |user: &str, vars: &[(&str, &str)], args: &[&str]| {
        let user = root.join(user);
        let out = install_sh(&root, &user, "/bin/sh")
            .args(["--no-modify-path", "--archive", "nabi.tar.gz"])
            .args(args)
            .envs(vars.iter().copied())
            .output()
            .unwrap();
        ok(&out);
        (user.join(".nabi"), text(&out.stderr))
    };
    let dist = [("NABI_DIST", "https://dist.nabi-lang.org/")];

    let (home, err) = install("a", &dist, &[]);
    assert_eq!(
        read(&home.join("config.nabion")),
        "Config { dist: \"https://dist.nabi-lang.org\", toolchain: \"9.9.9\" }\n"
    );
    assert_eq!(read(&home.join("sources.nabion")), MIRROR_SOURCES);
    assert!(
        err.contains(
            "  Configured nabi toolchain update from https://dist.nabi-lang.org \
             (~/.nabi/config.nabion)\n  Configured package index from \
             https://dist.nabi-lang.org/packages-index (~/.nabi/sources.nabion)\n"
        ),
        "{err}"
    );
    // Again, with another mirror and a sources.nabion of one's own: the
    // value is replaced, the file kept.
    write(&home.join("sources.nabion"), "Sources { replace: {} }\n");
    let (_, err) = install("a", &[("NABI_DIST", "https://dist.nabi-lang.org/x")], &[]);
    assert!(!err.contains("package index"), "{err}");
    assert_eq!(
        read(&home.join("sources.nabion")),
        "Sources { replace: {} }\n"
    );
    assert_eq!(
        read(&home.join("config.nabion")),
        "Config { dist: \"https://dist.nabi-lang.org/x\", toolchain: \"9.9.9\" }\n"
    );

    // Opted out of the index mirror.
    let (home, _) = install("b", &dist, &["--no-index-mirror"]);
    assert!(home.join("config.nabion").is_file());
    assert!(!home.join("sources.nabion").exists());
    let (home, _) = install("c", &[dist[0], ("NABI_NO_INDEX_MIRROR", "1")], &[]);
    assert!(!home.join("sources.nabion").exists());

    // Another host: `dist` only; a config written over several lines
    // keeps its other fields.
    let other = root.join("d/.nabi/config.nabion");
    write(&other, "Config {\n    toolchain: \"9.9.9\",\n}\n");
    let (home, err) = install("d", &[("NABI_DIST", "https://example.org/rel")], &[]);
    assert!(!home.join("sources.nabion").exists());
    assert!(!err.contains("package index"), "{err}");
    assert_eq!(
        read(&other),
        "Config { dist: \"https://example.org/rel\",\n    toolchain: \"9.9.9\",\n}\n"
    );
    let list = Command::new(home.join("bin/nabi"))
        .args(["toolchain", "list"])
        .env("NABI_HOME", &home)
        .output()
        .unwrap();
    assert!(ok(&list).contains("9.9.9"));

    // No NABI_DIST, or the default one: neither file is touched.
    for vars in [
        &[][..],
        &[("NABI_DIST", "https://github.com/nabi-lang/nabi/releases")],
    ] {
        let (home, err) = install("e", vars, &[]);
        assert!(!read(&home.join("config.nabion")).contains("dist"));
        assert!(!home.join("sources.nabion").exists());
        assert!(!err.contains("Configured"), "{err}");
    }

    // A plain http NABI_DIST is refused with --archive too.
    let out = install_sh(&root, &root.join("f"), "/bin/sh")
        .args(["--archive", "nabi.tar.gz"])
        .env("NABI_DIST", "http://dist.nabi-lang.org")
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).starts_with("install.sh: error: NABI_DIST must be an https:// URL"),
        "{}",
        text(&out.stderr)
    );
    assert!(!root.join("f/.nabi").exists());
}

/// `--no-modify-path` and `NABI_NO_MODIFY_PATH=1` write no shell files and
/// print what to add to PATH instead.
#[cfg(unix)]
#[test]
fn install_sh_no_modify_path() {
    let root = scratch("install-sh-no-path");
    fake_archive(&root, "9.9.6");
    for (i, how) in ["flag", "env"].into_iter().enumerate() {
        let user = root.join(format!("user{i}"));
        write(&user.join(".profile"), "# mine\n");
        write(&user.join(".tcshrc"), "# mine\n");
        let mut c = install_sh(&root, &user, "/bin/tcsh");
        c.args(["--archive", "nabi.tar.gz"]);
        if how == "flag" {
            c.arg("--no-modify-path");
        } else {
            c.env("NABI_NO_MODIFY_PATH", "1");
        }
        let out = c.output().unwrap();
        ok(&out);
        let err = text(&out.stderr);
        assert!(err.contains("Add ~/.nabi/bin to PATH"), "{how}: {err}");
        assert!(!err.contains("Modified"), "{how}: {err}");
        assert!(
            err.contains("  csh / tcsh:  echo 'setenv PATH "),
            "{how}: {err}"
        );
        assert_eq!(read(&user.join(".profile")), "# mine\n");
        assert_eq!(read(&user.join(".tcshrc")), "# mine\n");
        assert!(!user.join(".zshenv").exists());
        assert!(!user.join(".nabi/env").exists());
        assert!(!user.join(".nabi/env.csh").exists());
        assert!(!user.join(".nabi/zsh").exists());
        assert!(!user.join(".local").exists());
    }
}

/// Without `$SHELL` (containers, some CI) install.sh does not fail.
/// Some `sh`s refill it from the user database, so only the run and
/// `$NABI_HOME/env` are checked.
#[cfg(unix)]
#[test]
fn install_sh_without_shell() {
    let root = scratch("install-sh-no-shell");
    fake_archive(&root, "9.9.7");
    let user = root.join("user");
    let mut c = install_sh(&root, &user, "");
    c.env_remove("SHELL").args(["--archive", "nabi.tar.gz"]);
    let out = c.output().unwrap();
    ok(&out);
    assert!(user.join(".nabi/env").exists(), "{}", text(&out.stderr));
}

/// `install.sh --archive` checks the archive against the `.sha256`
/// beside it before unpacking.
#[cfg(unix)]
#[test]
fn install_sh_checks_sums() {
    let root = scratch("install-sh");
    let home = root.join("home");
    fake_toolchain(&root.join("stage/nabi-9.9.1"), "9.9.1");
    let tar = Command::new("tar")
        .current_dir(root.join("stage"))
        .args(["-czf", "../nabi.tar.gz", "nabi-9.9.1"])
        .status()
        .unwrap();
    assert!(tar.success());
    let install = || {
        install_sh(&root, &root.join("user"), "/bin/sh")
            .args(["--archive", "nabi.tar.gz"])
            .env("NABI_HOME", &home)
            .output()
            .unwrap()
    };
    let sum = root.join("nabi.tar.gz.sha256");
    write(&sum, &format!("{}  nabi.tar.gz\n", "a".repeat(64)));
    fails(&install(), "its .sha256 says aaaa");
    assert!(!home.join("toolchains").exists());
    write(
        &sum,
        &format!("{}  nabi.tar.gz\n", sha256_of(&root.join("nabi.tar.gz"))),
    );
    let out = install();
    assert_eq!(ok(&out), "");
    let err = text(&out.stderr);
    assert!(err.starts_with("   Installed nabi 9.9.1 to "), "{err}");
    assert!(err.contains("Next steps:\n  nabi --version\n"), "{err}");
    let host = env!("NABI_HOST");
    assert!(
        home.join(format!("toolchains/9.9.1-{host}/bin/nabic"))
            .is_file()
    );
}

/// `c`'s stderr on a pseudo-terminal; it must succeed.
#[cfg(unix)]
pub(crate) fn stderr_on_tty(mut c: Command) -> String {
    // SAFETY: plain libc calls on a pseudo-terminal this function owns.
    let (master, slave) = unsafe {
        let m = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY);
        assert!(m >= 0 && libc::grantpt(m) == 0 && libc::unlockpt(m) == 0);
        let name = std::ffi::CStr::from_ptr(libc::ptsname(m)).to_owned();
        let master = <fs::File as std::os::fd::FromRawFd>::from_raw_fd(m);
        let slave = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(name.to_str().unwrap())
            .unwrap();
        (master, slave)
    };
    let mut child = c.stderr(slave).spawn().unwrap();
    // The slave closes with the child: the reader then sees EOF or EIO.
    drop(c);
    let reader = std::thread::spawn(move || {
        let mut master = master;
        let mut out = Vec::new();
        let mut b = [0u8; 4096];
        while let Ok(n @ 1..) = master.read(&mut b) {
            out.extend_from_slice(&b[..n]);
        }
        out
    });
    assert!(child.wait().unwrap().success());
    text(&reader.join().unwrap())
}

/// install.sh colours its status words the logo's pink (#ec7fa9, xterm-256
/// 211, bright magenta): on a terminal (its stderr, so `curl .. | sh`
/// too) or with `CLICOLOR_FORCE`, never with `NO_COLOR` or `TERM=dumb` or
/// when piped.
#[cfg(unix)]
#[test]
fn install_sh_colours() {
    let root = scratch("install-sh-colour");
    fake_archive(&root, "9.9.4");
    let install = |vars: &[(&str, &str)]| {
        let mut c = install_sh(&root, &root.join("user"), "/bin/sh");
        c.args(["--no-modify-path", "--archive", "nabi.tar.gz"])
            .env("NABI_HOME", root.join("home"))
            .env("TERM", "xterm")
            .env_remove("NO_COLOR")
            .env_remove("COLORTERM")
            .envs(vars.iter().copied())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null());
        c
    };
    let pink = "\x1b[1;95m   Installed\x1b[0m nabi 9.9.4 to ";
    let err = stderr_on_tty(install(&[]));
    assert!(err.starts_with(pink), "{err:?}");
    let err = stderr_on_tty(install(&[("TERM", "xterm-256color")]));
    assert!(
        err.starts_with("\x1b[1;38;5;211m   Installed\x1b[0m "),
        "{err:?}"
    );
    let err = stderr_on_tty(install(&[("COLORTERM", "24bit")]));
    assert!(
        err.starts_with("\x1b[1;38;2;236;127;169m   Installed\x1b[0m "),
        "{err:?}"
    );
    for vars in [&[("NO_COLOR", "1")][..], &[("TERM", "dumb")]] {
        let err = stderr_on_tty(install(vars));
        assert!(err.starts_with("   Installed nabi 9.9.4 to "), "{err:?}");
        assert!(!err.contains('\x1b'), "{vars:?}: {err:?}");
    }
    let piped = |vars: &[(&str, &str)]| {
        let out = install(vars)
            .stderr(std::process::Stdio::piped())
            .output()
            .unwrap();
        assert!(out.status.success());
        text(&out.stderr)
    };
    let err = piped(&[]);
    assert!(
        err.starts_with("   Installed nabi 9.9.4 to ") && !err.contains('\x1b'),
        "{err:?}"
    );
    let err = piped(&[("CLICOLOR_FORCE", "1"), ("COLORTERM", "truecolor")]);
    assert!(
        err.starts_with("\x1b[1;38;2;236;127;169m   Installed\x1b[0m "),
        "{err:?}"
    );
    let err = piped(&[("CLICOLOR_FORCE", "1"), ("NO_COLOR", "1")]);
    assert!(!err.contains('\x1b'), "{err:?}");
    // Errors: the label is there either way.
    let bad = |vars: &[(&str, &str)]| {
        let out = install_sh(&root, &root.join("user"), "/bin/sh")
            .args(["--archive", "missing.tar.gz"])
            .env("TERM", "xterm")
            .env_remove("NO_COLOR")
            .env_remove("COLORTERM")
            .envs(vars.iter().copied())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        text(&out.stderr)
    };
    assert!(bad(&[]).starts_with("install.sh: error: "), "{}", bad(&[]));
    let err = bad(&[("CLICOLOR_FORCE", "1")]);
    assert!(
        err.starts_with("install.sh: \x1b[1;91merror:\x1b[0m "),
        "{err:?}"
    );
}

/// `install.sh --archive` takes a release's `.tar.xz` as well; `-q`
/// prints nothing.
#[cfg(unix)]
#[test]
fn install_sh_reads_tar_xz() {
    let root = scratch("install-sh-xz");
    let home = root.join("home");
    fake_toolchain(&root.join("stage/nabi-9.9.2"), "9.9.2");
    let tar = Command::new("tar")
        .current_dir(root.join("stage"))
        .args(["-cJf", "../nabi.tar.xz", "nabi-9.9.2"])
        .status()
        .unwrap();
    assert!(tar.success(), "tar -cJf (tar needs xz)");
    let out = install_sh(&root, &root.join("user"), "/bin/sh")
        .args(["-q", "--archive", "nabi.tar.xz"])
        .env("NABI_HOME", &home)
        .output()
        .unwrap();
    assert_eq!(ok(&out), "");
    assert_eq!(text(&out.stderr), "");
    let host = env!("NABI_HOST");
    assert!(
        home.join(format!("toolchains/9.9.2-{host}/bin/nabic"))
            .is_file()
    );
}
