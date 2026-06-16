//! # AgentCoin L2 Rollup
//!
//! The L2 rollup system provides:
//!
//! - **Pluggable Data Availability** (`da` module) — MockDaClient for zero-cost
//!   local development, plus Celestia and EigenDA adapters for production.
//! - **Sequencer** (`sequencer` module) — collects transactions, executes them
//!   in the L2 execution engine, generates STARK validity proofs, and submits
//!   batches to the configured DA layer.
//!
//! # Zero-Cost Local Development
//!
//! ```rust
//! use l2_rollup::sequencer::{Sequencer, SequencerConfig};
//!
//! let mut seq = Sequencer::new_local();
//! // seq.submit_batch(&transactions)?;
//! ```
//!
//! This uses `MockDaClient` by default — stores blobs as files on disk.
//! No Docker, no testnet tokens, no internet required.

pub mod da;
pub mod sequencer;
