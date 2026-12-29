//! Use cases of mediasort. UI-agnostic: CLI, daemon and web only call into this crate.
//!
//! The use cases depend only on the [`ports`]; adapters are injected by the composition root.

pub mod archive;
pub mod bindings;
pub mod history;
pub mod media_files;
pub mod naming;
pub mod ports;
pub mod postprocess;
pub mod preview;
pub mod rename;
pub mod resolver;
pub mod samples;
pub mod watch;

#[cfg(test)]
pub(crate) mod testing;
