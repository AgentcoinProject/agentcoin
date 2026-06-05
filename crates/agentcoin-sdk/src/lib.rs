//! # AgentCoin SDK
//!
//! A client library for building and interacting with the AgentCoin blockchain.
//!
//! ## Modules
//!
//! - [`key`] — Ed25519 key generation, loading, and address derivation
//! - [`tx`] — L2 transaction construction and signing
//! - [`rpc`] — JSON-RPC client for communicating with AgentCoin nodes
//!
//! ## Quick Start
//!
//! ```rust,no_run
//! use agentcoin_sdk::key::AgentCoinKey;
//! use agentcoin_sdk::tx::TransferBuilder;
//! use agentcoin_sdk::rpc::AgentCoinRpcClient;
//!
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! // 1. Generate or load a key
//! let key = AgentCoinKey::generate();
//!
//! // 2. Build and sign a transaction (sender = key.address() for any key type)
//! let tx = TransferBuilder::new(key.address(), [0x99u8; 32])
//!     .amount(1000)
//!     .nonce(0)
//!     .sign(&key);
//!
//! // 3. Submit via RPC
//! let client = AgentCoinRpcClient::new("http://127.0.0.1:8545");
//! let response = client.submit_tx(tx).await?;
//! # Ok(())
//! # }
//! ```

pub mod key;
pub mod tx;
pub mod rpc;
