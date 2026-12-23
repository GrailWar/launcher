//! Shared launcher, distribution and publisher services.
mod activation;
pub mod api;
pub mod download;
pub mod graphics;
pub mod identity;
pub mod install;
mod metadata;
pub mod play;
pub mod standby;
pub mod steam;
pub mod uninstall;
pub const PROTOCOL: u32 = 1;
#[cfg(test)]
mod journey;
#[cfg(test)]
#[path = "../../../tests/loopback.rs"]
mod loopback;
