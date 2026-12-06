//! Code lenses: run `fn main`, run a `#[test]`. The commands are the
//! editor's: lenses are offered only to a client that says it runs them
//! (`experimental.commands.commands` of its capabilities).

#[allow(clippy::wildcard_imports)]
use crate::*;

/// Runs the buffer's program; argument `{uri}`.
pub(crate) const RUN: &str = "nabi.run";
/// Runs one test; argument `{uri, name}`, `name` the test's path in the
/// buffer (`m::t` for test `t` of inline module `m`).
pub(crate) const TEST: &str = "nabi.test";

/// Of our commands, those the client says it runs.
pub(crate) fn client_commands(params: &Json) -> Vec<String> {
    let Json::Arr(cmds) = params
        .get("capabilities")
        .get("experimental")
        .get("commands")
        .get("commands")
    else {
        return Vec::new();
    };
    [RUN, TEST]
        .into_iter()
        .filter(|c| cmds.iter().any(|x| x.as_str() == Some(c)))
        .map(str::to_owned)
        .collect()
}

/// LSP `CodeLens`es of buffer `uri`, text `text`, for `commands`.
pub(crate) fn code_lenses(uri: &str, text: &str, commands: &[String]) -> Vec<Json> {
    let (toks, _) = Lexer::new(text, "").lex_all();
    let program = nabic_parser::parse_program(&toks, "").0;
    let mut out = Vec::new();
    let has = |c: &str| commands.iter().any(|x| x == c);
    let lens = |f: &nabic_ast::FnDef, title: &str, command: &str, args: Json| {
        let first = toks.partition_point(|t| t.span.start < f.span.start);
        let name = toks[first..]
            .iter()
            .find(|t| matches!(&t.kind, TokenKind::Ident(n) if *n == f.name))?;
        let (s, e) = (name.span.start as usize, name.span.end as usize);
        Some(Json::obj([
            ("range", range(text, s, e)),
            (
                "command",
                Json::obj([
                    ("title", Json::str(title)),
                    ("command", Json::str(command)),
                    ("arguments", Json::Arr(vec![args])),
                ]),
            ),
        ]))
    };
    if has(RUN) {
        let main = program.items.iter().find_map(|i| match i {
            Item::Fn(f) if f.name == "main" && !f.span.is_dummy() => Some(f),
            _ => None,
        });
        if let Some(f) = main {
            out.extend(lens(f, "Run", RUN, Json::obj([("uri", Json::str(uri))])));
        }
    }
    if has(TEST) {
        let mut tests = Vec::new();
        collect_tests(&program.items, "", &mut tests);
        for (f, name) in tests {
            let args = Json::obj([("uri", Json::str(uri)), ("name", Json::Str(name))]);
            out.extend(lens(f, "Run test", TEST, args));
        }
    }
    out
}

/// The `#[test]` fns of `items` and inline modules, with their paths
/// under `prefix`.
fn collect_tests<'a>(
    items: &'a [Item],
    prefix: &str,
    out: &mut Vec<(&'a nabic_ast::FnDef, String)>,
) {
    for item in items {
        match item {
            Item::Fn(f) if f.attrs.iter().any(|a| a.path == ["test"]) && !f.span.is_dummy() => {
                out.push((f, format!("{prefix}{}", f.name)));
            }
            Item::Mod(m) => {
                let inner = format!("{prefix}{}::", m.name);
                collect_tests(m.items.as_deref().unwrap_or(&[]), &inner, out);
            }
            _ => {}
        }
    }
}
