// Copyright 2019 Conflux Foundation. All rights reserved.
// Conflux is free software and distributed under GNU General Public License.
// See http://www.gnu.org/licenses/

use crate::RpcAddress;
use cfx_types::{H256, U256};
use serde::{Deserialize, Serialize};

/// Request for `cfx_getSpeculativeState`.
///
/// The agent specifies which addresses to query and which pending transactions
/// to include in the speculation. The node returns the state *as if* those
/// transactions had already been committed.
#[derive(Debug, Default, Deserialize, PartialEq, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SpeculativeStateRequest {
    /// Addresses to query (balance + nonce returned for each).
    pub addresses: Vec<RpcAddress>,

    /// Optional storage keys to query.
    #[serde(default)]
    pub storage_keys: Vec<SpeculativeStorageKey>,

    /// Optional transaction hashes already in the mempool to include in the
    /// speculative state calculation. If empty, all pending (ready)
    /// transactions for the requested addresses are included automatically.
    #[serde(default)]
    pub transactions: Vec<H256>,

    /// Max speculative depth (blocks ahead of pivot chain).
    /// Defaults to 2. Rejected if > `MAX_SPEC_DEPTH`.
    #[serde(default = "default_max_spec_depth")]
    pub max_spec_depth: u32,
}

fn default_max_spec_depth() -> u32 { 2 }

/// A specific storage key to query in the speculative state.
#[derive(Debug, Deserialize, PartialEq, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SpeculativeStorageKey {
    pub address: RpcAddress,
    pub position: U256,
}

/// Result of a single speculative transaction.
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SpeculativeTxResult {
    /// Transaction hash
    pub tx_hash: H256,
    /// Execution succeeded?
    pub success: bool,
    /// Gas used by this transaction
    pub gas_used: U256,
    /// Output data (if any)
    pub output: String,
    /// Error message (if execution failed)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Response for `cfx_getSpeculativeState`.
///
/// Contains the state as it would be if the specified pending transactions
/// were committed, along with execution results for each speculated tx.
#[derive(Debug, Default, Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SpeculativeStateResponse {
    /// Whether this state is speculative (not finalized).
    pub is_speculative: bool,

    /// The epoch number this speculation is based on.
    pub epoch_number: U256,

    /// Balances for each requested address, after speculative execution.
    #[serde(default)]
    pub balances: Vec<SpeculativeBalance>,

    /// Nonces for each requested address, after speculative execution.
    #[serde(default)]
    pub nonces: Vec<SpeculativeNonce>,

    /// Storage values for each requested key, after speculative execution.
    #[serde(default)]
    pub storage: Vec<SpeculativeStorageEntry>,

    /// Results of executing each speculated transaction.
    #[serde(default)]
    pub executed_transactions: Vec<SpeculativeTxResult>,
}

/// Balance for a single address in the speculative state.
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SpeculativeBalance {
    pub address: RpcAddress,
    pub balance: U256,
}

/// Nonce for a single address in the speculative state.
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SpeculativeNonce {
    pub address: RpcAddress,
    pub nonce: U256,
}

/// A storage entry in the speculative state.
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SpeculativeStorageEntry {
    pub address: RpcAddress,
    pub position: U256,
    pub value: H256,
}
