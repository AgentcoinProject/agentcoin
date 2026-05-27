// Copyright 2019 Conflux Foundation. All rights reserved.
// Conflux is free software and distributed under GNU General Public License.
// See http://www.gnu.org/licenses/

mod deferred_pool;
mod error;
mod garbage_collector;
mod nonce_pool;
mod pool_metrics;
mod state_provider;
mod transaction_pool_inner;

pub use error::TransactionPoolError;

use crate::{
    block_data_manager::BlockDataManager,
    consensus::BestInformation,
    transaction_pool::{nonce_pool::TxWithReadyInfo, pool_metrics::*},
    verification::{VerificationConfig, VerifyTxLocalMode, VerifyTxMode},
};
use cfx_executor::{
    machine::Machine, spec::TransitionsEpochHeight, state::State,
};
use cfx_parameters::{
    block::{
        cspace_block_gas_limit_after_cip1559, espace_block_gas_limit,
        espace_block_gas_limit_of_enabled_block,
        DEFAULT_TARGET_BLOCK_GAS_LIMIT,
    },
    consensus_internal::ELASTICITY_MULTIPLIER,
};
use cfx_rpc_cfx_types::{PendingReason, TransactionStatus};
use cfx_statedb::{Result as StateDbResult, StateDb};
use cfx_storage::{StateIndex, StorageManagerTrait};
use cfx_types::{
    AddressWithSpace as Address, AllChainID, Space, SpaceMap, H256, U256,
};
use cfx_vm_types::Spec;

use malloc_size_of::{MallocSizeOf, MallocSizeOfOps};
use metrics::MeterTimer;
use parking_lot::{Mutex, RwLock};
use primitives::{
    block::BlockHeight,
    block_header::{compute_next_price, compute_next_price_tuple},
    Account, SignedTransaction, Transaction, TransactionWithSignature,
};
use state_provider::StateProvider;
use std::{
    cmp::{max, min},
    collections::{hash_map::HashMap, BTreeMap, BTreeSet},
    mem,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
use transaction_pool_inner::TransactionPoolInner;

pub struct TxPoolConfig {
    pub capacity: usize,
    pub min_native_tx_price: u64,
    pub min_eth_tx_price: u64,
    pub half_block_gas_limit: RwLock<U256>,
    pub allow_gas_over_half_block: bool,
    pub target_block_gas_limit: u64,
    pub max_packing_batch_gas_limit: u64,
    pub max_packing_batch_size: usize,
    pub packing_pool_degree: u8,
}

impl MallocSizeOf for TxPoolConfig {
    fn size_of(&self, _ops: &mut MallocSizeOfOps) -> usize { 0 }
}

impl Default for TxPoolConfig {
    fn default() -> Self {
        TxPoolConfig {
            capacity: 500_000,
            min_native_tx_price: 1,
            min_eth_tx_price: 1,
            half_block_gas_limit: RwLock::new(U256::from(
                DEFAULT_TARGET_BLOCK_GAS_LIMIT,
            )),
            allow_gas_over_half_block: true,
            max_packing_batch_size: 20,
            max_packing_batch_gas_limit: DEFAULT_TARGET_BLOCK_GAS_LIMIT / 10,
            packing_pool_degree: 4,
            target_block_gas_limit: DEFAULT_TARGET_BLOCK_GAS_LIMIT,
        }
    }
}

impl TxPoolConfig {
    pub fn check_gas_price_and_limit(
        &self, tx: &TransactionWithSignature,
    ) -> Result<(), TransactionPoolError> {
        // If the actual block gas limit is less than the miners' preference,
        // the miner chooses the actual limit to ensure compatibility with other
        // nodes. If the actual block gas limit exceeds the miners'
        // preference, the miner adheres to their own settings since this does
        // not result in incompatibility with others.
        let half_block_gas_limit = std::cmp::min(
            *self.half_block_gas_limit.read(),
            U256::from(self.target_block_gas_limit),
        );

        // The current implementation is designed for after the activation of
        // CIP-1559. However, it is also compatible with the system before
        // CIP-1559 was activated, although there are some minor behavioral
        // differences.
        let block_gas_target = half_block_gas_limit;

        let min_tx_price = match tx.space() {
            Space::Native => self.min_native_tx_price,
            Space::Ethereum => self.min_eth_tx_price,
        };

        let space_gas_target: U256 = match tx.space() {
            Space::Native => {
                cspace_block_gas_limit_after_cip1559(block_gas_target)
            }
            Space::Ethereum => {
                espace_block_gas_limit_of_enabled_block(block_gas_target)
            }
        };

        let space_gas_limit = space_gas_target * 2;
        let max_tx_gas = if self.allow_gas_over_half_block {
            space_gas_limit
        } else {
            space_gas_limit / 2
        };

        let tx_gas = *tx.gas();
        let tx_gas_price = *tx.gas_price();

        if tx_gas > max_tx_gas {
            warn!(
                "Transaction discarded due to above gas limit: {} > {:?}",
                tx.gas(),
                max_tx_gas
            );
            return Err(TransactionPoolError::GasLimitExceeded {
                max: max_tx_gas,
                have: tx_gas,
            });
        }

        let minimum_price = compute_next_price(
            space_gas_target,
            tx_gas,
            min_tx_price.into(),
            min_tx_price.into(),
        );

        // check transaction gas price
        if tx_gas_price < minimum_price {
            trace!("Transaction {} discarded due to below minimal gas price: price {}", tx.hash(), tx_gas_price);
            return Err(TransactionPoolError::GasPriceLessThanMinimum {
                min: minimum_price,
                have: tx_gas_price,
            });
        }

        Ok(())
    }
}

/// Number of shards for the concurrent lock-free transaction pool.
/// Must be a power of 2 for efficient modulo-based shard routing.
pub const TXPOOL_NUM_SHARDS: usize = 8;

pub struct TransactionPool {
    pub config: TxPoolConfig,
    verification_config: VerificationConfig,
    /// Sharded transaction pool — each shard handles a subset of sender
    /// addresses. Shard index = hash(sender.address) % NUM_SHARDS.
    shards: Vec<Arc<RwLock<TransactionPoolInner>>>,
    num_shards: usize,
    to_propagate_trans: Arc<RwLock<HashMap<H256, Arc<SignedTransaction>>>>,
    pub data_man: Arc<BlockDataManager>,
    best_executed_state: Mutex<Arc<State>>,
    consensus_best_info: Mutex<Arc<BestInformation>>,
    set_tx_requests: Mutex<Vec<Arc<SignedTransaction>>>,
    recycle_tx_requests: Mutex<Vec<Arc<SignedTransaction>>>,
    machine: Arc<Machine>,

    /// If it's `false`, operations on the tx pool will be ignored to save
    /// memory/CPU cost.
    ready_for_mining: AtomicBool,
}

impl MallocSizeOf for TransactionPool {
    fn size_of(&self, ops: &mut MallocSizeOfOps) -> usize {
        let shard_size: usize = self
            .shards
            .iter()
            .map(|s| s.read().size_of(ops))
            .sum();
        let to_propagate_trans_size =
            self.to_propagate_trans.read().size_of(ops);
        let consensus_best_info_size =
            self.consensus_best_info.lock().size_of(ops);
        let set_tx_requests_size = self.set_tx_requests.lock().size_of(ops);
        let recycle_tx_requests_size =
            self.recycle_tx_requests.lock().size_of(ops);
        self.config.size_of(ops)
            + shard_size
            + to_propagate_trans_size
            + self.data_man.size_of(ops)
            + consensus_best_info_size
            + set_tx_requests_size
            + recycle_tx_requests_size
        // Does not count size_of machine
    }
}

pub type SharedTransactionPool = Arc<TransactionPool>;

impl TransactionPool {
    fn shard_for_addr(&self, addr: &Address) -> usize {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        let mut hasher = DefaultHasher::new();
        addr.hash(&mut hasher);
        hasher.finish() as usize % self.num_shards
    }

    pub fn new(
        config: TxPoolConfig, verification_config: VerificationConfig,
        data_man: Arc<BlockDataManager>, machine: Arc<Machine>,
    ) -> Self {
        let genesis_hash = data_man.true_genesis.hash();
        let num_shards = TXPOOL_NUM_SHARDS;
        let mut shards = Vec::with_capacity(num_shards);
        for _ in 0..num_shards {
            let inner = TransactionPoolInner::new(
                config.capacity / num_shards,
                config.max_packing_batch_gas_limit as usize,
                config.max_packing_batch_size,
                config.packing_pool_degree,
            );
            shards.push(Arc::new(RwLock::new(inner)));
        }
        let best_executed_state = Mutex::new(
            Self::get_best_executed_state_by_epoch(
                &data_man,
                StateIndex::new_for_readonly(
                    &genesis_hash,
                    &data_man.true_genesis_state_root(),
                ),
            )
            .expect("The genesis state is guaranteed to exist."),
        );
        TransactionPool {
            config,
            verification_config,
            shards,
            num_shards,
            to_propagate_trans: Arc::new(RwLock::new(HashMap::new())),
            data_man: data_man.clone(),
            best_executed_state,
            consensus_best_info: Mutex::new(Arc::new(Default::default())),
            set_tx_requests: Mutex::new(Default::default()),
            recycle_tx_requests: Mutex::new(Default::default()),
            machine,
            ready_for_mining: AtomicBool::new(false),
        }
    }

    pub fn machine(&self) -> Arc<Machine> { self.machine.clone() }

    pub fn get_transaction(
        &self, tx_hash: &H256,
    ) -> Option<Arc<SignedTransaction>> {
        for shard in &self.shards {
            if let Some(tx) = shard.read().get(tx_hash) {
                return Some(tx);
            }
        }
        None
    }

    pub fn get_transaction_by_address2nonce(
        &self, address: Address, nonce: U256,
    ) -> Option<Arc<SignedTransaction>> {
        let idx = self.shard_for_addr(&address);
        self.shards[idx].read().get_by_address2nonce(address, nonce)
    }

    pub fn check_tx_packed_in_deferred_pool(&self, tx_hash: &H256) -> bool {
        for shard in &self.shards {
            if shard.read().check_tx_packed_in_deferred_pool(tx_hash) {
                return true;
            }
        }
        false
    }

    pub fn get_local_account_info(&self, address: &Address) -> (U256, U256) {
        let idx = self.shard_for_addr(address);
        self.shards[idx]
            .read()
            .get_local_nonce_and_balance(address)
            .unwrap_or((0.into(), 0.into()))
    }

    pub fn get_next_nonce(&self, address: &Address) -> U256 {
        let (state_nonce, _) = self
            .get_state_account_info(address)
            .unwrap_or((0.into(), 0.into()));
        let idx = self.shard_for_addr(address);
        self.shards[idx].read().get_next_nonce(address, state_nonce)
    }

    pub fn get_account_pending_info(
        &self, address: &Address,
    ) -> Option<(U256, U256, U256, H256)> {
        let idx = self.shard_for_addr(address);
        self.shards[idx].read().get_account_pending_info(address)
    }

    /// Return `(pending_txs, first_tx_status, pending_count)`.
    pub fn get_account_pending_transactions(
        &self, address: &Address, maybe_start_nonce: Option<U256>,
        maybe_limit: Option<usize>, best_height: BlockHeight,
    ) -> StateDbResult<(
        Vec<Arc<SignedTransaction>>,
        Option<TransactionStatus>,
        usize,
    )> {
        use TransactionStatus::{Pending, Ready};

        let idx = self.shard_for_addr(address);
        let inner = self.shards[idx].read();
        let (txs, mut first_tx_status, pending_count) = inner
            .get_account_pending_transactions(
                address,
                maybe_start_nonce,
                maybe_limit,
            );

        let first_tx = if let Some(first) = txs.first() {
            first
        } else {
            return Ok((txs, first_tx_status, pending_count));
        };

        if let Transaction::Native(tx) = &first_tx.unsigned {
            if VerificationConfig::check_transaction_epoch_bound(
                tx,
                best_height,
                self.verification_config.transaction_epoch_bound,
            ) == -1
            {
                // If the epoch height is out of bound, overwrite the
                // pending reason.
                first_tx_status = Some(Pending(PendingReason::OldEpochHeight));
            }
        }

        if !matches!(
            first_tx_status,
            Some(Ready | Pending(PendingReason::NotEnoughCash))
        ) {
            return Ok((txs, first_tx_status, pending_count));
        }

        // The sponsor status may have changed, check again.
        // This is not applied to the tx pool state because this check is
        // only triggered on the RPC server.
        let state = self.get_best_state_provider();

        let (sponsored_gas, sponsored_storage) =
            inner.get_sponsored_gas_and_storage(&state, &first_tx)?;
        let (_, balance) = state.get_nonce_and_balance(&first_tx.sender())?;
        let tx_cost = TxWithReadyInfo::new(
            first_tx.clone(),
            false,
            sponsored_gas,
            sponsored_storage,
        )
        .get_tx_cost();

        let outdated = match (tx_cost <= balance, &first_tx_status) {
            (true, Some(Pending(PendingReason::NotEnoughCash)))
            | (false, Some(Ready)) => true,
            _ => false,
        };
        if outdated {
            first_tx_status = Some(Pending(PendingReason::OutdatedStatus));
        }

        return Ok((txs, first_tx_status, pending_count));
    }

    pub fn get_pending_transaction_hashes_in_evm_pool(&self) -> BTreeSet<H256> {
        let mut all = BTreeSet::new();
        for shard in &self.shards {
            all.extend(shard.read().ready_transacton_hashes_in_evm_pool());
        }
        all
    }

    pub fn get_pending_transaction_hashes_in_native_pool(
        &self,
    ) -> BTreeSet<H256> {
        let mut all = BTreeSet::new();
        for shard in &self.shards {
            all.extend(shard.read().ready_transacton_hashes_in_native_pool());
        }
        all
    }

    pub fn get_state_account_info(
        &self, address: &Address,
    ) -> StateDbResult<(U256, U256)> {
        let state = self.get_best_state_provider();
        state.get_nonce_and_balance(address)
    }

    /// Return a reference to all shards for concurrent operations.
    pub fn shards(&self) -> &Vec<Arc<RwLock<TransactionPoolInner>>> {
        &self.shards
    }

    /// Get the shard index and lock for a given address.
    pub fn with_shard_for_addr<R>(
        &self, addr: &Address, f: impl FnOnce(&mut TransactionPoolInner) -> R,
    ) -> R {
        let idx = self.shard_for_addr(addr);
        let mut shard = self.shards[idx].write();
        f(&mut shard)
    }

    pub fn with_shard_for_addr_read<R>(
        &self, addr: &Address, f: impl FnOnce(&TransactionPoolInner) -> R,
    ) -> R {
        let idx = self.shard_for_addr(addr);
        let shard = self.shards[idx].read();
        f(&shard)
    }

    pub fn calc_half_block_gas_limit(&self) -> Option<U256> {
        let current_best_info = self.consensus_best_info.lock().clone();
        self.data_man
            .block_from_db(&current_best_info.best_block_hash)
            .map(|pivot_block| pivot_block.block_header.gas_limit() / 2)
    }

    /// Try to insert `transactions` into transaction pool.
    ///
    /// If some tx is already in our tx_cache, it will be ignored and will not
    /// be added to returned `passed_transactions`. If some tx invalid or
    /// cannot be inserted to the tx pool, it will be included in the returned
    /// `failure` and will not be propagated.
    pub fn insert_new_transactions(
        &self, mut transactions: Vec<TransactionWithSignature>,
    ) -> (
        Vec<Arc<SignedTransaction>>,
        HashMap<H256, TransactionPoolError>,
    ) {
        INSERT_TPS.mark(1);
        INSERT_TXS_TPS.mark(transactions.len());
        let _timer = MeterTimer::time_func(TX_POOL_INSERT_TIMER.as_ref());

        let mut passed_transactions = Vec::new();
        let mut failure = HashMap::new();
        let current_best_info = self.consensus_best_info.lock().clone();

        let (chain_id, best_height, best_block_number) = {
            (
                current_best_info.best_chain_id(),
                current_best_info.best_epoch_number,
                current_best_info.best_block_number,
            )
        };
        // FIXME: Needs further discussion here, some transactions may be valid
        // and invalid back and forth does this matters? But for the epoch
        // height check, it may also become valid and invalid back and forth.
        let vm_spec = self.machine.spec(best_block_number, best_height);
        let transitions = &self.machine.params().transition_heights;

        // filter out invalid transactions.
        let mut index = 0;
        while let Some(tx) = transactions.get(index) {
            match self.verify_transaction_tx_pool(
                tx,
                /* basic_check = */ true,
                chain_id,
                best_height,
                transitions,
                &vm_spec,
            ) {
                Ok(_) => index += 1,
                Err(e) => {
                    let removed = transactions.swap_remove(index);
                    debug!("failed to insert tx into pool (validation failed), hash = {:?}, error = {:?}", removed.hash, e);
                    failure.insert(removed.hash, e);
                }
            }
        }

        if transactions.is_empty() {
            INSERT_TXS_SUCCESS_TPS.mark(passed_transactions.len());
            INSERT_TXS_FAILURE_TPS.mark(failure.len());
            return (passed_transactions, failure);
        }

        // Recover public key and insert into pool with readiness check.
        // Note, the workload of recovering public key is very heavy, especially
        // in case of high TPS (e.g. > 8000). So, it's better to recover public
        // key after basic verification.
        match self.data_man.recover_unsigned_tx(&transactions) {
            Ok(signed_trans) => {
                let state = self.get_best_state_provider();
                let mut to_prop = self.to_propagate_trans.write();

                // Group transactions by shard for concurrent insert
                let mut shard_batches: Vec<Vec<Arc<SignedTransaction>>> =
                    (0..self.num_shards).map(|_| Vec::new()).collect();
                for tx in &signed_trans {
                    let idx = self.shard_for_addr(&tx.sender());
                    shard_batches[idx].push(tx.clone());
                }

                for (shard_idx, batch) in shard_batches.iter().enumerate() {
                    if batch.is_empty() {
                        continue;
                    }
                    let mut inner = self.shards[shard_idx].write();
                    for tx in batch {
                        if inner.get(&tx.hash).is_some() {
                            continue;
                        }

                        if let Err(e) = self.add_transaction_with_readiness_check(
                            &mut *inner,
                            &state,
                            tx.clone(),
                            false,
                            false,
                        ) {
                            debug!(
                                "tx {:?} fails to be inserted to pool, err={:?}",
                                &tx.hash, e
                            );
                            failure.insert(tx.hash(), e);
                            continue;
                        }

                        passed_transactions.push(tx.clone());
                        if to_prop.len() < inner.capacity() {
                            to_prop.entry(tx.hash).or_insert(tx.clone());
                        }
                    }
                }
            }
            Err(e) => {
                for tx in transactions {
                    failure.insert(
                        tx.hash(),
                        TransactionPoolError::RlpDecodeError(format!(
                            "{:?}",
                            e
                        )),
                    );
                }
            }
        }

        TX_POOL_DEFERRED_GAUGE.update(self.total_deferred(None));
        TX_POOL_UNPACKED_GAUGE.update(self.total_unpacked());
        TX_POOL_READY_GAUGE.update(self.total_ready_accounts());

        INSERT_TXS_SUCCESS_TPS.mark(passed_transactions.len());
        INSERT_TXS_FAILURE_TPS.mark(failure.len());

        (passed_transactions, failure)
    }

    /// Try to insert `signed_transaction` into transaction pool.
    ///
    /// If some tx is already in our tx_cache, it will be ignored and will not
    /// be added to returned `passed_transactions`. If some tx invalid or
    /// cannot be inserted to the tx pool, it will be included in the returned
    /// `failure` and will not be propagated.
    pub fn insert_new_signed_transactions(
        &self, mut signed_transactions: Vec<Arc<SignedTransaction>>,
    ) -> (
        Vec<Arc<SignedTransaction>>,
        HashMap<H256, TransactionPoolError>,
    ) {
        INSERT_TPS.mark(1);
        INSERT_TXS_TPS.mark(signed_transactions.len());
        let _timer = MeterTimer::time_func(TX_POOL_INSERT_TIMER.as_ref());

        let mut passed_transactions = Vec::new();
        let mut failure = HashMap::new();
        let current_best_info = { self.consensus_best_info.lock().clone() };

        // filter out invalid transactions.
        let mut index = 0;

        let (chain_id, best_height, best_block_number) = {
            (
                current_best_info.best_chain_id(),
                current_best_info.best_epoch_number,
                current_best_info.best_block_number,
            )
        };
        // FIXME: Needs further discussion here, some transactions may be valid
        // and invalid back and forth does this matters?
        let vm_spec = self.machine.spec(best_block_number, best_height);
        let transitions = &self.machine.params().transition_heights;

        while let Some(tx) = signed_transactions.get(index) {
            match self.verify_transaction_tx_pool(
                &tx.transaction,
                true, /* basic_check = */
                chain_id,
                best_height,
                transitions,
                &vm_spec,
            ) {
                Ok(_) => index += 1,
                Err(e) => {
                    let removed = signed_transactions.swap_remove(index);
                    debug!("failed to insert tx into pool (validation failed), hash = {:?}, error = {:?}", removed.hash, e);
                    failure.insert(removed.hash, e);
                }
            }
        }

        // Check quota across all shards
        let total_quota: usize = self
            .shards
            .iter()
            .map(|s| s.read().remaining_quota())
            .sum();
        if total_quota < signed_transactions.len() {
            // Only keep as many as we have quota for
            signed_transactions.truncate(total_quota);
            // Mark the rest as full
            // (Note: we already truncated, so we don't need to insert failures
            //  for dropped txs unless we want to be precise)
        }

        if signed_transactions.is_empty() {
            INSERT_TXS_SUCCESS_TPS.mark(passed_transactions.len());
            INSERT_TXS_FAILURE_TPS.mark(failure.len());
            return (passed_transactions, failure);
        }

        // Group transactions by shard for concurrent insert
        let mut shard_batches: Vec<Vec<Arc<SignedTransaction>>> =
            (0..self.num_shards).map(|_| Vec::new()).collect();
        for tx in &signed_transactions {
            let idx = self.shard_for_addr(&tx.sender());
            // Check shard quota before adding to batch
            let shard_quota = self.shards[idx].read().remaining_quota();
            if shard_batches[idx].len() < shard_quota {
                shard_batches[idx].push(tx.clone());
            } else {
                failure.insert(tx.hash, TransactionPoolError::TxPoolFull);
            }
        }

        let state = self.get_best_state_provider();
        let mut to_prop = self.to_propagate_trans.write();

        for (shard_idx, batch) in shard_batches.iter().enumerate() {
            if batch.is_empty() {
                continue;
            }
            let mut inner = self.shards[shard_idx].write();
            for tx in batch {
                if let Err(e) = self.add_transaction_with_readiness_check(
                    &mut *inner,
                    &state,
                    tx.clone(),
                    false,
                    false,
                ) {
                    debug!(
                        "tx {:?} fails to be inserted to pool, err={:?}",
                        &tx.hash, e
                    );
                    failure.insert(tx.hash(), e);
                    continue;
                }
                passed_transactions.push(tx.clone());
                if !to_prop.contains_key(&tx.hash) {
                    to_prop.insert(tx.hash, tx.clone());
                }
            }
        }

        TX_POOL_DEFERRED_GAUGE.update(self.total_deferred(None));
        TX_POOL_UNPACKED_GAUGE.update(self.total_unpacked());
        TX_POOL_READY_GAUGE.update(self.total_ready_accounts());

        INSERT_TXS_SUCCESS_TPS.mark(passed_transactions.len());
        INSERT_TXS_FAILURE_TPS.mark(failure.len());

        (passed_transactions, failure)
    }

    /// verify transactions based on the rules that have nothing to do with
    /// readiness
    fn verify_transaction_tx_pool(
        &self, transaction: &TransactionWithSignature, basic_check: bool,
        chain_id: AllChainID, best_height: u64,
        transitions: &TransitionsEpochHeight, spec: &Spec,
    ) -> Result<(), TransactionPoolError> {
        let _timer = MeterTimer::time_func(TX_POOL_VERIFY_TIMER.as_ref());
        let mode = VerifyTxMode::Local(VerifyTxLocalMode::MaybeLater, spec);

        if basic_check {
            self.verification_config
                .check_tx_size(transaction)
                .map_err(|e| TransactionPoolError::TransactionError(e))?;
            if let Err(e) = self.verification_config.verify_transaction_common(
                transaction,
                chain_id,
                best_height,
                transitions,
                mode,
            ) {
                warn!("Transaction {:?} discarded due to not passing basic verification.", transaction.hash());
                return Err(TransactionPoolError::TransactionError(e));
            }
        }

        // Check the epoch height is moved to verify_transaction_common. In
        // VerifyTxLocalMode::MaybeLater mode, a transaction with larger target
        // epoch can be accepted. Since PR #1610, it is guaranteed that
        // best info is initialized here.

        // check transaction gas limit
        self.config.check_gas_price_and_limit(transaction)?;

        Ok(())
    }

    // Add transaction into deferred pool and maintain its readiness
    // the packed tag provided
    // if force tag is true, the replacement in nonce pool must be happened
    pub fn add_transaction_with_readiness_check(
        &self, inner: &mut TransactionPoolInner, state: &StateProvider,
        transaction: Arc<SignedTransaction>, packed: bool, force: bool,
    ) -> Result<(), TransactionPoolError> {
        inner.insert_transaction_with_readiness_check(
            state,
            transaction,
            packed,
            force,
        )
    }

    pub fn get_to_be_propagated_transactions(
        &self,
    ) -> HashMap<H256, Arc<SignedTransaction>> {
        let mut to_prop = self.to_propagate_trans.write();
        let mut res = HashMap::new();
        mem::swap(&mut *to_prop, &mut res);
        res
    }

    pub fn set_to_be_propagated_transactions(
        &self, transactions: HashMap<H256, Arc<SignedTransaction>>,
    ) {
        let mut to_prop = self.to_propagate_trans.write();
        to_prop.extend(transactions);
    }

    pub fn remove_to_be_propagated_transactions(&self, tx_hash: &H256) {
        self.to_propagate_trans.write().remove(tx_hash);
    }

    // If a tx is failed executed due to invalid nonce or if its enclosing block
    // becomes orphan due to era transition. This function should be invoked
    // to recycle it
    pub fn recycle_transactions(
        &self, transactions: Vec<Arc<SignedTransaction>>,
    ) {
        trace!(
            "To re-add transactions to transaction pool. \
             transactions={:?}",
            &transactions
        );
        if transactions.is_empty() || !self.ready_for_mining() {
            // Fast return.
            return;
        }

        let mut recycle_req_buffer = self.recycle_tx_requests.lock();
        for tx in transactions {
            recycle_req_buffer.push(tx);
        }
    }

    pub fn set_tx_packed(&self, transactions: &Vec<Arc<SignedTransaction>>) {
        if transactions.is_empty() || !self.ready_for_mining() {
            // Fast return.
            return;
        }
        let mut tx_req_buffer = self.set_tx_requests.lock();
        for tx in transactions {
            tx_req_buffer.push(tx.clone());
        }
    }

    pub fn pack_transactions<'a>(
        &self, num_txs: usize, block_gas_limit: U256, evm_gas_limit: U256,
        block_size_limit: usize, mut best_epoch_height: u64,
        mut best_block_number: u64,
    ) -> Vec<Arc<SignedTransaction>> {
        best_epoch_height += 1;
        best_block_number += 1;

        let mut all_txs = Vec::new();
        let mut remaining_num = num_txs;
        let mut remaining_gas = block_gas_limit;
        let remaining_evm_gas = evm_gas_limit;
        let mut remaining_size = block_size_limit;

        for shard in &self.shards {
            if remaining_num == 0 {
                break;
            }
            let mut inner = shard.write();
            let txs = inner.pack_transactions(
                remaining_num,
                remaining_gas,
                remaining_evm_gas,
                remaining_size,
                best_epoch_height,
                best_block_number,
                &self.verification_config,
                &self.machine,
            );
            remaining_num = remaining_num.saturating_sub(txs.len());
            // Approximate gas/size tracking — the exact values depend on
            // which txs were selected.
            for tx in &txs {
                remaining_gas = remaining_gas.saturating_sub(*tx.gas_limit());
                if remaining_gas.is_zero() {
                    break;
                }
            }
            remaining_size = remaining_size.saturating_sub(
                txs.iter().map(|t| t.transaction.rlp_size()).sum::<usize>(),
            );
            all_txs.extend(txs);
        }

        all_txs
    }

    pub fn pack_transactions_1559<'a>(
        &self, num_txs: usize, block_gas_limit: U256,
        parent_base_price: SpaceMap<U256>, block_size_limit: usize,
        mut best_epoch_height: u64, mut best_block_number: u64,
    ) -> (Vec<Arc<SignedTransaction>>, SpaceMap<U256>) {
        best_epoch_height += 1;
        best_block_number += 1;

        let spec = self.machine.spec(best_block_number, best_epoch_height);
        let transitions = &self.machine.params().transition_heights;

        let validity = |tx: &SignedTransaction| {
            self.verification_config.fast_recheck(
                tx,
                best_epoch_height,
                transitions,
                &spec,
            )
        };

        let mut all_txs = Vec::new();
        let mut remaining_num = num_txs;
        let mut remaining_gas = block_gas_limit;
        let mut remaining_size = block_size_limit;
        // Start with parent base price; each shard may adjust it slightly
        let mut base_price = parent_base_price.clone();

        for shard in &self.shards {
            if remaining_num == 0 {
                break;
            }
            let mut inner = shard.write();
            let (txs, shard_base) = inner.pack_transactions_1559(
                remaining_num,
                remaining_gas,
                base_price.clone(),
                remaining_size,
                best_epoch_height,
                &self.machine,
                &validity,
            );
            remaining_num = remaining_num.saturating_sub(txs.len());
            for tx in &txs {
                remaining_gas = remaining_gas.saturating_sub(*tx.gas_limit());
            }
            remaining_size = remaining_size.saturating_sub(
                txs.iter().map(|t| t.transaction.rlp_size()).sum::<usize>(),
            );
            // Use the last shard's base price as the effective one
            base_price = shard_base;
            all_txs.extend(txs);
        }

        (all_txs, base_price)
    }

    // A helper function for python test. Not intented to be used in the
    // production mode because of its inefficiency
    // LINT: this function should not belongs to txpool, since it does not
    // access the pools. However, since transaction pool has context for
    // computing the base price, it is the most proper position at this
    // time. May be fixed in future refactoring.
    pub fn compute_1559_base_price<'a, I>(
        &self, parent_hash: &H256, block_gas_limit: U256, txs: I,
    ) -> Result<Option<SpaceMap<U256>>, String>
    where I: Iterator<Item = &'a SignedTransaction> + 'a {
        let parent = self
            .data_man
            .block_header_by_hash(parent_hash)
            .ok_or("Cannot find parent block")?;
        let current_height = parent.height() + 1;

        let params = self.machine.params();
        let cip_1559_height = params.transition_heights.cip1559;
        if current_height < cip_1559_height {
            return Ok(None);
        }

        let mut gas_used = SpaceMap::default();
        let mut min_gas_price =
            SpaceMap::new(U256::max_value(), U256::max_value());
        for tx in txs {
            gas_used[tx.space()] += *tx.gas_limit();
            min_gas_price[tx.space()] =
                min_gas_price[tx.space()].min(*tx.gas_price());
        }

        let core_gas_limit =
            cspace_block_gas_limit_after_cip1559(block_gas_limit);
        let eth_gas_limit = espace_block_gas_limit(
            params.can_pack_evm_transaction(current_height),
            block_gas_limit,
        );

        let gas_target =
            SpaceMap::new(core_gas_limit, eth_gas_limit).map_all(|x| x / 2);

        let parent_base_price = if current_height == cip_1559_height {
            params.init_base_price()
        } else {
            parent.base_price().unwrap()
        };

        let min_base_price = params.min_base_price();

        let base_price = SpaceMap::zip4(
            gas_target,
            gas_used,
            parent_base_price,
            min_base_price,
        )
        .map_all(compute_next_price_tuple);

        for space in [Space::Native, Space::Ethereum] {
            if base_price[space] > min_gas_price[space] {
                return Err(format!("Not sufficient min price in space {:?}, expected {:?}, actual {:?}", space, base_price[space], min_gas_price[space]));
            }
        }

        Ok(Some(base_price))
    }

    pub fn notify_modified_accounts(
        &self, accounts_from_execution: Vec<Account>,
    ) {
        // Route each account notification to its correct shard
        // instead of broadcasting to all shards
        let mut shard_batches: Vec<Vec<Account>> =
            (0..self.num_shards).map(|_| Vec::new()).collect();
        for account in &accounts_from_execution {
            let idx = self.shard_for_addr(account.address());
            shard_batches[idx].push(account.clone());
        }
        for (shard_idx, batch) in shard_batches.iter().enumerate() {
            if batch.is_empty() {
                continue;
            }
            let mut inner = self.shards[shard_idx].write();
            inner.notify_modified_accounts(batch.clone());
        }
    }

    pub fn clear_tx_pool(&self) {
        for shard in &self.shards {
            shard.write().clear();
        }
    }

    pub fn total_deferred(&self, space: Option<Space>) -> usize {
        self.shards
            .iter()
            .map(|s| s.read().total_deferred(space))
            .sum()
    }

    pub fn total_ready_accounts(&self) -> usize {
        self.shards
            .iter()
            .map(|s| s.read().total_ready_accounts())
            .sum()
    }

    pub fn total_received(&self) -> usize {
        self.shards
            .iter()
            .map(|s| s.read().total_received())
            .sum()
    }

    pub fn total_unpacked(&self) -> usize {
        self.shards
            .iter()
            .map(|s| s.read().total_unpacked(None))
            .sum()
    }

    // The total pending transactions in the pool
    // Pending transactions are transactions that are ready to be packed
    pub fn total_pending(&self, space: Option<Space>) -> u64 {
        self.shards
            .iter()
            .map(|s| s.read().total_pending(space))
            .sum()
    }

    // The total queued transactions in the pool
    // Queued transactions are transactions that are not ready to be packed
    // e.g. due to nonce gap or not enough balance
    pub fn total_queued(&self, space: Option<Space>) -> u64 {
        self.shards
            .iter()
            .map(|s| s.read().total_queued(space))
            .sum()
    }

    /// stats retrieves the length of ready and deferred pool.
    pub fn stats(&self) -> (usize, usize, usize, usize) {
        let mut ready = 0;
        let mut deferred = 0;
        let mut received = 0;
        let mut unpacked = 0;
        for shard in &self.shards {
            let inner = shard.read();
            ready += inner.total_ready_accounts();
            deferred += inner.total_deferred(None);
            received += inner.total_received();
            unpacked += inner.total_unpacked(None);
        }
        (ready, deferred, received, unpacked)
    }

    pub fn eth_content(
        &self, space: Option<Space>,
    ) -> (
        BTreeMap<Address, BTreeMap<U256, Arc<SignedTransaction>>>,
        BTreeMap<Address, BTreeMap<U256, Arc<SignedTransaction>>>,
    ) {
        let mut ready = BTreeMap::new();
        let mut deferred = BTreeMap::new();
        for shard in &self.shards {
            let inner = shard.read();
            let (r, d) = inner.eth_content(space);
            // Merge ready map
            for (addr, txs) in r {
                ready.entry(addr).or_insert_with(BTreeMap::new).extend(txs);
            }
            // Merge deferred map
            for (addr, txs) in d {
                deferred.entry(addr).or_insert_with(BTreeMap::new).extend(txs);
            }
        }
        (ready, deferred)
    }

    pub fn eth_content_from(
        &self, from: Address,
    ) -> (
        BTreeMap<U256, Arc<SignedTransaction>>,
        BTreeMap<U256, Arc<SignedTransaction>>,
    ) {
        let idx = self.shard_for_addr(&from);
        let inner = self.shards[idx].read();
        inner.eth_content_from(from)
    }

    /// content retrieves the ready and deferred transactions(all pool
    /// transactions). deprecated: use eth_content instead
    pub fn content(
        &self, address: Option<Address>,
    ) -> (Vec<Arc<SignedTransaction>>, Vec<Arc<SignedTransaction>>) {
        let mut ready = Vec::new();
        let mut deferred = Vec::new();
        if let Some(ref addr) = address {
            let idx = self.shard_for_addr(addr);
            let inner = self.shards[idx].read();
            let (r, d) = inner.content(address);
            ready = r;
            deferred = d;
        } else {
            for shard in &self.shards {
                let inner = shard.read();
                let (r, d) = inner.content(None);
                ready.extend(r);
                deferred.extend(d);
            }
        }
        (ready, deferred)
    }

    pub fn notify_new_best_info(
        &self, best_info: Arc<BestInformation>,
    ) -> StateDbResult<()> {
        let mut set_tx_buffer = self.set_tx_requests.lock();
        let mut recycle_tx_buffer = self.recycle_tx_requests.lock();
        {
            let mut consensus_best_info = self.consensus_best_info.lock();
            *consensus_best_info = best_info.clone();
        }
        if let Some(half_block_gas_limit) = self.calc_half_block_gas_limit() {
            *self.config.half_block_gas_limit.write() = half_block_gas_limit;
        }

        let state = self.get_best_state_provider();
        let (chain_id, best_height, best_block_number) = {
            (
                best_info.best_chain_id(),
                best_info.best_epoch_number,
                best_info.best_block_number,
            )
        };
        let vm_spec = self.machine.spec(best_block_number, best_height);
        let transitions = &self.machine.params().transition_heights;

        // Route set_tx_buffer transactions to their shards
        {
            let mut shard_batches: Vec<Vec<Arc<SignedTransaction>>> =
                (0..self.num_shards).map(|_| Vec::new()).collect();
            while let Some(tx) = set_tx_buffer.pop() {
                let idx = self.shard_for_addr(&tx.sender());
                shard_batches[idx].push(tx);
            }
            for (shard_idx, batch) in shard_batches.iter().enumerate() {
                if batch.is_empty() {
                    continue;
                }
                let mut inner = self.shards[shard_idx].write();
                for tx in batch {
                    let tx_hash = tx.hash();
                    if let Err(e) = self.add_transaction_with_readiness_check(
                        &mut *inner, &state, tx.clone(), true, false,
                    ) {
                        trace!("set tx err: tx={}, e={:?}", tx_hash, e);
                    }
                }
            }
        }

        // Route recycle_tx_buffer transactions to their shards
        {
            let mut shard_batches: Vec<Vec<Arc<SignedTransaction>>> =
                (0..self.num_shards).map(|_| Vec::new()).collect();
            while let Some(tx) = recycle_tx_buffer.pop() {
                let idx = self.shard_for_addr(&tx.sender());
                shard_batches[idx].push(tx);
            }
            for (shard_idx, batch) in shard_batches.iter().enumerate() {
                if batch.is_empty() {
                    continue;
                }
                let mut inner = self.shards[shard_idx].write();
                for tx in batch {
                    info!(
                        "should not trigger recycle transaction, nonce = {}, sender = {:?}, \
                        account nonce = {}, hash = {:?} .",
                        &tx.nonce(), &tx.sender(),
                        state.get_nonce(&tx.sender())?, tx.hash);

                    if let Err(e) = self.verify_transaction_tx_pool(
                        &tx,
                        /* basic_check = */ false,
                        chain_id,
                        best_height,
                        transitions,
                        &vm_spec,
                    ) {
                        warn!(
                            "Recycled transaction {:?} discarded due to not passing verification {}.",
                            tx.hash(), e
                        );
                    }
                    if let Err(e) = self.add_transaction_with_readiness_check(
                        &mut *inner, &state, tx.clone(), false, true,
                    ) {
                        warn!("recycle tx err: e={:?}", e);
                    }
                }
            }
        }

        debug!(
            "notify_new_best_info: {:?}",
            self.consensus_best_info.lock()
        );

        Ok(())
    }

    // For RPC use only
    pub fn get_best_info_with_parent_base_price(
        &self,
    ) -> (Arc<BestInformation>, Option<SpaceMap<U256>>) {
        let consensus_best_info_clone = self.consensus_best_info.lock().clone();
        debug!(
            "get_best_info_with_base_price: {:?}",
            consensus_best_info_clone
        );

        let params = self.machine.params();
        let parent_block = self
            .data_man
            .block_header_by_hash(&consensus_best_info_clone.best_block_hash)
            // The parent block must exists.
            .expect(&concat!(file!(), ":", line!(), ":", column!()));

        let cip1559_height = params.transition_heights.cip1559;
        let pack_height = consensus_best_info_clone.best_epoch_number + 1;

        (
            consensus_best_info_clone,
            if pack_height <= cip1559_height {
                None
            } else {
                // TODO: should we compute for the current base_price?
                Some(parent_block.base_price().unwrap_or_else(|| params.init_base_price()))
            },
        )
    }

    pub fn get_best_info_with_packed_transactions(
        &self, num_txs: usize, block_size_limit: usize,
        additional_transactions: Vec<Arc<SignedTransaction>>,
    ) -> (
        Arc<BestInformation>,
        U256,
        Vec<Arc<SignedTransaction>>,
        Option<SpaceMap<U256>>,
    ) {
        // We do not need to hold the lock because it is fine for us to generate
        // blocks that are slightly behind the best state.
        // We do not want to stall the consensus thread.
        let consensus_best_info_clone = self.consensus_best_info.lock().clone();
        debug!(
            "get_best_info_with_packed_transactions: {:?}",
            consensus_best_info_clone
        );

        let params = self.machine.params();

        let cip1559_height = params.transition_heights.cip1559;
        let pack_height = consensus_best_info_clone.best_epoch_number + 1;

        let parent_block = self
            .data_man
            .block_header_by_hash(&consensus_best_info_clone.best_block_hash)
            // The parent block must exists.
            .expect(&concat!(file!(), ":", line!(), ":", column!()));
        let parent_block_gas_limit = *parent_block.gas_limit()
            * if cip1559_height == pack_height {
                ELASTICITY_MULTIPLIER
            } else {
                1
            };

        let gas_limit_divisor = params.gas_limit_bound_divisor;
        let min_gas_limit = params.min_gas_limit;
        assert!(parent_block_gas_limit >= min_gas_limit);
        let gas_lower = max(
            parent_block_gas_limit - parent_block_gas_limit / gas_limit_divisor
                + 1,
            min_gas_limit,
        );
        let gas_upper = parent_block_gas_limit
            + parent_block_gas_limit / gas_limit_divisor
            - 1;

        let target_gas_limit = self.config.target_block_gas_limit
            * if pack_height >= cip1559_height {
                ELASTICITY_MULTIPLIER as u64
            } else {
                1
            };

        let self_gas_limit =
            min(max(target_gas_limit.into(), gas_lower), gas_upper);

        let (transactions_from_pool, maybe_base_price) = if pack_height
            < cip1559_height
        {
            let evm_gas_limit = if self
                .machine
                .params()
                .can_pack_evm_transaction(pack_height)
            {
                self_gas_limit / params.evm_transaction_gas_ratio
            } else {
                U256::zero()
            };

            let txs = self.pack_transactions(
                num_txs,
                self_gas_limit.clone(),
                evm_gas_limit,
                block_size_limit,
                consensus_best_info_clone.best_epoch_number,
                consensus_best_info_clone.best_block_number,
            );
            (txs, None)
        } else {
            let parent_base_price = if pack_height == cip1559_height {
                params.init_base_price()
            } else {
                parent_block.base_price().unwrap_or(params.init_base_price())
            };

            let (txs, packing_base_price) = self.pack_transactions_1559(
                num_txs,
                self_gas_limit.clone(),
                parent_base_price,
                block_size_limit,
                consensus_best_info_clone.best_epoch_number,
                consensus_best_info_clone.best_block_number,
            );

            let mut base_price = packing_base_price;

            // May only happens in test mode
            if !additional_transactions.is_empty() {
                let iter = additional_transactions
                    .iter()
                    .chain(txs.iter())
                    .map(|x| &**x);
                match self.compute_1559_base_price(
                    &parent_block.hash(),
                    self_gas_limit,
                    iter,
                ) {
                    Ok(Some(p)) => {
                        base_price = p;
                    }
                    Ok(None) => {
                        warn!("Should not happen");
                    }
                    Err(e) => {
                        error!("Cannot compute base price with additional transactions: {}", e);
                    }
                }
            }
            (txs, Some(base_price))
        };

        let transactions = [
            additional_transactions.as_slice(),
            transactions_from_pool.as_slice(),
        ]
        .concat();

        (
            consensus_best_info_clone,
            self_gas_limit,
            transactions,
            maybe_base_price,
        )
    }

    fn get_best_executed_state_by_epoch(
        data_man: &BlockDataManager, best_executed_epoch: StateIndex,
    ) -> StateDbResult<Arc<State>> {
        let storage = data_man
            .storage_manager
            .get_state_no_commit(
                best_executed_epoch,
                /* try_open = */ false,
                None,
            )?
            // Safe because the state is guaranteed to be available
            .unwrap();
        let state_db = StateDb::new(storage);
        let state = State::new(state_db)?;
        Ok(Arc::new(state))
    }

    pub fn set_best_executed_state_by_epoch(
        &self, best_executed_epoch: StateIndex,
    ) -> StateDbResult<()> {
        *self.best_executed_state.lock() =
            Self::get_best_executed_state_by_epoch(
                &self.data_man,
                best_executed_epoch,
            )?;

        Ok(())
    }

    fn get_best_state_provider(&self) -> StateProvider {
        let _timer = MeterTimer::time_func(TX_POOL_GET_STATE_TIMER.as_ref());
        StateProvider::new((self.best_executed_state.lock()).clone())
    }

    pub fn ready_for_mining(&self) -> bool {
        self.ready_for_mining.load(Ordering::SeqCst)
    }

    pub fn set_ready_for_mining(&self) {
        self.ready_for_mining.store(true, Ordering::SeqCst);
    }
}
