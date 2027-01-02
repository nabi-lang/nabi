//! `nabi bindgen`.

#[allow(clippy::wildcard_imports)]
use crate::tools::*;

/// `nabi bindgen <args>` in `dir`.
pub(crate) fn bindgen(dir: &Path, args: &[&str]) -> Output {
    let mut args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
    if !args.iter().any(|a| a == "--target") {
        let dirs = host_c_includes();
        if !dirs.is_empty() && !args.iter().any(|a| a == "--") {
            args.push("--".into());
        }
        for d in dirs {
            args.extend(["-isystem".into(), d.to_string_lossy().into_owned()]);
        }
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    nabi_in(None, dir, &[&["bindgen"], &args[..]].concat())
}

/// Linux: the host C compiler's include directories but those of its
/// built-in headers (nabic has its own), for the C library headers the
/// FHS defaults miss (`NixOS` has no `/usr/include`). FreeBSD: base's
/// `/usr/include`.
pub(crate) fn host_c_includes() -> Vec<PathBuf> {
    if cfg!(target_os = "freebsd") {
        return vec![PathBuf::from("/usr/include")];
    }
    if !cfg!(target_os = "linux") {
        return Vec::new();
    }
    let Ok(out) = Command::new("cc")
        .args(["-xc", "-E", "-v", "-"])
        .stdin(std::process::Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    text(&out.stderr)
        .lines()
        .skip_while(|l| !l.starts_with("#include <...>"))
        .skip(1)
        .take_while(|l| l.starts_with(' '))
        .map(|l| PathBuf::from(l.trim()))
        // Not the compiler's own headers (stddef.h without stdio.h); musl
        // keeps a stddef.h of its own beside stdio.h.
        .filter(|d| !d.join("stddef.h").is_file() || d.join("stdio.h").is_file())
        .collect()
}

pub(crate) const BINDGEN_H: &str = r#"#include <stddef.h>
#include <stdint.h>
#include <stdio.h>

#define TINY_VERSION 3
#define TINY_NAME "tiny"
#define TINY_MASK (1u << 4)
#define TINY_BIG 0xffffffffffffffffULL
#define TINY_NEG (-2)
#define TINY_PI 3.25
#define TINY_SUM (TINY_VERSION + 4)
#define TINY_FN(x) ((x) + 1)
#define TINY_API

typedef int32_t tiny_id;
typedef struct tiny_point { int x; int y; } tiny_point;
typedef struct { double w, h; } tiny_size;
struct tiny_opaque;
typedef struct tiny_opaque tiny_handle;
enum tiny_color { TINY_RED, TINY_GREEN = 5, TINY_BLUE };
typedef enum { TINY_A = -1, TINY_B = 7 } tiny_mode;
enum { TINY_ANON_X = 100 };
union tiny_value { int i; float f; uint8_t bytes[8]; };
struct tiny_flags { unsigned a : 3; unsigned b : 5; int c; unsigned d : 1; };
struct tiny_nested { struct { int u, v; } inner; union { long long l; char c; }; int tail[]; };
#pragma pack(push, 1)
struct tiny_packed { char c; int i; };
#pragma pack(pop)
struct tiny_aligned { _Alignas(16) char c; };
typedef int (*tiny_cb)(int, void *);
typedef void tiny_fn_t(int);

extern int tiny_counter;
extern const char *const tiny_names[];

tiny_point tiny_add(tiny_point a, tiny_point b);
int tiny_apply(tiny_cb cb, void *data, int n);
size_t tiny_len(const char *s);
int tiny_sum(int n, ...);
tiny_handle *tiny_open(const char *path, FILE *log);
int tiny_close(tiny_handle *h);
void tiny_on(tiny_fn_t *f);
static inline int tiny_twice(int x) { return 2 * x; }
int match(int type, int fn);
enum tiny_color tiny_next(enum tiny_color c, tiny_mode m);
size_t tiny_size_of(int which);
"#;

pub(crate) const BINDGEN_C: &str = r#"#include "tiny.h"
#include <stdarg.h>
#include <string.h>

int tiny_counter = 41;
const char *const tiny_names[] = {"zero", "one"};

struct tiny_opaque { int fd; };
static struct tiny_opaque the_handle = {9};

tiny_point tiny_add(tiny_point a, tiny_point b) {
    tiny_point r = {a.x + b.x, a.y + b.y};
    return r;
}

int tiny_apply(tiny_cb cb, void *data, int n) { return cb ? cb(n, data) : -1; }

size_t tiny_len(const char *s) { return strlen(s); }

int tiny_sum(int n, ...) {
    va_list ap;
    int s = 0;
    va_start(ap, n);
    for (int i = 0; i < n; i++) s += va_arg(ap, int);
    va_end(ap);
    return s;
}

tiny_handle *tiny_open(const char *path, FILE *log) {
    (void)log;
    return path ? &the_handle : 0;
}

int tiny_close(tiny_handle *h) { return h->fd; }

void tiny_on(tiny_fn_t *f) { f(7); }

int match(int type, int fn) { return type * 10 + fn; }

enum tiny_color tiny_next(enum tiny_color c, tiny_mode m) { return m == TINY_B ? TINY_BLUE : c; }

size_t tiny_size_of(int which) {
    size_t sizes[] = {sizeof(struct tiny_flags), sizeof(struct tiny_nested),
                      sizeof(struct tiny_packed), sizeof(struct tiny_aligned),
                      sizeof(union tiny_value), sizeof(tiny_size)};
    return sizes[which];
}
"#;

pub(crate) const BINDGEN_NABI: &str = r#"mod tiny_sys;
use tiny_sys::*;
use bare::ffi::CString;
use bare::mem::size_of;
use bare::ptr::CPtr;

extern "C" fn twice(n: c_int, data: CPtr<c_void>) -> c_int {
    n * 2 + (data.addr() as i32)
}

extern "C" fn seen(x: i32) {
    println(f"seen {x}");
}

fn main() {
    println(f"{TINY_VERSION} {TINY_NAME} {TINY_MASK} {TINY_BIG} {TINY_SUM} {TINY_NEG} {TINY_PI}");
    let p = unsafe { tiny_add(tiny_point { x: 1, y: 2 }, tiny_point { x: 10, y: 20 }) };
    println(f"add {p.x} {p.y}");
    println(f"apply {unsafe { tiny_apply(twice, CPtr::null(), 21) }}");
    let s = try! CString::new("hello");
    let path = CPtr::from_const(s.as_ptr());
    println(f"len {unsafe { tiny_len(path) }} sum {unsafe { tiny_sum(3, 1, 2, 3) }}");
    let h = unsafe { tiny_open(path, CPtr::null()) };
    println(f"open {h.is_null()} {unsafe { tiny_close(h) }}");
    unsafe { tiny_on(seen) };
    println(f"match {unsafe { match_(4, 2) }}");
    let next = unsafe { tiny_next(TINY_RED, tiny_mode::TINY_B) };
    println(f"next {next:?} {TINY_GREEN as i64} {TINY_A as i32} {TINY_ANON_X}");
    println(f"counter {unsafe { tiny_counter }}");
    let nabi = [size_of::<tiny_flags>(), size_of::<tiny_nested>(), size_of::<tiny_packed>(), size_of::<tiny_aligned>(), size_of::<tiny_value>(), size_of::<tiny_size>()];
    let same = 0;
    for i in 0..6 {
        if nabi[i] == unsafe { tiny_size_of(i as i32) } {
            same += 1;
        }
    }
    println(f"sizes {same} of 6");
}
"#;

/// Bindings to a small C library: generated, compiled and run against
/// it, their layouts checked against clang's `sizeof`.
#[test]
fn bindgen_binds_a_c_library() {
    let env = setup();
    if crate::tools::test_target().is_some() {
        return;
    }
    let dir = scratch("bindgen");
    put(dir.join("tiny.h"), BINDGEN_H).unwrap();
    put(dir.join("tiny.c"), BINDGEN_C).unwrap();
    put(dir.join("app/src/main.nabi"), BINDGEN_NABI).unwrap();
    let out = bindgen(&dir, &["tiny.h", "-o", "app/src/tiny_sys.nabi"]);
    assert_exit(&out, 0);
    let nabi = fs::read_to_string(dir.join("app/src/tiny_sys.nabi")).unwrap();
    for want in [
        "use bare::ptr::CPtr;",
        "pub const TINY_NAME: str = \"tiny\";",
        "pub const TINY_SUM: i32 = 7;",
        "#[repr(C)]\npub struct tiny_point {\n    pub x: c_int;\n    pub y: c_int;\n}",
        "pub type tiny_id = i32;",
        "pub struct tiny_opaque;",
        "pub type tiny_handle = tiny_opaque;",
        "pub union tiny_value {",
        "pub _bitfield0: [u8; 4];",
        "#[repr(packed)]\npub struct tiny_packed {",
        "#[repr(C, align(16))]\npub struct tiny_aligned {",
        "pub _anon0: tiny_nested_anon0;",
        "pub tail: [c_int; 0];",
        "pub type tiny_cb = unsafe extern \"C\" fn(c_int, CPtr<c_void>) -> c_int | none;",
        "// skipped fn `tiny_twice`: static or inline, no symbol to link",
        "pub static tiny_names: [CPtr<c_char>; 0];",
        "pub static mut tiny_counter: c_int;",
        "pub fn tiny_sum(n: c_int, ...) -> c_int;",
        "pub fn tiny_on(f: unsafe extern \"C\" fn(c_int) | none);",
        "#[link_name = \"match\"]\n    pub fn match_(type_: c_int, fn_: c_int) -> c_int;",
        "pub fn tiny_len(s: CPtr<c_char>) -> usize;",
    ] {
        assert!(nabi.contains(want), "missing {want:?} in:\n{nabi}");
    }
    // An enum of small values is `int` under MSVC, `unsigned int` elsewhere.
    let repr = if cfg!(target_env = "msvc") {
        "i32"
    } else {
        "u32"
    };
    for want in [
        format!(
            "#[repr({repr})]\n#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]\n\
             pub enum tiny_color {{\n    TINY_RED = 0,\n    TINY_GREEN = 5,\n    TINY_BLUE = 6,\n}}\n"
        ),
        "pub const TINY_GREEN: tiny_color = tiny_color::TINY_GREEN;".to_owned(),
        "#[repr(i32)]\n#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]\n\
         pub enum tiny_mode {\n    TINY_A = -1,\n    TINY_B = 7,\n}\n"
            .to_owned(),
    ] {
        assert!(nabi.contains(&want), "missing {want:?} in:\n{nabi}");
    }
    // `FILE` comes along from <stdio.h>, the rest of it does not.
    assert!(
        nabi.contains("pub type FILE = ") || nabi.contains("pub struct FILE"),
        "{nabi}"
    );
    assert!(!nabi.contains("fn printf"), "{nabi}");

    // The library, as the platform's archive; position-independent, as
    // a PIE needs (FreeBSD's clang does not default to it).
    let run_ok = |c: &mut Command| assert_exit(&c.current_dir(&dir).output().unwrap(), 0);
    let pic: &[&str] = if cfg!(windows) { &[] } else { &["-fPIC"] };
    run_ok(
        Command::new("clang")
            .args(pic)
            .args(["-c", "tiny.c", "-o", "tiny.o"]),
    );
    if cfg!(windows) {
        run_ok(Command::new("lib").args(["/nologo", "/OUT:tiny.lib", "tiny.o"]));
    } else {
        run_ok(Command::new("ar").args(["rcs", "libtiny.a", "tiny.o"]));
    }
    let lib_dir = dir.to_str().unwrap();
    assert_exit(
        &nabi_in(
            Some(&env),
            &dir,
            &["-q", "build", "app", "-L", lib_dir, "-l", "static=tiny"],
        ),
        0,
    );
    let run = Command::new(dir.join("app/target/debug").join(exe_name("app")))
        .output()
        .unwrap();
    assert_exit(&run, 0);
    assert_eq!(
        text(&run.stdout),
        "3 tiny 16 18446744073709551615 7 -2 3.25\nadd 11 22\napply 42\nlen 5 sum 6\n\
         open false 9\nseen 7\nmatch 42\nnext TINY_BLUE 5 -1 100\ncounter 41\n\
         sizes 6 of 6\n"
    );

    // A header clang rejects is its error, exit 1.
    put(dir.join("bad.h"), "int f(;\n").unwrap();
    let out = bindgen(&dir, &["bad.h"]);
    assert_exit(&out, 1);
    assert!(
        text(&out.stderr).contains("bad.h:1:7: error"),
        "{}",
        text(&out.stderr)
    );
}

pub(crate) const BINDGEN_UNSUPPORTED_H: &str = r"#include <stddef.h>
typedef int (*vcb)(const char *fmt, ...);
__int128 add128(__int128 a);
unsigned __int128 uadd128(unsigned __int128 a);
_Float16 half(_Float16 x);
long double ld(long double x);
struct wide { long double x; int y; };
struct inner { __int128 v; };
struct outer { struct inner i; int k; };
struct plain { int a; double b; };
void take_wide(struct wide w);
void take_wide_ptr(struct wide *w);
struct outer give_outer(void);
void take_plain(struct plain p, size_t n);
typedef void (*wide_cb)(struct wide);
struct has_vcb { vcb f; int n; };
int use_vcb(vcb f);
#define LD_ONE 1.0L
#define HALF_ONE 1.0f16
";

/// Types nabi cannot express are skipped; a struct holding one is opaque
/// bytes; `_Float16` is `f16`. A cross target gets only clang's own
/// headers.
#[test]
fn bindgen_skips_what_nabi_cannot_express() {
    if crate::tools::test_target().is_some() {
        return;
    }
    let dir = scratch("bindgen_unsupported");
    put(dir.join("u.h"), BINDGEN_UNSUPPORTED_H).unwrap();
    put(dir.join("app/src/main.nabi"), "mod u;\n\nfn main() {}\n").unwrap();
    let t = "x86_64-unknown-linux-gnu";
    let out = bindgen(&dir, &["u.h", "--target", t, "-o", "app/src/u.nabi"]);
    assert_exit(&out, 0);
    let b = fs::read_to_string(dir.join("app/src/u.nabi")).unwrap();
    for want in [
        "// skipped typedef `vcb`: a variadic function pointer\n",
        "// skipped fn `add128`: type `__int128` has no nabi form\n",
        "// skipped fn `uadd128`: type `unsigned __int128` has no nabi form\n",
        "    pub fn half(x: f16) -> f16;\n",
        "// skipped fn `ld`: type `long double` has no nabi form\n",
        "// `wide` as bytes (field `x`: type `long double` has no nabi form)\n\
         #[repr(C, align(16))]\npub struct wide {\n    pub _opaque: [u8; 32];\n}\n",
        "#[repr(C)]\npub struct outer {\n    pub i: inner;\n    pub k: c_int;\n}\n",
        "// skipped fn `take_wide`: `wide` is passed by value but written as bytes (field `x`: \
         type `long double` has no nabi form)\n",
        "// skipped fn `give_outer`: `inner` is passed by value but written as bytes (field `v`: \
         type `__int128` has no nabi form)\n",
        "// skipped typedef `wide_cb`: `wide` is passed by value but written as bytes",
        "// `has_vcb` as bytes (field `f`: `vcb` is a variadic function pointer)\n",
        "// skipped fn `use_vcb`: `vcb` is a variadic function pointer\n",
        "    pub fn take_wide_ptr(w: CPtr<wide>);\n",
        "    pub fn take_plain(p: plain, n: usize);\n",
    ] {
        assert!(b.contains(want), "lacks {want:?}:\n{b}");
    }
    assert!(!b.contains("LD_ONE") && !b.contains("HALF_ONE"), "{b}");
    assert_exit(
        &nabi_in(None, &dir.join("app"), &["-q", "check", "--target", t]),
        0,
    );

    // wasm32-wasip2 is never this machine: its headers are given. Given
    // some, the toolchain's sysroot (there or not) is not used.
    put(dir.join("s.h"), "#include <stdio.h>\nint f(FILE *f);\n").unwrap();
    fs::create_dir(dir.join("inc")).unwrap();
    let inc = dir.join("inc");
    let args = [
        "s.h",
        "--target",
        "wasm32-wasip2",
        "--",
        "-isystem",
        inc.to_str().unwrap(),
    ];
    let out = bindgen(&dir, &args);
    assert_exit(&out, 1);
    assert!(
        text(&out.stderr).contains(
            "'stdio.h' file not found\nnote: wasm32-wasip2 is not this machine's platform, so its \
             system headers are not used; give the target's after `--` (`-isystem <dir>` or \
             `--sysroot <dir>`)"
        ),
        "{}",
        text(&out.stderr)
    );
    put(dir.join("inc/stdio.h"), "typedef struct _IO_FILE FILE;\n").unwrap();
    let out = bindgen(&dir, &args);
    assert_exit(&out, 0);
    assert!(
        text(&out.stdout).contains("    pub fn f(f: CPtr<FILE>) -> c_int;\n"),
        "{}",
        text(&out.stdout)
    );
}

/// System headers bind (with what they include from their own tree)
/// into declarations nabic accepts.
#[test]
fn bindgen_binds_system_headers() {
    if crate::tools::test_target().is_some() {
        return;
    }
    // Where the host's C headers are.
    let mut dirs: Vec<PathBuf> = Vec::new();
    if cfg!(windows) {
        dirs.extend(std::env::split_paths(
            &std::env::var_os("INCLUDE").unwrap_or_default(),
        ));
    } else if cfg!(target_os = "macos") {
        let sdk = Command::new("xcrun")
            .arg("--show-sdk-path")
            .output()
            .unwrap();
        dirs.push(PathBuf::from(text(&sdk.stdout).trim()).join("usr/include"));
    } else {
        dirs = host_c_includes();
    }
    let dir = scratch("bindgen_sys");
    let mut bound = 0;
    for h in [
        "stdio.h", "stdlib.h", "string.h", "math.h", "time.h", "zlib.h",
    ] {
        // The C library's own header, not a wrapper that defers to it
        // (Alpine's fortify-headers come first in cc's search list).
        let Some(path) = dirs
            .iter()
            .map(|d| d.join(h))
            .find(|p| fs::read_to_string(p).is_ok_and(|c| !c.contains("#include_next")))
        else {
            continue;
        };
        let pkg = dir.join(h.replace('.', "_"));
        put(pkg.join("src/main.nabi"), "mod b;\n\nfn main() {}\n").unwrap();
        let out = pkg.join("src/b.nabi");
        let args = [path.to_str().unwrap(), "-o", out.to_str().unwrap()];
        let made = bindgen(&dir, &args);
        assert_exit(&made, 0);
        let b = fs::read_to_string(&out).unwrap();
        assert!(b.contains("extern \"C\" {"), "{h}:\n{b}");
        assert_exit(&nabi_in(None, &pkg, &["-q", "check"]), 0);
        bound += 1;
    }
    assert!(bound >= 3, "found only {bound} of the headers in {dirs:?}");
}

/// A header shaped like webgpu.h and SDL3's: flag constants as `static
/// const`, `*_INIT` compound-literal macros, function-like macros, and a
/// `static inline` function.
pub(crate) const BINDGEN_GAME_H: &str = r"#include <math.h>
#include <stddef.h>
#include <stdint.h>

#define _game_COMMA ,
#define _game_MAKE_INIT(type, value) ((type) value)
#define _game_ZERO {0}
#define GAME_STRLEN SIZE_MAX
#define GAME_POS_CENTERED 0x2FFF0000u
#define GAME_POS_CENTERED_DISPLAY(x) (GAME_POS_CENTERED | (x))
#define GAME_MIN(a, b) ((a) < (b) ? (a) : (b))
#define GAME_LOG(...) game_log(__VA_ARGS__)

typedef uint64_t game_flags;
typedef game_flags game_usage;
static const game_usage GAME_USAGE_NONE = 0x0;
static const game_usage GAME_USAGE_VERTEX = 0x20;
static const game_usage GAME_USAGE_INDEX = GAME_USAGE_VERTEX << 1;
static const float GAME_SCALE = 1.5f;
static int game_hidden;

typedef struct game_view { const char *data; size_t length; } game_view;
typedef struct game_inner { const void *next; uint32_t kind; } game_inner;
typedef void (*game_cb)(int status, void *ud);
typedef struct game_desc {
    const void *next;
    game_view label;
    game_usage usage;
    uint32_t limits[3];
    game_inner inner;
    game_cb cb;
    float clear;
    int32_t layer;
} game_desc;

#define GAME_VIEW_INIT _game_MAKE_INIT(game_view, { NULL _game_COMMA GAME_STRLEN _game_COMMA })
#define GAME_DESC_INIT _game_MAKE_INIT(game_desc, { \
    .label = GAME_VIEW_INIT _game_COMMA \
    .usage = GAME_USAGE_VERTEX | GAME_USAGE_INDEX _game_COMMA \
    .limits = { 7 _game_COMMA 8 } _game_COMMA \
    .inner = _game_ZERO _game_COMMA \
    .clear = NAN _game_COMMA \
    -1 _game_COMMA \
})
#define GAME_ZERO_INIT ((game_desc){0})
#define GAME_BAD_INIT ((game_view){ game_name(), 0 })

const char *game_name(void);
void game_log(const char *fmt, ...);
static inline int game_twice(int x) { return 2 * x; }
";

pub(crate) const BINDGEN_GAME_NABI: &str = r#"mod game;
use game::*;

fn main() {
    let d = GAME_DESC_INIT;
    println(f"{GAME_USAGE_NONE} {GAME_USAGE_VERTEX} {GAME_USAGE_INDEX} {GAME_SCALE} {d.usage}");
    println(f"{d.label.data.is_null()} {d.label.length == GAME_STRLEN} {d.limits[0]} {d.limits[1]} {d.limits[2]}");
    println(f"{d.inner.next.is_null()} {d.inner.kind} {d.cb is none} {d.clear != d.clear} {d.layer}");
    let z = GAME_ZERO_INIT;
    println(f"{z.usage} {z.label.length} {z.clear} {GAME_POS_CENTERED}");
}
"#;

/// Constants with a C initializer (`static const` scalars, compound
/// literal macros) bind as `const`s; function-like macros get a comment;
/// `--const-type` types macro constants; the shim includes the header as
/// its `-I` directory reaches it.
#[test]
fn bindgen_binds_constants_and_initializers() {
    let env = setup();
    if crate::tools::test_target().is_some() {
        return;
    }
    let dir = scratch("bindgen_game");
    put(dir.join("inc/game/game.h"), BINDGEN_GAME_H).unwrap();
    put(dir.join("app/src/main.nabi"), BINDGEN_GAME_NABI).unwrap();
    let args = [
        "inc/game/game.h",
        "-o",
        "app/src/game.nabi",
        "--c-shim",
        "shim.c",
        "--const-type",
        "GAME_POS_*=c_int",
        "--const-type",
        "GAME_STRLEN=usize",
        "--",
        "-I",
        "inc",
    ];
    let out = bindgen(&dir, &args);
    assert_exit(&out, 0);
    let b = fs::read_to_string(dir.join("app/src/game.nabi")).unwrap();
    for want in [
        "pub const GAME_USAGE_NONE: game_usage = 0;\n",
        "pub const GAME_USAGE_VERTEX: game_usage = 32;\n",
        "pub const GAME_USAGE_INDEX: game_usage = 64;\n",
        "pub const GAME_SCALE: f32 = 1.5;\n",
        "// skipped static `game_hidden`: `static` has no symbol to link",
        "pub const GAME_POS_CENTERED: c_int = 805240832;\n",
        "pub const GAME_STRLEN: usize = 18446744073709551615;\n",
        "pub const GAME_VIEW_INIT: game_view = game_view {\n    data: CPtr::null(),\n    \
         length: 18446744073709551615,\n};\n",
        "    limits: [7, 8, 0],\n",
        "    inner: game_inner { next: CPtr::null(), kind: 0 },\n",
        "    cb: none,\n",
        "    clear: f32::NAN,\n",
        "    layer: -1,\n",
        "// skipped macro `GAME_POS_CENTERED_DISPLAY(x)`: function-like; write it as a Nabi fn\n",
        "// skipped macro `GAME_MIN(a, b)`: function-like",
        "// skipped macro `GAME_LOG(...)`: function-like",
        "// skipped macro `GAME_BAD_INIT`: `game_name ( )` is not a constant\n",
        "#[link_name = \"nabi_shim_game_twice\"]",
    ] {
        assert!(b.contains(want), "lacks {want:?}:\n{b}");
    }
    // The header's own helpers (`_` names) are not its API.
    assert!(!b.contains("`_game_"), "{b}");
    assert!(
        text(&out.stderr)
            .contains("note: skipped 4 macros, 1 static: the `// skipped` comments say why"),
        "{}",
        text(&out.stderr)
    );
    let shim = fs::read_to_string(dir.join("shim.c")).unwrap();
    assert!(shim.contains("#include \"game/game.h\"\n"), "{shim}");
    assert_exit(&nabi_in(Some(&env), &dir.join("app"), &["-q", "build"]), 0);
    let run = Command::new(dir.join("app/target/debug").join(exe_name("app")))
        .output()
        .unwrap();
    assert_exit(&run, 0);
    assert_eq!(
        text(&run.stdout),
        "0 32 64 1.5 96\ntrue true 7 8 0\ntrue 0 true true -1\n0 0 0 805240832\n"
    );
}

/// A header that includes another bound as its own module: `--use`
/// names that module's declarations rather than writing them again;
/// `--allow`, `--block` and the header filters narrow what is bound.
#[test]
fn bindgen_filters_and_reuses_modules() {
    if crate::tools::test_target().is_some() {
        return;
    }
    let dir = scratch("bindgen_use");
    put(
        dir.join("inc/base.h"),
        "#include <stdint.h>\ntypedef struct base_impl *base_handle;\n\
         typedef struct base_size { uint32_t w, h; } base_size;\ntypedef uint32_t base_flags;\n\
         static const base_flags BASE_ONE = 1;\nenum base_mode { BASE_A, BASE_B };\n\
         base_handle base_open(void);\n",
    )
    .unwrap();
    put(
        dir.join("inc/ext.h"),
        "#include \"base.h\"\n#define EXT_ALL (BASE_ONE | 2)\n\
         typedef struct ext_info { base_size size; enum base_mode mode; } ext_info;\n\
         void ext_resize(base_handle h, base_size s, base_flags f);\n\
         int ext_secret(void);\nint other_fn(void);\n",
    )
    .unwrap();
    put(
        dir.join("app/src/main.nabi"),
        "mod base;\nmod ext;\n\nfn main() {}\n",
    )
    .unwrap();
    let base = bindgen(&dir, &["inc/base.h", "-o", "app/src/base.nabi"]);
    assert_exit(&base, 0);
    let args = [
        "inc/ext.h",
        "--use",
        "pkg::base=base.h",
        "--block",
        "ext_secret",
        "-o",
        "app/src/ext.nabi",
    ];
    let ext = bindgen(&dir, &args);
    assert_exit(&ext, 0);
    let b = fs::read_to_string(dir.join("app/src/ext.nabi")).unwrap();
    for want in [
        "use pkg::base::*;\n",
        "pub const EXT_ALL: u32 = 3;\n",
        "    pub size: base_size;\n",
        "    pub mode: base_mode;\n",
        "    pub fn ext_resize(h: base_handle, s: base_size, f: base_flags);\n",
        "    pub fn other_fn() -> c_int;\n",
    ] {
        assert!(b.contains(want), "lacks {want:?}:\n{b}");
    }
    for not in [
        "struct base_size",
        "base_impl",
        "base_open",
        "BASE_ONE",
        "BASE_A",
        "ext_secret",
    ] {
        assert!(!b.contains(not), "has {not:?}:\n{b}");
    }
    assert_exit(&nabi_in(None, &dir.join("app"), &["-q", "check"]), 0);

    // Only some names; another header's declarations left out (the types
    // the bound ones use still come along).
    let args = ["inc/ext.h", "--allow", "ext_*", "--block-header", "base.h"];
    let out = bindgen(&dir, &args);
    assert_exit(&out, 0);
    let b = text(&out.stdout);
    assert!(
        b.contains("pub fn ext_resize(") && b.contains("pub fn ext_secret("),
        "{b}"
    );
    assert!(b.contains("pub struct base_size {"), "{b}");
    assert!(
        !b.contains("other_fn") && !b.contains("base_open") && !b.contains("EXT_ALL"),
        "{b}"
    );
    let args = ["inc/ext.h", "--allow-header", "base.h"];
    let out = bindgen(&dir, &args);
    assert_exit(&out, 0);
    let b = text(&out.stdout);
    assert!(
        b.contains("pub fn base_open(") && !b.contains("ext_resize"),
        "{b}"
    );
}

/// A named C enum is a Nabi enum of its integer `repr`: one variant per
/// value, an alias a `const` of the first; constants of its type name a
/// variant (`--const-type` ones too). `--int-enum` keeps one an integer,
/// for flags.
#[test]
fn bindgen_binds_enums() {
    if crate::tools::test_target().is_some() {
        return;
    }
    let dir = scratch("bindgen_enum");
    put(
        dir.join("e.h"),
        "typedef enum { MODE_A, MODE_B = 5, MODE_SAME = 5, MODE_NEG = -1 } mode;\n\
         enum flags { F_ONE = 1, F_TWO = 2 };\n\
         typedef struct cfg { mode m; int n; } cfg;\n\
         #define CFG_INIT ((cfg){ .m = MODE_B, .n = 1 })\n\
         static const mode DEFAULT_MODE = MODE_SAME;\nstatic const mode BAD_MODE = 3;\n\
         #define LAST_MODE 5\n\
         mode get_mode(cfg c);\nvoid set_flags(enum flags f);\n",
    )
    .unwrap();
    put(
        dir.join("app/src/main.nabi"),
        "mod e;\nuse e::*;\n\nfn main() {\n    let m: mode = CFG_INIT.m;\n    \
         println(f\"{m == MODE_SAME} {m as i32} {DEFAULT_MODE:?}\");\n    \
         println(match m { mode::MODE_B => F_ONE | F_TWO, _ => 0 });\n}\n",
    )
    .unwrap();
    let out = bindgen(
        &dir,
        &[
            "e.h",
            "--int-enum",
            "flags",
            "--const-type",
            "LAST_*=mode",
            "-o",
            "app/src/e.nabi",
        ],
    );
    assert_exit(&out, 0);
    let b = fs::read_to_string(dir.join("app/src/e.nabi")).unwrap();
    for want in [
        "#[repr(i32)]\n#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]\npub enum mode {\n    \
         MODE_A = 0,\n    MODE_B = 5,\n    MODE_NEG = -1,\n}\n",
        "pub const MODE_B: mode = mode::MODE_B;\n",
        "pub const MODE_SAME: mode = mode::MODE_B;\n",
        "pub const CFG_INIT: cfg = cfg {\n    m: mode::MODE_B,\n    n: 1,\n};\n",
        "pub const DEFAULT_MODE: mode = mode::MODE_B;\n",
        "pub const LAST_MODE: mode = mode::MODE_B;\n",
        "// skipped static `BAD_MODE`: 3 is no value of enum `mode`\n",
        "pub const F_TWO: flags = 2;\n",
        "    pub fn get_mode(c: cfg) -> mode;\n",
    ] {
        assert!(b.contains(want), "lacks {want:?}:\n{b}");
    }
    assert!(
        b.contains("pub type flags = c_") && !b.contains("enum flags"),
        "{b}"
    );
    let run = nabi_in(None, &dir.join("app"), &["-q", "run"]);
    assert_exit(&run, 0);
    assert_eq!(text(&run.stdout), "true 5 MODE_B\n3\n");
}

/// Generated bindings open with a `//!` doc, so a library that makes
/// them a `pub` module gets no `plain_module_doc` warning.
#[test]
fn bindgen_output_has_a_module_doc() {
    if crate::tools::test_target().is_some() {
        return;
    }
    let dir = scratch("bindgen_doc");
    put(dir.join("one.h"), "int one_get(void);\n").unwrap();
    put(
        dir.join("lib/src/lib.nabi"),
        "//! Bindings to one.\n\npub mod sys;\n",
    )
    .unwrap();
    assert_exit(&bindgen(&dir, &["one.h", "-o", "lib/src/sys.nabi"]), 0);
    let b = fs::read_to_string(dir.join("lib/src/sys.nabi")).unwrap();
    assert!(
        b.starts_with("//! Generated by `nabi bindgen` from one.h"),
        "{b}"
    );
    let out = nabi_in(None, &dir.join("lib"), &["check"]);
    assert_exit(&out, 0);
    let err = text(&out.stderr);
    assert!(
        !err.contains("plain_module_doc") && !err.contains("reads as"),
        "{err}"
    );
}

const MERGE_H: &str = "#include <stdarg.h>\n#include <stddef.h>\n\
                       typedef enum m_mode { M_A, M_B } m_mode;\n\
                       int m_vsum(int n, va_list ap);\nsize_t m_len(void);\n\
                       #ifdef __linux__\nint m_linux_only(void);\n\
                       static inline int m_linux_twice(int x) { return 2 * x; }\n#endif\n\
                       #ifdef _WIN32\ntypedef int m_sock;\n#else\ntypedef long m_sock;\n#endif\n\
                       static inline int m_twice(int x) { return 2 * x; }\n";

/// `--target a,b,c`: each target bound, then one file with what they
/// share once and the rest under the narrowest `#[cfg(..)]`; the C
/// wrappers alike, under `#if`.
#[test]
fn bindgen_merges_targets() {
    if crate::tools::test_target().is_some() {
        return;
    }
    let dir = scratch("bindgen_merge");
    put(dir.join("m.h"), MERGE_H).unwrap();
    let targets = "x86_64-unknown-linux-gnu,aarch64-unknown-linux-gnu,x86_64-pc-windows-msvc";
    let args = [
        "m.h", "--target", targets, "--c-shim", "shim.c", "-o", "m.nabi",
    ];
    assert_exit(&bindgen(&dir, &args), 0);
    let b = fs::read_to_string(dir.join("m.nabi")).unwrap();
    for want in [
        "//! Generated by `nabi bindgen` from m.h for x86_64-unknown-linux-gnu, \
         aarch64-unknown-linux-gnu, x86_64-pc-windows-msvc.\n",
        "#[cfg(target_os = \"linux\")]\n#[repr(u32)]\n",
        "#[cfg(target_os = \"windows\")]\n#[repr(i32)]\n",
        "pub const M_B: m_mode = m_mode::M_B;\n",
        "#[cfg(target_os = \"linux\")]\npub type m_sock = c_long;\n",
        "#[cfg(target_os = \"windows\")]\npub type m_sock = c_int;\n",
        "    #[cfg(target_os = \"linux\")]\n    pub fn m_linux_only() -> c_int;\n",
        "    #[cfg(all(target_os = \"linux\", target_arch = \"x86_64\"))]\n    \
         pub fn m_vsum(n: c_int, ap: CPtr<__va_list_tag>) -> c_int;\n",
        "\n    pub fn m_len() -> usize;\n",
    ] {
        assert!(b.contains(want), "lacks {want:?}:\n{b}");
    }
    assert_eq!(b.matches("pub fn m_len").count(), 1, "{b}");
    let shim = fs::read_to_string(dir.join("shim.c")).unwrap();
    assert!(
        shim.ends_with(
            "#if (defined(__linux__) && !defined(__ANDROID__))\n__typeof__(int) \
             nabi_shim_m_linux_twice(__typeof__(int) a0) { return m_linux_twice(a0); }\n#endif\n\
             __typeof__(int) nabi_shim_m_twice(__typeof__(int) a0) { return m_twice(a0); }\n"
        ),
        "{shim}"
    );
    // `--merge`: the same, of one run per target (on the machines that
    // have each target's headers).
    let mut files = Vec::new();
    for t in targets.split(',') {
        let (o, c) = (format!("{t}.nabi"), format!("{t}.c"));
        let args = ["m.h", "--target", t, "--c-shim", &c, "-o", &o];
        assert_exit(&bindgen(&dir, &args), 0);
        files.extend([o, c]);
    }
    let mut args = vec!["--merge", "-o", "merged.nabi", "--c-shim", "merged.c"];
    args.extend(files.iter().map(String::as_str));
    assert_exit(&nabi_in(None, &dir, &[&["bindgen"], &args[..]].concat()), 0);
    assert_eq!(fs::read_to_string(dir.join("merged.nabi")).unwrap(), b);
    assert_eq!(fs::read_to_string(dir.join("merged.c")).unwrap(), shim);
    let bad = bindgen(
        &dir,
        &[
            "m.h",
            "--target",
            "x86_64-pc-windows-msvc,x86_64-pc-windows-msvc",
        ],
    );
    assert_exit(&bad, 2);
    assert!(text(&bad.stderr).contains("lists x86_64-pc-windows-msvc twice"));
}

/// Merged bindings and wrappers build and run on the host.
#[test]
fn bindgen_merged_bindings_run() {
    if crate::tools::test_target().is_some() {
        return;
    }
    let dir = scratch("bindgen_merge_run");
    let app = dir.join("app");
    put(app.join("c/m.h"), MERGE_H).unwrap();
    put(
        app.join("c/m.c"),
        "#include \"m.h\"\nint m_vsum(int n, va_list ap) {\n    int s = 0;\n    \
         for (int i = 0; i < n; i++) s += va_arg(ap, int);\n    return s;\n}\n\
         size_t m_len(void) { return sizeof(m_sock); }\n\
         #ifdef __linux__\nint m_linux_only(void) { return 1; }\n#endif\n",
    )
    .unwrap();
    put(
        app.join("nabi.nabion"),
        "Package {\n    name: \"app\",\n    c: { sources: [\"c/m.c\", \"c/shim.c\"] },\n}\n",
    )
    .unwrap();
    put(
        app.join("src/main.nabi"),
        "mod m;\nuse m::*;\nuse bare::mem::size_of;\n\nfn main() {\n    \
         let same = unsafe { m_len() } == size_of::<m_sock>();\n    \
         println(f\"{same} {unsafe { m_twice(21) }} {M_B as i64}\");\n}\n",
    )
    .unwrap();
    let host = &nabic_target::TargetSpec::host().name;
    let other = if host.contains("windows") {
        "x86_64-unknown-linux-gnu"
    } else {
        "x86_64-pc-windows-msvc"
    };
    let targets = format!("{host},{other}");
    let args = [
        "c/m.h",
        "--target",
        &targets,
        "--c-shim",
        "c/shim.c",
        "-o",
        "src/m.nabi",
    ];
    assert_exit(&bindgen(&app, &args), 0);
    let run = nabi_in(None, &app, &["-q", "run"]);
    assert_exit(&run, 0);
    assert_eq!(text(&run.stdout), "true 42 1\n");
}
