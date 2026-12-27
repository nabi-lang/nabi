//! `nabic`: see the library.

#[global_allocator]
static ALLOC: nabic_core::alloc::Alloc = nabic_core::alloc::Alloc;

fn main() {
    nabic::main();
}
