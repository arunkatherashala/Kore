//! Layer 19 — KoreCluster
//!
//! Multi-process query distribution over TCP.
//!
//! Architecture:
//!   Coordinator  — splits DataBlocks into shards, distributes to Workers,
//!                  merges partial results.
//!   Worker       — tokio TCP server; executes tasks (currently: row count +
//!                  pass-through) and returns partial DataBlocks.
//!   Protocol     — length-prefixed JSON messages (u32 BE length + JSON body).

pub mod coordinator;
pub mod protocol;
pub mod worker;

pub use coordinator::Coordinator;
pub use protocol::{KoreMessage, ResultPayload, TaskPayload};
pub use worker::Worker;
