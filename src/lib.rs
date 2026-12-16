//! Focus Widget — Vikunja desktop timer.
//!
//! The crate is split into a pure domain layer, a Vikunja REST client, local
//! storage (TOML config + SQLite journal), a serialized background sync worker,
//! Windows platform helpers and the GPUI user interface.

pub mod api;
pub mod app;
pub mod domain;
pub mod platform;
pub mod secret;
pub mod storage;
pub mod sync;
pub mod ui;
