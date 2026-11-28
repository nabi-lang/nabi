//! `ref self` calls on a borrowed `Drop` parameter. A call borrows a
//! `Drop` value unless the callee keeps it, and a borrowed struct is a
//! copy: a `ref self` method called on it changes the callee's copy, and
//! the caller never sees the change. Warned when the type is plain data
//! (its state lives in the value, not behind a handle) and the body reads
//! the parameter nowhere else.

use crate::lower::MethodOrFn;
#[allow(clippy::wildcard_imports)]
use crate::lower::affine::*;

/// The lint the warning belongs to.
pub(crate) const LINT: &str = "borrowed_ref_call";

/// Warn for each function `own` says is the package's.
pub(crate) fn borrowed(
    env: &Env<'_>,
    functions: &[HirFunction],
    sums: &Sums,
    own: &dyn Fn(&str) -> bool,
) {
    if env.names.lang_item("drop_method").is_empty() {
        return;
    }
    let no_subst = HashMap::default();
    let ctx = LowerCtx::new(env, &no_subst, None, Span::DUMMY);
    let drop = ctx.lang("drop_method");
    for f in functions {
        let (Some(body), Some(decl)) = (&f.body, env.decl(f.id)) else {
            continue;
        };
        let module = match decl {
            MethodOrFn::Fn(d) => crate::lower::fn_module(env, d),
            MethodOrFn::Method { module, .. } => module.clone(),
        };
        if !own(&module) || f.name.contains(nabic_ir_common::MONO_MARK) {
            continue;
        }
        let def = decl.def();
        for (i, p) in f.params.iter().enumerate() {
            let Some(ap) = def.params.get(i) else { break };
            if p.by_ref || ap.by_ref || ap.variadic {
                continue;
            }
            let HirTy::Struct(sid) = &p.ty else { continue };
            #[allow(clippy::cast_possible_truncation)]
            if sums.keeps(f.id, i as u32) || !ctx.has_trait(&p.ty, drop) {
                continue;
            }
            let sd = ctx.struct_def(*sid);
            if sd.union_kind.is_some()
                || !sd
                    .fields
                    .iter()
                    .all(|x| crate::lower::expr::plain_value(&ctx, &x.ty, 1))
            {
                continue;
            }
            let Some((at, method)) = lost_call(env, body, p.local) else {
                continue;
            };
            let fname = def.name.rsplit("::").next().unwrap_or_default();
            let name = &p.name;
            let mut sig = def.signature();
            sig.params[i].by_ref = true;
            fname.clone_into(&mut sig.name);
            let sig = nabic_ast::print::print_fn_sig(&sig);
            let sig = sig.strip_suffix(" -> ()").unwrap_or(&sig);
            let (msg, help) = if name == "self" {
                (
                    format!(
                        "`{method}` takes `ref self` and changes `self`, but `{fname}` takes \
                         `self` by value: the change is lost when `{fname}` returns"
                    ),
                    format!("take `ref self` to change the caller's value: `{sig}`"),
                )
            } else {
                (
                    format!(
                        "`{method}` takes `ref self` and changes `{name}`, but `{fname}` only \
                         borrows `{name}`: the change is lost when `{fname}` returns"
                    ),
                    format!(
                        "take `ref {name}` to change the caller's value: `{sig}`, and call it \
                         with `ref` before the argument"
                    ),
                )
            };
            ctx.push_warning(crate::lower::diag::lint_diag(LINT, at, msg, help));
        }
    }
}

/// The first `ref self` call on local `p` (not its release), when nothing
/// else in `body` reads `p`: its span and the method's name.
fn lost_call(env: &Env<'_>, body: &HirBlock, p: LocalId) -> Option<(Span, String)> {
    let by_ref_method = |c: FunctionId| {
        let d = env.decl(c)?.def();
        let name = d.name.rsplit("::").next().unwrap_or_default();
        let recv = d.params.first()?;
        (recv.by_ref && recv.name == "self" && name != "drop").then(|| name.to_owned())
    };
    let is_p = |e: &HirExpr| matches!(e.kind, HirExprKind::Local(l) if l == p);
    let mut skip: HashSet<*const HirExpr> = HashSet::default();
    let mut first = None;
    let mut read = false;
    crate::each_block(body, &mut |e| match &e.kind {
        HirExprKind::Call { callee, args } => {
            let Some(a) = args.first().filter(|a| is_p(a)) else {
                return;
            };
            let drop_call = env
                .decl(*callee)
                .is_some_and(|d| d.def().name.rsplit("::").next() == Some("drop"));
            if let Some(m) = by_ref_method(*callee) {
                first.get_or_insert((e.span, m));
                skip.insert(std::ptr::from_ref(a));
            } else if drop_call {
                skip.insert(std::ptr::from_ref(a));
            }
        }
        // The write-back of a field the body sets.
        HirExprKind::WithField { target, .. } if is_p(target) => {
            skip.insert(std::ptr::from_ref(&**target));
        }
        HirExprKind::Local(l) if *l == p && !skip.contains(&std::ptr::from_ref(e)) => read = true,
        _ => {}
    });
    first.filter(|_| !read)
}
