//! `nabi outdated`: locked versions against the index, read only.

#[allow(clippy::wildcard_imports)]
use crate::*;

#[test]
fn outdated_compatible_latest_yanked() {
    let root = scratch("outdated");
    let home = root.join("home");
    let index = local_index(&root, &home);
    let app = root.join("app");
    write(&app.join("src/main.nabi"), "println(\"x\");\n");
    // Locked at num 1.0.0, then a requirement 1.1.0 also meets.
    write(
        &app.join("nabi.nabion"),
        "Package { name: \"app\", deps: { \"geom\": \"^0.3\", \"num\": \"=1.0.0\" } }\n",
    );
    ok(&nabi(&home, &app, &["deps"]));
    write(
        &app.join("nabi.nabion"),
        "Package { name: \"app\", deps: { \"geom\": \"^0.3\", \"num\": \"^1.0\" } }\n",
    );
    let lock = read(&app.join("nabi.lock"));
    assert_eq!(locked_packages(&lock), ["geom@0.3.0", "num@1.0.0"]);
    let table =
        "name  locked  compatible  latest  kind\nnum   1.0.0   1.1.0       2.0.0   direct\n";
    let out = nabi(&home, &app, &["outdated"]);
    assert_eq!(ok(&out), table);
    assert!(text(&out.stderr).contains("`nabi update` takes the compatible versions"));
    // The cached index serves offline; nothing is written.
    assert_eq!(ok(&nabi(&home, &app, &["--offline", "outdated"])), table);
    assert_eq!(read(&app.join("nabi.lock")), lock);
    assert_eq!(
        ok(&nabi(&home, &app, &["-q", "outdated", "--all"])),
        "name  locked  compatible  latest  kind\ngeom  0.3.0   0.3.0       0.3.0   direct\nnum   \
         1.0.0   1.1.0       2.0.0   direct\n"
    );
    let json = ok(&nabi(&home, &app, &["outdated", "--format", "json"]));
    assert!(
        json.contains(
            "\"type\":\"package\",\"name\":\"num\",\"locked\":\"1.0.0\",\"compatible\":\"1.1.0\",\
             \"latest\":\"2.0.0\",\"yanked\":false,\"direct\":true}"
        ) && json.contains("\"type\":\"summary\",\"outdated\":1}"),
        "{json}"
    );
    // A yanked locked version shows, though nothing newer fits.
    let reg = index.display().to_string();
    ok(&nabi(
        &home,
        &app,
        &["yank", "geom@0.3.0", "--index-dir", &reg],
    ));
    let out = ok(&nabi(&home, &app, &["outdated"]));
    assert!(out.contains("geom  0.3.0 (yanked)  -  "), "{out}");
    // After `nabi update`, only a newer series is left.
    ok(&nabi(
        &home,
        &app,
        &["yank", "--undo", "geom@0.3.0", "--index-dir", &reg],
    ));
    ok(&nabi(&home, &app, &["update"]));
    assert_eq!(
        ok(&nabi(&home, &app, &["outdated"])),
        "name  locked  compatible  latest  kind\nnum   1.1.0   1.1.0       2.0.0   direct\n"
    );
    write(
        &app.join("nabi.nabion"),
        "Package { name: \"app\", deps: { \"geom\": \"^0.3\" } }\n",
    );
    // Through `geom`, whose index line asks `^1.0` of it.
    ok(&nabi(&home, &app, &["update"]));
    assert_eq!(
        ok(&nabi(&home, &app, &["outdated"])),
        "name  locked  compatible  latest  kind\nnum   1.1.0   1.1.0       2.0.0   transitive\n"
    );
    // Not cached and offline: an error, no fetch.
    fails(
        &nabi(&root.join("home2"), &app, &["--offline", "outdated"]),
        "is not cached, and --offline is set",
    );
    let bare = root.join("bare");
    write(&bare.join("src/main.nabi"), "println(\"x\");\n");
    fails(
        &nabi(&home, &bare, &["outdated"]),
        "there is no nabi.lock here",
    );
    fails(
        &nabi(&home, &app, &["outdated", "x"]),
        "unexpected argument `x`",
    );
}
