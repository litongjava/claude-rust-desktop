//! Lowest layer of the engine: filesystem helpers, the data-directory layout,
//! logging, diffing and streaming primitives. This crate has no dependency on
//! the model, tool or session layers.

pub mod cache;
pub mod cost_tracker;
pub mod data_layout;
pub mod diff;
pub mod fs;
pub mod logger;
pub mod request_usage;
pub mod streaming;
pub mod structured_output;
