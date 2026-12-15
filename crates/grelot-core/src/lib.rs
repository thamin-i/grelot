//! Deterministic lifecycle. The caller serializes events and executes effects.
#![forbid(unsafe_code)]
mod engine;
mod model;
mod schedule;
pub use engine::{Engine, Item};
pub use model::*;
pub use schedule::{BatchQueue, DISPATCH_LIMIT, Deadline};
