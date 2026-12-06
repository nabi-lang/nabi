//! References and renames of an item across the files of its package.
//!
//! The item at the cursor is resolved through the package's check; each
//! same-named identifier of every package file is resolved the same way
//! and kept when it names the same declaration. Locals stay with the
//! buffer (`definition::references`).

#[allow(clippy::wildcard_imports)]
use crate::*;

/// A file's URI, its text now and the name's byte ranges there.
pub(crate) type FileUses = (String, String, Vec<(usize, usize)>);

/// An item's uses: the files that name it, and why it cannot be renamed
/// when it is not the package's own.
pub(crate) struct Uses {
    pub(crate) name: String,
    /// By URI.
    pub(crate) files: Vec<FileUses>,
    pub(crate) foreign: Option<String>,
}

impl<W: Write> Server<W> {
    /// The uses of the item the identifier at `off` of `uri` names;
    /// `None` for a local or a name the check does not resolve.
    pub(crate) fn uses(&self, uri: &str, off: usize) -> Result<Option<Uses>, String> {
        let Some(doc) = self.docs.get(uri) else {
            return Ok(None);
        };
        let text = doc.text.as_str();
        let path = uri_path(uri);
        let key = path.display().to_string();
        let Some((name, start)) = ident_at(text, off) else {
            return Ok(None);
        };
        if is_local(text, &key, name, start) {
            return Ok(None);
        }
        let Some(good) = doc.good.as_ref() else {
            return Ok(None);
        };
        let (fresh, src) = self.package_check(&path, doc, good);
        let a = fresh.as_ref().unwrap_or(good);
        let Some((vtext, voff)) = view(a, &key, text, off) else {
            return Ok(None);
        };
        let Some((def, _, from, to)) = definition_in(Some(a), &key, vtext, voff) else {
            return Ok(None);
        };
        // The package's files: the check's own, and with a library the
        // files it mounts from under `src/`.
        let own = |p: &str| {
            a.sources.iter().any(|f| {
                f.package.is_empty() && a.source_map.file(f.file_id).is_some_and(|(q, _)| q == p)
            }) || src.as_deref().is_some_and(|d| Path::new(p).starts_with(d))
        };
        let foreign = (!own(&def)).then(|| self.origin(&path, &def));
        let owner = ident_at(vtext, voff)
            .and_then(|(_, s)| member_at(a, &key, vtext, name, s))
            .and_then(|m| match m {
                Member::Field(s, _) => Some(owner_name(s).to_owned()),
                Member::Method(_) => None,
            });
        let mut files = Vec::new();
        let mut seen: Vec<&str> = Vec::new();
        for (p, old) in a.source_map.files().iter().filter(|(p, _)| own(p)) {
            if seen.contains(&p.as_str()) {
                continue;
            }
            seen.push(p);
            let mut found = uses_in(a, p, old, name, (&def, from));
            if *p == def {
                found.push((from, to));
            }
            if let Some(owner) = &owner {
                found.extend(field_inits(&parse_doc(old, p), old, owner, name));
            }
            if found.is_empty() {
                continue;
            }
            found.sort_unstable();
            found.dedup();
            files.push(self.now(p, old, found)?);
        }
        files.sort_by(|x, y| x.0.cmp(&y.0));
        Ok(Some(Uses {
            name: name.to_owned(),
            files,
            foreign,
        }))
    }

    /// A check that sees every file of `path`'s package when `good`
    /// does not (`None`: `good` does), and the package's `src/`. With
    /// both root files that is the executable's, which mounts the
    /// library.
    fn package_check(
        &self,
        path: &Path,
        doc: &Doc,
        good: &Analysis,
    ) -> (Option<Analysis>, Option<PathBuf>) {
        let Some(pkg) = nabic_interface::discover(path)
            .ok()
            .filter(|p| !p.anonymous)
        else {
            return (None, None);
        };
        let abs = |p: &Path| std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
        let src = Some(abs(&pkg.dir).join("src"));
        let main = abs(&pkg.root);
        let Some(lib) = pkg.library.as_deref() else {
            return (None, src);
        };
        if good.text_of(&main.display().to_string()).is_some() {
            return (None, src);
        }
        let a = self
            .root(&main, path, &doc.text, Some((&pkg.name, abs(lib))))
            .check(&self.levels);
        (a.hir.is_some().then_some(a), src)
    }

    /// Why the declaration in file `def` is not the package's to rename:
    /// where it comes from.
    fn origin(&self, path: &Path, def: &str) -> String {
        let (externs, _) = self.externs_of(path);
        let dep = externs
            .iter()
            .find(|(_, root)| root.parent().is_some_and(|d| Path::new(def).starts_with(d)));
        match dep {
            Some((name, _)) => format!("it is defined in dependency `{name}`"),
            None => "it is defined in the standard library".to_owned(),
        }
    }

    /// `ranges` of `old`, file `path`'s text in the check, in its text
    /// now (an open buffer's) and the URI to edit it by.
    fn now(&self, path: &str, old: &str, ranges: Vec<(usize, usize)>) -> Result<FileUses, String> {
        let open = self
            .docs
            .iter()
            .find(|(u, _)| uri_path(u) == Path::new(path));
        let Some((uri, d)) = open else {
            return Ok((path_uri(Path::new(path)), old.to_owned(), ranges));
        };
        if d.text == old {
            return Ok((uri.clone(), old.to_owned(), ranges));
        }
        let delta = Delta::new(old, &d.text);
        let moved: Option<Vec<_>> = ranges
            .into_iter()
            .map(|(s, e)| Some((delta.to_new(s)?, delta.to_new(e)?)))
            .collect();
        let moved = moved.ok_or_else(|| format!("{path} changed since the last check"))?;
        Ok((uri.clone(), d.text.clone(), moved))
    }
}

/// Is the identifier `name` at `start` a local or a binding of one?
fn is_local(text: &str, key: &str, name: &str, start: usize) -> bool {
    let program = parse_doc(text, key);
    binding_at(&program, text, name, start) || resolve_local(&program, start).is_some()
}

fn binding_at(program: &nabic_ast::Program, text: &str, name: &str, start: usize) -> bool {
    locals(program, usize::MAX).binds.iter().any(|(n, at)| {
        n == name && name_range(text, at.start as usize, name).is_some_and(|r| r.0 == start)
    })
}

/// The identifiers `name` of file `key` (`text` in `a`) that name the
/// declaration at byte `def.1` of file `def.0`.
fn uses_in(
    a: &Analysis,
    key: &str,
    text: &str,
    name: &str,
    def: (&str, usize),
) -> Vec<(usize, usize)> {
    let (tokens, _) = Lexer::new(text, key.to_owned()).lex_all();
    let program = parse_doc(text, key);
    let binds: Vec<usize> = locals(&program, usize::MAX)
        .binds
        .iter()
        .filter(|(n, _)| n == name)
        .filter_map(|(_, at)| name_range(text, at.start as usize, name).map(|r| r.0))
        .collect();
    tokens
        .iter()
        .filter(|t| matches!(&t.kind, TokenKind::Ident(n) if n == name))
        .map(|t| (t.span.start as usize, t.span.end as usize))
        .filter(|(s, _)| !binds.contains(s))
        .filter(|&(s, _)| {
            definition_with(Some(a), key, text, &program, s)
                .is_some_and(|(f, _, from, _)| f == def.0 && from == def.1)
        })
        .collect()
}
