//! Selection ranges: from the name at a position out through its
//! expressions, statements, brackets and items to the whole buffer.

#[allow(clippy::wildcard_imports)]
use crate::*;

/// Every expression, statement, block and type the parser saw.
#[derive(Default)]
struct Spans(Vec<(usize, usize)>);

impl Spans {
    fn add(&mut self, s: Span) {
        if !s.is_dummy() && s.end > s.start {
            self.0.push((s.start as usize, s.end as usize));
        }
    }
}

impl AstVisitor for Spans {
    fn expr(&mut self, e: &Expr) {
        self.add(e.span);
    }
    fn stmt(&mut self, s: &nabic_ast::Stmt) {
        self.add(s.span);
        if let nabic_ast::StmtKind::Item(item) = &s.kind {
            walk_item(self, item);
        }
    }
    fn block(&mut self, b: &nabic_ast::Block) {
        self.add(b.span);
    }
    fn ty(&mut self, t: &nabic_ast::Ty) {
        self.add(t.span);
    }
}

/// LSP `SelectionRange`s of `text`, one per byte offset of `at`.
pub(crate) fn selection_ranges(text: &str, at: &[usize]) -> Vec<Json> {
    let (toks, _) = Lexer::new(text, "").lex_all();
    let program = nabic_parser::parse_program(&toks, "").0;
    let shape = Shape { text, toks };
    let mut spans = Spans::default();
    items(&shape, &program.items, &mut spans);
    program.stmts.iter().for_each(|s| walk_stmt(&mut spans, s));
    // Bracket pairs: inside, then with the brackets.
    let mut open: Vec<(usize, usize)> = Vec::new();
    for t in &shape.toks {
        match t.kind {
            K::LParen | K::LBracket | K::LBrace | K::HashLBracket | K::HashBangLBracket => {
                open.push((t.span.start as usize, t.span.end as usize));
            }
            K::RParen | K::RBracket | K::RBrace => {
                let Some((opener, after)) = open.pop() else {
                    continue;
                };
                let close = t.span.start as usize;
                let inner = &text[after..close];
                let lead = inner.len() - inner.trim_start().len();
                let trail = inner.len() - inner.trim_end().len();
                if after + lead < close - trail {
                    spans.0.push((after + lead, close - trail));
                }
                spans.0.push((opener, t.span.end as usize));
            }
            _ => {}
        }
    }
    // Tokens: a name, a literal, a string's inside. Punctuation is not
    // selected alone: a cursor between `f` and `(` means `f`.
    for t in &shape.toks {
        let (s, e) = (t.span.start as usize, t.span.end as usize);
        let word = text
            .get(s..e)
            .and_then(|w| w.chars().next())
            .is_some_and(|c| is_ident_char(c) || c == '"' || c == '\'');
        if word {
            spans.0.push((s, e));
        }
        if matches!(t.kind, K::StrLit(_)) && e >= s + 2 && text[s..].starts_with('"') {
            spans.0.push((s + 1, e - 1));
        }
    }
    spans.0.push((0, text.len()));
    spans.0.retain(|&(s, e)| e <= text.len() && s <= e);
    // Smallest first; of two as small, the later: the name a cursor
    // starts rather than the one it ends.
    spans
        .0
        .sort_unstable_by_key(|&(s, e)| (e - s, std::cmp::Reverse(s)));
    spans.0.dedup();
    at.iter().map(|&off| chain(text, &spans.0, off)).collect()
}

/// The items' extents, as written, and what they hold.
fn items(shape: &Shape<'_>, items: &[Item], spans: &mut Spans) {
    let extent = |spans: &mut Spans, s: Span| {
        if !s.is_dummy() {
            spans.0.push(shape.extent(s.start as usize));
        }
    };
    for item in items {
        match item {
            Item::Mod(m) => {
                extent(spans, m.span);
                self::items(shape, m.items.as_deref().unwrap_or(&[]), spans);
                continue;
            }
            Item::Impl(i) => {
                for ii in &i.items {
                    if let ImplItem::Method(f) = ii {
                        extent(spans, f.span);
                    }
                }
            }
            Item::Trait(t) => {
                for ti in &t.items {
                    if let TraitItem::Method(f) = ti {
                        extent(spans, f.span);
                    }
                }
            }
            _ => {}
        }
        extent(spans, item.span());
        walk_item(spans, item);
    }
}

/// The ranges of `spans` (sorted, smallest first) around `off`, each
/// inside the next, as nested `SelectionRange`s.
fn chain(text: &str, spans: &[(usize, usize)], off: usize) -> Json {
    let mut picked: Vec<(usize, usize)> = Vec::new();
    for &(s, e) in spans {
        if !(s..=e).contains(&off) {
            continue;
        }
        if picked
            .last()
            .is_none_or(|&(ps, pe)| s <= ps && e >= pe && e - s > pe - ps)
        {
            picked.push((s, e));
        }
    }
    let mut node = Json::Null;
    for (s, e) in picked.into_iter().rev() {
        let mut fields = vec![("range".to_owned(), range(text, s, e))];
        if node != Json::Null {
            fields.push(("parent".to_owned(), node));
        }
        node = Json::Obj(fields);
    }
    node
}
