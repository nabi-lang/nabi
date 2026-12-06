//! `nabi vendor`: dependencies copied into the package, builds from them.

#[allow(clippy::wildcard_imports)]
use crate::*;

#[test]
fn vendor_copies_and_builds_without_fetching() {
    let root = scratch("vendor");
    let home = root.join("home");
    local_index(&root, &home);
    let greet = root.join("greet");
    let c = commit(
        &greet,
        &[("src/lib.nabi", "pub fn hi() -> i32 { return 3; }\n")],
    );
    let app = root.join("app");
    write(
        &app.join("src/main.nabi"),
        "use geom::two;\nuse greet::hi;\nprintln(f\"{two() + hi()}\");\n",
    );
    let manifest = format!(
        "Package {{ name: \"app\", deps: {{ \"geom\": \"^0.3\", \"greet\": Dep::git({}) }} }}\n",
        q(greet.display())
    );
    write(&app.join("nabi.nabion"), &manifest);

    // --no-config: the copies and the line to add, nabi.nabion as it is.
    let out = nabi(&home, &app, &["vendor", "--no-config"]);
    ok(&out);
    let err = text(&out.stderr);
    assert!(
        err.contains("Vendored 3 packages into vendor")
            && err.contains("with `vendor: \"vendor\"` in nabi.nabion"),
        "{err}"
    );
    assert_eq!(read(&app.join("nabi.nabion")), manifest);
    let list = read(&app.join("vendor/vendor.nabion"));
    for dir in ["geom-0.3.0", "num-1.1.0", &format!("greet-{}", &c[..12])] {
        assert!(
            app.join("vendor").join(dir).join("src/lib.nabi").is_file(),
            "{dir}"
        );
        assert!(list.contains(&format!("dir: \"{dir}\"")), "{list}");
    }
    assert!(
        !app.join("vendor")
            .join(format!("greet-{}", &c[..12]))
            .join(".git")
            .exists()
    );
    assert!(
        list.contains("entry: Package {") && list.contains("sha256: \""),
        "{list}"
    );

    // Again with the config: the same copies, byte for byte.
    let out = nabi(&home, &app, &["vendor"]);
    ok(&out);
    assert!(text(&out.stderr).contains("added `vendor: \"vendor\"` to nabi.nabion"));
    assert_eq!(read(&app.join("vendor/vendor.nabion")), list);
    assert!(read(&app.join("nabi.nabion")).contains("vendor: \"vendor\""));

    // A home with no index, cache or mirror builds it, fetching nothing.
    let bare = root.join("home2");
    assert_eq!(ok(&nabi(&bare, &app, &["--offline", "-q", "run"])), "5\n");
    assert!(!bare.join("cache/registry").exists() && !bare.join("cache/git").exists());

    // A changed copy stops the build.
    write(
        &app.join("vendor/num-1.1.0/src/lib.nabi"),
        "pub fn one() -> i32 { return 2; }\n",
    );
    fails(
        &nabi(&bare, &app, &["--offline", "check"]),
        "the copy was changed; run `nabi vendor` to copy it again",
    );
    ok(&nabi(&home, &app, &["vendor"]));
    assert_eq!(read(&app.join("vendor/vendor.nabion")), list);
    ok(&nabi(&bare, &app, &["--offline", "check"]));

    // A package the copies lack: say how to fix it.
    write(
        &app.join("nabi.nabion"),
        "Package { name: \"app\", vendor: \"vendor\", deps: { \"num\": \"^2\" } }\n",
    );
    fails(
        &nabi(&bare, &app, &["--offline", "check"]),
        "these are the versions vendored in",
    );

    // Not over a directory of the user's.
    write(&app.join("mine/notes.txt"), "keep\n");
    fails(
        &nabi(&home, &app, &["vendor", "mine"]),
        "is not a vendor directory (no vendor.nabion)",
    );
    assert_eq!(read(&app.join("mine/notes.txt")), "keep\n");
    fails(
        &nabi(&home, &app, &["vendor", "../out"]),
        "a relative path without `..`",
    );
}
