//! `nabic`: see the library.

mod alloc;

#[global_allocator]
static ALLOC: alloc::Alloc = alloc::Alloc;

fn main() {
    nabic::main();
}
