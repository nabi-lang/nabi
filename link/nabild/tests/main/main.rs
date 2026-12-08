//! The linker tests, one binary with a module per format: `cargo test -p
//! nabild --test main elf::riscv::` runs one of them.

mod coff;
mod elf;
mod link;
mod malformed;
mod wasm;

use std::process::{Command, Output};
use std::time::Duration;

/// The output of `cmd`, whose program a test just linked. A child that
/// another test thread forked before that file was closed holds it open
/// for writing until its exec: ETXTBSY is tried again.
pub(crate) fn run(cmd: &mut Command) -> Output {
    const ETXTBSY: i32 = 26;
    for _ in 0..200 {
        match cmd.output() {
            Err(e) if cfg!(unix) && e.raw_os_error() == Some(ETXTBSY) => {
                std::thread::sleep(Duration::from_millis(10));
            }
            r => return r.unwrap(),
        }
    }
    panic!("{cmd:?}: text file busy");
}
