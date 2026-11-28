//! The names inside a `use a::{..}` group, sorted as `use` lines are.

use crate::fmt::header::cmp_path;
use crate::fmt::{is_close, is_open};
use nabic_lexer::{Token, TokenKind};

/// `src` (`tokens` its tokens) with the entries of every `use` group
/// sorted. A group holding a comment is left as written.
pub fn sort(src: &str, tokens: &[Token]) -> String {
    let mut out = String::with_capacity(src.len());
    let mut at = 0;
    let mut i = 0;
    while i < tokens.len() {
        if tokens[i].kind != TokenKind::Use {
            i += 1;
            continue;
        }
        let mut j = i + 1;
        while let Some(t) = tokens.get(j) {
            match t.kind {
                TokenKind::Semi | TokenKind::Eof => break,
                TokenKind::LBrace => {
                    let Some(c) = close(tokens, j) else {
                        return src.to_owned();
                    };
                    if let Some(new) = group(src, tokens, j, c) {
                        out.push_str(&src[at..tokens[j].span.start as usize]);
                        out.push_str(&new);
                        at = tokens[c].span.end as usize;
                    }
                    j = c + 1;
                }
                _ => j += 1,
            }
        }
        i = j;
    }
    if at == 0 {
        return src.to_owned();
    }
    out.push_str(&src[at..]);
    out
}

/// The bracket closing the one opened at `i`.
fn close(tokens: &[Token], i: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (j, t) in tokens.iter().enumerate().skip(i) {
        if is_open(&t.kind) {
            depth += 1;
        } else if is_close(&t.kind) {
            depth = depth.checked_sub(1)?;
            if depth == 0 {
                return Some(j);
            }
        } else if t.kind == TokenKind::Eof {
            return None;
        }
    }
    None
}

const fn start(t: &Token) -> usize {
    t.span.start as usize
}

const fn end(t: &Token) -> usize {
    t.span.end as usize
}

/// The sorted text of the group `{` at `open` .. `}` at `shut`; `None`
/// keeps it as written.
fn group(src: &str, tokens: &[Token], open: usize, shut: usize) -> Option<String> {
    // Trivia with a comment in it.
    if (open..shut).any(|i| src[end(&tokens[i])..start(&tokens[i + 1])].contains('/')) {
        return None;
    }
    // Entries as token ranges, split at the group's own commas.
    let mut entries: Vec<(usize, usize)> = Vec::new();
    let mut from = open + 1;
    let mut at = open + 1;
    while at < shut {
        match &tokens[at].kind {
            TokenKind::Comma => {
                if from < at {
                    entries.push((from, at - 1));
                }
                from = at + 1;
            }
            kind if is_open(kind) => at = close(tokens, at)?,
            _ => {}
        }
        at += 1;
    }
    if from < shut {
        entries.push((from, shut - 1));
    }
    let first = entries.first()?.0;
    let last = entries.last()?.1;
    let mut items = Vec::new();
    for &(a, b) in &entries {
        items.push(entry(src, tokens, a, b)?);
    }
    items.sort_by(|x, y| cmp_path(&x.0, &y.0));
    let mut out = String::from(&src[start(&tokens[open])..start(&tokens[first])]);
    for (n, (_, text)) in items.iter().enumerate() {
        out.push_str(text);
        if let Some(&(next, _)) = entries.get(n + 1) {
            out.push_str(&src[end(&tokens[entries[n].1])..start(&tokens[next])]);
        }
    }
    out.push_str(&src[end(&tokens[last])..end(&tokens[shut])]);
    Some(out)
}

/// The sort key and text of the entry over tokens `from..=to`, its own
/// group sorted.
fn entry(src: &str, tokens: &[Token], from: usize, to: usize) -> Option<(Vec<String>, String)> {
    let mut text = String::new();
    let mut key = String::new();
    let mut pos = start(&tokens[from]);
    let mut at = from;
    while at <= to {
        let tok = &tokens[at];
        if tok.kind == TokenKind::LBrace {
            let shut = close(tokens, at)?;
            text.push_str(&src[pos..start(tok)]);
            let inner = group(src, tokens, at, shut)
                .unwrap_or_else(|| src[start(tok)..end(&tokens[shut])].to_owned());
            text.push_str(&inner);
            pos = end(&tokens[shut]);
            key.push_str("{}");
            at = shut + 1;
            continue;
        }
        if tok.kind == TokenKind::As {
            key.push_str(" as ");
        } else {
            key.push_str(&src[start(tok)..end(tok)]);
        }
        at += 1;
    }
    text.push_str(&src[pos..end(&tokens[to])]);
    Some((key.split("::").map(str::to_owned).collect(), text))
}
