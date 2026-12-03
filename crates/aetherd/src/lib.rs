//! aetherd — the Aether control plane daemon.
//!
//! Aether does NOT reimplement model hot-swapping, LRU eviction or downloads: llama-server's
//! router mode does that. aetherd supervises ONE router-mode llama-server and adds a secure
//! multi-client gateway and a per-request flight recorder on top. See HANDOFF.md.

#[cfg(not(unix))]
compile_error!("aetherd targets macOS and Linux only");

pub mod adapters;
pub mod agent;
pub mod auth;
pub mod clients;
pub mod config;
pub mod gateway;
pub mod inspect;
pub mod logring;
pub mod paths;
pub mod presets;
pub mod procmem;
pub mod recorder;
pub mod rotlog;
pub mod scheduler;
pub mod signals;
pub mod supervisor;
