//! The mutator TLS block `nabi_tls`: slot offsets the
//! compiler and the runtime agree on. Plain constants only.

/// A slot `words` pointers plus `bytes` bytes into the block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slot {
    pub words: u32,
    pub bytes: u32,
}

impl Slot {
    /// Byte offset at pointer width `ptr` (bytes).
    #[must_use]
    pub const fn offset(self, ptr: u32) -> u32 {
        self.words * ptr + self.bytes
    }
}

const fn at(words: u32, bytes: u32) -> Slot {
    Slot { words, bytes }
}

pub const SHADOW_STACK_TOP: Slot = at(0, 0);
pub const TLAB_CURSOR: Slot = at(1, 0);
pub const TLAB_LIMIT: Slot = at(2, 0);
pub const WB_LOG_CURSOR: Slot = at(3, 0);
pub const WB_LOG_LIMIT: Slot = at(4, 0);
pub const SATB_CURSOR: Slot = at(5, 0);
pub const SATB_LIMIT: Slot = at(6, 0);
pub const TASK_WORKER: Slot = at(7, 0);
pub const STACK_GUARD: Slot = at(8, 0);
pub const WORKER_ID: Slot = at(10, 0);
pub const YIELD_FLAG: Slot = at(10, 8);
pub const MUTATOR_STATE: Slot = at(10, 9);
/// Implementation-defined slots (outside the ABI) follow the ABI part.
/// Depth of the `#[no_safepoint]` calls a debug nabic brackets (`u8`).
pub const NO_SAFEPOINT: Slot = at(10, 10);
/// How the thread joined the runtime (`u8`, `tls::ATTACHED_*`; 0: not).
pub const ATTACHED: Slot = at(10, 11);
/// A concurrent evacuation runs (`u8`, nonzero): the loaded-value
/// barrier of code built with `-C gc-load-barrier` takes its slow path.
pub const EVAC_FLAG: Slot = at(10, 12);
pub const TASK_LANE: Slot = at(10, 16);
pub const STATIC_INITS: Slot = at(11, 16);
pub const HELD_LOCKS: Slot = at(12, 16);
/// The thread's name in reports, `{ptr, len}` (null: unnamed).
pub const THREAD_NAME: Slot = at(13, 16);
/// Where the error in flight was thrown: the address of a static,
/// NUL-terminated `str` (null or empty: not known). Compiled code
/// stores it at a `throw`.
pub const THROW_SITE: Slot = at(15, 16);
/// The bump range of objects over a line that miss the TLAB
/// (`nabir_gc`), like `TLAB_CURSOR` / `TLAB_LIMIT`.
pub const MEDIUM_CURSOR: Slot = at(16, 16);
pub const MEDIUM_LIMIT: Slot = at(17, 16);
/// errno (`i32`) and, on Windows, `GetLastError` (`u32`) as the last
/// `#[errno]` call left them.
pub const ERRNO: Slot = at(18, 16);
pub const LAST_ERROR: Slot = at(18, 20);
/// C entries of `extern "C" fn`s running on this thread that foreign
/// code called (`u32`): a panic below one aborts.
pub const FOREIGN: Slot = at(18, 24);
/// The innermost `#[on_panic]` entry's recovery record, or null.
pub const CATCH: Slot = at(18, 32);
/// Bytes of GC objects this thread allocated (`u64`, 4-aligned on 32-bit
/// targets).
///
/// The bump ranges and large objects handed to it, less the unused tails
/// of the ranges a pause took back; only its owner writes it while it
/// runs.
pub const ALLOCATED: Slot = at(19, 32);
/// Size of the block; it is aligned to 8.
pub const SIZE: Slot = at(19, 40);
pub const ALIGN: u32 = 8;
