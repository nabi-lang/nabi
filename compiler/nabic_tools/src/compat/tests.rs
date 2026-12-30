//! Old and new sources of a package `k`, and what the new one breaks.

use crate::compat::{Report, compare, shape, wire::Wire};
use crate::doc::model::File;
use crate::doc::sig::Texts;
use nabic_interface::SourceFile;
use std::path::PathBuf;

/// The API text of package `k` made of `files` (module path, source).
fn api(files: &[(&str, &str)]) -> String {
    let parsed: Vec<SourceFile> = files
        .iter()
        .map(|(m, src)| {
            let (tokens, _) = nabic_lexer::Lexer::new(src, "a.nabi").lex_all();
            let (p, diags) = nabic_parser::parse_program(&tokens, "a.nabi");
            assert!(diags.is_empty(), "{src}: {diags:?}");
            SourceFile {
                path: PathBuf::from(format!("{m}.nabi")),
                file_id: 0,
                package: String::new(),
                module: (m.split('/').filter(|s| !s.is_empty()))
                    .map(str::to_owned)
                    .collect(),
                attrs: p.attrs,
                items: p.items,
                all_items: Vec::new(),
                stmts: Vec::new(),
                expanded: Vec::new(),
                meta_names: Vec::new(),
                template_names: Vec::new(),
            }
        })
        .collect();
    let files: Vec<File<'_>> = parsed
        .iter()
        .map(|f| File {
            root: "k".to_owned(),
            dir: "k".to_owned(),
            rel: f.module.clone(),
            file: f,
            src: String::new(),
        })
        .collect();
    shape::api("k", &files, &Texts(&[])).put().to_string()
}

fn diff(old: &[(&str, &str)], new: &[(&str, &str)]) -> Report {
    compare(&api(old), &api(new)).unwrap()
}

fn lines(r: &Report) -> Vec<String> {
    (r.breaking.iter())
        .map(|c| format!("{}: {}", c.path, c.what))
        .collect()
}

/// Nothing breaks from `old` to `new`.
#[track_caller]
fn fine(old: &str, new: &str) {
    let r = diff(&[("", old)], &[("", new)]);
    assert!(r.breaking.is_empty(), "{old}\n{new}\n{:#?}", r.breaking);
}

/// `new` breaks `old` in the one way `want` (`path: what`) starts.
#[track_caller]
fn breaks(old: &str, new: &str, want: &str) {
    let got = lines(&diff(&[("", old)], &[("", new)]));
    assert!(
        got.len() == 1 && got[0].starts_with(want),
        "{old}\n{new}\nwant {want}\ngot {got:#?}"
    );
}

#[test]
fn functions() {
    let f = "pub fn f(a: i32, b: str) -> i32 { a }";
    for (new, want) in [
        ("", "function removed"),
        ("fn f(a: i32, b: str) -> i32 { a }", "function removed"),
        ("pub fn f(a: i32) -> i32 { a }", "parameter `b` was removed"),
        ("pub fn f(b: str) -> i32 { 1 }", "parameter `a` was removed"),
        (
            "pub fn f(b: str, a: i32) -> i32 { a }",
            "the parameters are in another order",
        ),
        (
            "pub fn f(x: i32, b: str) -> i32 { x }",
            "parameter `a` is `x` now: calls may name it",
        ),
        (
            "pub fn f((x, y): i32, b: str) -> i32 { 1 }",
            "parameter `a` is a pattern now",
        ),
        (
            "pub fn f(a: i64, b: str) -> i32 { 1 }",
            "the type of parameter `a` changed",
        ),
        (
            "pub fn f(ref a: i32, b: str) -> i32 { 1 }",
            "parameter `a` is `ref` now",
        ),
        (
            "pub fn f(a: i32, b: str, c: i32) -> i32 { a }",
            "parameter `c` was added without a default",
        ),
        (
            "pub fn f(c: i32, a: i32, b: str) -> i32 { a }",
            "parameter `c` was added before `a`",
        ),
        (
            "pub fn f(a: i32, b: str) -> i64 { 1 }",
            "the return type changed",
        ),
        ("pub fn f(a: i32, b: str) { }", "the return type changed"),
        (
            "pub fn f(a: i32, b: str) throws -> i32 { a }",
            "it throws now",
        ),
        (
            "pub async fn f(a: i32, b: str) -> i32 { a }",
            "it is `async` now",
        ),
        (
            "pub unsafe fn f(a: i32, b: str) -> i32 { a }",
            "it is `unsafe` now",
        ),
        (
            "pub fn f<T>(a: i32, b: str) -> i32 { a }",
            "a generic parameter was added",
        ),
        ("pub static f: i32 = 1;", "was a function, is a static now"),
        ("pub struct f {}", "was a function, is a struct now"),
    ] {
        breaks(f, new, &format!("k::f: {want}"));
    }
    for new in [
        "/// Docs.\n#[deprecated(\"use g\")]\npub fn f(\n    a: i32,\n    b: str,\n) -> i32 {\n    1\n}",
        "pub const fn f(a: i32, b: str) -> i32 { a }",
        "pub fn f(a: i32, b: str, c: i32 = 1) -> i32 { a }",
        "pub fn f(a: i32, b: str = \"x\") -> i32 { a }",
        "pub fn f(a: i32, b: str) -> i32 { a }\npub fn g() {}",
    ] {
        fine(f, new);
    }
    breaks(
        "pub const fn f() -> i32 { 1 }",
        "pub fn f() -> i32 { 1 }",
        "k::f: it is not `const` any more",
    );
    breaks(
        "pub fn f(a: i32 = 1) {}",
        "pub fn f(a: i32) {}",
        "k::f: parameter `a` has no default any more",
    );
    fine("pub fn f(a: i32 = 1) {}", "pub fn f(a: i32 = 2) {}");
    fine("pub fn f() {}", "pub fn f() -> () {}");
    fine(
        "pub fn f() throws (A | B) -> i32 { 1 }",
        "pub fn f() throws (B | A) -> i32 { 1 }",
    );
    breaks(
        "pub fn f() throws (A | B) -> i32 { 1 }",
        "pub fn f() throws -> i32 { 1 }",
        "k::f: what it throws changed",
    );
    fine(
        "pub fn f(a: i32 | str | none) {}",
        "pub fn f(a: none | str | i32) {}",
    );
    // `f(1) { .. }` fills the last parameter.
    breaks(
        "pub fn f(a: i32, g: fn(i32) -> i32) {}",
        "pub fn f(a: i32, g: fn(i32) -> i32, n: i32 = 1) {}",
        "k::f: parameter `n` was added after `g`",
    );
}

#[test]
fn generics() {
    fine(
        "pub fn f<T>(a: T) -> T { a }",
        "pub fn f<U>(a: U) -> U { a }",
    );
    fine(
        "pub fn f<T: A + B>(a: T) {}",
        "pub fn f<U>(a: U) where U: B {}",
    );
    fine("pub fn f<T: A>(a: T) {}", "pub fn f<T>(a: T) where T: A {}");
    breaks(
        "pub fn f<T: A>(a: T) {}",
        "pub fn f<T: A + B>(a: T) {}",
        "k::f: the bound `T: B` was added",
    );
    breaks(
        "pub fn f<T, U>(a: T, b: U) {}",
        "pub fn f<T, U>(a: U, b: T) {}",
        "k::f: the type of parameter `a` changed",
    );
    breaks(
        "pub fn f<T: A>(a: T::Item) {}",
        "pub fn f<U: A>(a: U::Key) {}",
        "k::f: the type of parameter `a` changed",
    );
    fine(
        "pub fn f<T: A>(a: T::Item) {}",
        "pub fn f<U: A>(a: U::Item) {}",
    );
    breaks(
        "pub fn f<const N: usize>(a: [i32; N]) {}",
        "pub fn f<const N: i32>(a: [i32; N]) {}",
        "k::f: a generic parameter changed",
    );
    breaks(
        "pub fn f(a: [i32; 3]) {}",
        "pub fn f(a: [i32; 4]) {}",
        "k::f: the type of parameter `a` changed",
    );
    fine("pub fn f(a: [i32; 3]) {}", "pub fn f(a: [i32; 3usize]) {}");
    fine(
        "pub fn f<const N: usize>(a: A<N, 3>, b: [i32; N]) {}",
        "pub fn f<const M: usize>(a: A<M, 3usize>, b: [i32; M]) {}",
    );
    breaks(
        "pub fn f(a: some A) {}",
        "pub fn f(a: some (A + B)) {}",
        "k::f: the type of parameter `a` changed",
    );
    fine(
        "pub fn f(a: some (A + B)) {}",
        "pub fn f(a: some (B + A)) {}",
    );
    breaks(
        "pub struct S<T> {}",
        "pub struct S<T, U> {}",
        "k::S: a generic parameter was added",
    );
    breaks(
        "pub struct S<T> {}",
        "pub struct S<T: A> {}",
        "k::S: the bound `T: A` was added",
    );
    fine("pub struct S<T: A> {}", "pub struct S<T> {}");
}

#[test]
fn structs() {
    let pair = "pub struct S { pub a: i32; pub b: str; }";
    breaks(
        pair,
        "pub struct S { pub a: i32; }",
        "k::S::b: field removed",
    );
    breaks(
        pair,
        "pub struct S { pub a: i64; pub b: str; }",
        "k::S::a: field's type changed",
    );
    breaks(
        pair,
        "pub struct S { pub a: i32; b: str = \"\"; }",
        "k::S::b: field is not `pub` any more",
    );
    breaks(
        pair,
        "pub struct S { pub a: i32; pub b: str; pub c: i32; }",
        "k::S::c: field added without a default",
    );
    breaks(
        pair,
        "pub struct S { pub a: i32; pub b: str; c: i32; }",
        "k::S::c: field added without a default",
    );
    breaks(
        pair,
        "#[non_exhaustive]\npub struct S { pub a: i32; pub b: str; }",
        "k::S: `#[non_exhaustive]` was added",
    );
    breaks(
        pair,
        "pub struct S(pub i32, pub str);",
        "k::S: was a named struct, is a tuple one now",
    );
    breaks(
        pair,
        "pub enum S { A }",
        "k::S: was a struct, is an enum now",
    );
    fine(pair, "pub struct S { pub b: str; pub a: i32; }");
    fine(
        pair,
        "pub struct S { pub a: i32 = 1; pub b: str; pub c: i32 = 2; }",
    );
    // A field nobody else can give: no literal of it outside.
    let private = "pub struct S { pub a: i32; b: str; }";
    fine(private, "pub struct S { pub a: i32; c: i64; pub d: i32; }");
    // A private field with a default: a literal leaves it out.
    let default = "pub struct S { pub a: i32; b: str = \"\"; }";
    fine(default, "pub struct S { pub a: i32; c: i32 = 1; }");
    breaks(
        default,
        "pub struct S { pub a: i32; b: str; }",
        "k::S::b: field has no default any more",
    );
    // `#[non_exhaustive]` frees patterns, not literals.
    let open = "#[non_exhaustive]\npub struct S { pub a: i32 = 1; }";
    fine(
        open,
        "#[non_exhaustive]\npub struct S { pub a: i32 = 1; pub b: i32 = 2; }",
    );
    breaks(
        open,
        "#[non_exhaustive]\npub struct S { pub a: i32 = 1; pub b: i32; }",
        "k::S::b: field added without a default",
    );
    let tuple = "pub struct S(pub i32);";
    breaks(tuple, "pub struct S(pub i32, i32);", "k::S::1: field added");
    breaks(
        tuple,
        "pub struct S(i32);",
        "k::S::0: field is not `pub` any more",
    );
    fine("pub struct S(i32);", "pub struct S(str, i64);");
    fine("pub struct S(i32);", "pub struct S { a: str; }");
    breaks(
        "pub struct S;",
        "pub struct S {}",
        "k::S: was a unit struct",
    );
}

#[test]
fn enums() {
    let e = "pub enum E { A, B(i32), C { x: i32 } }";
    breaks(e, "pub enum E { A, B(i32) }", "k::E::C: variant removed");
    breaks(
        e,
        "pub enum E { A, B(i64), C { x: i32 } }",
        "k::E::B: variant's payload changed",
    );
    breaks(
        e,
        "pub enum E { A(i32), B(i32), C { x: i32 } }",
        "k::E::A: variant's payload changed",
    );
    breaks(
        e,
        "pub enum E { A, B(i32), C { y: i32 } }",
        "k::E::C: variant's payload changed",
    );
    breaks(
        e,
        "pub enum E { A, B(i32), C { x: i32 }, D }",
        "k::E::D: variant added to an enum",
    );
    breaks(
        e,
        &format!("#[non_exhaustive]\n{e}"),
        "k::E: `#[non_exhaustive]` was added",
    );
    fine(&format!("#[non_exhaustive]\n{e}"), e);
    fine(
        "#[non_exhaustive]\npub enum E { A }",
        "#[non_exhaustive]\npub enum E { B, A }",
    );
}

#[test]
fn traits() {
    let t = "pub trait T { fn a(self) -> i32; fn b(self) {} type I; const N: i32; }";
    for (new, want) in [
        (
            "pub trait T { fn a(self) -> i32; fn b(self) {} type I; const N: i32; fn c(self); }",
            "k::T::c: method added without a default",
        ),
        (
            "pub trait T { fn a(self) -> i32; type I; const N: i32; }",
            "k::T::b: method removed",
        ),
        (
            "pub trait T { fn a(self) -> i32; fn b(self); type I; const N: i32; }",
            "k::T::b: it has no default any more",
        ),
        (
            "pub trait T { fn a(self, n: i32 = 1) -> i32; fn b(self) {} type I; const N: i32; }",
            "k::T::a: parameter `n` was added: every impl must take it",
        ),
        (
            "pub trait T { fn a(self) -> i32; fn b(self) {} type I: A; const N: i32; }",
            "k::T::I: its bounds changed",
        ),
        (
            "pub trait T { fn a(self) -> i32; fn b(self) {} type I; const N: i64; }",
            "k::T::N: its type changed",
        ),
        (
            "pub trait T: A { fn a(self) -> i32; fn b(self) {} type I; const N: i32; }",
            "k::T: its supertraits changed",
        ),
        (
            "#[sealed]\npub trait T { fn a(self) -> i32; fn b(self) {} type I; const N: i32; }",
            "k::T: `#[sealed]` was added",
        ),
    ] {
        breaks(t, new, want);
    }
    fine(
        t,
        "pub trait T { fn a(self) -> i32 { 1 } fn b(self) {} fn c(self) {} type I; const N: i32 = 1; }",
    );
    fine(
        "#[sealed]\npub trait T { fn a(self); }",
        "#[sealed]\npub trait T { fn a(self, n: i32 = 1); fn b(self); }",
    );
    breaks(
        "#[sealed]\npub trait T { fn a(self); }",
        "#[sealed]\npub trait T {}",
        "k::T::a: method removed",
    );
    breaks(
        "pub trait T { fn a<U: A>(self, u: U); }",
        "pub trait T { fn a<U>(self, u: U); }",
        "k::T::a: the bound `U: A` was removed",
    );
}

#[test]
fn values_and_aliases() {
    breaks(
        "pub const A: i32 = 1;",
        "pub const A: i64 = 1;",
        "k::A: its type changed",
    );
    fine("pub const A: i32 = 1;", "pub const A: i32 = 2;");
    breaks(
        "pub static A: i32 = 1;",
        "pub static A: i64 = 1;",
        "k::A: its type changed",
    );
    breaks(
        "pub const A: i32 = 1;",
        "pub static A: i32 = 1;",
        "k::A: was a constant, is a static now",
    );
    breaks(
        "pub type A = i32;",
        "pub type A = i64;",
        "k::A: it stands for another type",
    );
    fine("pub type A<T> = List<T>;", "pub type A<U> = List<U>;");
}

#[test]
fn methods() {
    let s = "pub struct S<T> { x: T; }\nimpl<T> S<T> { pub fn get(self) -> T { self.x } fn own(self) {} }";
    fine(
        s,
        "pub struct S<U> { x: U; }\nimpl<V> S<V> { pub fn get(self) -> V { self.x } }",
    );
    breaks(
        s,
        "pub struct S<T> { x: T; }\nimpl<T> S<T> { }",
        "k::S::get: method removed",
    );
    breaks(
        s,
        "pub struct S<T> { x: T; }\nimpl<T: A> S<T> { pub fn get(self) -> T { self.x } }",
        "k::S::get: the bound `T: A` was added",
    );
    breaks(
        s,
        "pub struct S<T> { x: T; }\nimpl S<i32> { pub fn get(self) -> i32 { self.x } }",
        "k::S::get: it is of other type arguments now",
    );
    breaks(
        s,
        "pub struct S<T> { x: T; }\nimpl<T> S<T> { pub fn get(ref self) -> T { self.x } }",
        "k::S::get: parameter `self` is `ref` now",
    );
    let i = "pub struct S<T> { x: T; }\nimpl S<i32> { pub fn n(self) -> i32 { 1 } }";
    fine(
        i,
        "pub struct S<T> { x: T; }\nimpl<T> S<T> { pub fn n(self) -> i32 { 1 } }",
    );
    // `Self` is the type.
    fine(
        "pub struct S {}\nimpl S { pub fn new() -> S { S {} } pub const A: S = S {}; }",
        "pub struct S {}\nimpl S { pub fn new() -> Self { S {} } pub const A: Self = S {}; }",
    );
}

#[test]
fn trait_impls() {
    let s = "pub struct S<T> {}\npub trait A { type I; }\nimpl<T> A for S<T> { type I = T; }\n\
             impl Debug for S<i32> {}\nimpl A for i32 { type I = str; }";
    fine(
        s,
        "impl A for i32 { type I = str; }\nimpl Debug for S<i32> {}\npub trait A { type I; }\n\
         impl<U> A for S<U> { type I = U; }\npub struct S<T> {}\nimpl Clone for S<i32> {}",
    );
    for (new, want) in [
        (
            s.replace("impl Debug for S<i32> {}\n", ""),
            "k::S: impl removed",
        ),
        (
            s.replace("\nimpl A for i32 { type I = str; }", ""),
            "k::A: impl removed",
        ),
        (
            s.replace("impl<T> A for S<T>", "impl<T: B> A for S<T>"),
            "k::S: the bound `T: B` was added",
        ),
        (
            s.replace("type I = T;", "type I = i32;"),
            "k::S: its associated type `I` changed",
        ),
        (
            format!("{s}\nimpl !Send for S<i32> {{}}"),
            "k::S: negative impl added",
        ),
    ] {
        breaks(s, &new, want);
    }
    // The type gone says it all.
    breaks(
        "pub struct S {}\nimpl Debug for S {}",
        "",
        "k::S: struct removed",
    );
    // A private type's or trait's impls are nobody's.
    fine("struct S {}\nimpl Debug for S {}", "");
}

/// Where a declaration is does not matter, only the paths to it.
#[test]
fn moves_and_re_exports() {
    let old = [
        (
            "",
            "mod buf;\npub use buf::Buf;\npub mod io;\npub use Buf as B;",
        ),
        (
            "buf",
            "pub struct Buf {}\nimpl Buf { pub fn new() -> Buf { Buf {} } }\npub fn hidden() {}",
        ),
        ("io", "use pkg::Buf;\npub fn read(ref b: Buf) {}"),
    ];
    let moved = [
        (
            "",
            "mod store;\npub use store::{Buf, Buf as B};\npub mod io;",
        ),
        ("store", "pub mod inner;\npub use inner::*;"),
        ("store/inner", "pub struct Buf {}"),
        (
            "io",
            "pub fn read(ref b: pkg::store::inner::Buf) {}\nimpl pkg::B { pub fn new() -> pkg::B { pkg::B {} } }",
        ),
    ];
    assert_eq!(lines(&diff(&old, &moved)), [""; 0]);
    // Another type of the same name is another type.
    let other = [
        (
            "",
            "mod buf;\npub use buf::Buf;\npub mod io;\npub use Buf as B;",
        ),
        old[1],
        ("io", "pub struct Buf {}\npub fn read(ref b: Buf) {}"),
    ];
    assert_eq!(
        lines(&diff(&old, &other)),
        ["k::io::read: the type of parameter `b` changed"]
    );
    // A module gone is one line; a re-export too.
    let less = [("", "mod buf;\npub use buf::Buf;"), old[1]];
    assert_eq!(
        lines(&diff(&old, &less)),
        [
            "k::io: module removed",
            "k::B: struct moved to `k::Buf`; keep a `pub use` at the old path"
        ]
    );
    // A break in a type shows once, at its shortest path.
    let broken = [old[0], ("buf", "pub struct Buf {}"), old[2]];
    assert_eq!(lines(&diff(&old, &broken)), ["k::B::new: method removed"]);
    // Another package's item.
    breaks(
        "pub use json::Value;",
        "pub use json::Number as Value;",
        "k::Value: is another item now",
    );
    fine("pub use json::Value;", "pub use json::{Number, Value};");
    fine("pub fn f(a: some (A + B)) {}", "pub fn f(a: some A) {}");
}

/// What `#[doc(hidden)]` hides is no promise; hiding it breaks nobody.
#[test]
fn hidden() {
    fine("#[doc(hidden)]\npub fn f() {}", "");
    fine("pub fn f() {}", "#[doc(hidden)]\npub fn f() {}");
    fine("#[doc(hidden)]\npub mod m { pub fn f() {} }", "");
    fine(
        "pub struct S {}\nimpl S { #[doc(hidden)] pub fn f(self) {} }",
        "pub struct S {}",
    );
}

#[test]
fn extern_and_union() {
    breaks(
        "extern \"C\" { pub fn f(a: i32) -> i32; }",
        "extern \"C\" { pub fn f(a: i64) -> i32; }",
        "k::f: the type of parameter `a` changed",
    );
    breaks("extern \"C\" { pub fn f(); }", "", "k::f: function removed");
    fine(
        "pub union U { pub a: i32; pub b: f32; }",
        "pub union U { pub a: i32; pub b: f32; pub c: u8; }",
    );
}

#[test]
fn additions_are_counted() {
    let r = diff(
        &[("", "pub struct S {}\n#[non_exhaustive]\npub enum E { A }")],
        &[(
            "",
            "pub struct S {}\nimpl S { pub fn f(self) {} }\n#[non_exhaustive]\npub enum E { A, B }\npub fn g() {}",
        )],
    );
    assert_eq!((r.breaking.len(), r.added), (0, 3));
}

/// The signatures a change shows.
#[test]
fn signatures() {
    let r = diff(
        &[("", "pub fn f(a: i32) -> i32 { a }")],
        &[("", "pub fn f(a: i32, b: str) -> i32 { a }")],
    );
    let c = &r.breaking[0];
    assert_eq!(c.old, "pub fn f(a: i32) -> i32");
    assert_eq!(c.new, "pub fn f(a: i32, b: str) -> i32");
}
