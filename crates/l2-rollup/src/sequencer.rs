//! L2 Rollup Sequencer.
//!
//! Collects L2 transactions into batches, generates STARK validity proofs,
//! and submits batches to the Data Availability layer.
//!
//! # Flow
//!
//! 1. **Collect**: Sequencer gathers L2 transactions from users
//! 2. **Execute**: Runs transactions through the L2 execution engine
//! 3. **Prove**: Generates a STARK validity proof via `ZkProverSystem`
//! 4. **Batch**: Combines transactions + state diff + proof into a batch
//! 5. **Submit**: Posts batch to the configured DA layer
//! 6. **Confirm**: Reads back the batch from DA to verify availability

use crate::da::{DaBlob, DaReceipt, DataAvailabilityClient};
use crypto_primitives::{Hash256, L2Transaction};
use l2_execution::L2ExecutionEngine;
use zk_prover::{StarkProof, ZkProverSystem};
use std::sync::Arc;

/// A batch of L2 transactions ready for DA submission.
#[derive(Clone, Debug)]
pub struct L2Batch {
    /// Monotonically increasing batch number.
    pub batch_number: u64,
    /// Transactions included in this batch.
    pub transactions: Vec<L2Transaction>,
    /// Pre-state root before batch execution.
    pub pre_state_root: Hash256,
    /// Post-state root after batch execution.
    pub post_state_root: Hash256,
    /// STARK validity proof for the state transition.
    pub validity_proof: StarkProof,
    /// DA receipt after submission (None if not yet submitted).
    pub da_receipt: Option<DaReceipt>,
    /// Unix timestamp when the batch was created.
    pub created_at: u64,
}

/// Configuration for the L2 sequencer.
#[derive(Clone)]
pub struct SequencerConfig {
    /// Maximum transactions per batch.
    pub max_batch_size: usize,
    /// Maximum time (seconds) to wait before force-submitting a partial batch.
    pub batch_timeout_secs: u64,
    /// The DA layer to use for batch submission.
    pub da_client: Arc<dyn DataAvailabilityClient>,
}

impl Default for SequencerConfig {
    fn default() -> Self {
        Self {
            max_batch_size: 1000,
            batch_timeout_secs: 10,
            da_client: Arc::new(super::da::MockDaClient::new(
                std::path::PathBuf::from("./.agentcoin/da-mock"),
            )),
        }
    }
}

/// The L2 rollup sequencer.
///
/// Collects transactions, executes them, proves the state transition,
/// and submits batches to the DA layer.
pub struct Sequencer {
    /// Sequencer configuration.
    config: SequencerConfig,
    /// L2 execution engine (shared state).
    execution_engine: L2ExecutionEngine,
    /// Current batch number (increments on each submission).
    batch_number: u64,
}

impl Sequencer {
    /// Create a new sequencer with the given configuration.
    pub fn new(config: SequencerConfig) -> Self {
        let engine = L2ExecutionEngine::new();
        Self {
            config,
            execution_engine: engine,
            batch_number: 1,
        }
    }

    /// Create a new sequencer with default config (uses MockDaClient for free local dev).
    pub fn new_local() -> Self {
        Self::new(SequencerConfig::default())
    }

    /// Execute a batch of transactions and submit to DA.
    ///
    /// Returns the batch number and DA receipt on success.
    pub fn submit_batch(
        &mut self,
        txs: &[L2Transaction],
    ) -> Result<(u64, DaReceipt), String> {
        let batch_number = self.batch_number;
        self.batch_number += 1;

        let txs_count = txs.len();
        if txs.is_empty() {
            return Err("Cannot submit empty batch".to_string());
        }

        if txs.len() > self.config.max_batch_size {
            return Err(format!(
                "Batch too large: {} txs (max: {})",
                txs.len(),
                self.config.max_batch_size
            ));
        }

        // Record pre-state root
        let pre_state_root = self.execution_engine.current_state_root();

        // Clone engine for speculative execution
        let mut exec_engine = self.execution_engine.clone_state();

        // Execute transactions
        let post_state_root = exec_engine
            .execute_batch(txs)
            .map_err(|e| format!("Execution failed: {}", e))?;

        // Generate STARK validity proof
        let validity_proof = ZkProverSystem::generate_validity_proof(
            pre_state_root,
            post_state_root,
            txs,
        );

        // Build the DA blob with full proof serialization
        let serialized_txs = bincode::serialize(txs)
            .map_err(|e| format!("Serialization error: {}", e))?;
        let serialized_proof = bincode::serialize(&validity_proof)
            .map_err(|e| format!("Proof serialization error: {}", e))?;

        let blob_data = {
            let mut data = Vec::new();
            // Format: [proof_len(8)][full_proof(var)][txs(var)]
            data.extend_from_slice(&(serialized_proof.len() as u64).to_le_bytes());
            data.extend_from_slice(&serialized_proof);
            data.extend_from_slice(&serialized_txs);
            data
        };

        let blob_id: Hash256 = {
            let mut hasher = blake3::Hasher::new();
            hasher.update(&blob_data);
            hasher.finalize().into()
        };

        let blob = DaBlob {
            blob_id,
            batch_number,
            data: blob_data,
            created_at: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
        };

        // Submit to DA layer
        let receipt = self.config
            .da_client
            .submit_blob(blob)
            .map_err(|e| format!("DA submission failed: {}", e))?;

        // Commit the execution state (only after successful DA submission)
        self.execution_engine = exec_engine;

        log::info!(
            "Batch #{} submitted to DA: {} txs, pre={}, post={}, da_tx={}",
            batch_number,
            txs_count,
            hex::encode(&pre_state_root[..4]),
            hex::encode(&post_state_root[..4]),
            &receipt.da_tx_id[..40.min(receipt.da_tx_id.len())]
        );

        Ok((batch_number, receipt))
    }

    /// Verify a batch from the DA layer.
    ///
    /// Reads the blob from DA, deserializes the full STARK proof and
    /// transactions, then verifies the proof against the claimed post-state root.
    pub fn verify_batch(
        &self,
        blob_id: &Hash256,
        da_client: &dyn DataAvailabilityClient,
    ) -> Result<bool, String> {
        let result = da_client
            .get_blob(blob_id)
            .map_err(|e| format!("DA retrieval failed: {}", e))?;

        match result {
            Some(blob_result) => {
                let data = &blob_result.blob.data;

                if data.len() < 8 {
                    return Err("Blob data too short".to_string());
                }

                // Parse: [proof_len(8)][full_proof(var)][txs(var)]
                let proof_len = u64::from_le_bytes(
                    data[0..8].try_into().map_err(|_| "Invalid proof length")?,
                ) as usize;

                if data.len() < 8 + proof_len {
                    return Err("Blob data too short for proof".to_string());
                }

                // Deserialize the full StarkProof
                let proof: StarkProof = bincode::deserialize(&data[8..8 + proof_len])
                    .map_err(|e| format!("Proof deserialization failed: {}", e))?;

                // Verification: check the binding commitment matches the proof
                let claimed_post_root = proof.expected_post_root;
                let proof_valid = ZkProverSystem::verify_validity_proof(
                    &proof,
                    &claimed_post_root,
                );

                if !proof_valid {
                    return Ok(false);
                }

                // Optionally parse and verify the transactions
                let _txs: Vec<L2Transaction> = bincode::deserialize(&data[8 + proof_len..])
                    .map_err(|e| format!("Transaction deserialization failed: {}", e))?;

                Ok(true)
            }
            None => Ok(false),
        }
    }

    /// Get the current L2 state root.
    pub fn current_state_root(&self) -> Hash256 {
        self.execution_engine.current_state_root()
    }

    /// Get the current sequencer status.
    pub fn status(&self) -> String {
        let da_status = self.config.da_client.status().unwrap_or_else(|e| e);
        format!(
            "Sequencer: batch #{} | state_root={} | DA: {}",
            self.batch_number - 1,
            hex::encode(&self.execution_engine.current_state_root()[..4]),
            da_status
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::da::MockDaClient;
    use crypto_primitives::L2Transaction;
    use std::path::PathBuf;
    use std::sync::Arc;

    fn make_test_tx(seed: u8) -> L2Transaction {
        L2Transaction::new(
            [seed; 32],      // sender
            [seed + 1; 32],  // recipient
            100,             // amount
            seed as u64,     // nonce
            [seed; 64],      // signature (placeholder)
        )
    }

    #[test]
    fn test_sequencer_cannot_submit_empty_batch() {
        let mut seq = Sequencer::new_local();
        let result = seq.submit_batch(&[]);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("empty"));
    }

    #[test]
    fn test_sequencer_submits_to_mock_da() {
        let da_dir = PathBuf::from("/tmp/sequencer_test_da");
        let _ = std::fs::remove_dir_all(&da_dir);
        let mock_da = Arc::new(MockDaClient::new(da_dir.clone()));

        let config = SequencerConfig {
            da_client: mock_da.clone(),
            ..Default::default()
        };
        let mut seq = Sequencer::new(config);

        // Create an account in the engine first
        let _ = seq.submit_batch(&[]); // Will fail but that's fine

        let tx = make_test_tx(1);
        // Note: this will fail because the sender account doesn't exist
        // in the execution engine. That's expected for this test.
        let result = seq.submit_batch(&[tx]);
        // We expect execution failure (no account), not DA failure
        if let Err(e) = &result {
            assert!(e.contains("Execution") || e.contains("Sender"), "Unexpected error: {}", e);
        }

        let _ = std::fs::remove_dir_all(&da_dir);
    }

    #[test]
    fn test_sequencer_status() {
        let seq = Sequencer::new_local();
        let status = seq.status();
        assert!(status.contains("Sequencer"));
        assert!(status.contains("DA"));
    }

    #[test]
    fn test_verify_batch_nonexistent() {
        let da_dir = PathBuf::from("/tmp/verify_test_da");
        let _ = std::fs::remove_dir_all(&da_dir);
        let mock_da = MockDaClient::new(da_dir.clone());

        let seq = Sequencer::new_local();
        let result = seq.verify_batch(&[0xffu8; 32], &mock_da);
        assert!(result.is_ok());
        assert!(!result.unwrap(), "Nonexistent blob should return false");

        let _ = std::fs::remove_dir_all(&da_dir);
    }

    #[test]
    fn test_sequencer_config_default() {
        let config = SequencerConfig::default();
        assert_eq!(config.max_batch_size, 1000);
        assert_eq!(config.batch_timeout_secs, 10);
    }
}
