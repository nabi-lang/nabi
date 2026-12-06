//! `nabi tree`: the resolved graph, deduplicated, by depth and inverted.

#[allow(clippy::wildcard_imports)]
use crate::*;

#[test]
fn tree_depth_invert_features() {
    let root = scratch("tree");
    let home = root.join("home");
    local_index(&root, &home);
    let greet = root.join("greet");
    let c = commit(&greet, &[("src/lib.nabi", ONE)]);
    let url = greet.display().to_string();
    let app = root.join("app");
    write(&app.join("src/main.nabi"), "println(\"x\");\n");
    write(
        &app.join("util/nabi.nabion"),
        "Package { name: \"util\", version: \"0.2.0\", deps: { \"geom\": \"^0.3\" }, features: { \
         \"fast\": [] } }\n",
    );
    write(&app.join("util/src/lib.nabi"), ONE);
    write(
        &app.join("nabi.nabion"),
        &format!(
            "Package {{ name: \"app\", version: \"0.1.0\", deps: {{ \"geom\": \"^0.3\", \"util\": \
             Dep::path(\"util\", features: [\"fast\"]), \"greet\": Dep::git({}) }} }}\n",
            q(&url)
        ),
    );
    let short = &c[..7];
    // A package shown with its dependencies once is marked after.
    let want = [
        "app v0.1.0".to_owned(),
        "├── geom v0.3.0".to_owned(),
        "│   └── num v1.1.0".to_owned(),
        format!("├── greet (git {url}#{short})"),
        "└── util v0.2.0 (path util) [fast]".to_owned(),
        "    └── geom v0.3.0 (*)".to_owned(),
    ];
    assert_eq!(ok(&nabi(&home, &app, &["tree"])), want.join("\n") + "\n");
    assert_eq!(
        ok(&nabi(&home, &app, &["tree", "--depth", "1"])),
        format!(
            "app v0.1.0\n├── geom v0.3.0\n├── greet (git {url}#{short})\n└── util v0.2.0 (path \
             util) [fast]\n"
        )
    );
    assert_eq!(
        ok(&nabi(&home, &app, &["tree", "--invert", "num"])),
        "num v1.1.0\n└── geom v0.3.0\n    ├── app v0.1.0\n    └── util v0.2.0 (path util) \
         [fast]\n        └── app v0.1.0\n"
    );
    assert_eq!(
        ok(&nabi(
            &home,
            &app,
            &["--offline", "tree", "-i", "greet", "--depth=0"]
        )),
        format!("greet (git {url}#{short})\n")
    );
    fails(
        &nabi(&home, &app, &["tree", "--invert", "nope"]),
        "`nope` is not in the dependency graph",
    );
    fails(
        &nabi(&home, &app, &["tree", "--depth", "x"]),
        "`--depth` takes a number of levels, not `x`",
    );
}
