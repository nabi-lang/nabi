//! Hygiene: which names of a template are its own locals, renamed at
//! expansion, and which only look like one (a field, a member, a named
//! argument). Decided over the template's tokens: nothing is parsed yet.

#[allow(clippy::wildcard_imports)]
use crate::parser::meta::*;

/// A name the template binds and the tokens it is in scope over.
struct Local {
    name: String,
    from: usize,
    to: usize,
    /// Renamed. Not a `fn`'s parameter, which callers may name: it only
    /// hides an outer local.
    fresh: bool,
}

/// The locals of one template.
#[derive(Default)]
pub(crate) struct Locals {
    bound: Vec<Local>,
    /// Indices of the binding occurrences.
    pos: HashSet<usize>,
}

/// What the identifier at a token index is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Name {
    /// Emitted as written.
    Written,
    /// A local of the template: renamed.
    Local,
    /// `S { x }`: the field `x`, given or bound to the local `x`.
    Shorthand,
}

/// What a `{..}` or `(..)` holds.
#[derive(Clone, Copy, Eq, PartialEq)]
enum Group {
    /// A struct literal's or struct pattern's fields.
    Fields,
    /// The fields or variants a type declares, the names a `use` lists.
    Decl,
    /// Arguments or parameters.
    Args,
    /// Statements, match arms, dict entries.
    Other,
}

fn kind(body: &[Token], k: usize) -> Option<&TokenKind> {
    body.get(k).map(|t| &t.kind)
}

fn before(body: &[Token], k: usize) -> Option<&TokenKind> {
    k.checked_sub(1).and_then(|p| kind(body, p))
}

fn is_word(t: Option<&TokenKind>, word: &str) -> bool {
    matches!(t, Some(K::Ident(w)) if w == word)
}

/// Index of the first token `want` at or after `from` outside any group.
fn next_at_top(body: &[Token], from: usize, want: &TokenKind) -> Option<usize> {
    let mut k = from;
    while let Some(t) = kind(body, k) {
        if t == want {
            return Some(k);
        }
        match t {
            K::LParen | K::LBracket | K::LBrace | K::HashLBracket | K::HashBangLBracket => {
                k = close_of(body, k)?;
            }
            K::RParen | K::RBracket | K::RBrace => return None,
            _ => {}
        }
        k += 1;
    }
    None
}

/// Index of the token opening the group closed at `close`.
fn open_of(body: &[Token], close: usize) -> Option<usize> {
    let mut depth = 0u32;
    for k in (0..=close).rev() {
        match body[k].kind {
            K::RParen | K::RBracket | K::RBrace => depth += 1,
            K::LParen | K::LBracket | K::LBrace | K::HashLBracket | K::HashBangLBracket => {
                depth -= 1;
                if depth == 0 {
                    return Some(k);
                }
            }
            _ => {}
        }
    }
    None
}

/// Index of the token opening the innermost group around `k`.
fn enclosing_open(body: &[Token], k: usize) -> Option<usize> {
    let mut at = k;
    while at > 0 {
        at -= 1;
        match body[at].kind {
            K::RParen | K::RBracket | K::RBrace => at = open_of(body, at)?,
            K::LParen | K::LBracket | K::LBrace | K::HashLBracket | K::HashBangLBracket => {
                return Some(at);
            }
            _ => {}
        }
    }
    None
}

/// Whether the `{` at `open` only repeats or selects template text
/// (`@for_fields {`, `@apply_if(..) {`, a macro's `@for @x {`): what it
/// holds belongs to the group around it.
fn splices(body: &[Token], open: usize) -> bool {
    let Some(mut head) = open.checked_sub(1) else {
        return false;
    };
    if body[head].kind == K::RParen {
        match open_of(body, head).and_then(|o| o.checked_sub(1)) {
            Some(h) => head = h,
            None => return false,
        }
        return is_word(kind(body, head), "apply_if") && before(body, head) == Some(&K::At);
    }
    let K::Ident(w) = &body[head].kind else {
        return false;
    };
    if before(body, head) != Some(&K::At) {
        return false;
    }
    let repeats = head >= 3 && body[head - 2].kind == K::For && body[head - 3].kind == K::At;
    repeats || w.starts_with("for_") || w.starts_with("if_")
}

/// What the group opened at `open` holds.
fn group(body: &[Token], open: usize) -> Group {
    match body[open].kind {
        K::LParen => return Group::Args,
        K::LBrace => {}
        _ => return Group::Other,
    }
    if splices(body, open) {
        return enclosing_open(body, open).map_or(Group::Other, |o| group(body, o));
    }
    // A type's path before the `{`.
    match before(body, open) {
        Some(K::Ident(w)) if !matches!(w.as_str(), "catch" | "const") => {}
        Some(K::SelfUpper | K::Gt | K::Shr) => {}
        // `use a::{n};`
        Some(K::ColonColon) => return Group::Decl,
        _ => return Group::Other,
    }
    head_group(body, open)
}

/// `group` for a `{` after a path, by what leads up to it: `if x {` and
/// `-> T {` open a block, `let y = T {` and `if let T {` hold fields.
fn head_group(body: &[Token], open: usize) -> Group {
    let (mut assigned, mut within) = (false, false);
    let mut k = open;
    while k > 0 {
        k -= 1;
        match &body[k].kind {
            K::LParen
            | K::LBracket
            | K::LBrace
            | K::HashLBracket
            | K::HashBangLBracket
            | K::Semi
            | K::FatArrow => break,
            // The end of an earlier statement or item, unless the head
            // goes on after it (`if let P { a } = b {`).
            K::RBrace
                if !matches!(
                    kind(body, k + 1),
                    Some(
                        K::Eq
                            | K::EqEq
                            | K::NotEq
                            | K::AmpAmp
                            | K::PipePipe
                            | K::Pipe
                            | K::Dot
                            | K::QuestionDot
                    )
                ) && !is_word(kind(body, k + 1), "in") =>
            {
                break;
            }
            K::RParen | K::RBracket | K::RBrace => match open_of(body, k) {
                Some(o) => k = o,
                None => break,
            },
            K::Struct | K::Enum => return Group::Decl,
            K::Arrow
            | K::Fn
            | K::Impl
            | K::Trait
            | K::Mod
            | K::If
            | K::While
            | K::Match
            | K::Using => return Group::Other,
            K::Eq => assigned = true,
            // `let T { x } = ..`; in `if let y = x {` the `if` decides.
            K::Let if !assigned => return Group::Fields,
            K::For if before(body, k) == Some(&K::At) => break,
            // `for T { x } in ..`, `impl Tr for T {`.
            K::For if within || in_impl_header(body, k) => return Group::Other,
            K::For => return Group::Fields,
            K::Ident(w) => match w.as_str() {
                "in" => within = true,
                "union" => return Group::Decl,
                "catch" | "where" => return Group::Other,
                _ => {}
            },
            _ => {}
        }
    }
    Group::Fields
}

/// Whether `body[k]` sits in an `impl` header: `impl` comes before it
/// with no `{`, `}` or `;` between.
pub(crate) fn in_impl_header(body: &[Token], k: usize) -> bool {
    body[..k]
        .iter()
        .rev()
        .take_while(|t| !matches!(t.kind, K::LBrace | K::RBrace | K::Semi))
        .any(|t| t.kind == K::Impl)
}

impl Locals {
    /// The names bound by `let` / `for` / closure parameters written in
    /// the template itself (not those spliced in by `@..`), each with
    /// the token range it is in scope over.
    pub(crate) fn scan(body: &[Token]) -> Self {
        let mut locals = Self::default();
        for k in 0..body.len() {
            let prev_at = before(body, k) == Some(&K::At);
            match body[k].kind {
                K::Let if !prev_at => locals.scan_let(body, k),
                K::For if !prev_at => locals.scan_for(body, k),
                K::Fn => locals.scan_fn(body, k),
                // A closure's `|a, b: T|` (a `|` where an expression
                // starts).
                K::Pipe
                    if matches!(
                        before(body, k),
                        Some(
                            K::LParen
                                | K::Comma
                                | K::Eq
                                | K::LBrace
                                | K::Semi
                                | K::FatArrow
                                | K::Return
                        )
                    ) =>
                {
                    locals.scan_closure(body, k);
                }
                _ => {}
            }
        }
        locals
    }

    fn bind(&mut self, body: &[Token], k: usize, from: usize, to: usize) {
        if let K::Ident(n) = &body[k].kind
            && n != "mut"
            && n != "in"
            && n != "_"
        {
            self.bound.push(Local {
                name: n.clone(),
                from,
                to,
                fresh: true,
            });
            self.pos.insert(k);
        }
    }

    /// The names of a `let` / `for` pattern at `j`: one, or a tuple's.
    fn pattern(&mut self, body: &[Token], j: usize, from: usize, to: usize) {
        match kind(body, j) {
            // `let m::E::V(..)` / `let V { .. }`: a path binds nothing.
            Some(K::Ident(_))
                if matches!(
                    kind(body, j + 1),
                    Some(K::ColonColon | K::LParen | K::LBrace)
                ) => {}
            Some(K::Ident(_)) => self.bind(body, j, from, to),
            Some(K::LParen) => {
                let end = close_of(body, j).unwrap_or(j);
                for m in j + 1..end {
                    if matches!(kind(body, m + 1), Some(K::Comma | K::RParen))
                        && !matches!(body[m - 1].kind, K::At | K::Dot | K::ColonColon)
                    {
                        self.bind(body, m, from, to);
                    }
                }
            }
            _ => {}
        }
    }

    /// A `let` holds from its end (its initializer reads what the name
    /// was before) to the end of its block.
    fn scan_let(&mut self, body: &[Token], k: usize) {
        let in_head = matches!(before(body, k), Some(K::If | K::While | K::AmpAmp));
        let end = if in_head {
            next_at_top(body, k, &K::Eq).and_then(|eq| next_at_top(body, eq, &K::LBrace))
        } else {
            next_at_top(body, k, &K::Semi)
        };
        let j = k + 1 + usize::from(is_word(kind(body, k + 1), "mut"));
        self.pattern(body, j, end.unwrap_or(k), enclosing_close(body, k, true));
    }

    /// `for x in xs {`, over the loop's body. `impl Tr for Ty` binds
    /// nothing.
    fn scan_for(&mut self, body: &[Token], k: usize) {
        let j = k + 1 + usize::from(is_word(kind(body, k + 1), "mut"));
        let after = match kind(body, j) {
            Some(K::LParen) => close_of(body, j).map(|e| e + 1),
            _ => Some(j + 1),
        };
        let Some(after) = after.filter(|&a| is_word(kind(body, a), "in")) else {
            return;
        };
        let open = next_at_top(body, after, &K::LBrace);
        let (from, to) = open
            .and_then(|o| Some((o, close_of(body, o)?)))
            .unwrap_or_else(|| (k, enclosing_close(body, k, true)));
        self.pattern(body, j, from, to);
    }

    fn scan_closure(&mut self, body: &[Token], k: usize) {
        let mut params = Vec::new();
        let mut m = k + 1;
        let mut expect_name = true;
        while m < body.len() && body[m].kind != K::Pipe {
            match body[m].kind {
                K::Ident(_) if expect_name => {
                    params.push(m);
                    expect_name = false;
                }
                K::Comma => expect_name = true,
                _ => {}
            }
            m += 1;
        }
        // The closure body: a block, else up to the end of the group the
        // closure is written in.
        let to = match kind(body, m + 1) {
            Some(K::LBrace) => close_of(body, m + 1),
            _ => None,
        }
        .unwrap_or_else(|| enclosing_close(body, k, false));
        for p in params {
            self.bind(body, p, k, to);
        }
    }

    /// The parameters of `fn name(n: T) {`, over the whole function.
    fn scan_fn(&mut self, body: &[Token], k: usize) {
        // `fn(T) -> R` is a type.
        if kind(body, k + 1) == Some(&K::LParen) {
            return;
        }
        // `fn @concat(a, @b)(`: the first group is the name.
        let concat = kind(body, k + 1) == Some(&K::At) && is_word(kind(body, k + 2), "concat");
        let name_end = concat
            .then(|| close_of(body, k + 3))
            .flatten()
            .map_or(k + 1, |e| e + 1);
        let Some(open) = next_at_top(body, name_end, &K::LParen) else {
            return;
        };
        let Some(close) = close_of(body, open) else {
            return;
        };
        let to = next_at_top(body, close + 1, &K::LBrace)
            .filter(|b| next_at_top(body, close + 1, &K::Semi).is_none_or(|s| *b < s))
            .and_then(|b| close_of(body, b))
            .unwrap_or(close);
        for m in open + 1..close {
            if let K::Ident(n) = &body[m].kind
                && kind(body, m + 1) == Some(&K::Colon)
                && matches!(body[m - 1].kind, K::LParen | K::Comma | K::Ref)
                && enclosing_open(body, m) == Some(open)
            {
                self.bound.push(Local {
                    name: n.clone(),
                    from: k,
                    to,
                    fresh: false,
                });
            }
        }
    }

    /// What the identifier `body[k]` is.
    pub(crate) fn name(&self, body: &[Token], k: usize) -> Name {
        let K::Ident(n) = &body[k].kind else {
            return Name::Written;
        };
        if self.pos.contains(&k) {
            return Name::Local;
        }
        // The innermost binding in scope: the last to begin.
        let local = self
            .bound
            .iter()
            .filter(|b| b.name == *n && (b.from..=b.to).contains(&k))
            .max_by_key(|b| b.from);
        if !local.is_some_and(|b| b.fresh) {
            return Name::Written;
        }
        let (prev, next) = (before(body, k), kind(body, k + 1));
        // A member, a path's segment, `@name`, a type, a declared name,
        // `name!(..)`.
        let elsewhere = matches!(
            prev,
            Some(
                K::Dot
                    | K::QuestionDot
                    | K::ColonColon
                    | K::At
                    | K::As
                    | K::Arrow
                    | K::Fn
                    | K::Struct
                    | K::Enum
                    | K::Trait
                    | K::Impl
                    | K::Mod
                    | K::Use
                    | K::HashLBracket
            )
        ) || next == Some(&K::ColonColon)
            || next == Some(&K::Bang)
                && matches!(kind(body, k + 2), Some(K::LParen | K::LBracket | K::LBrace));
        if elsewhere {
            return Name::Written;
        }
        if !matches!(prev, Some(K::LBrace | K::LParen | K::Comma)) {
            return Name::Local;
        }
        let holds = enclosing_open(body, k).map_or(Group::Other, |o| group(body, o));
        match (holds, next) {
            // `S { x: 1 }`, `f(x: 1)`, `struct S { x: T; }`.
            (Group::Fields | Group::Args | Group::Decl, Some(K::Colon)) | (Group::Decl, _) => {
                Name::Written
            }
            (Group::Fields, Some(K::Comma | K::RBrace)) => Name::Shorthand,
            _ => Name::Local,
        }
    }
}

/// `t`, the identifier `name`, as the tokens it expands to: `rename`
/// gives a local its fresh name.
pub(crate) fn fresh(t: Token, name: Name, rename: fn(&str) -> String) -> Vec<Token> {
    let K::Ident(n) = &t.kind else {
        return vec![t];
    };
    let local = |t: &Token| Token {
        kind: K::Ident(rename(n)),
        ..t.clone()
    };
    match name {
        Name::Written => vec![t],
        Name::Local => vec![local(&t)],
        Name::Shorthand => {
            let colon = Token {
                kind: K::Colon,
                ..t.clone()
            };
            let value = local(&t);
            vec![t, colon, value]
        }
    }
}
