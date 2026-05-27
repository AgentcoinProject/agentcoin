use cfx_parameters::consensus::GENESIS_GAS_LIMIT;
use cfx_types::{H256, U256};

use cfxcore::pow::{ProofOfWorkProblem, ProofOfWorkSolution};
use log::info;

use primitives::*;
use std::{ops::Deref, sync::Arc, thread, time::{Duration, Instant}};

use crate::BlockGenerator;

#[derive(Clone)]
pub struct BlockGeneratorTestApi(Arc<BlockGenerator>);

// Generate Block APIs for test only
impl BlockGeneratorTestApi {
    pub(crate) fn new(bg: Arc<BlockGenerator>) -> Self {
        BlockGeneratorTestApi(bg)
    }

    pub fn auto_block_generation(&self, interval_ms: u64) {
        let interval = Duration::from_millis(interval_ms);
        while self.is_running() {
            if !self.sync.catch_up_mode() {
                let block =
                    self.assembler.assemble_new_mining_block(Some(3000));
                self.generate_block_impl(block);
            }
            thread::sleep(interval);
        }
    }

    // This function is used in test only to simulate attacker behavior.
    pub fn generate_fixed_block(
        &self, parent_hash: H256, referee: Vec<H256>, num_txs: usize,
        difficulty: u64, adaptive: bool,
    ) -> Result<H256, String> {
        let block = self.assembler.assemble_new_fixed_block(
            parent_hash,
            referee,
            num_txs,
            difficulty,
            adaptive,
            GENESIS_GAS_LIMIT,
        )?;
        Ok(self.generate_block_impl(block))
    }

    /// Generate a block with transactions in the pool
    /// This is used for testing only
    pub fn generate_block(
        &self, num_txs: usize, block_size_limit: usize,
        additional_transactions: Vec<Arc<SignedTransaction>>,
    ) -> H256 {
        let block = self.assembler.assemble_new_block(
            num_txs,
            block_size_limit,
            additional_transactions,
        );
        self.generate_block_impl(block)
    }

    /// Generate a block with transactions in the pool.
    /// This is used for testing only
    pub fn generate_block_with_blame_info(
        &self, num_txs: usize, block_size_limit: usize,
        additional_transactions: Vec<Arc<SignedTransaction>>,
        blame: Option<u32>, state_root: Option<H256>,
        receipts_root: Option<H256>, logs_bloom_hash: Option<H256>,
    ) -> H256 {
        let block = self.assembler.assemble_new_block_with_blame_info(
            num_txs,
            block_size_limit,
            additional_transactions,
            blame,
            state_root,
            receipts_root,
            logs_bloom_hash,
        );
        self.generate_block_impl(block)
    }

    pub fn generate_custom_block(
        &self, transactions: Vec<Arc<SignedTransaction>>,
        adaptive: Option<bool>,
    ) -> H256 {
        let block =
            self.assembler.assemble_custom_block(transactions, adaptive);

        self.generate_block_impl(block)
    }

    pub fn generate_custom_block_with_parent(
        &self, parent_hash: H256, referee: Vec<H256>,
        transactions: Vec<Arc<SignedTransaction>>, adaptive: bool,
        maybe_custom: Option<Vec<Vec<u8>>>,
    ) -> Result<H256, String> {
        let block = self.assembler.assemble_custom_block_with_parent(
            parent_hash,
            referee,
            transactions,
            adaptive,
            maybe_custom,
        )?;

        Ok(self.generate_block_impl(block))
    }

    pub fn generate_block_with_nonce_and_timestamp(
        &self, parent_hash: H256, referee: Vec<H256>,
        transactions: Vec<Arc<SignedTransaction>>, nonce: U256, timestamp: u64,
        adaptive: bool,
    ) -> Result<H256, String> {
        let block = self.assembler.assemble_block_with_nonce_and_timestamp(
            parent_hash,
            referee,
            transactions,
            nonce,
            timestamp,
            adaptive,
        )?;

        Ok(self.generate_block_impl(block))
    }

    fn generate_block_impl(&self, block_init: Block) -> H256 {
        let t0 = Instant::now();
        let mut block = block_init;
        // Copy difficulty and other fields to avoid holding borrow across loops
        let difficulty = *block.block_header.difficulty();
        let block_height = block.block_header.height();
        let block_hash = block.block_header.problem_hash();
        let tx_count = block.transactions.len();
        let block_size = block.size();
        let problem = ProofOfWorkProblem::new(
            block_height,
            block_hash,
            difficulty,
        );
        let mut nonce: u64 = rand::random();
        loop {
            if self.pow.validate(
                &problem,
                &ProofOfWorkSolution {
                    nonce: U256::from(nonce),
                },
            ) {
                block.block_header.set_nonce(U256::from(nonce));
                break;
            }
            nonce += 1;
        }
        let t_pow = Instant::now();
        let hash = block.block_header.compute_hash();
        info!(
            "generate_block block={:?} tx={} size={} difficulty={} pow={:?}",
            hash,
            tx_count,
            block_size,
            difficulty,
            t_pow.duration_since(t0),
        );
        self.on_mined_block(block);
        let t_insert = Instant::now();
        info!(
            "generate_block on_mined_block={:?}",
            t_insert.duration_since(t_pow),
        );

        // Ensure that when `generate**` function returns, the block has been
        // handled by Consensus This order is assumed by some tests, and
        // this function is also only used in tests.
        self.consensus.wait_for_generation(&hash);
        let t_wait = Instant::now();
        info!(
            "generate_block wait_for_generation={:?} total={:?}",
            t_wait.duration_since(t_insert),
            t_wait.duration_since(t0),
        );

        hash
    }
}

impl Deref for BlockGeneratorTestApi {
    type Target = BlockGenerator;

    fn deref(&self) -> &Self::Target { &*self.0 }
}
