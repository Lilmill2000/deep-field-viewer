//! The parts of `dfv-server` (docs/ENGINE_DESIGN.md, 4 to 7). The supervisor speaks HTTP
//! and never parses a picture; each picture has a process of its own, which locks
//! itself in before it gets it.
#![cfg(target_os = "linux")]

// (Not used yet.)
use dfv_core as _;

#[cfg(target_arch = "aarch64")]
#[path = "calls_aarch64.rs"]
mod calls;
#[cfg(target_arch = "x86_64")]
#[path = "calls_x86_64.rs"]
mod calls;
pub mod config;
pub mod http;
pub mod imaginary;
pub mod jobdir;
pub mod log;
pub mod queue;
pub mod routes;
pub mod sandbox;
pub mod server;
pub mod wire;
pub mod worker;
