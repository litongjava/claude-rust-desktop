//! Standalone `ds-harness-remote` Host protocol crate (Noise IK tunnel,
//! DSHF v1 fragmentation, control WebSocket, and local RPC/Mux bridge).
//!
//! Zero coupling to `deepseek-code-core` or any specific HTTP server framework.

pub mod tunnel;

pub use crate::tunnel::{spawn_remote_host, RemoteHostConfig};
