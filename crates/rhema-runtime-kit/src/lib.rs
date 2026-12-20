//! Shared runtime services for rhema frontends.
//!
//! The shell macros live in `rhema-bash`; this crate owns the host-side
//! monitoring and state that make those macros useful in a session.
//! Frontends keep their display and lifecycle policy, while every
//! frontend gets the same job finish feed and vision transfer.

#![forbid(unsafe_code)]

pub mod accounting;
pub mod jobs;
pub mod kits;
pub mod mcp;
pub mod monitor;
pub mod shared;
pub mod vision;
