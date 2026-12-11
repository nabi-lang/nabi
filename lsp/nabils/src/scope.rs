//! The buffer's locals and statement lists, for the refactors: each
//! binding, each read and write of one, and where an expression may
//! not be hoisted from.

use nabic_ast::{Expr, ExprKind, Item, Program, Stmt, StmtKind};
use nabic_diagnostic::Span;
use nabic_hir::walk::{AstVisitor, walk_item, walk_stmt};
use nabic_tools::cursor::balanced_close;

/// A `let name = init;`.
pub(crate) struct Let {
    /// The statement's span: its binding's declaring construct.
    pub(crate) span: Span,
    pub(crate) name: String,
    pub(crate) typed: bool,
    pub(crate) init: Span,
    /// No effects and nothing to compute twice: a literal, a path, a
    /// field of one.
    pub(crate) pure: bool,
    /// Needs no parentheses where an operand goes.
    pub(crate) atomic: bool,
}

/// One entry of a statement list: a statement, or the block's trailing
/// expression.
pub(crate) struct Entry {
    pub(crate) start: usize,
    /// The end of its last token.
    pub(crate) end: usize,
    /// A statement extract function may move: not a nested item or a
    /// trailing expression.
    pub(crate) plain: bool,
}

/// The statements of a block, or of the file's top level.
pub(crate) struct List {
    pub(crate) entries: Vec<Entry>,
    /// The parser made some of them (two share a start).
    pub(crate) made: bool,
}

#[derive(Default)]
pub(crate) struct Scopes {
    /// Every binding: name and declaring construct.
    pub(crate) binds: Vec<(String, Span)>,
    /// One-segment paths naming a local: the path and its binding.
    pub(crate) uses: Vec<(Span, usize)>,
    /// Assignment targets, whole.
    pub(crate) places: Vec<Span>,
    /// Assignment targets: the target's root and the local it writes.
    pub(crate) writes: Vec<(Span, usize)>,
    pub(crate) lets: Vec<Let>,
    pub(crate) lists: Vec<List>,
    /// Every expression.
    pub(crate) exprs: Vec<Span>,
    /// Code that runs other than once, in order, where its statement
    /// does: closure bodies, loop conditions and bodies, the right of
    /// `&&` / `||` / `??`, match guards and arm bodies, `else` branches.
    pub(crate) fences: Vec<Span>,
    /// `return`, `throw`, `break`, `continue`, `?`, `try`, `await`,
    /// `yield` and `self`: what a function cut out of a body changes.
    pub(crate) escapes: Vec<Span>,
    pub(crate) fstrings: Vec<Span>,
    /// `S { x }`: the `x` of a field written by its local's name.
    pub(crate) shorthands: Vec<Span>,
    scopes: Vec<Vec<usize>>,
    /// Roots of assignment targets not yet reached.
    targets: Vec<Span>,
    /// Each block's entries and the start of its span, listed once the
    /// text is at hand.
    blocks: Vec<(Vec<(usize, bool)>, usize)>,
}

/// `inner` lies within `outer`.
pub(crate) const fn within(inner: Span, outer: Span) -> bool {
    outer.start <= inner.start && inner.end <= outer.end
}

impl Scopes {
    /// The scope walk of `program`, whose text is `text`.
    pub(crate) fn of(program: &Program, text: &str) -> Self {
        let mut s = Self {
            scopes: vec![Vec::new()],
            ..Self::default()
        };
        s.items(&program.items);
        for st in &program.stmts {
            walk_stmt(&mut s, st);
        }
        let (toks, _) = nabic_lexer::Lexer::new(text, String::new()).lex_all();
        for (starts, open) in std::mem::take(&mut s.blocks) {
            // Up to the closing brace.
            let at = toks.partition_point(|t| (t.span.start as usize) < open);
            let close = toks
                .get(at)
                .filter(|t| t.kind == nabic_lexer::TokenKind::LBrace)
                .and_then(|_| balanced_close(&toks, at))
                .map(|c| toks[c].span.start as usize);
            let Some(close) = close else { continue };
            s.lists.push(list(text, &starts, |_| close));
        }
        // A top-level statement ends where the next item or statement
        // starts.
        let top: Vec<(usize, bool)> = program
            .stmts
            .iter()
            .map(|st| (st.span.start as usize, plain(st)))
            .collect();
        let mut bounds: Vec<usize> = program.tops.iter().map(|t| t.0 as usize).collect();
        bounds.push(text.len());
        bounds.sort_unstable();
        let next = |start: usize| {
            bounds
                .iter()
                .copied()
                .find(|b| *b > start)
                .unwrap_or(text.len())
        };
        s.lists.push(list(text, &top, next));
        s
    }

    fn items(&mut self, items: &[Item]) {
        for item in items {
            match item {
                Item::Mod(m) => self.items(m.items.as_deref().unwrap_or(&[])),
                item => walk_item(self, item),
            }
        }
    }

    /// The local a one-segment `name` names here.
    fn resolve(&self, name: &str) -> Option<usize> {
        self.scopes
            .iter()
            .rev()
            .flat_map(|s| s.iter().rev())
            .copied()
            .find(|&b| self.binds[b].0 == name)
    }

    /// The uses of binding `b`.
    pub(crate) fn uses_of(&self, b: usize) -> impl Iterator<Item = Span> + '_ {
        self.uses.iter().filter(move |u| u.1 == b).map(|u| u.0)
    }

    /// The binding a `let` at `span` declares.
    pub(crate) fn bind_of(&self, span: Span) -> Option<usize> {
        self.binds.iter().position(|b| b.1 == span)
    }

    pub(crate) fn written(&self, b: usize) -> bool {
        self.writes.iter().any(|w| w.1 == b)
    }

    /// A fence holds `inner` and starts after `from`.
    pub(crate) fn fenced(&self, inner: Span, from: usize) -> bool {
        self.fences
            .iter()
            .any(|f| within(inner, *f) && f.start as usize > from)
    }
}

/// The entries at `starts` (`true`: plain), each ending at its last
/// token before the next one or `bound(start)`.
fn list(text: &str, starts: &[(usize, bool)], bound: impl Fn(usize) -> usize) -> List {
    let mut made = false;
    let mut entries = Vec::new();
    for (i, &(start, plain)) in starts.iter().enumerate() {
        let next = starts.get(i + 1).map_or_else(|| bound(start), |n| n.0);
        made |= next <= start;
        entries.push(Entry {
            start,
            end: code_end(text, start, next.max(start)),
            plain,
        });
    }
    List { entries, made }
}

/// The end of the code in `text[start..bound]`: before trailing blanks
/// and comments.
pub(crate) fn code_end(text: &str, start: usize, bound: usize) -> usize {
    let bound = bound.min(text.len());
    let Some(piece) = text.get(start..bound) else {
        return start;
    };
    let (toks, _) = nabic_lexer::Lexer::new(piece, String::new()).lex_all();
    toks.iter()
        .filter(|t| t.kind != nabic_lexer::TokenKind::Eof)
        .map(|t| start + t.span.end as usize)
        .max()
        .unwrap_or(start)
        .min(bound)
}

/// A statement extract function may move: not a nested item.
const fn plain(s: &Stmt) -> bool {
    !matches!(
        s.kind,
        StmtKind::Item(_) | StmtKind::Trailing(_) | StmtKind::LetStruct { .. }
    )
}

/// No effects, nothing allocated: a literal, a path, a field of one.
fn pure(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Literal(_) | ExprKind::Path(_) | ExprKind::SelfLower => true,
        ExprKind::Field(t, _) | ExprKind::TupleField(t, _) => pure(t),
        ExprKind::OpPrefix { op, operand } => {
            op == "-" && matches!(operand.kind, ExprKind::Literal(_))
        }
        _ => false,
    }
}

/// Binds tighter than any operator.
const fn atomic(e: &Expr) -> bool {
    matches!(
        e.kind,
        ExprKind::Literal(_)
            | ExprKind::Path(_)
            | ExprKind::SelfLower
            | ExprKind::Tuple(_)
            | ExprKind::List(_)
            | ExprKind::Dict(_)
            | ExprKind::Set(_)
            | ExprKind::Block(_)
            | ExprKind::Field(..)
            | ExprKind::TupleField(..)
            | ExprKind::MethodCall { .. }
            | ExprKind::Call { .. }
            | ExprKind::Index(..)
            | ExprKind::StructInit { .. }
            | ExprKind::FString(_)
    )
}

/// The local an assignment to `e` writes: `x`, `x.f`, `x[i]`.
fn root(e: &Expr) -> Option<Span> {
    match &e.kind {
        ExprKind::Path(p) if p.segments.len() == 1 => Some(e.span),
        ExprKind::Field(t, _) | ExprKind::TupleField(t, _) | ExprKind::Index(t, _) => root(t),
        _ => None,
    }
}

impl AstVisitor for Scopes {
    fn stmt(&mut self, s: &Stmt) {
        match &s.kind {
            StmtKind::Let { name, ty, init } => self.lets.push(Let {
                span: s.span,
                name: name.clone(),
                typed: ty.is_some(),
                init: init.span,
                pure: pure(init),
                atomic: atomic(init),
            }),
            StmtKind::Assign(target, _) | StmtKind::CompoundAssign { target, .. } => {
                self.places.push(target.span);
                self.targets.extend(root(target));
            }
            StmtKind::Return(_)
            | StmtKind::Throw(_)
            | StmtKind::Break { .. }
            | StmtKind::Continue { .. } => self.escapes.push(s.span),
            _ => {}
        }
    }

    fn block(&mut self, b: &nabic_ast::Block) {
        let mut starts: Vec<(usize, bool)> = b
            .stmts
            .iter()
            .map(|st| (st.span.start as usize, plain(st)))
            .collect();
        if let Some(t) = &b.trailing {
            starts.push((t.span.start as usize, false));
        }
        self.blocks.push((starts, b.span.start as usize));
    }

    fn expr(&mut self, e: &Expr) {
        self.exprs.push(e.span);
        match &e.kind {
            ExprKind::Path(p) if p.segments.len() == 1 => {
                if let Some(b) = self.resolve(&p.segments[0].name) {
                    self.uses.push((e.span, b));
                    if let Some(i) = self.targets.iter().position(|t| *t == e.span) {
                        self.targets.swap_remove(i);
                        self.writes.push((e.span, b));
                    }
                }
            }
            ExprKind::Closure { body, .. } => self.fences.push(body.span),
            ExprKind::While { cond, body, .. } => {
                self.fences.push(cond.span);
                self.fences.push(body.span);
            }
            ExprKind::Loop { body, .. } | ExprKind::For { body, .. } => {
                self.fences.push(body.span);
            }
            ExprKind::OpInfix { op, rhs, .. } if op == "&&" || op == "||" => {
                self.fences.push(rhs.span);
            }
            ExprKind::NullishCoalesce(_, rhs) => self.fences.push(rhs.span),
            ExprKind::QuestionDot(..) => self.fences.push(e.span),
            ExprKind::If {
                else_branch: Some(eb),
                ..
            } => self.fences.push(eb.span),
            ExprKind::Match { arms, .. } => {
                for a in arms {
                    self.fences.extend(a.guard.as_ref().map(|g| g.span));
                    self.fences.push(a.body.span);
                }
            }
            ExprKind::Try { .. }
            | ExprKind::TryQ(_)
            | ExprKind::Await(_)
            | ExprKind::Yield(_)
            | ExprKind::SelfLower
            | ExprKind::SelfUpper => self.escapes.push(e.span),
            ExprKind::FString(_) => self.fstrings.push(e.span),
            ExprKind::StructInit { fields, .. } => {
                for (name, value) in fields {
                    if let ExprKind::Path(p) = &value.kind
                        && p.segments.len() == 1
                        && p.segments[0].name == *name
                    {
                        self.shorthands.push(value.span);
                    }
                }
            }
            _ => {}
        }
    }

    fn bind_at(&mut self, name: &str, at: Span) {
        self.binds.push((name.to_owned(), at));
        let b = self.binds.len() - 1;
        if let Some(s) = self.scopes.last_mut() {
            s.push(b);
        }
    }

    fn push_scope(&mut self) {
        self.scopes.push(Vec::new());
    }

    fn pop_scope(&mut self) {
        self.scopes.pop();
    }
}
