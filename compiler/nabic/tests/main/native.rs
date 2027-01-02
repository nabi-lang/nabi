//! Native code against the platform: the C ABI against clang-built C, the
//! stack-overflow report, `-g` DWARF. The C ABI tests (`abi`, `ffi`, built
//! by [`ffi::c_program`]) run on every host and, with `NABI_TEST_TARGET`,
//! for that target; the rest on Unix hosts.

mod abi;
#[cfg(unix)]
mod debug;
mod ffi;
#[cfg(unix)]
mod formatters;
mod hot;
#[cfg(unix)]
mod link;
mod plugin;
#[cfg(unix)]
mod runtime;
#[cfg(unix)]
mod windows;

use crate::common::{Env, NABIC, scratch, setup, text};
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

/// `nabic build <src> <extra..>` with the harness library and runtime.
fn build(env: &Env, src: &Path, extra: &[&str]) -> Output {
    Command::new(NABIC)
        .arg("-q")
        .arg("build")
        .arg(src)
        .arg("--bootstrap")
        .arg(&env.bootstrap)
        .arg("--nabir")
        .arg(&env.nabir)
        .args(crate::common::test_target().map(|t| format!("--target={t}")))
        .envs(crate::common::in_progress_env())
        .args(crate::common::opt_flags())
        .args(extra)
        .output()
        .unwrap()
}

#[track_caller]
fn ok(out: &Output) {
    assert!(
        out.status.success(),
        "status {:?}\nstdout: {}\nstderr: {}",
        out.status,
        text(&out.stdout),
        text(&out.stderr)
    );
}

/// A nest of counted loops gets a copy entered when its bounds are at
/// most 8. At `-O0`, whatever `NABI_TEST_OPT` says: the test counts the
/// copy's two guards, which the passes above it merge.
#[cfg(unix)]
#[test]
fn short_nest_polls_nowhere() {
    let env = setup();
    let dir = scratch("shortnest");
    fs::write(
        dir.join("main.nabi"),
        r#"
fn square(n: usize) -> usize {
    let c: usize = 0;
    for i in 0..n {
        for j in 0..n {
            c += i * 10 + j;
        }
    }
    c
}

fn main() -> i32 {
    println(f"{square(3)}");
    return 0;
}
"#,
    )
    .unwrap();
    let path = dir.join("main.mir");
    ok(&build(
        &env,
        &dir.join("main.nabi"),
        &["-O0", "--emit=mir", "-o", path.to_str().unwrap()],
    ));
    let mir = fs::read_to_string(path).unwrap();
    let square = &mir[mir.find("fn square").unwrap()..];
    let square = &square[..square.find("\nfn ").unwrap_or(square.len())];
    assert_eq!(square.matches(", 8usize)").count(), 2, "{square}");
}

/// The text of `fn name` in MIR `mir`.
#[cfg(unix)]
fn mir_fn<'a>(mir: &'a str, name: &str) -> &'a str {
    let f = &mir[mir.find(&format!("fn {name}(")).unwrap()..];
    &f[..f.find("\nfn ").unwrap_or(f.len())]
}

/// At `-O2` a product both arms of an `if` computed is passed to the
/// join, a pure call made twice is made once, and a method of an `any`
/// value built in the function is that type's, inlined.
#[cfg(unix)]
#[test]
fn gvn_and_devirtualization() {
    let env = setup();
    let dir = scratch("gvndevirt");
    fs::write(
        dir.join("main.nabi"),
        r#"
trait Op { fn run(self, x: i64) -> i64; }
struct A { k: i64; }
struct B { k: i64; }
struct C { k: i64; }
struct D { k: i64; }
struct E { k: i64; }
struct F { k: i64; }
impl Op for A { fn run(self, x: i64) -> i64 { return x + self.k; } }
impl Op for B { fn run(self, x: i64) -> i64 { return x - self.k; } }
impl Op for C { fn run(self, x: i64) -> i64 { return x * self.k; } }
impl Op for D { fn run(self, x: i64) -> i64 { return x / self.k; } }
impl Op for E { fn run(self, x: i64) -> i64 { return x % self.k; } }
impl Op for F { fn run(self, x: i64) -> i64 { return x ^ self.k; } }

fn pick(i: i64) -> any Op {
    if i == 0 { return A { k: 1 }; }
    if i == 1 { return B { k: 2 }; }
    if i == 2 { return C { k: 3 }; }
    if i == 3 { return D { k: 4 }; }
    if i == 4 { return E { k: 5 }; }
    return F { k: 6 };
}

fn known(n: i64) -> i64 {
    let op: any Op = C { k: 3 };
    let s: i64 = 0;
    let i: i64 = 0;
    while i < n {
        s = op.run(s) % 1000003 + i;
        i += 1;
    }
    return s;
}

#[inline(never)]
fn weight(x: i64, k: i64) -> i64 { return x * k + 7; }

fn twice(x: i64, k: i64) -> i64 { return weight(x, k) + weight(x, k); }

fn diamond(a: i64, b: i64, c: bool) -> i64 {
    let x: i64 = 0;
    if c { x = a * b + 1; } else { x = a * b - 1; }
    return x + a * b;
}

fn main() -> i32 {
    let t: i64 = 0;
    let i: i64 = 0;
    while i < 6 {
        t += pick(i).run(100);
        i += 1;
    }
    println(f"{t} {known(10)} {twice(5, 3)} {diamond(3, 5, true)}");
    return 0;
}
"#,
    )
    .unwrap();
    let path = dir.join("main.mir");
    ok(&build(
        &env,
        &dir.join("main.nabi"),
        &["-O2", "--emit=mir", "-o", path.to_str().unwrap()],
    ));
    let mir = fs::read_to_string(path).unwrap();
    let known = mir_fn(&mir, "known");
    assert!(!known.contains("call "), "{known}");
    assert!(known.contains("Mul<i64>"), "{known}");
    let twice = mir_fn(&mir, "twice");
    assert_eq!(twice.matches("call ").count(), 1, "{twice}");
    let diamond = mir_fn(&mir, "diamond");
    assert_eq!(diamond.matches("Mul<i64>").count(), 2, "{diamond}");
    let exe = dir.join("out");
    ok(&build(
        &env,
        &dir.join("main.nabi"),
        &["-O2", "-o", exe.to_str().unwrap()],
    ));
    let run = Command::new(&exe).output().unwrap();
    ok(&run);
    assert_eq!(text(&run.stdout), "622 14757 44 31\n");
}

/// An iterator chain is the loop written by hand: its closures and
/// `next` inlined, the items it skips in no loop of their own. An
/// ordering asked one thing is one comparison; of a pair, two and a
/// choice, no branch.
#[cfg(unix)]
#[test]
fn iterator_chains_and_orderings_are_plain_code() {
    let env = setup();
    let dir = scratch("plain_chains");
    fs::write(
        dir.join("main.nabi"),
        r#"
#[inline(never)]
fn count(xs: List<bool>) -> usize { xs.iter().filter(|b| b).count() }

#[inline(never)]
fn above(a: u64, b: u64) -> bool { a.cmp(b).is_gt() }

#[inline(never)]
fn lows(xs: List<(u64, u64)>) -> usize {
    let n = 0usize;
    for i in 1..xs.len() { n += xs[i].cmp(xs[i - 1]).is_lt() as usize; }
    n
}

fn main() {
    println(f"{count([true, false, true])} {above(2, 1)} {lows([(3, 1), (2, 5), (2, 4)])}");
}
"#,
    )
    .unwrap();
    let path = dir.join("main.mir");
    ok(&build(
        &env,
        &dir.join("main.nabi"),
        &["-O3", "--emit=mir", "-o", path.to_str().unwrap()],
    ));
    let mir = fs::read_to_string(path).unwrap();
    let count = mir_fn(&mir, "count");
    assert!(!count.contains("call "), "{count}");
    assert_eq!(count.matches("buf_load<bool>").count(), 1, "{count}");
    let above = mir_fn(&mir, "above");
    assert!(!above.contains("if "), "{above}");
    assert_eq!(above.matches("Gt<u64>").count(), 1, "{above}");
    let lows = mir_fn(&mir, "lows");
    assert!(
        !lows.contains("call ") && !lows.contains("Gt<u64>"),
        "{lows}"
    );
    assert_eq!(lows.matches("Lt<u64>").count(), 2, "{lows}");
    assert_eq!(lows.matches("select<bool>").count(), 1, "{lows}");
}

/// A struct over the by-value limit (`lower::big`) is changed where the
/// caller has it, elements of its arrays too: nothing copies it.
#[cfg(unix)]
#[test]
fn big_values_change_in_place() {
    let env = setup();
    let dir = scratch("big_in_place");
    fs::write(
        dir.join("main.nabi"),
        r#"
struct Ch { vol: u32; env: [u8; 16]; }
struct Mem { bank: [[u8; 4096]; 2]; ch: [Ch; 4]; n: u32; }
struct Gb { mem: Mem; cycles: u32; }

impl Mem {
    #[inline(never)]
    fn write(ref self, b: usize, i: usize, v: u8) {
        self.bank[b][i] = v;
        self.ch[b].env[3] = v;
        self.ch[b].vol += 1;
        self.n += 1;
    }

    #[inline(never)]
    fn read(self, b: usize, i: usize) -> u8 { self.bank[b][i] }
}

impl Gb {
    #[inline(never)]
    fn step(ref self) {
        let v = self.mem.read(0, 5);
        self.mem.write(1, 7, v + 1);
        self.cycles += 1;
    }
}

fn main() {
    let ch = Ch { vol: 0, env: [0; 16] };
    let mem = Mem { bank: [[0; 4096]; 2], ch: [ch; 4], n: 0 };
    let g = Gb { mem: mem, cycles: 0 };
    g.step();
    g.mem.ch[1].env[4] = 2;
    println(f"{g.mem.bank[1][7]} {g.mem.ch[1].vol} {g.mem.n} {g.cycles}");
}
"#,
    )
    .unwrap();
    let path = dir.join("main.mir");
    for opt in ["-O0", "-O2"] {
        ok(&build(
            &env,
            &dir.join("main.nabi"),
            &[opt, "--emit=mir", "-o", path.to_str().unwrap()],
        ));
        let mir = fs::read_to_string(&path).unwrap();
        for name in ["Mem__write", "Mem__read", "Gb__step"] {
            let f = mir_fn(&mir, name);
            let f = &f[f.find("bb0:").unwrap()..];
            assert!(!f.contains("Struct#") && !f.contains("4096]"), "{f}");
        }
    }
}

/// At `-O2` a box handed only to a callee that keeps nothing lives in
/// the frame, one a callee keeps stays on the heap, and one only a
/// branch keeps is made in that branch.
#[cfg(unix)]
#[test]
fn stack_objects_and_sunk_allocations() {
    let env = setup();
    let dir = scratch("stackobjects");
    fs::write(
        dir.join("main.nabi"),
        r#"
trait Shape { fn area(self) -> i64; }
struct Rect { w: i64; h: i64; }
struct Sq { s: i64; }
impl Shape for Rect { fn area(self) -> i64 { return self.w * self.h; } }
impl Shape for Sq { fn area(self) -> i64 { return self.s * self.s; } }

#[inline(never)]
fn twice(s: any Shape) -> i64 { return s.area() + s.area(); }

#[inline(never)]
fn keep(s: any Shape, into: List<any Shape>) { into.push(s); }

fn frame(n: i64) -> i64 {
    let t: i64 = 0;
    let i: i64 = 0;
    while i < n {
        let r: any Shape = Rect { w: i, h: 2 };
        t += twice(r);
        i += 1;
    }
    return t;
}

fn escapes(n: i64, out: List<any Shape>) -> i64 {
    let r: any Shape = Rect { w: n, h: 2 };
    keep(r, out);
    return twice(r);
}

fn sunk(n: i64, out: List<any Shape>) -> i64 {
    let r: any Shape = Sq { s: n };
    if n > 100 { out.push(r); }
    return n;
}

fn main() -> i32 {
    let out: List<any Shape> = [];
    let t = frame(10) + escapes(5, out) + sunk(3, out) + sunk(200, out);
    println(f"{t} {out.len()} {out[1].area()}");
    return 0;
}
"#,
    )
    .unwrap();
    let path = dir.join("main.mir");
    ok(&build(
        &env,
        &dir.join("main.nabi"),
        &["-O2", "--emit=mir", "-o", path.to_str().unwrap()],
    ));
    let mir = fs::read_to_string(path).unwrap();
    let frame = mir_fn(&mir, "frame");
    assert!(!frame.contains("heap_box"), "{frame}");
    assert!(frame.contains("addr_of"), "{frame}");
    let escapes = mir_fn(&mir, "escapes");
    assert!(escapes.contains("heap_box"), "{escapes}");
    assert!(!escapes.contains("addr_of"), "{escapes}");
    // Made after the test, in the branch that keeps it.
    let sunk = mir_fn(&mir, "sunk");
    let test = sunk.find("if ").unwrap();
    assert!(sunk.rfind("heap_box").is_some_and(|b| b > test), "{sunk}");
    let exe = dir.join("out");
    ok(&build(
        &env,
        &dir.join("main.nabi"),
        &["-O2", "-o", exe.to_str().unwrap()],
    ));
    let run = Command::new(&exe).output().unwrap();
    ok(&run);
    assert_eq!(text(&run.stdout), "403 2 40000\n");
}

/// `print` / `println` take any `Display` value and default the argument to
/// the empty string, so `println()` writes a blank line.
#[cfg(unix)]
const PRINTING: &str = "fn main() {
    println(\"line\");
    println(42);
    println(3.5f64);
    println(true);
    print(\"a\");
    print(\"b\");
    println();
    println(f\"x={1 + 2}\");
    println();
}
";

#[cfg(unix)]
#[test]
fn printing_display_and_blank_line() {
    let env = setup();
    let dir = scratch("printing");
    fs::write(dir.join("main.nabi"), PRINTING).unwrap();
    let exe = dir.join("out");
    let out = Command::new(NABIC)
        .args(["-q", "build"])
        .arg(dir.join("main.nabi"))
        .arg("--bootstrap")
        .arg(&env.bootstrap)
        .arg("--bootstrap")
        .arg(env.workspace.join("library/std/src/lib.nabi"))
        .arg("--nabir")
        .arg(&env.nabir)
        .args(crate::common::opt_flags())
        .arg("-o")
        .arg(&exe)
        .output()
        .unwrap();
    ok(&out);
    let run = Command::new(&exe).output().unwrap();
    ok(&run);
    assert_eq!(text(&run.stdout), "line\n42\n3.5\ntrue\nab\nx=3\n\n");
}
