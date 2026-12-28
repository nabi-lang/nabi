//! Names of GC types (`--heap-profile`): what follows a `ScanTable` whose
//! version has `TABLE_NAMED`.
//!
//! The text's length in bytes, then the text, zero-padded to words: the
//! type's name (`[T]`: a buffer of `T`), then `\n<offset> <path>` per
//! reference word, its offset as the table counts and the field it is in.
//! The text is part of the table, so types of one layout and two names
//! get two type ids, in every place that compares tables.

use nabic_mir::gc_abi::{HEADER_SIZE, TABLE_NAMED};
use nabic_mir::{ANY_STRUCT, GcSlot, MirModule, MirTy, Target};
use std::fmt::Write as _;

/// Reference words a type names; a larger one's rest have no path.
const MAX_FIELDS: usize = 64;

/// Names the types of a module.
#[derive(Clone, Copy)]
pub struct Names<'a>(&'a MirModule);

impl<'a> Names<'a> {
    /// `None` when `m` is not built with `--heap-profile`.
    #[must_use]
    pub fn of(m: &'a MirModule) -> Option<Self> {
        m.heap_names.is_some().then_some(Self(m))
    }

    /// Those whose `MirTy` has none.
    fn listed(self) -> &'a [(MirTy, String)] {
        self.0.heap_names.as_deref().unwrap_or_default()
    }

    /// `words`, the `ScanTable` of `ty` (`array`: of a buffer of them),
    /// with its name.
    pub fn add(self, words: &mut Vec<u32>, ty: &MirTy, array: bool) {
        let t = &self.0.target;
        let own = self.listed().iter().rfind(|(t, _)| !array && t == ty);
        let mut text = own.map_or_else(|| self.name(ty), |(_, n)| n.clone());
        if array {
            // What a `List` or a `Dict` refers to (`ListHead<T>`), its
            // length and buffers: the list itself, to its user.
            let (k, args) = text.split_at(text.find('<').unwrap_or(text.len()));
            text = match k.strip_suffix("Head") {
                Some(k) if self.head(ty) => format!("{k}{args}"),
                _ => format!("[{text}]"),
            };
        }
        let base = if array { 0 } else { HEADER_SIZE };
        let mut slots = Vec::new();
        t.gc_offsets(ty, 0, &mut slots);
        let mut offs = Vec::new();
        words_of(&slots, t, &mut offs);
        offs.sort_unstable();
        offs.dedup();
        for off in offs.into_iter().take(MAX_FIELDS) {
            let path = self.path(ty, off);
            if !path.is_empty() {
                let _ = write!(text, "\n{} {path}", base + off);
            }
        }
        words[1] |= TABLE_NAMED;
        words.push(text.len() as u32);
        words.extend(text.as_bytes().chunks(4).map(|c| {
            let mut b = [0; 4];
            b[..c.len()].copy_from_slice(c);
            if t.endian == "big" {
                u32::from_be_bytes(b)
            } else {
                u32::from_le_bytes(b)
            }
        }));
    }

    /// `ty` as a user writes it.
    fn name(self, ty: &MirTy) -> String {
        let list = |ts: &[MirTy]| {
            let ts: Vec<String> = ts.iter().map(|t| self.name(t)).collect();
            ts.join(", ")
        };
        if !matches!(ty, MirTy::Struct(..) | MirTy::Prim(_))
            && let Some((_, n)) = self.listed().iter().find(|(t, _)| t == ty)
        {
            return n.clone();
        }
        match ty {
            MirTy::Unit => "()".to_owned(),
            MirTy::Prim(p) => p.name().to_owned(),
            MirTy::Any | MirTy::Struct(ANY_STRUCT, _) => "any".to_owned(),
            MirTy::Struct(id, _) => match self.0.struct_names.get(&id.0) {
                Some((n, _)) => short(n).replace(", RandomState>", ">"),
                None => "struct".to_owned(),
            },
            MirTy::Tuple(ts) => format!("({})", list(ts)),
            MirTy::Array(t, n) => format!("[{}; {n}]", self.name(t)),
            MirTy::Fn(ps, r) => match &**r {
                MirTy::Unit => format!("fn({})", list(ps)),
                r => format!("fn({}) -> {}", list(ps), self.name(r)),
            },
            MirTy::GcRef => "reference".to_owned(),
            MirTy::Union(..) => "union".to_owned(),
        }
    }

    /// `ty` is a sum: `(i32 tag, payload)`, named as one.
    fn sum(self, ty: &MirTy) -> bool {
        let MirTy::Tuple(ts) = ty else { return false };
        matches!(ts.as_slice(), [_, MirTy::Union(..)])
            || ts.len() == 2 && !self.name(ty).starts_with('(')
    }

    /// `ListHead`, `DictHead`.
    fn head(self, ty: &MirTy) -> bool {
        matches!(ty, MirTy::Struct(id, _) if self.library(id.0))
    }

    fn library(self, id: u32) -> bool {
        let names = &self.0.struct_names;
        names
            .get(&id)
            .is_some_and(|(n, _)| nabic_core::in_toolchain(n))
    }

    /// The field of `ty` at byte `off`: `pair.1`, `0.name`, `[2]`. A library type's own fields are left out: the path has what the
    /// program named.
    fn path(self, ty: &MirTy, off: u32) -> String {
        let t = &self.0.target;
        let inside = |ty: &MirTy, at: u32| off >= at && off < at + t.size_align(ty).0.max(1);
        let join = |head: String, ty: &MirTy, at: u32| {
            let rest = self.path(ty, off - at);
            match rest.chars().next() {
                None => head,
                Some(_) if head.is_empty() => rest,
                Some('[') => head + &rest,
                Some(_) => format!("{head}.{rest}"),
            }
        };
        match ty {
            MirTy::Struct(ANY_STRUCT, _) => String::new(),
            // A sum's payload: the value's own path.
            MirTy::Tuple(ts) if self.sum(ty) => {
                let at = t.field_offsets(ty)[1];
                off.checked_sub(at).map_or_default(|o| self.path(&ts[1], o))
            }
            MirTy::Struct(_, ts) | MirTy::Tuple(ts) => {
                let Some((i, at)) = (0..)
                    .zip(t.field_offsets(ty))
                    .find(|&(i, at)| inside(&ts[i], at))
                else {
                    return String::new();
                };
                let name = match ty {
                    MirTy::Struct(id, _) if self.library(id.0) => Some(String::new()),
                    MirTy::Struct(id, _) => self
                        .0
                        .struct_names
                        .get(&id.0)
                        .and_then(|(_, fs)| fs.get(i))
                        .cloned(),
                    _ => None,
                };
                join(name.unwrap_or_else(|| i.to_string()), &ts[i], at)
            }
            MirTy::Array(e, _) => {
                let i = off / t.size_align(e).0.max(1);
                join(format!("[{i}]"), e, i * t.size_align(e).0)
            }
            MirTy::Union(vs, ..) => vs
                .iter()
                .find(|(_, v)| {
                    let mut slots = Vec::new();
                    t.gc_offsets(v, 0, &mut slots);
                    let mut offs = Vec::new();
                    words_of(&slots, t, &mut offs);
                    offs.contains(&off)
                })
                .map_or_default(|(_, v)| self.path(v, off)),
            _ => String::new(),
        }
    }
}

/// The offsets of the reference words of `slots`.
fn words_of(slots: &[GcSlot], t: &Target, out: &mut Vec<u32>) {
    for s in slots {
        match s {
            GcSlot::Word(at, nabic_mir::gc_abi::ANY_SLOT) => out.push(at + t.pointer_width / 8),
            GcSlot::Word(at, _) => out.push(*at),
            GcSlot::Sum(_, vs) => {
                for (_, v) in vs {
                    words_of(v, t, out);
                }
            }
        }
    }
}

/// `path` without the standard library's modules (`List<i64>`); a
/// program's type keeps its own.
fn short(path: &str) -> &str {
    let head = path.split('<').next().unwrap_or(path);
    if !nabic_core::in_toolchain(path) {
        return path;
    }
    head.rfind("::").map_or(path, |i| &path[i + 2..])
}

#[cfg(test)]
mod tests {
    use super::*;
    use nabic_hir::StructId;
    use nabic_ir_common::PrimTy;

    fn text(words: &[u32], from: usize) -> String {
        let n = words[from] as usize;
        let bytes: Vec<u8> = words[from + 1..]
            .iter()
            .flat_map(|w| w.to_le_bytes())
            .collect();
        String::from_utf8(bytes[..n].to_vec()).unwrap()
    }

    #[test]
    fn a_table_carries_its_name_and_fields() {
        let mut m = MirModule {
            target: Target::builtin("x86_64-unknown-linux-gnu"),
            heap_names: Some(Vec::new()),
            ..MirModule::default()
        };
        m.struct_names.insert(
            7,
            (
                "app::Node".to_owned(),
                vec!["val".to_owned(), "next".to_owned(), "name".to_owned()],
            ),
        );
        let node = MirTy::Struct(
            StructId(7),
            vec![
                MirTy::Prim(PrimTy::I64),
                MirTy::GcRef,
                MirTy::Prim(PrimTy::Str),
            ],
        );
        let named = Names::of(&m);
        let t = crate::analysis::scan_table(&node, false, &m.target, named);
        assert_eq!(t[1] >> 16, 2);
        assert_ne!(t[1] & TABLE_NAMED, 0);
        assert_eq!(text(&t, 2 + 2 * 2), "app::Node\n24 next\n32 name");
        let t = crate::analysis::scan_table(&node, true, &m.target, named);
        assert_eq!(text(&t, 2 + 2 * 2), "[app::Node]\n8 next\n16 name");
        let t = crate::analysis::scan_table(&MirTy::Prim(PrimTy::I64), true, &m.target, named);
        assert_eq!(text(&t, 2), "[i64]");
    }

    #[test]
    fn library_paths_are_short() {
        assert_eq!(short("core::collections::list::List<a::B>"), "List<a::B>");
        assert_eq!(short("geom::Point"), "geom::Point");
    }
}
