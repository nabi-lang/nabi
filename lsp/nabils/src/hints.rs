//! Inlay hints: the types of unannotated `let`s and closure parameters,
//! and parameter names at literal call arguments.
//!
//! The buffer's AST says what is written (no annotation, a literal
//! argument); the check's HIR, matched by span, gives the types and the
//! callees.

#[allow(clippy::wildcard_imports)]
use crate::*;

use nabic_ast::{CallArg, Literal, Stmt, StmtKind};
use nabic_hir::{HirBlock, HirStmt, HirTy};

/// A hint: byte offset, label and LSP kind (1 type, 2 parameter).
pub(crate) type Hint = (usize, String, u32);

/// A label longer than this drops its type arguments.
const SHORT: usize = 32;

/// What the buffer writes that a hint may follow.
#[derive(Default)]
struct Written {
    /// `let name = init`: the end of `name` and the start of `init`.
    lets: Vec<(usize, usize)>,
    /// A closure's start and its unannotated parameters: the name and
    /// its end.
    closures: Vec<(usize, Vec<(String, usize)>)>,
    /// Literal positional arguments of calls, by span.
    literals: Vec<(usize, usize)>,
}

struct Scan<'t> {
    text: &'t str,
    out: Written,
}

impl Scan<'_> {
    fn name_end(&self, from: usize, name: &str) -> Option<usize> {
        name_range(self.text, from, name).map(|(_, e)| e)
    }
}

impl AstVisitor for Scan<'_> {
    fn stmt(&mut self, s: &Stmt) {
        if let StmtKind::Let {
            name,
            ty: None,
            init,
        } = &s.kind
        {
            let start = s.span.start as usize;
            if let Some(end) = self
                .name_end(start, name)
                .filter(|e| *e <= init.span.start as usize)
            {
                self.out.lets.push((end, init.span.start as usize));
            }
        }
    }

    fn expr(&mut self, e: &Expr) {
        match &e.kind {
            ExprKind::Closure { params, .. } => {
                let open: Vec<(String, usize)> = params
                    .iter()
                    .filter(|p| p.ty.is_none() && !p.span.is_dummy())
                    .filter_map(|p| {
                        Some((
                            p.name.clone(),
                            self.name_end(p.span.start as usize, &p.name)?,
                        ))
                    })
                    .collect();
                if !open.is_empty() {
                    self.out.closures.push((e.span.start as usize, open));
                }
            }
            ExprKind::Call { args, .. } | ExprKind::MethodCall { args, .. } => {
                for a in args {
                    if let CallArg::Positional(x) = a {
                        if is_literal(x) {
                            self.out
                                .literals
                                .push((x.span.start as usize, x.span.end as usize));
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

/// A literal, or a negated one.
fn is_literal(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Literal(l) => !matches!(l, Literal::None),
        ExprKind::OpPrefix { op, operand } => op == "-" && is_literal(operand),
        _ => false,
    }
}

/// The hints of buffer `key`, whose text in `a` is `text`.
pub(crate) fn inlay_hints(a: &Analysis, key: &str, text: &str) -> Vec<Hint> {
    let Some(hir) = a.hir.as_ref() else {
        return Vec::new();
    };
    let program = parse_doc(text, key);
    let mut scan = Scan {
        text,
        out: Written::default(),
    };
    for item in &program.items {
        walk_item(&mut scan, item);
    }
    program.stmts.iter().for_each(|s| walk_stmt(&mut scan, s));
    let written = scan.out;
    let here = |s: Span| !s.is_dummy() && a.file(s).is_some_and(|(p, _)| p == key);
    // Each offset's labels: a generic body is checked once per instance,
    // and instances that disagree get no hint.
    let mut found: Vec<Hint> = Vec::new();
    for f in &hir.functions {
        // A closure's body is lifted into a function at its span.
        let lifted = here(f.span)
            .then(|| {
                written
                    .closures
                    .iter()
                    .find(|(s, _)| *s == f.span.start as usize)
            })
            .flatten();
        for (name, end) in lifted.map(|(_, open)| open.as_slice()).unwrap_or_default() {
            if let Some(p) = f.params.iter().find(|p| p.name == *name) {
                found.push((*end, ty_label(a, hir, &p.ty), 1));
            }
        }
        let Some(body) = &f.body else { continue };
        let mut lets = |b: &HirBlock| {
            for s in &b.stmts {
                let HirStmt::Let { local, init } = s else {
                    continue;
                };
                if !here(init.span) {
                    continue;
                }
                let at = init.span.start as usize;
                let Some(&(end, _)) = written.lets.iter().find(|(_, i)| *i == at) else {
                    continue;
                };
                if let Some(l) = f.locals.iter().find(|l| l.id == *local) {
                    found.push((end, ty_label(a, hir, &l.ty), 1));
                }
            }
        };
        lets(body);
        nabic_hir::each_block(body, &mut |e| match &e.kind {
            HirExprKind::Block(b)
            | HirExprKind::While { body: b, .. }
            | HirExprKind::Loop { body: b, .. }
            | HirExprKind::If { then_block: b, .. } => lets(b),
            _ => {}
        });
        nabic_hir::each_block(body, &mut |e| {
            if !here(e.span) {
                return;
            }
            if let HirExprKind::Call { callee, args } = &e.kind {
                let Some(g) = hir.functions.iter().find(|g| g.id == *callee) else {
                    return;
                };
                if g.params.len() != args.len() {
                    return;
                }
                for (p, x) in g.params.iter().zip(args) {
                    let span = (x.span.start as usize, x.span.end as usize);
                    if p.name == "self"
                        || p.name.is_empty()
                        || p.name.starts_with('_')
                        || !written.literals.contains(&span)
                    {
                        continue;
                    }
                    found.push((span.0, format!("{}:", p.name), 2));
                }
            }
        });
    }
    found.sort();
    found.dedup();
    found
        .chunk_by(|x, y| x.0 == y.0 && x.2 == y.2)
        .filter_map(|same| match same {
            [one] if !one.1.contains("{unknown}") && one.1 != ": _" => Some(one.clone()),
            _ => None,
        })
        .collect()
}

/// `: T` as hover shows `T`, its type arguments dropped when long.
fn ty_label(a: &Analysis, hir: &nabic_hir::HirModule, t: &HirTy) -> String {
    let full = a.shown_ty(hir, t);
    if full.len() <= SHORT {
        return format!(": {full}");
    }
    // `Dict<String, List<i32>>` -> `Dict<..>`, at every top-level `<`.
    let mut out = String::new();
    let mut depth = 0u32;
    for c in full.chars() {
        match c {
            '<' => {
                if depth == 0 {
                    out.push_str("<..");
                }
                depth += 1;
            }
            '>' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    out.push('>');
                }
            }
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    format!(": {out}")
}

/// The LSP `InlayHint` of `h` in `text`.
pub(crate) fn hint_json(text: &str, h: &Hint) -> Json {
    let (at, label, kind) = h;
    let pad = if *kind == 2 {
        ("paddingRight", Json::Bool(true))
    } else {
        ("paddingLeft", Json::Bool(false))
    };
    Json::obj([
        ("position", nabils_protocol::position(text, *at)),
        ("label", Json::str(label.as_str())),
        ("kind", Json::num(*kind)),
        pad,
    ])
}

impl<W: Write> Server<W> {
    /// `textDocument/inlayHint`: the hints of the buffer's last check
    /// that type-checked, those in `at` (a range) and not edited since.
    pub(crate) fn inlay_hints(&self, uri: &str, at: &Json) -> Json {
        let Some(doc) = self.docs.get(uri) else {
            return Json::Null;
        };
        let Some(a) = doc.good.as_ref() else {
            return Json::Arr(Vec::new());
        };
        let text = doc.text.as_str();
        let key = uri_path(uri).display().to_string();
        let old = a.text_of(&key).unwrap_or(text);
        let delta = (old != text).then(|| Delta::new(old, text));
        let pos = |p: &Json| {
            offset(
                text,
                p.get("line").as_u32().unwrap_or(0),
                p.get("character").as_u32().unwrap_or(0),
            )
        };
        let (from, to) = match at {
            Json::Null => (0, text.len()),
            r => (pos(r.get("start")), pos(r.get("end"))),
        };
        let hints = inlay_hints(a, &key, old)
            .into_iter()
            .filter_map(|(off, label, kind)| {
                let off = match &delta {
                    Some(d) => d.to_new(off)?,
                    None => off,
                };
                (from <= off && off <= to).then(|| hint_json(text, &(off, label, kind)))
            })
            .collect();
        Json::Arr(hints)
    }
}
