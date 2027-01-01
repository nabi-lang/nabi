//! The AST. Operators are kept as their lexical symbol; trait resolution
//! happens later.

use crate::{AttrArg, AttrBody, Attribute, Item, Literal};
use nabic_core::Visibility;
use nabic_diagnostic::Span;
use std::borrow::Cow;

#[derive(Clone, Debug)]
pub struct FnDef {
    pub vis: Visibility,
    pub attrs: Vec<Attribute>,
    pub name: String,
    pub generics: Generics,
    pub params: Vec<Param>,
    pub ret_ty: Option<Ty>,
    /// Read when first used where a decode keeps its bytes (a library
    /// stage's items).
    pub body: Option<nabic_core::codec::Lazy<Block>>,
    pub is_async: bool,
    pub is_generator: bool,
    /// `unsafe fn`: callers need an unsafe scope.
    pub is_unsafe: bool,
    pub throws: ThrowsKind,
    pub where_clause: Vec<WherePred>,
    pub span: Span,
}

impl FnDef {
    /// A copy without the body and attributes, private.
    #[must_use]
    pub fn signature(&self) -> Self {
        Self {
            vis: Visibility::Private,
            attrs: Vec::new(),
            name: self.name.clone(),
            generics: self.generics.clone(),
            params: self.params.clone(),
            ret_ty: self.ret_ty.clone(),
            body: None,
            is_async: self.is_async,
            is_generator: self.is_generator,
            is_unsafe: self.is_unsafe,
            throws: self.throws.clone(),
            where_clause: self.where_clause.clone(),
            span: self.span,
        }
    }
}

/// Marker attribute of an `async fn` rewritten into a plain fn returning
/// its coroutine (`nabic_driver::coro`): each call makes a fresh future.
pub const CORO_FN_ATTR: &str = "#coro_fn";

/// Marker attribute of a `pub` / `pub(pkg)` fn without `->`:
/// it returns `()`. HIR still infers its body's type, to name the `-> T`
/// to write when the body gives a value.
pub const UNIT_RET_ATTR: &str = "#unit_ret";

/// Marker attribute of what `#[cfg]` dropped, for not-found errors.
///
/// `[CFG_OFF_ATTR, kind..](name, pred, ..)`: on an `impl`, `["method"]`
/// for each of its dropped methods; on an empty `extern` block standing
/// in for a dropped item, none (an item), `["mod"]` or `["method", type]`.
pub const CFG_OFF_ATTR: &str = "#cfg_off";

/// Marker attributes of an item a derive or an attribute meta block
/// generated, for errors in it.
///
/// `[META_USE_ATTR] = "label"` at the use (`#[derive(X)]`),
/// `[META_USE_ATTR, "body"]` spanning the template's body, and
/// `[META_USE_ATTR, "field"]("name", "type", start, end)` at
/// each field of the item it was applied to, with the byte range of the
/// field's attributes, type and default.
pub const META_USE_ATTR: &str = "#meta_use";

/// Marker attribute of an `extern "ABI" fn f(..) { .. }` definition,
/// its value the ABI string.
pub const EXTERN_FN_ATTR: &str = "#extern_fn";

/// The ABI of an `extern "ABI" fn` definition with attributes `attrs`.
#[must_use]
pub fn extern_fn_abi(attrs: &[crate::Attribute]) -> Option<&str> {
    attrs.iter().find_map(|a| match &a.body {
        crate::AttrBody::Value(crate::Literal::Str(abi)) if a.path == [EXTERN_FN_ATTR] => {
            Some(abi.as_str())
        }
        _ => None,
    })
}

/// `#[inline]` / `#[inline(always)]` (not `never`): a prebuilt package's
/// function so marked is copied into its users.
#[must_use]
pub fn inline_wanted(attrs: &[crate::Attribute]) -> bool {
    attrs.iter().any(|a| {
        a.name() == "inline"
            && !matches!(&a.body, crate::AttrBody::Args(xs)
                if matches!(xs.as_slice(), [crate::AttrArg::Word(w)] if w == "never"))
    })
}

/// Marks a nested `fn` statement, lifted to a module item
/// named by the string (`outer/f`); a second `true` marks a sibling
/// visible from an enclosing block.
pub const NESTED_FN_ATTR: &str = "#nested_fn";

/// Marks a field, method or constant a template declares without `pub`;
/// the string is the template's module, whose templates may use it.
pub const TEMPLATE_ATTR: &str = "#template";

/// The module of the template that declares the member with attributes
/// `attrs`.
#[must_use]
pub fn template_of(attrs: &[crate::Attribute]) -> Option<&str> {
    attrs.iter().find_map(|a| match &a.body {
        crate::AttrBody::Value(crate::Literal::Str(m)) if a.path == [TEMPLATE_ATTR] => {
            Some(m.as_str())
        }
        _ => None,
    })
}

/// Marks an item lifted from a block; the string is the
/// enclosing fn's lifted path. Uses in scope are renamed to
/// `outer/name` (`rename`); a copy stays in the block.
pub const LOCAL_ITEM_ATTR: &str = "#local_item";

/// Marker attribute of a block's `use` copied into the bodies of the fns
/// lifted from the block.
pub const INHERITED_USE_ATTR: &str = "#inherited_use";

/// Marks a block-lifted item with `use p::*`s in scope, one
/// prefix per glob. HIR resolves them into the item's headers; its fn
/// bodies carry the `use`s themselves.
pub const BLOCK_GLOB_ATTR: &str = "#block_glob";

/// Marker attribute of a `const fn`: callable in const
/// contexts, evaluated at compile time there.
pub const CONST_FN_ATTR: &str = "#const_fn";

/// The type parameter a `x: some Tr` parameter stands for: `S#x`, a name
/// no source can write.
pub const SOME_PARAM_PREFIX: &str = "S#";

/// Marker attribute of a C variadic declaration `fn printf(fmt: str, ...)`.
pub const C_VARIADIC_ATTR: &str = "#c_variadic";

/// Marker attribute of a method the compiler wrote for a binding (an
/// `extern "objc"` method's wrapper): its generic body is checked where
/// it is instantiated, not on its own.
pub const GLUE_ATTR: &str = "#glue";

/// Method name of the `using` desugar's release call (`x.#drop()`):
/// `Drop::drop`, exempt from the direct-call ban.
pub const USING_DROP_METHOD: &str = "#drop";

/// The error type of an untyped `throws`: `any core::error::Error`.
#[must_use]
pub fn untyped_throws_ty(span: Span) -> Ty {
    let segments = UNTYPED_THROWS_TRAIT
        .iter()
        .map(|s| PathSegment {
            name: (*s).to_owned(),
            generics: Vec::new(),
        })
        .collect();
    Ty {
        kind: TyKind::AnyTrait(vec![Path {
            segments,
            span,
            origin: None,
        }]),
        span,
    }
}

/// Is `t` the error type of an untyped `throws` (`untyped_throws_ty`)?
#[must_use]
pub fn is_untyped_throws(t: &Ty) -> bool {
    matches!(&t.kind, TyKind::AnyTrait(b) if matches!(b.as_slice(), [p]
        if p.segments.iter().map(|s| s.name.as_str()).eq(UNTYPED_THROWS_TRAIT.iter().copied())
            && p.segments.iter().all(|s| s.generics.is_empty())))
}

const UNTYPED_THROWS_TRAIT: &[&str] = &["", "core", "error", "Error"];

/// `Name = Ty` if `ty` is an associated-type binding (`TyKind::Binding`).
#[must_use]
pub fn as_assoc_binding(ty: &Ty) -> Option<(&str, &Ty)> {
    match &ty.kind {
        TyKind::Binding(name, t) => Some((name, t)),
        _ => None,
    }
}

/// `throws` clause. The parser desugars `rethrows` into
/// `Typed` over synthetic error parameters (`#E0`, ...), one per throwing
/// fn-typed parameter.
#[derive(Clone, Debug, Default)]
pub enum ThrowsKind {
    #[default]
    None,
    /// Bare `throws` = `throws (any Error)`; the parser rewrites it to
    /// `Typed([untyped_throws_ty(..)])`.
    Untyped,
    /// `throws (A | B)` - the listed types form the error sum.
    Typed(Vec<Ty>),
}

#[derive(Clone, Debug, Default)]
pub struct Generics {
    pub params: Vec<GenericParam>,
}

#[derive(Clone, Debug)]
pub enum GenericParam {
    /// `T`, `T: Bound`, or `T = Default`; the default applies
    /// when nothing else fixes `T`.
    Type {
        name: String,
        bounds: Vec<Ty>,
        default: Option<Ty>,
    },
    Const {
        name: String,
        ty: Ty,
    },
}

#[derive(Clone, Debug)]
pub struct WherePred {
    pub ty: Ty,
    pub bounds: Vec<Ty>,
}

#[derive(Clone, Debug)]
pub struct Param {
    pub name: String,
    pub ty: Option<Ty>,
    pub by_ref: bool,
    pub default: Option<Expr>,
    pub variadic: bool,
    /// `xs: ..T`: takes the arguments from its place on as the tuple `T`.
    pub pack: bool,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct Block {
    pub stmts: Vec<Stmt>,
    pub trailing: Option<Box<Expr>>,
    pub span: Span,
    /// `'b: { ... }` label; `break 'b value` exits the block with `value`.
    /// Loops carry their label on their own variant.
    pub label: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Stmt {
    pub kind: StmtKind,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum StmtKind {
    /// `let name [: ty] = init;` - fresh binding.
    Let {
        name: String,
        ty: Option<Ty>,
        init: Expr,
    },
    /// `let (a, b, ...) [: ty] = init;`; `_` discards. `rest` is a `..` /
    /// `..name` spliced in before `names[index]`:
    ///   `(first, ..rest)`      -> `names=["first"], rest=(1, Some("rest"))`
    ///   `(head, ..mid, tail)`  -> `names=["head","tail"], rest=(1, Some("mid"))`
    ///   `(..)`                 -> `names=[], rest=(0, None)`
    LetTuple {
        names: Vec<String>,
        rest: Option<(usize, Option<String>)>,
        ty: Option<Ty>,
        init: Expr,
    },
    /// `let S { f1, f2: alias, .. } [: ty] = init;`: `(field, binding)`
    /// pairs; `rest` for a trailing `..`.
    LetStruct {
        path: Path,
        fields: Vec<(Member, String)>,
        rest: bool,
        ty: Option<Ty>,
        init: Expr,
    },
    /// `let pat = init;` for any irrefutable pattern (the `pat` of
    /// `let name @ pat = ..`, after `name` is bound).
    LetPattern {
        pat: Pattern,
        ty: Option<Ty>,
        init: Expr,
    },
    /// `name = expr;` - reassignment (no `let`).
    Assign(Expr, Expr),
    /// `name op= expr;` - `op` is the lexical compound symbol (`+=` etc.).
    CompoundAssign {
        target: Expr,
        op: String,
        value: Expr,
    },
    /// Item declaration appearing inside a block / module body.
    Item(Item),
    /// Bare expression statement (terminated with `;`).
    Expr(Expr),
    /// Trailing expression that yields the block's value (no `;`).
    Trailing(Expr),
    Return(Option<Expr>),
    Break {
        label: Option<String>,
        value: Option<Expr>,
    },
    Continue {
        label: Option<String>,
    },
    Throw(Expr),
}

/// One `#[literal]` handler a literal matched, with its captures.
#[derive(Clone, Debug)]
pub struct LitCand {
    /// The handler's absolute path.
    pub handler: Path,
    pub args: Vec<LitArg>,
    pub priority: i64,
    /// The `#[literal]` attribute.
    pub reg: Span,
}

/// A handler argument: one capture, or a repetition's items (a
/// variadic `...T` parameter's arguments, else one array argument).
// An AST node, built once and moved: boxing would cost an allocation each.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug)]
pub enum LitArg {
    One(Expr),
    Many(Vec<Expr>),
}

impl LitArg {
    #[must_use]
    pub fn exprs(&self) -> &[Expr] {
        match self {
            Self::One(e) => std::slice::from_ref(e),
            Self::Many(es) => es,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

impl Expr {
    /// A closure written after a call, as its last argument.
    #[must_use]
    pub const fn into_trailing(mut self) -> Self {
        if let ExprKind::Closure { trailing, .. } = &mut self.kind {
            *trailing = true;
        }
        self
    }

    /// The closure written after the call this is, outside its `(..)`.
    #[must_use]
    pub fn trailing_closure(&self) -> Option<&Self> {
        match &self.kind {
            ExprKind::Call {
                trailing_closure, ..
            }
            | ExprKind::MethodCall {
                trailing_closure, ..
            } => trailing_closure.as_deref(),
            ExprKind::QuestionDot(_, tails) => match tails.last()? {
                AccessTail::Method { args, .. } => split_trailing(args).1,
                _ => None,
            },
            _ => None,
        }
    }
}

/// A qualified path `<T as Tr>::item`: `item` of the impl
/// of `Tr` for `T` (an associated type, method or const).
#[derive(Clone, Debug)]
pub struct QPath {
    pub self_ty: Ty,
    pub trait_path: Path,
    pub item: String,
    /// Types only: `<T as Tr>::X<A>`.
    pub args: Vec<Ty>,
    /// Expressions only: `<T as Tr>::X::m` names the associated function
    /// `m` of the associated type `X`.
    pub member: Option<String>,
}

#[derive(Clone, Debug)]
pub enum ExprKind {
    Literal(Literal),
    /// Bare identifier reference (variable or item).
    Path(Path),
    /// `<T as Tr>::m` / `<T as Tr>::N`.
    QPath(Box<QPath>),
    SelfLower,
    SelfUpper,
    Tuple(Vec<Expr>),
    List(Vec<Expr>),
    /// `[v; N]`: `v` evaluated once, then cloned into each element, a
    /// `[T; N]`.
    ArrayRepeat {
        value: Box<Expr>,
        len: ConstExpr,
        /// Compiler-made: a placeholder fill whose elements after the first
        /// are written next, so `v` is copied as is.
        fill: bool,
    },
    Dict(Vec<(Expr, Expr)>),
    Set(Vec<Expr>),
    /// Source matched by `#[literal(..)]` patterns, one
    /// candidate per handler; HIR picks by slot type, then priority.
    MagicLiteral(Vec<LitCand>),
    Block(Block),
    /// `unsafe { ... }`.
    Unsafe(Block),
    /// `const { ... }`: evaluated at compile time, once per instance.
    ConstBlock(Block),
    If {
        cond: Box<Expr>,
        then_branch: Block,
        else_branch: Option<Box<Expr>>,
    },
    Match {
        scrutinee: Box<Expr>,
        arms: Vec<MatchArm>,
    },
    Loop {
        label: Option<String>,
        body: Block,
    },
    While {
        label: Option<String>,
        cond: Box<Expr>,
        body: Block,
    },
    For {
        label: Option<String>,
        pat: Pattern,
        iter: Box<Expr>,
        body: Block,
        /// `for await` over a `Stream`.
        is_await: bool,
        /// `for ref x in xs`: `x` is each element as a place.
        by_ref: bool,
    },
    /// Prefix `try e` / `try? e` / `try! e`: marks the throwing calls in
    /// `e` (everything to its right).
    Try {
        kind: TryKind,
        operand: Box<Expr>,
    },
    /// `e catch pat { .. } ... finally { .. }` (at least one part).
    /// `try { .. } catch ..` is a `Catch` over a `Try` of a block.
    Catch {
        body: Box<Expr>,
        catches: Vec<CatchArm>,
        finally: Option<Block>,
    },
    /// Infix operator. `op` is the lexeme (e.g. `"+"`, `"<="`, `".+"`,
    /// `"≤"`); resolved to a stdlib trait method later.
    OpInfix {
        op: String,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
    },
    /// Prefix operator (`!`, `-`, `~`, ...).
    OpPrefix {
        op: String,
        operand: Box<Expr>,
    },
    /// Postfix operator (registered via `#[postfix]`).
    OpPostfix {
        op: String,
        operand: Box<Expr>,
    },
    Cast(Box<Expr>, Ty),
    Is(Box<Expr>, Pattern),
    /// `expr.field`.
    Field(Box<Expr>, Member),
    /// Tuple field access: `expr.0`, `expr.1` ...
    TupleField(Box<Expr>, Member<u32>),
    /// `expr.method(args...)`
    MethodCall {
        receiver: Box<Expr>,
        method: String,
        type_args: Vec<Ty>,
        args: Vec<CallArg>,
        trailing_closure: Option<Box<Expr>>,
        /// As `Path::origin`, for the method name: its traits are those
        /// in scope there.
        origin: Option<Origin>,
        /// Written in the source (not made by the compiler): only the
        /// traits in scope give the method.
        written: bool,
    },
    Call {
        callee: Box<Expr>,
        args: Vec<CallArg>,
        trailing_closure: Option<Box<Expr>>,
    },
    Index(Box<Expr>, Box<Expr>),
    Slice {
        target: Box<Expr>,
        start: Option<Box<Expr>>,
        end: Option<Box<Expr>>,
        step: Option<Box<Expr>>,
    },
    /// `a:b:k` as one part of a multi-part index (`m[1:, 0]`): only
    /// inside the index tuple of an `Index`.
    AxisSlice {
        start: Option<Box<Expr>>,
        end: Option<Box<Expr>>,
        step: Option<Box<Expr>>,
    },
    Range {
        start: Option<Box<Expr>>,
        end: Option<Box<Expr>>,
        inclusive: bool,
    },
    /// `x?.a.b(..)[i]`: the links after `?.` are all skipped when `x` is
    /// `none`.
    QuestionDot(Box<Expr>, Vec<AccessTail>),
    /// `lhs ?? rhs` - language-level sum-type-aware coalesce.
    NullishCoalesce(Box<Expr>, Box<Expr>),
    /// `expr?` - postfix early-return for sum types. Yields the
    /// non-none value or `return none` from the enclosing function.
    TryQ(Box<Expr>),
    Closure {
        captures: Vec<CaptureSpec>,
        params: Vec<Param>,
        ret_ty: Option<Ty>,
        body: Box<Expr>,
        is_async: bool,
        is_generator: bool,
        /// Written after the call (`f(1) |x| { .. }`): it fills the last
        /// parameter, past defaulted or named ones. Set where it joins the
        /// arguments (`Expr::into_trailing`).
        trailing: bool,
    },
    Await(Box<Expr>),
    /// `expr` resolved in `module`'s scope with no locals: a parameter /
    /// field default spliced into a use in another module.
    InModule(String, Box<Expr>),
    Yield(Option<Box<Expr>>),
    AsyncBlock(Block),
    YieldBlock(Block),
    AsyncYieldBlock(Block),
    StructInit {
        path: Path,
        fields: Vec<(Member, Expr)>,
        spread: Option<Box<Expr>>,
    },
    /// `f.(a, b)`: `f` applied to each element of the
    /// `List` / `Slice` / array arguments (others are passed as is).
    Broadcast {
        callee: Box<Expr>,
        args: Vec<CallArg>,
    },
    /// `f"..."`: literal runs and `{expr:spec}` holes,
    /// formatted by type in HIR.
    FString(Vec<FStringPart>),
}

// An AST node, built once and moved: boxing would cost an allocation each.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug)]
pub enum FStringPart {
    /// Literal text as written (escapes not yet decoded, `{{` / `}}`
    /// folded).
    Lit(String),
    Hole {
        expr: Expr,
        /// The format spec after `:`; empty when there is none.
        spec: Vec<SpecPiece>,
    },
}

/// A piece of a format spec: text (`$$` folded to `$`) or a dynamic
/// `${expr}`.
// An AST node, built once and moved: boxing would cost an allocation each.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug)]
pub enum SpecPiece {
    Text(String),
    Expr(Expr),
}

#[derive(Clone, Debug)]
pub enum AccessTail {
    Field(Member),
    TupleField(Member<u32>),
    Method {
        method: String,
        type_args: Vec<Ty>,
        args: Vec<CallArg>,
        /// As `ExprKind::MethodCall`'s.
        origin: Option<Origin>,
    },
    Index(Box<Expr>),
}

/// `args` without the closure written after them, and that closure.
#[must_use]
pub const fn split_trailing(args: &[CallArg]) -> (&[CallArg], Option<&Expr>) {
    match args {
        [
            rest @ ..,
            CallArg::Positional(
                c @ Expr {
                    kind: ExprKind::Closure { trailing: true, .. },
                    ..
                },
            ),
        ] => (rest, Some(c)),
        _ => (args, None),
    }
}

#[derive(Clone, Debug)]
pub enum CallArg {
    Positional(Expr),
    Named {
        name: String,
        value: Expr,
    },
    Spread(Expr),
    /// `f(ref x)`: pass the binding `x` by reference.
    Ref(Expr),
}

#[derive(Clone, Debug)]
pub enum CaptureSpec {
    Value(String),
    Ref(String),
    /// `[move x]`: `x` belongs to the closure from its creation on.
    Move(String),
}

#[derive(Clone, Debug)]
pub struct MatchArm {
    pub pat: Pattern,
    pub guard: Option<Expr>,
    pub body: Expr,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TryKind {
    /// `try e` - errors propagate.
    Plain,
    /// `try? e` - errors become `none`.
    Optional,
    /// `try! e` - errors panic.
    Force,
}

/// `catch pat { body }`; an omitted pattern is `_`.
#[derive(Clone, Debug)]
pub struct CatchArm {
    pub pat: Pattern,
    pub body: Block,
}

#[derive(Clone, Debug)]
pub struct Pattern {
    pub kind: PatternKind,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum PatternKind {
    Wildcard,
    Binding {
        name: String,
        sub: Option<Box<Pattern>>,
    },
    Literal(Literal),
    Range {
        start: Option<Literal>,
        end: Option<Literal>,
        inclusive: bool,
    },
    /// `0b01_ddd_sss`: `text`, and the binding of each of its fields.
    Bits {
        text: String,
        fields: Vec<Pattern>,
    },
    /// `name: T` - type-narrowing pattern.
    TypeCheck {
        binder: Option<String>,
        ty: Ty,
    },
    Tuple(Vec<Pattern>),
    /// `[a, ..rest, z]`: the elements of a list, slice or fixed array;
    /// at most one `Rest` among them.
    Slice(Vec<Pattern>),
    /// `..rest` (rest pattern).
    Rest(Option<String>),
    Struct {
        path: Path,
        fields: Vec<FieldPattern>,
        rest: bool,
    },
    EnumVariant {
        path: Path,
        args: Vec<Pattern>,
    },
    Or(Vec<Pattern>),
}

#[derive(Clone, Debug)]
pub struct FieldPattern {
    pub name: Member,
    pub pat: Option<Pattern>,
}

#[derive(Clone, Debug)]
pub struct Path {
    pub segments: Vec<PathSegment>,
    pub span: Span,
    /// The meta template (or the compiler) that wrote the first segment.
    /// `None`: the path resolves where it is written.
    pub origin: Option<Origin>,
}

/// Where a path no source at its place holds comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Origin {
    /// The template's module: the path resolves and is access-checked
    /// there.
    pub module: String,
    /// The expansion the template wrote it in (`Token::mark`); 0: the
    /// compiler's own path.
    pub mark: u32,
}

/// A field's name or index where it is used, and the template that wrote it
/// there: that one's module is what may see the field.
#[derive(Clone, Debug)]
pub struct Member<T = String> {
    pub name: T,
    pub origin: Option<Origin>,
}

impl<T> std::ops::Deref for Member<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.name
    }
}

impl<T> From<T> for Member<T> {
    fn from(name: T) -> Self {
        Self { name, origin: None }
    }
}

impl<T: std::fmt::Display> std::fmt::Display for Member<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.name.fmt(f)
    }
}

impl Origin {
    /// What bound `name`, when an expansion did.
    #[must_use]
    pub fn of(name: &str) -> Option<Self> {
        let (mark, module) = nabic_core::mark::origin(name)?;
        Some(Self {
            module: module.to_owned(),
            mark,
        })
    }
}

impl From<&str> for Origin {
    fn from(module: &str) -> Self {
        module.to_owned().into()
    }
}

impl From<String> for Origin {
    fn from(module: String) -> Self {
        Self { module, mark: 0 }
    }
}

impl Path {
    /// A path written at the use site.
    #[must_use]
    pub const fn new(segments: Vec<PathSegment>, span: Span) -> Self {
        Self {
            segments,
            span,
            origin: None,
        }
    }

    /// The module it resolves in, when that is not where it is written.
    #[must_use]
    pub fn home(&self) -> Option<&str> {
        self.origin.as_ref().map(|o| o.module.as_str())
    }

    /// Whether a template wrote it, to name what its module sees or what
    /// the template itself binds: never something of the caller's scope.
    #[must_use]
    pub fn from_template(&self) -> bool {
        self.origin.as_ref().is_some_and(|o| o.mark != 0)
    }

    /// The first segment as a name in scope at this place would be called
    /// (`nabic_core::mark`); `None`: the compiler's path, to an item.
    #[must_use]
    pub fn head(&self) -> Option<Cow<'_, str>> {
        let name = &self.segments.first()?.name;
        match &self.origin {
            None => Some(Cow::Borrowed(name)),
            Some(o) if o.mark != 0 => Some(Cow::Owned(nabic_core::mark::marked(
                name, o.mark, &o.module,
            ))),
            Some(_) => None,
        }
    }

    /// The local variable a lone name is, if there is one.
    #[must_use]
    pub fn local(&self) -> Option<Cow<'_, str>> {
        (self.segments.len() == 1).then(|| self.head()).flatten()
    }

    /// The type parameter a lone name is, if there is one. A template's
    /// own are unmarked once its item is parsed.
    #[must_use]
    pub fn param(&self) -> Option<&str> {
        match self.segments.as_slice() {
            [s] if s.generics.is_empty() && !self.from_template() => Some(&s.name),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct PathSegment {
    pub name: String,
    pub generics: Vec<Ty>,
}

#[derive(Clone, Debug)]
pub struct Ty {
    pub kind: TyKind,
    pub span: Span,
}

impl Ty {
    /// `X` of a nested sum member (`TyKind::Nest`).
    #[must_use]
    pub const fn nest_inner(&self) -> Option<&Self> {
        match &self.kind {
            TyKind::Nest(x) => Some(x),
            _ => None,
        }
    }
}

/// What a `fn` type says beyond its signature.
#[derive(Clone, Debug, Default)]
pub struct FnTyBounds {
    /// `+ Send + Sync`: auto-trait bounds.
    pub auto: Vec<Path>,
    /// `unsafe fn(..)`.
    pub unsafe_fn: bool,
    /// `extern "C" fn(..)`.
    pub c_abi: bool,
    /// `extern "system" fn(..)` (with `c_abi`).
    pub system: bool,
}

#[derive(Clone, Debug)]
pub enum TyKind {
    /// Path type (`i32`, `List<T>`, `std::time::Duration`).
    Path(Path),
    /// `<T as Tr>::X`.
    QPath(Box<QPath>),
    /// Sum type `A | B | C`.
    Sum(Vec<Ty>),
    /// Tuple `(A, B)`.
    Tuple(Vec<Ty>),
    /// `..T`, last in a tuple type or a `fn` type's parameters: the
    /// elements of the tuple `T`.
    Rest(Box<Ty>),
    /// Function type `fn(A, B) -> R [+ Send + Sync]`. A throwing one has
    /// a `Throws` return type.
    Fn(Vec<Ty>, Box<Ty>, FnTyBounds),
    /// A sum member kept as one layer (`T` of `T?`, a substituted
    /// associated type): `HirTy::sum` keeps it nested when it overlaps.
    Nest(Box<Ty>),
    /// An associated-type binding `Name = Ty` among a trait's generic
    /// arguments (`Iterator<Item = i32>`).
    Binding(String, Box<Ty>),
    /// Return slot of `fn(..) throws (err) -> ok`; only appears as the
    /// return type of `Fn`.
    Throws { ok: Box<Ty>, err: Box<Ty> },
    /// Fixed-size array `[T; N]`.
    Array(Box<Ty>, ConstExpr),
    /// `any` slot.
    Any,
    /// `any Tr` / `any (A + B)` - a dynamic slot bounded by traits.
    AnyTrait(Vec<Path>),
    /// `some Tr` / `some (A + B)` / `some fn(A) -> R`: a function's
    /// return type, one concrete type that callers see only through the
    /// bounds; a parameter's, an anonymous type parameter
    /// (`SOME_PARAM_PREFIX`).
    Some(Vec<Ty>),
    /// `none` (used inside sum types).
    None,
    /// Self type.
    SelfUpper,
    /// `!` - the never type of a diverging function (`panic`, `exit`).
    Never,
    /// A const generic argument in a type-argument list (`Matrix<f64, 3, 4>`,
    /// `replicate::<i32, 8>`).
    Const(ConstExpr),
}

/// Const-expression placeholder for array length / const generics.
#[derive(Clone, Debug)]
pub enum ConstExpr {
    Literal(Literal),
    Path(Path),
    Expr(Box<Expr>),
}

#[derive(Clone, Debug)]
pub struct StructDef {
    pub vis: Visibility,
    pub attrs: Vec<Attribute>,
    pub name: String,
    pub generics: Generics,
    pub kind: StructKind,
    /// `where` predicates after the header.
    pub where_clause: Vec<WherePred>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum StructKind {
    Unit,
    Tuple(Vec<TupleField>),
    Named(Vec<NamedField>),
}

#[derive(Clone, Debug)]
pub struct NamedField {
    pub vis: Visibility,
    pub attrs: Vec<Attribute>,
    pub name: String,
    pub ty: Ty,
    pub default: Option<Expr>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct TupleField {
    pub vis: Visibility,
    pub attrs: Vec<Attribute>,
    pub ty: Ty,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct EnumDef {
    pub vis: Visibility,
    pub attrs: Vec<Attribute>,
    pub name: String,
    pub generics: Generics,
    pub variants: Vec<EnumVariant>,
    /// `where` predicates after the header.
    pub where_clause: Vec<WherePred>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct EnumVariant {
    pub attrs: Vec<Attribute>,
    pub name: String,
    pub kind: EnumVariantKind,
    pub span: Span,
}

// An AST node, built once and moved: boxing would cost an allocation each.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug)]
pub enum EnumVariantKind {
    Unit,
    Tuple(Vec<Ty>),
    Named(Vec<NamedField>),
    Value(Expr),
}

#[derive(Clone, Debug)]
pub struct UnionDef {
    pub vis: Visibility,
    pub attrs: Vec<Attribute>,
    pub name: String,
    pub generics: Generics,
    pub fields: Vec<NamedField>,
    /// `where` predicates after the header.
    pub where_clause: Vec<WherePred>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct TraitDef {
    pub vis: Visibility,
    pub attrs: Vec<Attribute>,
    /// `unsafe trait`: every impl must be `unsafe impl`.
    pub is_unsafe: bool,
    pub name: String,
    pub generics: Generics,
    pub supertraits: Vec<Ty>,
    pub items: Vec<TraitItem>,
    pub where_clause: Vec<WherePred>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum TraitItem {
    Method(FnDef),
    /// `type X<T>: Bound = Default;`.
    AssocType {
        name: String,
        generics: Generics,
        bounds: Vec<Ty>,
        default: Option<Ty>,
    },
    /// `const N: T;` / `const N: T = v;`.
    Const {
        name: String,
        ty: Ty,
        default: Option<Expr>,
    },
}

#[derive(Clone, Debug)]
pub struct ImplDef {
    pub vis: Visibility,
    pub attrs: Vec<Attribute>,
    pub generics: Generics,
    pub trait_path: Option<Path>,
    /// `unsafe impl` (manual `Send` / `Sync` opt-in, an `unsafe trait`).
    pub is_unsafe: bool,
    /// `impl !Tr for T` (auto-trait opt-out).
    pub negative: bool,
    pub self_ty: Ty,
    pub where_clause: Vec<WherePred>,
    pub items: Vec<ImplItem>,
    /// The module the impl is declared in (`a::b`; empty at a package
    /// root), set by the driver when it flattens modules.
    pub module: String,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum ImplItem {
    Method(FnDef),
    AssocType {
        name: String,
        generics: Generics,
        ty: Ty,
    },
    Const(ConstDef),
}

#[derive(Clone, Debug)]
pub struct ConstDef {
    pub vis: Visibility,
    pub attrs: Vec<Attribute>,
    pub name: String,
    pub ty: Ty,
    pub value: Expr,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct StaticDef {
    pub vis: Visibility,
    pub attrs: Vec<Attribute>,
    pub name: String,
    pub ty: Ty,
    pub value: Option<Expr>,
    pub is_mut: bool,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct TypeAliasDef {
    pub vis: Visibility,
    pub attrs: Vec<Attribute>,
    pub name: String,
    pub generics: Generics,
    pub ty: Ty,
    /// `where` predicates after the header.
    pub where_clause: Vec<WherePred>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct ModDef {
    pub vis: Visibility,
    pub attrs: Vec<Attribute>,
    pub name: String,
    pub items: Option<Vec<Item>>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct UseDef {
    pub vis: Visibility,
    pub attrs: Vec<Attribute>,
    pub tree: UseTree,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct UseTree {
    pub prefix: Path,
    /// The template that wrote the name it binds, or its `*`: only what
    /// that expansion wrote sees it.
    pub by: Option<Origin>,
    /// One span per prefix segment, for diagnostics that name one.
    pub spans: Vec<Span>,
    pub kind: UseTreeKind,
}

#[derive(Clone, Debug)]
pub enum UseTreeKind {
    Simple(Option<String>),
    Glob,
    GlobRecursive,
    Group(Vec<UseTree>),
}

#[derive(Clone, Debug)]
pub struct ExternBlock {
    pub attrs: Vec<Attribute>,
    pub abi: String,
    pub items: Vec<ExternItem>,
    pub span: Span,
    /// `ffi::wit::import { "a.wit", .. }` / `ffi::wit::export { .. }`:
    /// no items; the driver adds the bindings.
    pub wit: Option<WitRef>,
    /// `ffi::objc::import { "AppKit/AppKit.h", .. }` (ABI `"objc"`): the
    /// headers; no items, the driver adds their bindings.
    pub headers: Option<Vec<String>>,
}

/// The `.wit` paths of an `ffi::wit::import` / `ffi::wit::export`.
#[derive(Clone, Debug)]
pub struct WitRef {
    pub export: bool,
    pub paths: Vec<String>,
}

#[derive(Clone, Debug)]
pub enum ExternItem {
    Fn(FnDef),
    Static(StaticDef),
}

/// `(lifted name, inherited)` of a nested fn marker (`NESTED_FN_ATTR`).
#[must_use]
pub fn nested_marker_of(f: &FnDef) -> Option<(&str, bool)> {
    let a = f
        .attrs
        .iter()
        .find(|a| a.path.first().map(String::as_str) == Some(NESTED_FN_ATTR))?;
    let AttrBody::Args(args) = &a.body else {
        return None;
    };
    let AttrArg::Lit(Literal::Str(name)) = args.first()? else {
        return None;
    };
    Some((name.as_str(), args.len() > 1))
}

/// The callee marking `d[k, default: v]`'s index: `Index(d, #index_default(k, v))`
/// (no source spells `#`).
pub const INDEX_DEFAULT: &str = "#index_default";

/// The index of `d[k, default: v]`.
#[must_use]
pub fn index_default(key: Expr, default: Expr) -> Expr {
    let span = key.span;
    Expr {
        span,
        kind: ExprKind::Call {
            callee: Box::new(Expr {
                span,
                kind: ExprKind::Path(Path::new(
                    vec![PathSegment {
                        name: INDEX_DEFAULT.to_owned(),
                        generics: Vec::new(),
                    }],
                    span,
                )),
            }),
            args: vec![CallArg::Positional(key), CallArg::Positional(default)],
            trailing_closure: None,
        },
    }
}

/// The key and default of `d[k, default: v]`'s index.
#[must_use]
pub fn as_index_default(idx: &Expr) -> Option<(&Expr, &Expr)> {
    let ExprKind::Call { callee, args, .. } = &idx.kind else {
        return None;
    };
    let ExprKind::Path(p) = &callee.kind else {
        return None;
    };
    match (p.segments.as_slice(), args.as_slice()) {
        ([s], [CallArg::Positional(k), CallArg::Positional(d)]) if s.name == INDEX_DEFAULT => {
            Some((k, d))
        }
        _ => None,
    }
}
