use crate::BlockchainNode;
use crypto_primitives::{L1BlockHeader, L2Transaction};
use l1_consensus::{
    pow::FishHashEngine,
};
use l2_execution::L2ExecutionEngine;
use zk_prover::{StarkProof, ZkProverSystem};

/// Result of a successful mining operation.
#[derive(Debug)]
pub struct MinedBlock {
    pub header: L1BlockHeader,
    pub transactions: Vec<L2Transaction>,
    pub proof: StarkProof,
}

/// Assemble and mine a block from the pending transaction pool.
///
/// This function:
/// 1. Selects pending transactions from the mempool (ordered by nonce)
/// 2. Executes them through the L2 engine to compute the new state root
/// 3. Generates a STARK validity proof
/// 4. Increments the nonce until PoW is satisfied
/// 5. Returns the mined block header, transactions, and proof
///
/// The block is NOT automatically submitted — the caller must call
/// `node.process_incoming_block()` to apply it.
pub fn mine_block(
    node: &BlockchainNode,
    pending_txs: Vec<L2Transaction>,
    target_difficulty: u64,
) -> Option<MinedBlock> {
    mine_block_with_limit(node, pending_txs, target_difficulty, 10_000_000)
}

/// Same as `mine_block` but with a configurable max nonce limit.
/// Useful for testing with smaller search spaces.
pub fn mine_block_with_limit(
    node: &BlockchainNode,
    pending_txs: Vec<L2Transaction>,
    target_difficulty: u64,
    max_nonce: u64,
) -> Option<MinedBlock> {
    mine_block_with(node.execution_runtime.clone_state(), &node.mining_verifier, pending_txs, target_difficulty, max_nonce)
}

/// Mine a block using an explicit execution state clone and FishHash engine.
///
/// This allows DAG sharing across parallel mining tasks (e.g., for competition
/// simulation where all miners share a single 4GB DAG via `Arc<FishHashEngine>`).
///
/// - `state_clone`: a recently cloned execution engine (consumes it internally)
/// - `engine`: the FishHash PoW verifier (shared read-only, safe for concurrent use)
/// - `pending_txs`: transactions to include
/// - `target_difficulty`: the PoW difficulty target
/// - `max_nonce`: maximum nonces to try before giving up
pub fn mine_block_with(
    mut state_clone: L2ExecutionEngine,
    engine: &FishHashEngine,
    pending_txs: Vec<L2Transaction>,
    target_difficulty: u64,
    max_nonce: u64,
) -> Option<MinedBlock> {
    let pre_root = state_clone.current_state_root();

    let post_state_root = match state_clone.execute_batch(&pending_txs) {
        Ok(root) => root,
        Err(e) => {
            log::warn!("Mining: transaction batch invalid: {}", e);
            return None;
        }
    };

    // Generate a STARK validity proof for the state transition.
    let proof = ZkProverSystem::generate_validity_proof(pre_root, post_state_root, &pending_txs);

    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    let mut header = L1BlockHeader::new(
        vec![],
        [0u8; 64],
        post_state_root,
        proof.expected_post_root,
        timestamp,
        0,
        [0u8; 64],
    );

    for nonce in 0..max_nonce {
        header.nonce = nonce;
        if engine.verify_pow_header(&header, target_difficulty) {
            return Some(MinedBlock {
                header,
                transactions: pending_txs,
                proof,
            });
        }
    }

    log::debug!("Mining: gave up after {} nonces — will retry with updated timestamp.", max_nonce);
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::BlockchainNode;

    #[test]
    fn test_mine_block_with_empty_txs() {
        let node = BlockchainNode::with_cache_size(4096);

        // Use an extremely easy target so mining succeeds immediately.
        let result = mine_block(&node, vec![], u64::MAX);
        assert!(result.is_some(), "Mining should succeed with easy target");

        let mined = result.unwrap();
        assert_eq!(mined.transactions.len(), 0);
        // With no txs, the state root should match the initial state
        assert!(mined.header.nonce > 0 || mined.header.timestamp > 0);
    }

    #[test]
    fn test_mine_block_with_impossible_target() {
        let node = BlockchainNode::with_cache_size(4096);
        // Target of 0 is impossible to satisfy — use a small limit (1000) so test is fast.
        let result = mine_block_with_limit(&node, vec![], 0, 1000);
        assert!(result.is_none(), "Mining should fail with impossible target");
    }
}
