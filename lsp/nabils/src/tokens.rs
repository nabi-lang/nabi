//! Semantic tokens.
//!
//! Names are classified from the buffer alone: its items, the locals its
//! scopes resolve and the shape around each name. What the static
//! grammar cannot know is lit up too: macro calls, user-defined literal
//! suffixes, keywords, operators, derives and attributes.

use crate::lines::{Lines, utf16_len};
#[allow(clippy::wildcard_imports)]
use crate::*;
use nabic_ast::{EnumVariantKind, StmtKind, StructKind};
use nabic_core::HashSet;

/// The legend's token types; a token's type is its index.
pub(crate) const TOKEN_TYPES: [&str; 16] = [
    "macro",
    "decorator",
    "keyword",
    "operator",
    "namespace",
    "type",
    "struct",
    "enum",
    "interface",
    "typeParameter",
    "parameter",
    "variable",
    "property",
    "enumMember",
    "function",
    "method",
];

/// The legend's token modifiers; a token's modifiers are a bit set.
pub(crate) const TOKEN_MODIFIERS: [&str; 5] =
    ["declaration", "readonly", "static", "async", "modification"];

const MACRO: u32 = 0;
const DECORATOR: u32 = 1;
const KEYWORD: u32 = 2;
const OPERATOR: u32 = 3;
const NAMESPACE: u32 = 4;
const TYPE: u32 = 5;
const STRUCT: u32 = 6;
const ENUM: u32 = 7;
const INTERFACE: u32 = 8;
const TYPE_PARAM: u32 = 9;
const PARAMETER: u32 = 10;
const VARIABLE: u32 = 11;
const PROPERTY: u32 = 12;
const ENUM_MEMBER: u32 = 13;
const FUNCTION: u32 = 14;
const METHOD: u32 = 15;

pub(crate) const DECLARATION: u32 = 1;
const READONLY: u32 = 2;
const STATIC: u32 = 4;
const ASYNC: u32 = 8;
pub(crate) const MODIFICATION: u32 = 16;

/// A classified name: byte offset, byte length, type and modifiers.
pub(crate) type Sem = (usize, usize, u32, u32);

/// The tokens of `sems` (sorted, from `classify`) that overlap bytes
/// `start..end`.
pub(crate) fn in_range(sems: &[Sem], start: usize, end: usize) -> Vec<Sem> {
    sems.iter()
        .copied()
        .filter(|&(o, l, _, _)| o < end && o + l > start)
        .collect()
}

/// `sems` delta-encoded, relative to the start of the buffer.
pub(crate) fn encode(text: &str, sems: &[Sem]) -> Vec<u32> {
    let lines = Lines::new(text);
    let mut data = Vec::with_capacity(sems.len() * 5);
    let (mut pl, mut pc) = (0u32, 0u32);
    for &(off, len, ty, mods) in sems {
        let (l, c) = lines.line_col(off);
        let (dl, dc) = (l - pl, if l == pl { c - pc } else { c });
        let len16 = text.get(off..off + len).map_or(0, utf16_len);
        data.extend([dl, dc, len16, ty, mods]);
        (pl, pc) = (l, c);
    }
    data
}

/// The one edit that turns `old` into `new`, both encoded tokens: its
/// start, how many integers it deletes and what it inserts. It starts
/// and ends on whole tokens.
pub(crate) fn token_edit(old: &[u32], new: &[u32]) -> (usize, usize, Vec<u32>) {
    let pre = old.iter().zip(new).take_while(|(a, b)| a == b).count() / 5 * 5;
    let room = old.len().min(new.len()) - pre;
    let suf = old
        .iter()
        .rev()
        .zip(new.iter().rev())
        .take(room)
        .take_while(|(a, b)| a == b)
        .count()
        / 5
        * 5;
    (
        pre,
        old.len() - suf - pre,
        new[pre..new.len() - suf].to_vec(),
    )
}

/// Every classified name of `text`, sorted, one per name.
pub(crate) fn classify(text: &str, ops: &[String]) -> Vec<Sem> {
    let (raw, _) = Lexer::new(text, "").with_ext_ops(ops.to_vec()).lex_all();
    // This buffer's own `#[infix/prefix/postfix("X")]`, as edited, valid
    // or not: re-lex with them so their uses tokenize as operators.
    let mut all: Vec<String> = raw
        .windows(4)
        .filter_map(|w| {
            let (
                TokenKind::HashLBracket,
                TokenKind::Ident(a),
                TokenKind::LParen,
                TokenKind::StrLit(s),
            ) = (&w[0].kind, &w[1].kind, &w[2].kind, &w[3].kind)
            else {
                return None;
            };
            let s = nabic_lexer::escape::unescape(s, nabic_lexer::escape::EscapeMode::Str).ok()?;
            matches!(a.as_str(), "infix" | "prefix" | "postfix").then_some(s)
        })
        .collect();
    all.extend(ops.iter().cloned());
    let (toks, _) = Lexer::new(text, "").with_ext_ops(all).lex_all();
    let program = nabic_parser::parse_program(&toks, "").0;
    // User-defined literal suffixes registered in this file by
    // `#[literal(number "x")]` - only these are highlighted, so
    // `5kg` lights up when the user defined `kg`, not for any stray suffix.
    let suffixes: HashSet<String> = nabic_parser::collect_literals(&toks, "")
        .iter()
        .filter_map(|d| match d.tokens.as_slice() {
            [a, b] if matches!(&a.kind, TokenKind::Ident(n) if n == "number") => match &b.kind {
                TokenKind::StrLit(s) => Some(s.clone()),
                _ => None,
            },
            _ => None,
        })
        .collect();
    // User-defined keywords (#[keyword]) and derives / attributes (meta
    // blocks); the macro / operator / literal forms are recognised from the
    // token stream directly.
    let keywords: HashSet<String> = nabic_parser::collect_keywords(&program.items, "")
        .into_iter()
        .map(|k| k.name)
        .collect();
    let metas = nabic_parser::collect_meta_blocks(&toks, "");
    let is_kind =
        |want: nabic_parser::MetaKind, n: &str| metas.iter().any(|d| d.kind == want && d.name == n);
    let mut names = Names::new(&toks);
    for item in &program.items {
        names.item(item, false);
    }
    program.stmts.iter().for_each(|s| walk_stmt(&mut names, s));
    names.merge_types();
    let kind = |i: usize| toks.get(i).map(|t| &t.kind);
    let mut spans: Vec<Sem> = Vec::new();
    let span =
        |t: &nabic_lexer::Token| (t.span.start as usize, (t.span.end - t.span.start) as usize);
    // Past the `]` of the attribute being read: its names are its own.
    let mut attr_end = 0;
    for (i, t) in toks.iter().enumerate() {
        match &t.kind {
            // A macro call `name!( .. )`.
            TokenKind::Ident(_)
                if kind(i + 1) == Some(&TokenKind::Bang)
                    && matches!(
                        kind(i + 2),
                        Some(TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace)
                    ) =>
            {
                let start = t.span.start as usize;
                let end = toks[i + 1].span.end as usize; // through the `!`
                spans.push((start, end - start, MACRO, 0));
            }
            // A user-defined keyword (#[keyword(..)]).
            TokenKind::Ident(n) if !t.raw && keywords.contains(n) => {
                let (o, l) = span(t);
                spans.push((o, l, KEYWORD, 0));
            }
            TokenKind::Ident(n) if i >= attr_end => {
                if let Some((ty, mods)) = names.class(&toks, i, n) {
                    let (o, l) = span(t);
                    spans.push((o, l, ty, mods));
                }
            }
            // A user-defined literal suffix (#[literal(number "x")]).
            TokenKind::IntLit(s) | TokenKind::FloatLit(s) => {
                if let Some(sfx) = nabic_parser::user_suffix(s)
                    && suffixes.contains(sfx)
                {
                    let end = t.span.end as usize;
                    spans.push((end - sfx.len(), sfx.len(), DECORATOR, 0));
                }
            }
            // A user-defined operator (#[infix] / #[prefix] / #[postfix]):
            // an extension operator token is user-defined by construction.
            TokenKind::ExtOp(_) => {
                let (o, l) = span(t);
                spans.push((o, l, OPERATOR, 0));
            }
            // `#[derive(X, ..)]` / `#[attr]`: light up user-defined names.
            TokenKind::HashLBracket | TokenKind::HashBangLBracket => {
                if let Some(close) = balanced_close(&toks, i) {
                    attr_end = attr_end.max(close);
                    if let Some(TokenKind::Ident(n)) = kind(i + 1)
                        && is_kind(nabic_parser::MetaKind::Attribute, n)
                    {
                        let (o, l) = span(&toks[i + 1]);
                        spans.push((o, l, DECORATOR, 0));
                    }
                    for x in &toks[i + 1..close] {
                        if let TokenKind::Ident(n) = &x.kind
                            && is_kind(nabic_parser::MetaKind::Derive, n)
                        {
                            let (o, l) = span(x);
                            spans.push((o, l, DECORATOR, 0));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    spans.sort_by_key(|s| s.0);
    spans.dedup_by_key(|s| s.0);
    spans
}

/// What the buffer declares and what its locals resolve to.
struct Names<'t> {
    toks: &'t [nabic_lexer::Token],
    /// Type and modifiers by the offset of a declaring name.
    decls: HashMap<usize, (u32, u32)>,
    /// Type and modifiers of a local's use, by the offset of its path.
    uses: HashMap<usize, (u32, u32)>,
    /// What each item name the buffer declares is.
    kinds: HashMap<String, (u32, u32)>,
    methods: HashSet<String>,
    fields: HashSet<String>,
    /// The declaring spans of parameters, closures' included.
    params: HashSet<(u32, u32)>,
    /// Paths assigned to, by offset.
    assigned: HashSet<usize>,
    /// The bytes of every type written; after `merge_types`, sorted
    /// and disjoint.
    types: Vec<(usize, usize)>,
    /// The locals in scope: name, type of binding.
    scopes: Vec<Vec<(String, u32)>>,
}

impl<'t> Names<'t> {
    fn new(toks: &'t [nabic_lexer::Token]) -> Self {
        Self {
            toks,
            decls: HashMap::default(),
            uses: HashMap::default(),
            kinds: HashMap::default(),
            methods: HashSet::default(),
            fields: HashSet::default(),
            params: HashSet::default(),
            assigned: HashSet::default(),
            types: Vec::new(),
            scopes: vec![Vec::new()],
        }
    }

    /// The first identifier `name` at or after byte `from`.
    fn name_at(&self, name: &str, from: u32) -> Option<usize> {
        let first = self.toks.partition_point(|t| t.span.start < from);
        self.toks[first..]
            .iter()
            .find(|t| matches!(&t.kind, TokenKind::Ident(n) if n == name))
            .map(|t| t.span.start as usize)
    }

    /// Declare `name`, found from byte `from`, as `ty` with `mods`.
    fn declare(&mut self, name: &str, from: Span, ty: u32, mods: u32) {
        if from.is_dummy() {
            return;
        }
        if let Some(at) = self.name_at(name, from.start) {
            self.decls.entry(at).or_insert((ty, mods | DECLARATION));
        }
    }

    fn generics(&mut self, g: &nabic_ast::Generics) {
        for p in &g.params {
            let (nabic_ast::GenericParam::Type { name, .. }
            | nabic_ast::GenericParam::Const { name, .. }) = p;
            self.kinds.entry(name.clone()).or_insert((TYPE_PARAM, 0));
        }
    }

    fn fn_def(&mut self, f: &nabic_ast::FnDef, method: bool) {
        let ty = if method { METHOD } else { FUNCTION };
        let mods = if f.is_async { ASYNC } else { 0 };
        self.declare(&f.name, f.span, ty, mods);
        if method {
            self.methods.insert(f.name.clone());
        } else {
            self.kinds.insert(f.name.clone(), (ty, mods));
        }
        self.generics(&f.generics);
        for p in &f.params {
            self.params.insert((p.span.start, p.span.end));
        }
    }

    fn field(&mut self, f: &nabic_ast::NamedField) {
        self.declare(&f.name, f.span, PROPERTY, 0);
        self.fields.insert(f.name.clone());
    }

    /// Declare `item` (`method`: a fn of an impl or trait) and walk it
    /// in a scope of its own.
    fn item(&mut self, item: &Item, method: bool) {
        let kind = |s: &mut Self, name: &str, span: Span, ty: u32, mods: u32| {
            s.declare(name, span, ty, mods);
            s.kinds.insert(name.to_owned(), (ty, mods));
        };
        match item {
            Item::Fn(f) => self.fn_def(f, method),
            Item::Struct(s) => {
                kind(self, &s.name, s.span, STRUCT, 0);
                self.generics(&s.generics);
                if let StructKind::Named(fields) = &s.kind {
                    for f in fields {
                        self.field(f);
                    }
                }
            }
            Item::Union(u) => {
                kind(self, &u.name, u.span, STRUCT, 0);
                self.generics(&u.generics);
                u.fields.iter().for_each(|f| self.field(f));
            }
            Item::Enum(e) => {
                kind(self, &e.name, e.span, ENUM, 0);
                self.generics(&e.generics);
                for v in &e.variants {
                    kind(self, &v.name, v.span, ENUM_MEMBER, 0);
                    if let EnumVariantKind::Named(fields) = &v.kind {
                        for f in fields {
                            self.field(f);
                        }
                    }
                }
            }
            Item::Trait(t) => {
                kind(self, &t.name, t.span, INTERFACE, 0);
                self.generics(&t.generics);
                for ti in &t.items {
                    match ti {
                        TraitItem::Method(f) => self.fn_def(f, true),
                        TraitItem::AssocType { name, .. } => {
                            self.kinds.entry(name.clone()).or_insert((TYPE, 0));
                        }
                        TraitItem::Const { .. } => {}
                    }
                }
            }
            Item::Impl(i) => {
                self.generics(&i.generics);
                for ii in &i.items {
                    match ii {
                        ImplItem::Method(f) => self.fn_def(f, true),
                        ImplItem::Const(c) => self.declare(&c.name, c.span, VARIABLE, READONLY),
                        ImplItem::AssocType { .. } => {}
                    }
                }
            }
            Item::Const(c) => kind(self, &c.name, c.span, VARIABLE, READONLY),
            Item::Static(s) => {
                let ro = if s.is_mut { 0 } else { READONLY };
                kind(self, &s.name, s.span, VARIABLE, STATIC | ro);
            }
            Item::TypeAlias(t) => {
                kind(self, &t.name, t.span, TYPE, 0);
                self.generics(&t.generics);
            }
            Item::Mod(m) => {
                kind(self, &m.name, m.span, NAMESPACE, 0);
                for i in m.items.iter().flatten() {
                    self.item(i, false);
                }
                return;
            }
            Item::Extern(b) => {
                for ei in &b.items {
                    match ei {
                        nabic_ast::ExternItem::Fn(f) => self.fn_def(f, false),
                        nabic_ast::ExternItem::Static(s) => {
                            kind(self, &s.name, s.span, VARIABLE, STATIC);
                        }
                    }
                }
            }
            Item::Use(_) => return,
        }
        // An item sees no locals around it.
        let outer = std::mem::replace(&mut self.scopes, vec![Vec::new()]);
        walk_item(self, item);
        self.scopes = outer;
    }

    /// Sort and join the type ranges, for lookup by offset.
    fn merge_types(&mut self) {
        self.types.sort_unstable();
        let mut out: Vec<(usize, usize)> = Vec::with_capacity(self.types.len());
        for &(s, e) in &self.types {
            match out.last_mut() {
                Some(last) if s <= last.1 => last.1 = last.1.max(e),
                _ => out.push((s, e)),
            }
        }
        self.types = out;
    }

    /// The type and modifiers of identifier `n`, token `i`.
    fn class(&self, toks: &[nabic_lexer::Token], i: usize, n: &str) -> Option<(u32, u32)> {
        let at = toks[i].span.start as usize;
        if let Some(&c) = self.decls.get(&at).or_else(|| self.uses.get(&at)) {
            return Some(c);
        }
        let kind = |j: usize| toks.get(j).map(|t| &t.kind);
        let prev = i.checked_sub(1).and_then(kind);
        let next = kind(i + 1);
        if matches!(prev, Some(K::Dot | K::QuestionDot)) {
            return Some(if next == Some(&K::LParen) {
                (METHOD, 0)
            } else {
                (PROPERTY, 0)
            });
        }
        // `P { x: 1 }`: a field the buffer declares.
        if next == Some(&K::Colon)
            && matches!(prev, Some(K::LBrace | K::Comma))
            && self.fields.contains(n)
        {
            return Some((PROPERTY, 0));
        }
        if prev == Some(&K::ColonColon) && self.methods.contains(n) && !self.kinds.contains_key(n) {
            return Some((METHOD, 0));
        }
        if let Some(&(ty, mods)) = self.kinds.get(n) {
            return Some((ty, mods & !DECLARATION));
        }
        let upper = n.starts_with(|c: char| c.is_uppercase());
        if next == Some(&K::ColonColon) {
            return Some(if upper { (TYPE, 0) } else { (NAMESPACE, 0) });
        }
        let i = self.types.partition_point(|t| t.1 <= at);
        if self.types.get(i).is_some_and(|t| t.0 <= at) {
            return Some((TYPE, 0));
        }
        (next == Some(&K::LParen) && !upper).then_some((FUNCTION, 0))
    }
}

impl AstVisitor for Names<'_> {
    fn expr(&mut self, e: &Expr) {
        match &e.kind {
            ExprKind::Path(p) => {
                let [seg] = p.segments.as_slice() else {
                    return;
                };
                let hit = self
                    .scopes
                    .iter()
                    .rev()
                    .flat_map(|s| s.iter().rev())
                    .find(|(n, _)| *n == seg.name);
                if let Some(&(_, ty)) = hit {
                    let at = e.span.start as usize;
                    let mods = if self.assigned.contains(&at) {
                        MODIFICATION
                    } else {
                        0
                    };
                    self.uses.insert(at, (ty, mods));
                }
            }
            ExprKind::Closure { params, .. } => {
                for p in params {
                    self.params.insert((p.span.start, p.span.end));
                }
            }
            _ => {}
        }
    }
    fn stmt(&mut self, s: &nabic_ast::Stmt) {
        match &s.kind {
            StmtKind::Assign(target, _) | StmtKind::CompoundAssign { target, .. } => {
                self.assigned.insert(target.span.start as usize);
            }
            // Nested items: declared, and walked on their own.
            StmtKind::Item(item) => self.item(item, false),
            _ => {}
        }
    }
    fn ty(&mut self, t: &nabic_ast::Ty) {
        if !t.span.is_dummy() {
            self.types
                .push((t.span.start as usize, t.span.end as usize));
        }
    }
    fn bind_at(&mut self, name: &str, at: Span) {
        let ty = if self.params.contains(&(at.start, at.end)) {
            PARAMETER
        } else {
            VARIABLE
        };
        self.declare(name, at, ty, 0);
        if let Some(s) = self.scopes.last_mut() {
            s.push((name.to_owned(), ty));
        }
    }
    fn push_scope(&mut self) {
        self.scopes.push(Vec::new());
    }
    fn pop_scope(&mut self) {
        self.scopes.pop();
    }
}
