//! Auto-generated gRPC client/server code from `api.proto`.
//!
//! This crate compiles `api.proto` at build time using `tonic-build` /
//! `prost-build`, and exposes the generated types and services here.
//!
//! ## Usage
//!
//! ```toml
//! [dependencies]
//! proto-build = { path = "../crates/proto-build" }
//! tonic = "0.12"
//! ```
//!
//! ```rust,ignore
//! use proto::blockchain::api::v1::{
//!     transaction_service_client::TransactionServiceClient,
//!     transaction_service_server::{TransactionService, TransactionServiceServer},
//!     L2TransactionMessage,
//! };
//! ```

/// Generated protocol buffer types and gRPC service definitions.
pub mod proto {
    tonic::include_proto!("blockchain.api.v1");
}
