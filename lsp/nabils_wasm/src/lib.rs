//! `nabils` for the browser: the language server as a wasm32-wasip1
//! reactor (`Embedded`). Its host, `nabils.mjs`, gives it a file system
//! in memory; `nabils_start` writes the library sources it carries there,
//! under `/nabi/lib`, and the host adds packages and other files.
//!
//! Strings cross as UTF-8 in memory from `nabils_alloc`. A call that
//! answers returns the byte length of a JSON array of the messages the
//! server sent, at `nabils_output`.

#![cfg(target_family = "wasm")]

use nabils::Embedded;
use std::cell::RefCell;
use std::path::{Path, PathBuf};

mod library {
    include!(concat!(env!("OUT_DIR"), "/library.rs"));
}

#[global_allocator]
static ALLOC: nabic_core::alloc::Alloc = nabic_core::alloc::Alloc;

/// Where the library sources go.
const LIB: &str = "/nabi/lib";

thread_local! {
    static SERVER: RefCell<Option<Embedded>> = const { RefCell::new(None) };
    static OUTPUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// `len` bytes for the host to write a string into.
#[unsafe(no_mangle)]
pub extern "C" fn nabils_alloc(len: usize) -> *mut u8 {
    let mut v = Vec::<u8>::with_capacity(len.max(1));
    let p = v.as_mut_ptr();
    std::mem::forget(v);
    p
}

/// Free what `nabils_alloc(len)` gave.
///
/// # Safety
///
/// `p` is from `nabils_alloc(len)` and freed once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nabils_free(p: *mut u8, len: usize) {
    drop(unsafe { Vec::from_raw_parts(p, 0, len.max(1)) });
}

/// The last answer.
#[unsafe(no_mangle)]
pub extern "C" fn nabils_output() -> *const u8 {
    OUTPUT.with(|o| o.borrow().as_ptr())
}

/// Write the library into the file system and start the server: 0, or
/// 1 when a file cannot be written (said on stderr).
#[unsafe(no_mangle)]
pub extern "C" fn nabils_start() -> i32 {
    let lib = Path::new(LIB);
    for (rel, text) in library::FILES {
        let path = lib.join(rel);
        let made = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(&path, text));
        if let Err(e) = made {
            eprintln!("nabils: cannot write {}: {e}", path.display());
            return 1;
        }
    }
    let bootstrap = ["core", "std", "bare"]
        .iter()
        .map(|t| lib.join(t).join("src/lib.nabi"))
        .collect();
    SERVER.with(|s| *s.borrow_mut() = Some(Embedded::new(bootstrap, Vec::new())));
    0
}

/// Mount package `name` (UTF-8 at `name`, `name_len` bytes) from its
/// root file (at `root`) for every check from now on.
///
/// # Safety
///
/// Both strings are `len` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nabils_extern(
    name: *const u8,
    name_len: usize,
    root: *const u8,
    root_len: usize,
) {
    let name = unsafe { text(name, name_len) };
    let root = PathBuf::from(unsafe { text(root, root_len) });
    with(|s| {
        s.add_extern(&name, root);
        Vec::new()
    });
}

/// Handle a JSON-RPC message (UTF-8 at `msg`, `len` bytes); the answer.
///
/// # Safety
///
/// `msg` is `len` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn nabils_message(msg: *const u8, len: usize) -> usize {
    let msg = unsafe { text(msg, len) };
    with(|s| s.message(&msg))
}

/// Run the checks waiting for edits to settle; the answer.
#[unsafe(no_mangle)]
pub extern "C" fn nabils_idle() -> usize {
    with(Embedded::idle)
}

/// Milliseconds until `nabils_idle` has work, or -1 for none.
#[unsafe(no_mangle)]
pub extern "C" fn nabils_due() -> i32 {
    SERVER.with(|s| {
        s.borrow()
            .as_ref()
            .and_then(Embedded::due)
            .map_or(-1, |d| i32::try_from(d.as_millis()).unwrap_or(i32::MAX))
    })
}

/// The exit code once `exit` came, else -1.
#[unsafe(no_mangle)]
pub extern "C" fn nabils_exit_code() -> i32 {
    SERVER.with(|s| {
        s.borrow()
            .as_ref()
            .and_then(Embedded::exit_code)
            .unwrap_or(-1)
    })
}

/// `f` on the server; its messages become the answer.
fn with(f: impl FnOnce(&mut Embedded) -> Vec<String>) -> usize {
    let msgs = SERVER.with(|s| s.borrow_mut().as_mut().map_or_default(f));
    let json = format!("[{}]", msgs.join(","));
    OUTPUT.with(|o| {
        let mut o = o.borrow_mut();
        *o = json.into_bytes();
        o.len()
    })
}

unsafe fn text(p: *const u8, len: usize) -> String {
    let bytes = unsafe { std::slice::from_raw_parts(p, len) };
    String::from_utf8_lossy(bytes).into_owned()
}
