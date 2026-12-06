//! Folding ranges: brackets over lines, comment runs and `use` runs.

use crate::lines::Lines;
#[allow(clippy::wildcard_imports)]
use crate::*;

/// LSP `FoldingRange`s of `text`, whole lines only.
pub(crate) fn folding_ranges(text: &str) -> Vec<Json> {
    let (toks, _) = Lexer::new(text, "").lex_all();
    let lines = Lines::new(text);
    // (start line, end line, kind)
    let mut out: Vec<(u32, u32, Option<&str>)> = Vec::new();
    let mut open: Vec<usize> = Vec::new();
    for t in &toks {
        match t.kind {
            K::LParen | K::LBracket | K::LBrace | K::HashLBracket | K::HashBangLBracket => {
                open.push(t.span.start as usize);
            }
            K::RParen | K::RBracket | K::RBrace => {
                let Some(from) = open.pop() else {
                    continue;
                };
                let close = t.span.start as usize;
                let (first, last) = (lines.line(from), lines.line(close));
                // A closer that starts its line stays in sight.
                let last = if lines.leads(close) {
                    last.saturating_sub(1)
                } else {
                    last
                };
                if last > first {
                    out.push((first, last, None));
                }
            }
            _ => {}
        }
    }
    comments(text, &toks, &lines, &mut out);
    let program = nabic_parser::parse_program(&toks, "").0;
    imports(&program.items, &lines, &mut out);
    out.sort_unstable();
    out.dedup_by_key(|r| (r.0, r.1));
    out.into_iter()
        .map(|(s, e, kind)| {
            let mut fields = vec![
                ("startLine".to_owned(), Json::num(s)),
                ("endLine".to_owned(), Json::num(e)),
            ];
            fields.extend(kind.map(|k| ("kind".to_owned(), Json::str(k))));
            Json::Obj(fields)
        })
        .collect()
}

/// The comments between tokens: runs of line comments that start their
/// lines, and block comments over lines.
fn comments(
    text: &str,
    toks: &[nabic_lexer::Token],
    lines: &Lines<'_>,
    out: &mut Vec<(u32, u32, Option<&str>)>,
) {
    let mut run: Option<(u32, u32)> = None;
    let flush = |run: &mut Option<(u32, u32)>, out: &mut Vec<_>| {
        if let Some((s, e)) = run.take().filter(|(s, e)| e > s) {
            out.push((s, e, Some("comment")));
        }
    };
    let ends = std::iter::once(0).chain(toks.iter().map(|t| t.span.end as usize));
    let starts = toks
        .iter()
        .map(|t| t.span.start as usize)
        .chain(std::iter::once(text.len()));
    for (from, to) in ends.zip(starts) {
        let Some(gap) = text.get(from..to) else {
            continue;
        };
        let mut i = 0;
        while i < gap.len() {
            let rest = &gap[i..];
            if rest.starts_with("//") {
                let at = from + i;
                let line = lines.line(at);
                if lines.leads(at) {
                    match &mut run {
                        Some((_, e)) if *e + 1 == line => *e = line,
                        _ => {
                            flush(&mut run, out);
                            run = Some((line, line));
                        }
                    }
                } else {
                    flush(&mut run, out);
                }
                i += rest.find('\n').unwrap_or(rest.len());
            } else if rest.starts_with("/*") {
                flush(&mut run, out);
                let len = block_len(rest);
                let (s, e) = (lines.line(from + i), lines.line(from + i + len - 1));
                if e > s {
                    out.push((s, e, Some("comment")));
                }
                i += len;
            } else {
                i += rest.chars().next().map_or(1, char::len_utf8);
            }
        }
        // Code between comments ends a run.
        flush(&mut run, out);
    }
}

/// The length of the (nested) block comment `s` starts with.
fn block_len(s: &str) -> usize {
    let (b, mut depth, mut i) = (s.as_bytes(), 0u32, 0);
    while i < b.len() {
        if b[i..].starts_with(b"/*") {
            depth += 1;
            i += 2;
        } else if b[i..].starts_with(b"*/") {
            depth -= 1;
            i += 2;
            if depth == 0 {
                return i;
            }
        } else {
            i += 1;
        }
    }
    s.len()
}

/// Runs of `use` items, in `items` and inline modules.
fn imports(items: &[Item], lines: &Lines<'_>, out: &mut Vec<(u32, u32, Option<&str>)>) {
    let mut run: Option<(u32, u32)> = None;
    for item in items {
        match item {
            Item::Use(u) if !u.span.is_dummy() => {
                let s = lines.line(u.span.start as usize);
                let e = lines.line(
                    (u.span.end as usize)
                        .saturating_sub(1)
                        .max(u.span.start as usize),
                );
                run = Some(run.map_or((s, e), |(f, _)| (f, e)));
                continue;
            }
            Item::Mod(m) => imports(m.items.as_deref().unwrap_or(&[]), lines, out),
            _ => {}
        }
        if let Some((s, e)) = run.take().filter(|(s, e)| e > s) {
            out.push((s, e, Some("imports")));
        }
    }
    if let Some((s, e)) = run.filter(|(s, e)| e > s) {
        out.push((s, e, Some("imports")));
    }
}
