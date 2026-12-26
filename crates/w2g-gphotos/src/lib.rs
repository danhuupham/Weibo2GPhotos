//! Google Photos mobile protobuf/RPC client and first-party maintenance operations.

#![forbid(unsafe_code)]
#![warn(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]

pub mod archive;
pub mod auth;
pub mod collections;
pub mod dedup;
pub mod embedded_auth;
pub mod error;
pub mod metadata;
pub mod pagination;
pub mod pool;
pub mod proto;
pub mod rpc;
pub mod search;
pub mod trash;
pub mod uploader;

pub use pagination::{retry_mutation_rpc, retry_mutation_rpc_finalizing};
pub use uploader::sleep_for_client;
