// Copyright 2025 Agentcoin Foundation. All rights reserved.
// Agentcoin is free software and distributed under GNU General Public License.
// See http://www.gnu.org/licenses/

//! Stateless Witness Types
//!
//! A block witness is a compact bundle of data that allows a light client or
//! AI agent to locally verify the execution of a block without having the full
//! state. It contains:
//!
//! 1. The execution bytecodes accessed during block execution
//! 2. The values of all storage keys read/written
//! 3. The Merkle proofs connecting those keys to the block's state root

use cfx_types::{H160, H256, U256};
use serde::{Deserialize, Serialize};

/// A single storage key-access record within a witness.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WitnessStorageEntry {
    /// The address of the contract whose storage was accessed.
    pub address: H160,
    /// The 32-byte storage position that was read or written.
    pub position: H256,
    /// The value at this storage position at the time of execution.
    pub value: H256,
}

/// A single account access within a witness.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WitnessAccountEntry {
    /// The address of the account.
    pub address: H160,
    /// The nonce of the account at this state.
    pub nonce: U256,
    /// The balance of the account at this state.
    pub balance: U256,
    /// The code hash of the account.
    pub code_hash: H256,
    /// The storage root of the account.
    pub storage_root: H256,
}

/// The read/write set for a single transaction within a block.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransactionWitness {
    /// The transaction hash.
    pub tx_hash: H256,
    /// Accounts accessed (read or written) during execution.
    pub accessed_accounts: Vec<WitnessAccountEntry>,
    /// Storage keys accessed during execution.
    pub accessed_storage: Vec<WitnessStorageEntry>,
    /// Bytecode of contracts that were executed (deduplicated by code hash).
    pub bytecodes: Vec<BytecodeEntry>,
}

/// A single bytecode entry (contract code) referenced in a witness.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BytecodeEntry {
    /// The code hash (keccak of the bytecode).
    pub code_hash: H256,
    /// The raw bytecode bytes (hex-encoded).
    pub code: String,
}

/// A compact Merkle proof for a key in the state trie.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StateProof {
    /// The address of the account this proof is for.
    pub address: H160,
    /// The storage position (empty for account proof).
    pub position: Option<H256>,
    /// RLP-encoded Merkle proof nodes.
    pub proof_nodes: Vec<String>,
}

/// The full block witness response.
///
/// Intended for use by light clients and AI agents that want to verify
/// block execution without the full state database. Enough data is included
/// to reconstruct the state transitions and verify against the block's
/// `deferred_state_root`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockWitness {
    /// The block hash this witness is for.
    pub block_hash: H256,
    /// The epoch number of the pivot block.
    pub epoch_number: U256,
    /// The deferred state root after executing this block.
    pub state_root: H256,
    /// Per-transaction witness data.
    pub transaction_witnesses: Vec<TransactionWitness>,
    /// Merkle proofs for all accessed state keys.
    pub state_proofs: Vec<StateProof>,
}

/// Request for `cfx_getBlockWitness`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockWitnessRequest {
    /// The block hash to get a witness for.
    pub block_hash: H256,
}

impl BlockWitness {
    /// Estimate the compressed size of this witness.
    /// Useful for clients to budget download bandwidth.
    pub fn estimated_size(&self) -> usize {
        let mut size = std::mem::size_of::<BlockWitness>();
        for tx_witness in &self.transaction_witnesses {
            size += std::mem::size_of::<TransactionWitness>();
            size += tx_witness.accessed_accounts.len()
                * std::mem::size_of::<WitnessAccountEntry>();
            size += tx_witness.accessed_storage.len()
                * std::mem::size_of::<WitnessStorageEntry>();
            for bc in &tx_witness.bytecodes {
                size += 32 + bc.code.len() / 2; // hex encoding overhead
            }
        }
        for proof in &self.state_proofs {
            size += std::mem::size_of::<StateProof>();
            for node in &proof.proof_nodes {
                size += node.len();
            }
        }
        size
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_witness_estimated_size() {
        let witness = BlockWitness {
            block_hash: H256::default(),
            epoch_number: U256::zero(),
            state_root: H256::default(),
            transaction_witnesses: vec![TransactionWitness {
                tx_hash: H256::default(),
                accessed_accounts: vec![WitnessAccountEntry {
                    address: H160::default(),
                    nonce: U256::zero(),
                    balance: U256::zero(),
                    code_hash: H256::default(),
                    storage_root: H256::default(),
                }],
                accessed_storage: vec![WitnessStorageEntry {
                    address: H160::default(),
                    position: H256::default(),
                    value: H256::default(),
                }],
                bytecodes: vec![BytecodeEntry {
                    code_hash: H256::default(),
                    code: "0x60006000".into(),
                }],
            }],
            state_proofs: vec![StateProof {
                address: H160::default(),
                position: None,
                proof_nodes: vec![],
            }],
        };
        assert!(witness.estimated_size() > 0);
    }
}
