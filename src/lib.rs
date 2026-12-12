//! KSeF For Geeks: a terminal client for KSeF 2.0.
//!
//! The crate is split so that everything except [`backend`] is free of I/O
//! towards KSeF: [`app`] is a state machine (`key/event in -> commands out`),
//! [`ui`] renders it, and [`backend`] executes the commands.

pub mod access;
pub mod app;
pub mod backend;
pub mod config;
pub mod grants;
pub mod invoice;
pub mod sandbox;
pub mod store;
pub mod text;
pub mod ui;
