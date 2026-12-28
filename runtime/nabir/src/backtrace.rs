//! Backtraces: the frame-pointer chain of compiled code, named and
//! placed (`path:line`) by the function table the linker writes
//! (`nabi_backtrace_symbols` says where it is). A panic prints its own
//! (`NABI_BACKTRACE=1` or `full`); `std::backtrace` captures one
//! (`nabi_backtrace_capture`) and resolves its frames.
//!
//! The panic entry points and the capture compiled code calls are small
//! assembly stubs that hand over the caller's frame pointer and return
//! address before the Rust code runs (the runtime itself keeps no frame
//! pointers). Every function nabic emits keeps one; the walk stops at
//! the first return address outside the table, before reading a frame
//! it cannot trust.
//!
//! `x86_64` Windows steps through `.pdata` instead (`RtlVirtualUnwind`):
//! a Win64 frame pointer may point anywhere into its frame (LLVM's sits
//! up to 128 bytes above the stack pointer, as `UWOP_SET_FPREG` allows),
//! not at the saved one, so the chain is not a list there.

use crate::str::{NabiStr, build};
use core::sync::atomic::{AtomicIsize, AtomicUsize, Ordering};
use nabir_common::header::HEADER_SIZE;
use nabir_gc::profile::{self, Call};

/// The function table's address less this word's own, written by the
/// linker; 1: no table (the link was not nabi's).
#[unsafe(no_mangle)]
pub static nabi_backtrace_symbols: AtomicIsize = AtomicIsize::new(1);

/// Frame pointer, return address and stack pointer (past the return
/// address; `x86_64` only) of the last panic entry's caller.
#[repr(C)]
pub(crate) struct Frame([AtomicUsize; 3]);

pub(crate) static FRAME: Frame = Frame([
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
]);

/// The linker's table (`nabild::trace` has the layout).
struct Table {
    base: usize,
    n: usize,
    files: usize,
    nfiles: usize,
}

/// What the table says of a code address.
struct Place {
    name: &'static [u8],
    /// Path and line, when the function has a line table and a row
    /// covers the address.
    at: Option<(&'static [u8], u32)>,
}

impl Table {
    fn get() -> Option<Self> {
        let d = nabi_backtrace_symbols.load(Ordering::Relaxed);
        if d == 1 {
            return None;
        }
        let base = (&raw const nabi_backtrace_symbols as usize).wrapping_add_signed(d);
        // SAFETY: the linker put the table's header at `base`.
        let (n, version, files, nfiles) =
            unsafe { (word(base), word(base + 4), word(base + 8), word(base + 12)) };
        (version == 2).then_some(Self {
            base,
            n: n as usize,
            files: files as usize,
            nfiles: nfiles as usize,
        })
    }

    /// Entry `i`'s word `k`: start (from the table), size, name offset,
    /// name length, line table offset.
    const fn field(&self, i: usize, k: usize) -> u32 {
        // SAFETY: `i < n`, inside the table.
        unsafe { word(self.base + 16 + 20 * i + 4 * k) }
    }

    /// `len` bytes at table offset `off`.
    const fn bytes(&self, off: u32, len: u32) -> &'static [u8] {
        // SAFETY: names and paths lie in the table, as the linker wrote
        // them.
        unsafe {
            core::slice::from_raw_parts((self.base + off as usize) as *const u8, len as usize)
        }
    }

    /// The function holding `pc`: its entry and `pc`'s offset in it.
    fn find(&self, pc: usize) -> Option<(usize, u64)> {
        let rel = pc.wrapping_sub(self.base) as isize;
        let (mut lo, mut hi) = (0, self.n);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.field(mid, 0) as i32 as isize <= rel {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let i = lo.checked_sub(1)?;
        let off = rel - self.field(i, 0) as i32 as isize;
        if off < 0 || off as usize >= self.field(i, 1) as usize {
            return None;
        }
        Some((i, off as u64))
    }

    /// The start of the function holding `pc`.
    #[cfg(all(target_arch = "x86_64", unix, not(target_vendor = "apple")))]
    fn start(&self, pc: usize) -> Option<usize> {
        self.find(pc).map(|(_, off)| pc - off as usize)
    }

    /// The function holding `pc`, and the source line there.
    fn place(&self, pc: usize) -> Option<Place> {
        let (i, off) = self.find(pc)?;
        Some(Place {
            name: self.bytes(self.field(i, 2), self.field(i, 3)),
            at: self.line(self.field(i, 4), off),
        })
    }

    /// The row of line table `lines` (a table offset; 0: none) covering
    /// code offset `off`: path and line.
    fn line(&self, lines: u32, off: u64) -> Option<(&'static [u8], u32)> {
        if lines == 0 {
            return None;
        }
        let mut at = self.base + lines as usize;
        let n = uleb(&mut at);
        let (mut pc, mut file, mut line) = (0u64, u64::MAX, 0i64);
        let mut found = None;
        for _ in 0..n {
            let d = uleb(&mut at);
            if d & 1 != 0 {
                file = uleb(&mut at);
            }
            line += sleb(&mut at);
            pc += d >> 1;
            if pc > off {
                break;
            }
            found = Some((file, line));
        }
        let (file, line) = found?;
        let file = usize::try_from(file).ok().filter(|&f| f < self.nfiles)?;
        let p = self.files + 8 * file;
        // SAFETY: the file entries lie in the table.
        let (o, len) = unsafe { (word(self.base + p), word(self.base + p + 4)) };
        Some((self.bytes(o, len), u32::try_from(line).ok()?))
    }
}

/// A ULEB128 of the table at `*at`, which it moves past.
fn uleb(at: &mut usize) -> u64 {
    let mut v = 0u64;
    let mut shift = 0;
    loop {
        // SAFETY: the line tables lie in the table, as the linker wrote
        // them.
        let b = unsafe { (*at as *const u8).read() };
        *at += 1;
        if shift < 64 {
            v |= u64::from(b & 0x7f) << shift;
        }
        shift += 7;
        if b & 0x80 == 0 {
            return v;
        }
    }
}

/// A SLEB128 of the table at `*at`, which it moves past.
fn sleb(at: &mut usize) -> i64 {
    let mut v = 0i64;
    let mut shift = 0;
    loop {
        // SAFETY: as in `uleb`.
        let b = unsafe { (*at as *const u8).read() };
        *at += 1;
        if shift < 64 {
            v |= i64::from(b & 0x7f) << shift;
        }
        shift += 7;
        if b & 0x80 == 0 {
            if shift < 64 && b & 0x40 != 0 {
                v |= -1 << shift;
            }
            return v;
        }
    }
}

/// A 32-bit word of the table.
///
/// # Safety
/// `at` must be readable for 4 bytes, 4-aligned.
const unsafe fn word(at: usize) -> u32 {
    // SAFETY: as the caller promises.
    unsafe { (at as *const u32).read() }
}

/// Where a frame record keeps the caller's frame pointer and the return
/// address, from the frame pointer: as each prologue nabic emits saves
/// them.
#[cfg(not(all(windows, target_arch = "x86_64")))]
const RECORD: (isize, isize) = if cfg!(target_arch = "arm") {
    // push {r4-r11, lr}; mov r11, sp
    (28, 32)
} else if cfg!(target_arch = "s390x") {
    // stmg r6, r15, 48(r15); lgr r11, r15
    (88, 112)
} else if cfg!(target_arch = "riscv64") {
    // s0 is the caller's sp, ra and s0 just below it.
    (-16, -8)
} else if cfg!(target_arch = "riscv32") {
    (-8, -4)
} else {
    // x86, aarch64: the old frame pointer, then the return address.
    (0, size_of::<usize>() as isize)
};

/// The most one frame of the walk may span: past it the chain is not a
/// stack's.
const MAX_FRAME: usize = 1 << 28;

/// # Safety
/// `at` must be a readable word.
unsafe fn read(at: usize) -> usize {
    // SAFETY: as the caller promises.
    unsafe { (at as *const usize).read_volatile() }
}

/// The caller of the frame at return address `pc` with frame pointer
/// `fp` and stack pointer `sp`: its frame pointer, return address and
/// stack pointer, as each prologue nabic emits saves them.
#[cfg(not(all(windows, target_arch = "x86_64")))]
fn caller(fp: usize, _sp: usize, _pc: usize) -> (usize, usize, usize) {
    let next = (fp as isize + RECORD.0) as usize;
    // SAFETY: `fp` is the frame pointer of a function nabic emitted
    // (its `pc` is in the table), whose prologue saved both words at
    // these offsets.
    unsafe { (read(next), read((fp as isize + RECORD.1) as usize), 0) }
}

/// As above, by the function's unwind codes: all three registers are
/// exact after the call returns, so the OS unwinder can undo the
/// prologue as an exception would. 0s where no `.pdata` covers `pc`.
#[cfg(all(windows, target_arch = "x86_64"))]
fn caller(fp: usize, sp: usize, pc: usize) -> (usize, usize, usize) {
    /// `CONTEXT`: `Rsp`, `Rbp` and `Rip` are words 19, 20 and 31.
    #[repr(C, align(16))]
    struct Context([u64; 154]);

    unsafe extern "system" {
        fn RtlLookupFunctionEntry(
            pc: u64,
            base: *mut u64,
            history: *mut core::ffi::c_void,
        ) -> *mut core::ffi::c_void;
        fn RtlVirtualUnwind(
            kind: u32,
            base: u64,
            pc: u64,
            entry: *mut core::ffi::c_void,
            ctx: *mut Context,
            data: *mut *mut core::ffi::c_void,
            frame: *mut u64,
            pointers: *mut core::ffi::c_void,
        ) -> *mut core::ffi::c_void;
    }

    let mut base = 0;
    // The call, not the return address: a call that ends its function
    // returns to the next one.
    // SAFETY: a lookup; the image list is the loader's.
    let entry =
        unsafe { RtlLookupFunctionEntry(pc as u64 - 1, &raw mut base, core::ptr::null_mut()) };
    if entry.is_null() {
        return (0, 0, 0);
    }
    let mut ctx = Context([0; 154]);
    (ctx.0[19], ctx.0[20], ctx.0[31]) = (sp as u64, fp as u64, pc as u64);
    let (mut data, mut frame) = (core::ptr::null_mut(), 0);
    // SAFETY: `entry` covers `pc`, a return address into a frame whose
    // registers `ctx` holds; it reads only that frame's stack.
    unsafe {
        RtlVirtualUnwind(
            0,
            base,
            pc as u64,
            entry,
            &raw mut ctx,
            &raw mut data,
            &raw mut frame,
            core::ptr::null_mut(),
        );
    }
    (ctx.0[20] as usize, ctx.0[31] as usize, ctx.0[19] as usize)
}

/// The frames from return address `pc` in the function whose frame
/// pointer is `fp` and stack pointer `sp`, outward: each return address
/// and what the table says of it. The last is the first outside
/// compiled code (`None`).
struct Walk<'t> {
    table: &'t Table,
    fp: usize,
    sp: usize,
    pc: usize,
    left: usize,
}

impl Iterator for Walk<'_> {
    type Item = (usize, Option<Place>);

    fn next(&mut self) -> Option<Self::Item> {
        if self.left == 0 {
            return None;
        }
        self.left -= 1;
        let pc = self.pc;
        // A return address: the call is the instruction before it.
        let place = self.table.place(pc.wrapping_sub(1));
        // Outside compiled code the frame pointer means nothing.
        if place.is_none() {
            self.left = 0;
            return Some((pc, None));
        }
        let fp = self.fp;
        let (prev, ret, sp) = caller(fp, self.sp, pc);
        // Stacks grow down: a caller's frame is above, and not far.
        if prev <= fp || prev - fp > MAX_FRAME || prev % size_of::<usize>() != 0 || ret == 0 {
            self.left = 0;
        }
        (self.fp, self.sp, self.pc) = (prev, sp, ret);
        Some((pc, place))
    }
}

/// The calls in progress on this thread for a heap profile, innermost
/// first; how many (0 where the runtime's own frames cannot be walked).
pub(crate) fn calls(out: &mut [Call]) -> usize {
    let (Some(table), true) = (Table::get(), cfg!(nabi_frames) && !cfg!(test)) else {
        return 0;
    };
    let Some((mut fp, mut sp, mut pc)) = from_runtime(&table) else {
        return 0;
    };
    let win = cfg!(all(windows, target_arch = "x86_64"));
    let mut n = 0;
    while n < out.len() && table.place(pc.wrapping_sub(1)).is_some() {
        if fp == 0 {
            // Its caller is unknown.
            out[n] = Call { pc, top: 0 };
            return n + 1;
        }
        let (prev, ret, up) = caller(fp, sp, pc);
        out[n] = Call {
            pc,
            top: if win { up } else { fp },
        };
        n += 1;
        if (!win && prev <= fp) || prev.wrapping_sub(fp) as isize > MAX_FRAME as isize || ret == 0 {
            break;
        }
        (fp, sp, pc) = (prev, up, ret);
    }
    n
}

/// What the table says of return address `pc`, for a heap profile.
pub(crate) fn place(pc: usize) -> profile::Place {
    let p = Table::get().and_then(|t| t.place(pc.wrapping_sub(1)));
    p.map_or_default(|p| {
        let (path, line) = p.at.unwrap_or((b"", 0));
        profile::Place {
            name: p.name,
            path,
            line,
        }
    })
}

/// Frame pointer, stack pointer and return address of the innermost
/// compiled function that called into the runtime. Rust keeps frame
/// pointers on these targets.
#[cfg(any(
    all(target_vendor = "apple", nabi_frames),
    all(target_arch = "aarch64", nabi_frames)
))]
#[inline(never)]
fn from_runtime(table: &Table) -> Option<(usize, usize, usize)> {
    let mut fp: usize;
    // SAFETY: reads a register.
    unsafe {
        #[cfg(target_arch = "aarch64")]
        core::arch::asm!("mov {}, x29", out(reg) fp, options(nomem, nostack));
        #[cfg(target_arch = "x86_64")]
        core::arch::asm!("mov {}, rbp", out(reg) fp, options(nomem, nostack));
    }
    for _ in 0..64 {
        // SAFETY: a frame record of this thread's chain.
        let (prev, ret) = unsafe { (read(fp), read(fp + size_of::<usize>())) };
        if table.place(ret.wrapping_sub(1)).is_some() {
            return Some((prev, 0, ret));
        }
        if prev <= fp || prev - fp > MAX_FRAME || prev % size_of::<usize>() != 0 {
            return None;
        }
        fp = prev;
    }
    None
}

/// As above, through the runtime's unwind codes.
#[cfg(all(windows, target_arch = "x86_64"))]
#[inline(never)]
fn from_runtime(table: &Table) -> Option<(usize, usize, usize)> {
    let (mut fp, mut sp, mut pc): (usize, usize, usize);
    // SAFETY: reads registers.
    unsafe {
        core::arch::asm!(
            "mov {}, rbp",
            "mov {}, rsp",
            "lea {}, [rip]",
            out(reg) fp,
            out(reg) sp,
            out(reg) pc,
            options(nomem, nostack)
        );
    }
    for _ in 0..64 {
        (fp, pc, sp) = caller(fp, sp, pc);
        if pc == 0 {
            return None;
        }
        if table.place(pc.wrapping_sub(1)).is_some() {
            return Some((fp, sp, pc));
        }
    }
    None
}

/// As above, where Rust keeps no frame pointers: up the stack, the
/// first word that is a return address of compiled code and fits. A
/// function's stack pointer stays put after its prologue, so its frame
/// pointer is the size of its frame above the word, and there a call of
/// it returns.
#[cfg(all(
    nabi_frames,
    target_arch = "x86_64",
    not(windows),
    not(target_vendor = "apple")
))]
#[inline(never)]
fn from_runtime(table: &Table) -> Option<(usize, usize, usize)> {
    const W: usize = size_of::<usize>();
    let sp: usize;
    // SAFETY: reads a register.
    unsafe {
        core::arch::asm!("mov {}, rsp", out(reg) sp, options(nomem, nostack));
    }
    let top = crate::stack::top()? - 2 * W;
    // A function called by the runtime: no call in the table to check.
    let mut lone = None;
    for at in (sp..top.min(sp + (32 << 10))).step_by(W) {
        // SAFETY: a word of this thread's stack.
        let pc = unsafe { read(at) };
        let Some(start) = table.start(pc.wrapping_sub(1)) else {
            continue;
        };
        // The runtime was called, not compiled code.
        if target(pc).is_some_and(|t| table.start(t).is_some()) {
            continue;
        }
        let Some(fp) = frame_size(start).map(|n| at + W + n).filter(|&fp| fp < top) else {
            continue;
        };
        // SAFETY: inside this thread's stack.
        let (prev, ret) = unsafe { (read(fp), read(fp + W)) };
        if table.start(ret.wrapping_sub(1)).is_none() {
            lone = lone.or(Some((fp, 0, pc)));
        } else if prev > fp && target(ret).is_none_or(|t| t == start) {
            return Some((fp, 0, pc));
        }
    }
    lone
}

/// Where the call before return address `pc` goes, if it says.
#[cfg(all(target_arch = "x86_64", unix, not(target_vendor = "apple")))]
fn target(pc: usize) -> Option<usize> {
    // SAFETY: `pc` is a return address in compiled code, a call before it.
    unsafe {
        let at = (pc - 5) as *const u8;
        (at.read() == 0xe8)
            .then(|| pc.wrapping_add_signed(at.add(1).cast::<i32>().read_unaligned() as isize))
    }
}

/// How far below its frame pointer the stack pointer of the function at
/// `start` is, by its prologue. `None`: the function is not a nabic one,
/// or its frame is over 8 pages.
#[cfg(all(target_arch = "x86_64", unix, not(target_vendor = "apple")))]
fn frame_size(start: usize) -> Option<usize> {
    // SAFETY: the code of a function; each pattern but the last ends
    // before it does.
    let code = |i: usize| unsafe { ((start + i) as *const u8).read() };
    // push rbp; mov rbp, rsp
    if [code(0), code(1), code(2), code(3)] != [0x55, 0x48, 0x89, 0xe5] {
        return None;
    }
    let (mut i, mut n) = (4, 0);
    loop {
        match code(i) {
            // push rbx; push r12 .. r15
            0x53 => (i, n) = (i + 1, n + 8),
            0x41 if (0x54..0x58).contains(&code(i + 1)) => (i, n) = (i + 2, n + 8),
            // mov r11d, pages
            0x41 if code(i + 1) == 0xbb => return None,
            0x48 => match (code(i + 1), code(i + 2)) {
                // sub rsp, imm32
                (0x81, 0xec) => {
                    let b = [code(i + 3), code(i + 4), code(i + 5), code(i + 6)];
                    (i, n) = (i + 7, n + u32::from_le_bytes(b) as usize);
                }
                // sub rsp, imm8
                (0x83, 0xec) => (i, n) = (i + 4, n + usize::from(code(i + 3))),
                // or qword ptr [rsp], 0
                (0x83, 0x0c) => i += 5,
                _ => return Some(n),
            },
            _ => return Some(n),
        }
    }
}

#[cfg(not(any(
    all(target_vendor = "apple", nabi_frames),
    all(target_arch = "aarch64", nabi_frames),
    all(target_arch = "x86_64", nabi_frames)
)))]
const fn from_runtime(_: &Table) -> Option<(usize, usize, usize)> {
    None
}

/// What `NABI_BACKTRACE` asks for: 0 none, 1 short, 2 full.
fn mode() -> u8 {
    match nabir_common::env_choice(c"NABI_BACKTRACE", "0|1|full") {
        Some("1") => 1,
        Some("full") => 2,
        _ => 0,
    }
}

/// `n` in decimal, at the end of `b` (10 bytes or more).
// Out of line, over a slice: a loop the optimizer does not unroll.
#[inline(never)]
fn decimal(mut n: u32, b: &mut [u8]) -> &[u8] {
    let mut i = b.len();
    loop {
        i -= 1;
        b[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            return &b[i..];
        }
    }
}

fn hex(n: usize, b: &mut [u8; 18]) -> &[u8] {
    b[0] = b'0';
    b[1] = b'x';
    let digits = 2 * size_of::<usize>();
    for i in 0..digits {
        b[2 + i] = b"0123456789abcdef"[(n >> (4 * (digits - 1 - i))) & 15];
    }
    &b[..2 + digits]
}

/// The backtrace of the panicking thread, to stderr, as `NABI_BACKTRACE`
/// asks.
pub(crate) fn report() {
    let mode = mode();
    if mode == 0 {
        return;
    }
    let out = |parts: &[&[u8]]| {
        nabir_common::write_all(2, parts);
    };
    let (fp, pc, sp) = (
        FRAME.0[0].swap(0, Ordering::Relaxed),
        FRAME.0[1].swap(0, Ordering::Relaxed),
        FRAME.0[2].swap(0, Ordering::Relaxed),
    );
    let Some(table) = Table::get().filter(|_| cfg!(nabi_frames) && pc != 0) else {
        out(&[
            b"note: no backtrace: this program was not linked with nabi's function table, or \
                 the panic came from inside the runtime\n",
        ]);
        return;
    };
    out(&[b"stack backtrace:\n"]);
    let mut shown = 0u32;
    let mut top = true;
    let mut last: Option<&[u8]> = None;
    let walk = Walk {
        table: &table,
        fp,
        sp,
        pc,
        left: 1024,
    };
    for (pc, place) in walk {
        let name = place.as_ref().map(|p| p.name);
        // The panic machinery's own frames lead the short form.
        let hidden = mode == 1 && top && name.is_some_and(|n| n.starts_with(b"core::panic::"));
        // The short form shows a name once in a row (a thunk and its
        // function, the C entry and the `main` it calls).
        let repeat = mode == 1 && name.is_some() && name == last;
        last = name;
        if hidden || repeat || (mode == 1 && name.is_none()) {
            continue;
        }
        top = false;
        let (mut dec, mut hexbuf, mut lb) = ([0u8; 10], [0u8; 18], [0u8; 10]);
        let (addr, dash): (&[u8], &[u8]) = if mode == 2 {
            (hex(pc, &mut hexbuf), b" - ")
        } else {
            (b"", b"")
        };
        let empty: &[u8] = b"";
        let at = if let Some((path, line)) = place.and_then(|p| p.at) {
            [
                b"             at ",
                path,
                b":",
                decimal(line, &mut lb),
                b"\n",
            ]
        } else {
            [empty; 5]
        };
        let index = decimal(shown, &mut dec);
        out(&[
            &b"   "[..4usize.saturating_sub(index.len())],
            index,
            b": ",
            addr,
            dash,
            name.unwrap_or(b"<unknown>"),
            b"\n",
            at[0],
            at[1],
            at[2],
            at[3],
            at[4],
        ]);
        shown += 1;
    }
    if mode == 1 {
        out(&[
            b"note: some details are omitted, run with `NABI_BACKTRACE=full` for a verbose \
                 backtrace.\n",
        ]);
    }
}

/// `NABI_BACKTRACE` (`std::backtrace::Backtrace::capture`): 0 off, 1
/// short, 2 full.
#[unsafe(no_mangle)]
pub extern "C" fn nabi_backtrace_mode() -> i32 {
    i32::from(mode())
}

/// The calling thread's frames in compiled code, innermost first: up to
/// `cap` return addresses into the `GcBuf<usize>` `out`; how many. The
/// stub of the same name passes the caller's frame pointer `fp` and
/// return address `ra` (`x86_64` Windows: the stack pointer past it, the
/// return address below that); without one (no frame walk on this
/// target) there are none.
///
/// # Safety
/// `out` must be a live `GcBuf<usize>` of at least `cap` elements.
#[cfg_attr(any(test, not(nabi_frames)), unsafe(no_mangle))]
#[allow(clippy::cast_ptr_alignment)] // `GcBuf` elements start 8-aligned
pub unsafe extern "C" fn nabi_backtrace_capture(
    out: *mut u8,
    cap: usize,
    fp: usize,
    ra: usize,
) -> usize {
    let Some(table) = Table::get().filter(|_| cfg!(nabi_frames) && !cfg!(test) && ra != 0) else {
        return 0;
    };
    let (pc, sp) = if cfg!(all(windows, target_arch = "x86_64")) {
        // SAFETY: the stub's stack pointer, just past the return address.
        (unsafe { read(ra - size_of::<usize>()) }, ra)
    } else {
        (ra, 0)
    };
    let walk = Walk {
        table: &table,
        fp,
        sp,
        pc,
        left: cap,
    };
    let mut n = 0;
    for (pc, place) in walk {
        if place.is_none() {
            break;
        }
        // SAFETY: `n < cap`, inside `out`'s elements, as the caller
        // promises.
        unsafe { out.add(HEADER_SIZE).cast::<usize>().add(n).write(pc) };
        n += 1;
    }
    n
}

/// The function name of return address `pc` (a frame
/// `nabi_backtrace_capture` found); empty when unknown.
#[unsafe(no_mangle)]
pub extern "C" fn nabi_backtrace_name(pc: usize) -> NabiStr {
    let p = Table::get().and_then(|t| t.place(pc.wrapping_sub(1)));
    build(&[p.map_or(&b""[..], |p| p.name)])
}

/// The source path of return address `pc`; empty when unknown.
#[unsafe(no_mangle)]
pub extern "C" fn nabi_backtrace_file(pc: usize) -> NabiStr {
    let p = Table::get().and_then(|t| t.place(pc.wrapping_sub(1)));
    build(&[p.and_then(|p| p.at).map_or(&b""[..], |a| a.0)])
}

/// The source line of return address `pc`; 0 when unknown.
#[unsafe(no_mangle)]
pub extern "C" fn nabi_backtrace_line(pc: usize) -> u32 {
    let p = Table::get().and_then(|t| t.place(pc.wrapping_sub(1)));
    p.and_then(|p| p.at).map_or(0, |a| a.1)
}

// The panic entry points compiled code calls: each saves its caller's
// frame pointer and return address in `FRAME`, then jumps to the Rust
// function of the same name.

#[cfg(all(not(test), nabi_frames, target_vendor = "apple"))]
macro_rules! head {
    ($n:ident) => {
        concat!(
            ".globl _",
            stringify!($n),
            "\n.p2align 2\n_",
            stringify!($n),
            ":\n"
        )
    };
}

#[cfg(all(not(test), nabi_frames, windows, target_arch = "x86"))]
macro_rules! head {
    ($n:ident) => {
        concat!(
            ".globl _",
            stringify!($n),
            "\n.p2align 4\n_",
            stringify!($n),
            ":\n"
        )
    };
}

#[cfg(all(not(test), nabi_frames, windows, not(target_arch = "x86")))]
macro_rules! head {
    ($n:ident) => {
        concat!(
            ".globl ",
            stringify!($n),
            "\n.p2align 4\n",
            stringify!($n),
            ":\n"
        )
    };
}

#[cfg(all(not(test), nabi_frames, not(windows), not(target_vendor = "apple")))]
macro_rules! head {
    ($n:ident) => {
        concat!(
            ".globl ",
            stringify!($n),
            "\n.type ",
            stringify!($n),
            ", %function\n.p2align 4\n",
            stringify!($n),
            ":\n"
        )
    };
}

#[cfg(all(not(test), nabi_frames))]
macro_rules! stub {
    ($n:ident, $save:expr $(, $opt:ident)?) => {
        core::arch::global_asm!(
            concat!(".text\n", head!($n), $save),
            imp = sym crate::$n,
            frame = sym FRAME,
            $(options($opt))?
        );
    };
}

#[cfg(all(not(test), nabi_frames, target_arch = "x86_64"))]
macro_rules! save {
    () => {
        "mov qword ptr [rip + {frame}], rbp
         mov rax, qword ptr [rsp]
         mov qword ptr [rip + {frame} + 8], rax
         lea rax, [rsp + 8]
         mov qword ptr [rip + {frame} + 16], rax
         jmp {imp}\n"
    };
}

// i386 Linux code is position independent: the address from a call.
#[cfg(all(not(test), nabi_frames, target_arch = "x86", not(windows)))]
macro_rules! save {
    () => {
        "call 2f
         2: popl %ecx
         movl %ebp, {frame}-2b(%ecx)
         movl (%esp), %eax
         movl %eax, {frame}+4-2b(%ecx)
         jmp {imp}\n"
    };
}

#[cfg(all(not(test), nabi_frames, target_arch = "x86", windows))]
macro_rules! save {
    () => {
        "movl %ebp, {frame}
         movl (%esp), %eax
         movl %eax, {frame}+4
         jmp {imp}\n"
    };
}

#[cfg(all(
    not(test),
    nabi_frames,
    target_arch = "aarch64",
    target_vendor = "apple"
))]
macro_rules! save {
    () => {
        "adrp x16, {frame}@PAGE
         add x16, x16, {frame}@PAGEOFF
         stp x29, x30, [x16]
         b {imp}\n"
    };
}

#[cfg(all(
    not(test),
    nabi_frames,
    target_arch = "aarch64",
    not(target_vendor = "apple")
))]
macro_rules! save {
    () => {
        "adrp x16, {frame}
         add x16, x16, :lo12:{frame}
         stp x29, x30, [x16]
         b {imp}\n"
    };
}

#[cfg(all(not(test), nabi_frames, target_arch = "arm"))]
macro_rules! save {
    () => {
        "ldr ip, 3f
         2: add ip, pc, ip
         str r11, [ip]
         str lr, [ip, #4]
         b {imp}
         3: .word {frame} - (2b + 8)\n"
    };
}

#[cfg(all(not(test), nabi_frames, target_arch = "riscv64"))]
macro_rules! save {
    () => {
        "lla t0, {frame}
         sd s0, 0(t0)
         sd ra, 8(t0)
         tail {imp}\n"
    };
}

#[cfg(all(not(test), nabi_frames, target_arch = "riscv32"))]
macro_rules! save {
    () => {
        "lla t0, {frame}
         sw s0, 0(t0)
         sw ra, 4(t0)
         tail {imp}\n"
    };
}

#[cfg(all(not(test), nabi_frames, target_arch = "s390x"))]
macro_rules! save {
    () => {
        "larl %r1, {frame}
         stg %r11, 0(%r1)
         stg %r14, 8(%r1)
         jg {imp}\n"
    };
}

#[cfg(all(not(test), nabi_frames, target_arch = "x86"))]
macro_rules! stubs {
    ($($n:ident),*) => {$(stub!($n, save!(), att_syntax);)*};
}

#[cfg(all(not(test), nabi_frames, not(target_arch = "x86")))]
macro_rules! stubs {
    ($($n:ident),*) => {$(stub!($n, save!());)*};
}

#[cfg(all(not(test), nabi_frames))]
stubs!(nabi_panic, nabi_panic_at, nabi_panic_str, nabi_try_failed);

// `nabi_backtrace_capture`'s stub: the caller's frame pointer and return
// address become the third and fourth arguments.

#[cfg(all(not(test), nabi_frames))]
macro_rules! capture {
    ($body:expr $(, $opt:ident)?) => {
        core::arch::global_asm!(
            concat!(".text\n", head!(nabi_backtrace_capture), $body),
            imp = sym nabi_backtrace_capture,
            $(options($opt))?
        );
    };
}

#[cfg(all(not(test), nabi_frames, target_arch = "x86_64", not(windows)))]
capture!(
    "mov rdx, rbp
     mov rcx, qword ptr [rsp]
     jmp {imp}\n"
);

#[cfg(all(not(test), nabi_frames, target_arch = "x86_64", windows))]
capture!(
    "mov r8, rbp
     lea r9, [rsp + 8]
     jmp {imp}\n"
);

// i386: arguments on the stack, so a frame of its own that passes all
// four (16-byte aligned at the call).
#[cfg(all(not(test), nabi_frames, target_arch = "x86"))]
capture!(
    "subl $12, %esp
     pushl 12(%esp)
     pushl %ebp
     pushl 28(%esp)
     pushl 28(%esp)
     call {imp}
     addl $28, %esp
     ret\n",
    att_syntax
);

#[cfg(all(not(test), nabi_frames, target_arch = "aarch64"))]
capture!(
    "mov x2, x29
     mov x3, x30
     b {imp}\n"
);

#[cfg(all(not(test), nabi_frames, target_arch = "arm"))]
capture!(
    "mov r2, r11
     mov r3, lr
     b {imp}\n"
);

#[cfg(all(
    not(test),
    nabi_frames,
    any(target_arch = "riscv64", target_arch = "riscv32")
))]
capture!(
    "mv a2, s0
     mv a3, ra
     tail {imp}\n"
);

#[cfg(all(not(test), nabi_frames, target_arch = "s390x"))]
capture!(
    "lgr %r4, %r11
     lgr %r5, %r14
     jg {imp}\n"
);
