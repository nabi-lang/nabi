//! `nabi owner`: a package's owners through the registry API
//! (`fake_api`, never the real registry).

#[allow(clippy::wildcard_imports)]
use crate::*;

#[test]
fn owner_list_add_remove_accept() {
    let root = scratch("owner");
    let home = root.join("home");
    let log = Arc::new(Mutex::new(Vec::new()));
    let api = format!("http://127.0.0.1:{}", fake_api(log.clone()));
    let last = || log.lock().unwrap().last().cloned().unwrap_or_default();
    let index = root.join("index");
    commit(
        &index,
        &[("config.nabion", &format!("Config {{ api: \"{api}\" }}\n"))],
    );
    mirror(&home, &index.display().to_string());
    let num = root.join("num");
    package(&num, "num", "1.0.0", "", &[("src/lib.nabi", ONE)]);
    let run = |args: &[&str]| nabi(&home, &num, args);
    let with_token = |args: &[&str]| {
        nabi_cmd(&home, &num, args)
            .env("NABI_REGISTRY_TOKEN", "rks_ok")
            .output()
            .unwrap()
    };

    // The list needs no token; the package here is the default.
    let listed = "alice\nnabi-lang (organisation)\n";
    assert_eq!(ok(&run(&["owner", "num"])), listed);
    assert_eq!(last(), "GET /api/v1/packages/num [] ");
    assert_eq!(ok(&run(&["owner", "--list"])), listed);

    // Changes need a token.
    fails(&run(&["owner", "--add", "bob"]), "run `nabi login` first");
    assert_eq!(last(), "GET /api/v1/packages/num [] ");
    let out = with_token(&["owner", "num", "--add", "bob", "-a", "nabi-lang/core"]);
    ok(&out);
    let err = text(&out.stderr);
    assert!(
        err.contains("Invited bob to own num") && err.contains("Added nabi-lang/core as an owner"),
        "{err}"
    );
    let posts: Vec<String> = log
        .lock()
        .unwrap()
        .iter()
        .filter(|l| l.starts_with("POST"))
        .cloned()
        .collect();
    assert_eq!(
        posts,
        [
            "POST /api/v1/owners [Bearer rks_ok] Owner { package: \"num\", login: \"bob\" }",
            "POST /api/v1/owners [Bearer rks_ok] Owner { package: \"num\", login: \
             \"nabi-lang/core\" }",
        ]
    );
    ok(&with_token(&["owner", "num", "--remove", "bob"]));
    assert_eq!(
        last(),
        "POST /api/v1/owners/remove [Bearer rks_ok] Owner { package: \"num\", login: \"bob\" }"
    );
    ok(&with_token(&["owner", "num", "--accept"]));
    assert_eq!(
        last(),
        "POST /api/v1/owners/accept [Bearer rks_ok] Owner { package: \"num\" }"
    );
    // A token the API refuses.
    fails(
        &nabi_cmd(&home, &num, &["owner", "num", "--add", "x"])
            .env("NABI_REGISTRY_TOKEN", "rks_nope")
            .output()
            .unwrap(),
        "refused the token",
    );

    fails(
        &run(&["owner", "num", "--list", "--add", "x"]),
        "give at most one of",
    );
    fails(
        &run(&["--offline", "owner", "num"]),
        "asks the registry API; drop `--offline`",
    );
    fails(&run(&["owner", "../x"]), "`../x` is not a package name");
    fails(
        &nabi(&home, &root, &["owner"]),
        "name the package: `nabi owner <name>`",
    );
}
