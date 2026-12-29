//! Shared GWP format, local editor operations, installer and in-process VFS.
mod catalog;
mod format;
pub use catalog::*;
mod manifest;
mod modules;
pub use modules::*;
mod paths;
mod public_config;
mod reader;
mod writer;
pub use ed25519_dalek::{SigningKey, VerifyingKey};
pub use format::*;
pub use manifest::*;
pub use paths::*;
pub use reader::*;
pub use writer::*;
pub use zeroize::Zeroizing;
