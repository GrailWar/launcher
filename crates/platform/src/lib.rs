//! Shared launcher, distribution and publisher services.
mod activation;
pub mod api;
pub mod catalog;
pub mod download;
pub mod engine;
pub mod graphics;
pub mod identity;
pub mod install;
mod metadata;
pub mod objects;
pub mod operations;
pub mod play;
pub mod projects;
pub mod standby;
pub mod steam;
pub mod uninstall;
pub const PROTOCOL: u32 = 1;
