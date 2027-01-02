//! What `dfv_app`, `dfv_server`, `dfv_lib` and `dfv_thumbs` have in common
//! (docs/ENGINE_DESIGN.md, 7): what is asked of a picture, what that takes of the
//! machine, the work itself, and what is told of it. No window, no console, and
//! nothing that ends the program.

pub mod ask;
pub mod convert;
pub mod exit;
pub mod failure;
pub mod gate;
pub mod info;
pub mod json;
pub mod list;
pub mod needs;
pub mod options;
pub mod service;
pub mod stop;
pub mod trace;
pub mod words;

/// (As in the programs: `gate`'s test asks it for the memory that is held.)
#[cfg(test)]
#[global_allocator]
static ALLOC: dfv_engine::sys::alloc::Alloc = dfv_engine::sys::alloc::Alloc;
