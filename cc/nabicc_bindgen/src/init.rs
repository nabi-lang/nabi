//! Constants with a C initializer: `static const` objects and macros
//! that expand to a compound literal (`#define FOO_INIT ((Foo){ .. })`),
//! written as Nabi `const`s.

use crate::{Gen, Skip, float_literal, ident, int_literal, prim_name};
use nabicc_lex::{Kind, Tok};
use nabicc_parse::ty::{Type, TypeId};
use nabicc_parse::{Parser, Val};
use nabicc_target::Prim;

/// A constant initializer, its fields not yet matched to a type.
#[derive(Clone, Debug)]
pub(crate) enum CInit {
    /// A scalar's value.
    Scalar(Val),
    /// `{ a, .f = b }`: the items with their field designators.
    List(Vec<(Option<String>, Self)>),
    /// `(T){ .. }`.
    Compound(TypeId, Box<Self>),
}

/// Is `t` punctuator `s`?
fn is(p: &Parser<'_, '_>, t: &Tok, s: &str) -> bool {
    t.kind == Kind::Punct && p.pp.names.get(t.sym) == s
}

/// The index of the bracket closing the one at `toks[open]`.
fn closing(p: &Parser<'_, '_>, toks: &[Tok], open: usize) -> Option<usize> {
    let mut depth = 0i32;
    for (i, t) in toks.iter().enumerate().skip(open) {
        if is(p, t, "(") || is(p, t, "[") || is(p, t, "{") {
            depth += 1;
        } else if is(p, t, ")") || is(p, t, "]") || is(p, t, "}") {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
    }
    None
}

/// `toks` without the parentheses around all of it.
fn strip<'t>(p: &Parser<'_, '_>, mut toks: &'t [Tok]) -> &'t [Tok] {
    while toks.first().is_some_and(|t| is(p, t, "(")) && closing(p, toks, 0) == Some(toks.len() - 1)
    {
        toks = &toks[1..toks.len() - 1];
    }
    toks
}

/// Is `toks` (parenthesized or not) a compound literal `(T){ .. }`?
pub(crate) fn is_compound(p: &Parser<'_, '_>, toks: &[Tok]) -> bool {
    let toks = strip(p, toks);
    toks.first().is_some_and(|t| is(p, t, "("))
        && closing(p, toks, 0).is_some_and(|c| {
            toks.get(c + 1).is_some_and(|t| is(p, t, "{"))
                && closing(p, toks, c + 1) == Some(toks.len() - 1)
        })
}

/// The initializer `toks` spell (a compound literal, a braced list or a
/// constant expression), or why it is not constant.
pub(crate) fn read(p: &mut Parser<'_, '_>, toks: &[Tok]) -> Result<CInit, String> {
    let toks = strip(p, toks);
    let spell = |p: &Parser<'_, '_>, toks: &[Tok]| {
        toks.iter()
            .map(|t| p.pp.names.get(t.sym))
            .collect::<Vec<_>>()
            .join(" ")
    };
    if toks.first().is_some_and(|t| is(p, t, "{")) && closing(p, toks, 0) == Some(toks.len() - 1) {
        let mut items = Vec::new();
        let inner = &toks[1..toks.len() - 1];
        let mut start = 0;
        let mut i = 0;
        while i <= inner.len() {
            if i < inner.len() && !is(p, &inner[i], ",") {
                if is(p, &inner[i], "(") || is(p, &inner[i], "[") || is(p, &inner[i], "{") {
                    i = closing(p, inner, i).ok_or("unbalanced brackets")?;
                }
                i += 1;
                continue;
            }
            let mut item = &inner[start..i];
            (start, i) = (i + 1, i + 1);
            // A trailing `,`.
            if item.is_empty() {
                continue;
            }
            let mut field = None;
            if is(p, &item[0], "[") {
                return Err("an array designator".to_owned());
            }
            if is(p, &item[0], ".") {
                match item {
                    [_, f, eq, rest @ ..] if f.kind == Kind::Ident && is(p, eq, "=") => {
                        field = Some(p.pp.names.get(f.sym).to_owned());
                        item = rest;
                    }
                    _ => return Err("a nested designator".to_owned()),
                }
            }
            items.push((field, read(p, item)?));
        }
        return Ok(CInit::List(items));
    }
    if is_compound(p, toks) {
        let close = closing(p, toks, 0).unwrap_or_default();
        let e = p
            .eval_tokens(toks.to_vec())
            .ok_or_else(|| format!("`{}` is not a type", spell(p, &toks[1..close])))?;
        let inner = read(p, &toks[close + 1..])?;
        return Ok(CInit::Compound(e.ty.ty, Box::new(inner)));
    }
    match p.eval_tokens(toks.to_vec()).map(|e| e.v) {
        Some(v @ (Val::Int(_) | Val::Float(_) | Val::Ptr(_))) => Ok(CInit::Scalar(v)),
        _ => Err(format!("`{}` is not a constant", spell(p, toks))),
    }
}

/// A C scalar as Nabi spells it: an integer or float type, `bool` or a
/// pointer.
#[derive(Clone, Copy)]
pub(crate) enum Scalar {
    Int { signed: bool, bits: u32 },
    Float(u32),
    Bool,
    Char,
}

/// The literal of `value` as a C `scalar`, converted as C converts it.
pub(crate) fn literal(scalar: Scalar, value: &Val) -> Option<String> {
    let int = match value {
        Val::Int(n) | Val::Ptr(n) => Some(*n),
        _ => None,
    };
    match scalar {
        Scalar::Bool => Some(
            match value {
                Val::Float(f) => *f != 0.0,
                _ => int? != 0,
            }
            .to_string(),
        ),
        Scalar::Char => Some(format!("c'\\x{:02x}'", int? as u8)),
        Scalar::Int { signed, bits } => {
            let whole = match value {
                Val::Float(f) if f.is_finite() => *f as i128,
                _ => int?,
            };
            let low = if bits >= 128 {
                whole
            } else {
                whole & ((1i128 << bits) - 1)
            };
            if !signed {
                return Some((low as u64).to_string());
            }
            let wrapped = if bits < 128 && (low >> (bits - 1)) & 1 == 1 {
                low - (1i128 << bits)
            } else {
                low
            };
            Some(int_literal(wrapped as i64))
        }
        Scalar::Float(bits) => {
            let x = match value {
                Val::Float(f) => *f,
                _ => int? as f64,
            };
            let ty = if bits == 32 { "f32" } else { "f64" };
            let x = if bits == 32 { f64::from(x as f32) } else { x };
            Some(if x.is_nan() {
                format!("{ty}::NAN")
            } else if x.is_infinite() {
                let sign = if x < 0.0 { "-" } else { "" };
                format!("{sign}{ty}::INFINITY")
            } else {
                float_literal(x)
            })
        }
    }
}

impl Gen<'_> {
    /// What scalar a Nabi type name is: a primitive, a C alias
    /// (`c_int`) or a typedef or enum of the header.
    pub(crate) fn scalar_named(&self, name: &str) -> Option<Scalar> {
        let int = |signed, bits| Some(Scalar::Int { signed, bits });
        let ptr = (self.ptr_bytes * 8) as u32;
        let alias = |p: Prim| {
            let t = &self.t.t;
            int(t.signed(p), t.bits(p))
        };
        match name {
            "bool" => Some(Scalar::Bool),
            "c_char" => Some(Scalar::Char),
            "f32" => Some(Scalar::Float(32)),
            "f64" => Some(Scalar::Float(64)),
            "isize" => int(true, ptr),
            "usize" => int(false, ptr),
            "c_schar" => alias(Prim::SChar),
            "c_uchar" => alias(Prim::UChar),
            "c_short" => alias(Prim::Short),
            "c_ushort" => alias(Prim::UShort),
            "c_int" => alias(Prim::Int),
            "c_uint" => alias(Prim::UInt),
            "c_long" => alias(Prim::Long),
            "c_ulong" => alias(Prim::ULong),
            "c_longlong" => alias(Prim::LongLong),
            "c_ulonglong" => alias(Prim::ULongLong),
            _ => {
                if let Some(w) = name.strip_prefix('i').and_then(|w| w.parse::<u32>().ok()) {
                    return matches!(w, 8 | 16 | 32 | 64).then_some(Scalar::Int {
                        signed: true,
                        bits: w,
                    });
                }
                if let Some(w) = name.strip_prefix('u').and_then(|w| w.parse::<u32>().ok()) {
                    return matches!(w, 8 | 16 | 32 | 64).then_some(Scalar::Int {
                        signed: false,
                        bits: w,
                    });
                }
                let td = self.t.typedefs.iter().find(|d| ident(&d.name) == name)?;
                self.scalar_of(td.ty.ty)
            }
        }
    }

    /// The scalar C type `t` is, through typedefs and enums.
    pub(crate) fn scalar_of(&self, t: TypeId) -> Option<Scalar> {
        let canon = self.t.canon(t);
        let p = self.t.prim_of(canon)?;
        let size = self.size_align(canon).0;
        Some(match prim_name(p, size)? {
            "bool" => Scalar::Bool,
            "c_char" => Scalar::Char,
            "f32" => Scalar::Float(32),
            "f64" => Scalar::Float(64),
            n if n.starts_with(['i', 'u']) => Scalar::Int {
                signed: n.starts_with('i'),
                bits: n[1..].parse().ok()?,
            },
            _ => return None,
        })
    }

    /// A constant of C type `t` initialized by `v` (`None`: zero), as a
    /// Nabi expression.
    pub(crate) fn constant(&mut self, t: TypeId, v: Option<&CInit>) -> Result<String, Skip> {
        let t = self.peel(t);
        let canon = self.t.canon(t);
        let scalar =
            self.scalar_of(canon).is_some() || matches!(self.t.get(canon), Type::Pointer(_));
        let v = match v {
            // `{}` is zero.
            Some(CInit::List(items)) if items.is_empty() => None,
            // Braces around a scalar.
            Some(CInit::List(items)) if scalar => match items.as_slice() {
                [(None, x)] => Some(x),
                _ => return Err("excess elements in a scalar initializer".to_owned()),
            },
            // `{0}` reaching an aggregate's first scalar.
            Some(CInit::Scalar(Val::Int(0))) if !scalar => None,
            v => v,
        };
        if let Some(CInit::Compound(ct, inner)) = v {
            if self.t.canon(*ct) != canon {
                return Err("a compound literal of another type".to_owned());
            }
            return self.constant(t, Some(inner));
        }
        // A Nabi enum's value is its variant.
        if let Type::Enum(e) = *self.t.get(canon)
            && let Some((repr, vs)) = self.enum_variants(e)
        {
            let name = self.ty(canon)?;
            let at = match v {
                None => 0,
                Some(CInit::Scalar(Val::Int(n))) => *n,
                _ => return Err(format!("a value of enum `{name}` that is not an integer")),
            };
            let bits = self.size_align(canon).0 * 8;
            let at = crate::enum_value(at, bits, repr.starts_with('u'));
            return vs
                .iter()
                .find(|(x, _)| *x == at)
                .map(|(_, var)| format!("{name}::{var}"))
                .ok_or_else(|| format!("{at} is no value of enum `{name}`"));
        }
        if let Some(s) = self.scalar_of(canon) {
            return match v {
                None => Ok(literal(s, &Val::Int(0)).unwrap_or_default()),
                Some(CInit::Scalar(x)) => {
                    literal(s, x).ok_or_else(|| "a value of another type".to_owned())
                }
                _ => Err("a list for a scalar".to_owned()),
            };
        }
        match self.t.get(canon).clone() {
            Type::Pointer(to) => {
                self.ty(t)?;
                let func = self.function_type(to.ty).is_some();
                let addr = match v {
                    None => 0,
                    Some(CInit::Scalar(Val::Int(a) | Val::Ptr(a))) => *a,
                    _ => return Err("a pointer that is not an address".to_owned()),
                };
                match (func, addr) {
                    (true, 0) => Ok("none".to_owned()),
                    (true, _) => Err("a function pointer that is not null".to_owned()),
                    (false, 0) => Ok("CPtr::null()".to_owned()),
                    (false, a) => Ok(format!("CPtr::from_addr({})", a as u64)),
                }
            }
            Type::Array { elem, len: Some(n) } => {
                let items: &[(Option<String>, CInit)] = match v {
                    None => &[],
                    Some(CInit::List(items)) => items,
                    _ => return Err("an array not initialized by a list".to_owned()),
                };
                if items.len() as u64 > n || items.iter().any(|(f, _)| f.is_some()) {
                    return Err("an array initializer that does not fit".to_owned());
                }
                let zero = self.constant(elem.ty, None)?;
                let mut out = Vec::new();
                for (_, x) in items {
                    out.push(self.constant(elem.ty, Some(x))?);
                }
                if out.iter().all(|x| *x == zero) {
                    return Ok(format!("[{zero}; {n}]"));
                }
                out.resize(n as usize, zero);
                Ok(format!("[{}]", out.join(", ")))
            }
            Type::Record(_) => {
                let (name, fields) = self.fields_of(t, v)?;
                Ok(format!("{name} {{ {} }}", fields.join(", ")))
            }
            _ => Err(format!(
                "type `{}` has no constant form",
                self.t.spell(nabicc_parse::ty::QualType::new(t))
            )),
        }
    }

    /// The name and `field: value`s of struct `t` initialized by `v`.
    pub(crate) fn fields_of(
        &mut self,
        t: TypeId,
        v: Option<&CInit>,
    ) -> Result<(String, Vec<String>), Skip> {
        let t = self.peel(t);
        let Type::Record(r) = self.t.get(self.t.canon(t)).clone() else {
            return Err("not a struct".to_owned());
        };
        let rec = &self.t.records[r as usize];
        if rec.union {
            return Err("a union".to_owned());
        }
        let Some(def) = rec.def.clone() else {
            return Err("an incomplete struct".to_owned());
        };
        let name = self.ty(t)?;
        self.layout(r, &name)
            .map_err(|why| format!("`{name}` is written as bytes ({why})"))?;
        let items: &[(Option<String>, CInit)] = match v {
            None => &[],
            Some(CInit::List(items)) => items,
            _ => return Err(format!("`{name}` not initialized by a list")),
        };
        if def.fields.iter().any(|f| f.anon || f.bits.is_some()) {
            return Err(format!("`{name}` has bitfields or anonymous members"));
        }
        let mut set: Vec<Option<&CInit>> = vec![None; def.fields.len()];
        let mut at = 0;
        for (f, x) in items {
            if let Some(f) = f {
                at = def
                    .fields
                    .iter()
                    .position(|d| d.name.as_deref() == Some(f.as_str()))
                    .ok_or_else(|| format!("`{name}` has no field `{f}`"))?;
            }
            *set.get_mut(at)
                .ok_or_else(|| format!("excess elements for `{name}`"))? = Some(x);
            at += 1;
        }
        let mut fields = Vec::new();
        for (d, x) in def.fields.iter().zip(set) {
            let f = ident(d.name.as_deref().unwrap_or_default());
            let value = self
                .constant(d.ty.ty, x)
                .map_err(|why| format!("field `{f}`: {why}"))?;
            fields.push(format!("{f}: {value}"));
        }
        Ok((name, fields))
    }
}
