//! `nabic test` / `nabic bench` harness: the entry point is
//! replaced by a generated `main` running the `#[test]` named by
//! `argv[1]`; the runner spawns one process per test, so a panic (101) or
//! escaping error (1) fails only that test. One that takes parameters is
//! called with many inputs (`std::test`). `bench_main` times rounds of
//! calls instead.

use nabic_ast::{AttrArg, AttrBody, Attribute, Item, Literal, ThrowsKind};
use nabic_diagnostic::{Code, NabiDiagnostic, Span};
use nabic_lexer::{Lexer, TokenKind};
use nabic_parser::{ExtOps, parse_program_ext};
use std::fmt::Write as _;

/// Whether `attrs` carries `#[test]`.
pub fn is_test(attrs: &[nabic_ast::Attribute]) -> bool {
    has_attr(attrs, "test")
}

/// Whether `attrs` carries `#[name]` (one path segment).
pub fn has_attr(attrs: &[nabic_ast::Attribute], name: &str) -> bool {
    find(attrs, name).is_some()
}

fn find<'a>(attrs: &'a [Attribute], name: &str) -> Option<&'a Attribute> {
    attrs
        .iter()
        .find(|a| a.path.len() == 1 && a.path[0] == name)
}

/// A `#[test]` and what the runner expects of it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TestCase {
    /// `::`-qualified function name.
    pub name: String,
    /// `#[ignore]`: run only on request; the reason, maybe empty.
    pub ignore: Option<String>,
    /// `#[should_panic]`: passes only on a panic whose message holds the
    /// text (empty: any panic).
    pub panics: Option<String>,
    /// It takes parameters, which `std::test` makes up.
    pub inputs: bool,
}

fn text(l: &Literal) -> Option<String> {
    match l {
        Literal::Str(s) | Literal::RawStr(s) => Some(s.clone()),
        _ => None,
    }
}

/// `#[should_panic]` -> `""`, `#[should_panic(expected = "t")]` -> `"t"`;
/// `None` for any other form.
pub fn panic_expectation(a: &Attribute) -> Option<String> {
    match &a.body {
        AttrBody::Empty => Some(String::new()),
        AttrBody::Args(xs) => match xs.as_slice() {
            [AttrArg::KeyValue(k, v)] if k == "expected" => text(v),
            _ => None,
        },
        AttrBody::Value(_) => None,
    }
}

/// `#[ignore]` -> `""`, `#[ignore = "why"]` / `#[ignore("why")]` -> `"why"`.
fn ignore_reason(a: &Attribute) -> String {
    match &a.body {
        AttrBody::Value(l) => text(l),
        AttrBody::Args(xs) => match xs.as_slice() {
            [AttrArg::Lit(l)] => text(l),
            _ => None,
        },
        AttrBody::Empty => None,
    }
    .unwrap_or_default()
}

/// Turn the user items into a test (`bench`: benchmark) program; the
/// `::`-qualified names in source order.
pub fn install(
    items: &mut Vec<(String, Item)>,
    ext: &ExtOps,
    diags: &mut Vec<NabiDiagnostic>,
    bench: bool,
) -> Vec<TestCase> {
    let attr = if bench { "bench" } else { "test" };
    let mut tests = Vec::new();
    for (module, item) in items.iter() {
        let Item::Fn(f) = item else { continue };
        if !has_attr(&f.attrs, attr) {
            let stray = find(&f.attrs, "should_panic").or_else(|| find(&f.attrs, "ignore"));
            if let Some(a) = stray.filter(|_| !bench && !has_attr(&f.attrs, "bench")) {
                diags.push(NabiDiagnostic::error(
                    Code::MISPLACED_ATTRIBUTE,
                    a.span,
                    format!(
                        "`#[{}]` marks a test: write `#[test]` above `fn {}` too",
                        a.path[0], f.name
                    ),
                ));
            }
            continue;
        }
        // A bench takes one `Bench` handle; a test's parameters are made
        // up, each a value of its type.
        let params_ok = if bench {
            f.params.len() == 1
        } else {
            f.params.iter().all(|p| !p.by_ref && !p.variadic)
        };
        let expects = find(&f.attrs, "should_panic").filter(|_| !bench && !f.params.is_empty());
        if let Some(a) = expects {
            diags.push(NabiDiagnostic::error(
                Code::MISPLACED_ATTRIBUTE,
                a.span,
                format!(
                    "`#[should_panic]` goes with a test of one input: `{}` takes parameters, so \
                     write a test without them for an input that panics",
                    f.name
                ),
            ));
            continue;
        }
        if bench
            && let Some(a) = find(&f.attrs, "should_panic").or_else(|| find(&f.attrs, "ignore"))
        {
            diags.push(NabiDiagnostic::error(
                Code::MISPLACED_ATTRIBUTE,
                a.span,
                format!(
                    "`#[{}]` goes with `#[test]`, not `#[bench]`; remove it from `{}`",
                    a.path[0], f.name
                ),
            ));
        }
        if !params_ok || !f.generics.params.is_empty() {
            let want = if bench {
                "one `Bench` parameter and no generics"
            } else {
                "no generics, and its parameters by value"
            };
            diags.push(NabiDiagnostic::error(
                Code::INVALID_SIGNATURE,
                f.span,
                format!("`#[{attr}] fn {}` must take {want}", f.name),
            ));
            continue;
        }
        let name = if module.is_empty() {
            f.name.clone()
        } else {
            format!("{module}::{}", f.name)
        };
        let case = TestCase {
            name,
            ignore: find(&f.attrs, "ignore").map(ignore_reason),
            panics: find(&f.attrs, "should_panic").and_then(panic_expectation),
            inputs: !bench && !f.params.is_empty(),
        };
        let params = f.params.iter().map(|p| (p.name.clone(), p.span)).collect();
        tests.push((
            case,
            Call {
                throws: !matches!(f.throws, ThrowsKind::None),
                params,
            },
        ));
    }
    // The package's own entry point is replaced (top-level statements
    // were already dropped by the caller).
    items.retain(|(m, i)| !(m.is_empty() && matches!(i, Item::Fn(f) if f.name == "main")));

    let calls: Vec<(String, Call)> = tests
        .iter()
        .map(|(c, call)| (c.name.clone(), call.clone()))
        .collect();
    let (src, spans) = if bench {
        (bench_main(&calls), Vec::new())
    } else {
        test_main(&calls)
    };
    let (mut tokens, mut d) = Lexer::new(&src, "<test harness>").lex_all();
    diags.append(&mut d);
    // An argument no value can be made for is an error at its parameter.
    for (from, to, at) in spans {
        for t in &mut tokens {
            if t.span.start as usize >= from && t.span.end as usize <= to {
                t.span = at;
            }
        }
    }
    let (program, mut d) = parse_program_ext(&tokens, "<test harness>", ext);
    diags.append(&mut d);
    items.extend(program.items.into_iter().map(|i| (String::new(), i)));
    tests.into_iter().map(|(c, _)| c).collect()
}

/// The `::` path `path` as source: a keyword segment (module
/// `tests/gen.nabi`, `fn r#match`) written `r#gen`.
pub(crate) fn path_src(path: &str) -> String {
    path.split("::")
        .map(|s| TokenKind::Ident(s.to_owned()).text())
        .collect::<Vec<_>>()
        .join("::")
}

/// How the harness calls a test or benchmark.
#[derive(Clone, Default)]
struct Call {
    throws: bool,
    /// Each parameter's name and where it is.
    params: Vec<(String, Span)>,
}

/// Bytes of the generated source and the place they stand for.
type Placed = Vec<(usize, usize, Span)>;

/// `main` running the test named by `argv[1]`: once, or on each input
/// `std::test::Gen` makes from the arguments after it.
fn test_main(tests: &[(String, Call)]) -> (String, Placed) {
    let mut spans = Vec::new();
    let throws = tests.iter().any(|(_, t)| t.throws);
    let mut src = String::from("fn main() ");
    if throws {
        src.push_str("throws ");
    }
    src.push_str("{\n    let name = ::std::env::args()[1];\n");
    for (name, call) in tests {
        let f = path_src(name);
        let try_ = if call.throws { "try " } else { "" };
        let _ = write!(src, "    if name == \"{name}\" {{ ");
        if call.params.is_empty() {
            let _ = writeln!(src, "{try_}{f}(); return; }}");
            continue;
        }
        let _ = write!(
            src,
            "let g = ::std::test::Gen::start(::std::env::args()); while g.next() {{ {try_}{f}("
        );
        for (i, (param, span)) in call.params.iter().enumerate() {
            let last = i + 1 == call.params.len();
            let from = src.len();
            let _ = write!(src, "g.arg(\"{param}\", {last})");
            spans.push((from, src.len(), *span));
            src.push_str(if last { "" } else { ", " });
        }
        src.push_str("); } return; }\n");
    }
    src.push_str("    panic(\"nabic test: unknown test name\");\n}\n");
    (src, spans)
}

/// `nabic bench`'s `main`, `argv` = `name iters samples tty width` (`tty`
/// 1: the human line, 0: the `#nabibench` one): builds the `Bench` handle
/// and hands it to the named benchmark, which measures and reports itself
/// (`core::bench`). Exit 3: it never called `b.iter` (the runner
/// says so).
fn bench_main(benches: &[(String, Call)]) -> String {
    let mut src = String::from(if benches.is_empty() {
        "fn main() {\n"
    } else {
        "fn main() -> i32 {\n"
    });
    src.push_str(
        "\x20   let argv = std::env::args();\n\
         \x20   let name = argv[1];\n\
         \x20   let iters: i64 = try! argv[2].parse();\n\
         \x20   let samples: i64 = try! argv[3].parse();\n\
         \x20   let tty = argv[4] == \"1\";\n\
         \x20   let width: usize = try! argv[5].parse();\n\
         \x20   let b = core::bench::Bench::new(name, iters, samples, tty, width);\n",
    );
    for (k, (name, call)) in benches.iter().enumerate() {
        let call = if call.throws { "try! " } else { "" };
        let kw = if k == 0 { "if" } else { "else if" };
        let f = path_src(name);
        let _ = writeln!(src, "    {kw} name == \"{name}\" {{ {call}{f}(b); }}");
    }
    if !benches.is_empty() {
        src.push_str("    else ");
    }
    src.push_str("{ panic(\"nabic bench: unknown bench name\"); }\n");
    if !benches.is_empty() {
        src.push_str("    if ::core::bench::measured() { 0 } else { 3 }\n");
    }
    src.push_str("}\n");
    src
}
