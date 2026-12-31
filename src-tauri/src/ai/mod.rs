//! Glue shim: the AI modules live in `memlore_engine::ai`; only the
//! desktop-only parts stay here (mobile-app plan, phase 10): child processes and
//! the speech pack downloads.

pub use memlore_engine::ai::*;
pub mod on_device;
pub mod providers;
pub mod speech_assets;
