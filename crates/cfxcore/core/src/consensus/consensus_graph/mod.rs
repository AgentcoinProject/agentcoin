pub(super) mod best_info_provider;
pub(super) mod mining_api;
pub(super) mod onchain_blocks_provider;
pub(super) mod rpc_api;
pub(super) mod sync_graph_api;

use self::best_info_provider::BestInformation;

use super::{
    consensus_inner::{
        confirmation_meter::ConfirmationMeter,
        consensus_executor::ConsensusExecutor,
        consensus_new_block_handler::ConsensusNewBlockHandler,
    },
    pivot_hint::PivotHint,
};
pub use crate::consensus::consensus_inner::ConsensusGraphInner;
use crate::{
    block_data_manager::BlockDataManager,
    consensus::{
        consensus_inner::consensus_executor::ConsensusExecutionConfiguration,
    },
    pow::{PowComputer, ProofOfWorkConfig},
    statistics::SharedStatistics,
    transaction_pool::SharedTransactionPool,
    verification::VerificationConfig,
    NodeType, Notifications,
};

use cfx_executor::spec::CommonParams;

use super::config::ConsensusConfig;

use cfx_types::H256;

use malloc_size_of::{MallocSizeOf, MallocSizeOfOps};

use parking_lot::{Mutex, RwLock};
use primitives::EpochId;

use cfx_parameters::consensus::ERA_DEFAULT_EPOCH_COUNT;
use std::sync::{atomic::AtomicBool, Arc};

/// ConsensusGraph is a layer on top of SynchronizationGraph. A SyncGraph
/// collect all blocks that the client has received so far, but a block can only
/// be delivered to the ConsensusGraph if 1) the whole block content is
/// available and 2) all of its past blocks are also in the ConsensusGraph.
///
/// ConsensusGraph maintains the TreeGraph structure of the client and
/// implements *Timer Chain GHAST*/*Conflux* algorithm to determine the block
/// total order. It dispatches transactions in epochs to ConsensusExecutor to
/// process. To avoid executing too many execution reroll caused by transaction
/// order oscillation. It defers the transaction execution for a few epochs.
///
/// When recovery from database, ConsensusGraph requires that 1) the data
/// manager is in a consistent state, 2) the data manager stores the correct era
/// genesis and era stable hash, and 3) the data manager contains correct *block
/// status* for all blocks before era stable block (more restrictively speaking,
/// whose past sets do not contain the stable block).
pub struct ConsensusGraph {
    pub inner: Arc<RwLock<ConsensusGraphInner>>,
    pub txpool: SharedTransactionPool,
    pub data_man: Arc<BlockDataManager>,
    executor: Arc<ConsensusExecutor>,
    statistics: SharedStatistics,
    pub new_block_handler: ConsensusNewBlockHandler,
    pub confirmation_meter: ConfirmationMeter,
    /// Make sure that it is only modified when holding inner lock to prevent
    /// any inconsistency
    best_info: RwLock<Arc<BestInformation>>,
    /// Set to `true` when we enter NormalPhase
    pub ready_for_mining: AtomicBool,

    /// The epoch id of the remotely synchronized state.
    /// This is always `None` for archive nodes.
    pub synced_epoch_id: Mutex<Option<EpochId>>,
    pub config: ConsensusConfig,
    pub params: CommonParams,
}

impl MallocSizeOf for ConsensusGraph {
    fn size_of(&self, ops: &mut MallocSizeOfOps) -> usize {
        let best_info_size = self.best_info.read().size_of(ops);
        self.inner.read().size_of(ops)
            + self.txpool.size_of(ops)
            + self.data_man.size_of(ops)
            + best_info_size
    }
}

impl ConsensusGraph {
    /// Build the ConsensusGraph with a specific era genesis block and various
    /// other components. The execution will be skipped if bench_mode sets
    /// to true.
    pub fn with_era_genesis(
        conf: ConsensusConfig, txpool: SharedTransactionPool,
        statistics: SharedStatistics, data_man: Arc<BlockDataManager>,
        pow_config: ProofOfWorkConfig, pow: Arc<PowComputer>,
        era_genesis_block_hash: &H256, era_stable_block_hash: &H256,
        notifications: Arc<Notifications>,
        execution_conf: ConsensusExecutionConfiguration,
        verification_config: VerificationConfig,        node_type: NodeType,
        pivot_hint: Option<Arc<PivotHint>>,
        params: CommonParams,
    ) -> Self {
        let inner =
            Arc::new(RwLock::new(ConsensusGraphInner::with_era_genesis(
                pow_config,
                pow.clone(),
                data_man.clone(),
                conf.inner_conf.clone(),
                era_genesis_block_hash,
                era_stable_block_hash,
            )));
        let executor = ConsensusExecutor::start(
            txpool.clone(),
            data_man.clone(),
            inner.clone(),
            execution_conf,
            verification_config,
            conf.bench_mode,
        );
        let confirmation_meter = ConfirmationMeter::new();

        let graph = ConsensusGraph {
            inner,
            txpool: txpool.clone(),
            data_man: data_man.clone(),
            executor: executor.clone(),
            statistics: statistics.clone(),
            new_block_handler: ConsensusNewBlockHandler::new(
                conf.clone(),
                txpool,
                data_man,
                executor,
                statistics,
                notifications,
                node_type,
                pivot_hint,
            ),
            confirmation_meter,
            best_info: RwLock::new(Arc::new(Default::default())),
            ready_for_mining: AtomicBool::new(false),
            synced_epoch_id: Default::default(),
            config: conf,
            params,
        };
        graph.update_best_info(false /* ready_for_mining */);
        graph
            .txpool
            .notify_new_best_info(graph.best_info.read_recursive().clone())
            // FIXME: propogate error.
            .expect(&concat!(file!(), ":", line!(), ":", column!()));
        graph
    }

    /// Build the ConsensusGraph with the initial (checkpointed) genesis block
    /// in the data manager and various other components. The execution will
    /// be skipped if bench_mode sets to true.
    pub fn new(
        conf: ConsensusConfig, txpool: SharedTransactionPool,
        statistics: SharedStatistics, data_man: Arc<BlockDataManager>,
        pow_config: ProofOfWorkConfig, pow: Arc<PowComputer>,
        notifications: Arc<Notifications>,
        execution_conf: ConsensusExecutionConfiguration,
        verification_conf: VerificationConfig,        node_type: NodeType,
        pivot_hint: Option<Arc<PivotHint>>,
        params: CommonParams,
    ) -> Self {
        let genesis_hash = data_man.get_cur_consensus_era_genesis_hash();
        let stable_hash = data_man.get_cur_consensus_era_stable_hash();
        ConsensusGraph::with_era_genesis(
            conf,
            txpool,
            statistics,
            data_man,
            pow_config,
            pow,
            &genesis_hash,
            &stable_hash,
            notifications,
            execution_conf,
            verification_conf,
            node_type,
            pivot_hint,
            params,
        )
    }

    /// Get the number of processed blocks (i.e., the number of calls to
    /// on_new_block()
    #[cfg(feature = "consensus_bench")]
    pub fn get_processed_block_count(&self) -> usize {
        self.statistics.get_consensus_graph_processed_block_count()
    }

    pub fn config(&self) -> &ConsensusConfig { &self.config }

    pub fn data_manager(&self) -> &Arc<BlockDataManager> { &self.data_man }

    pub fn tx_pool(&self) -> &SharedTransactionPool { &self.txpool }

    /// Prune old blocks from memory caches to prevent unbounded memory growth.
    /// Removes blocks and headers older than `ERA_DEFAULT_EPOCH_COUNT` epochs
    /// before the current best epoch. This only removes from in-memory caches;
    /// the database is unaffected — blocks can be re-loaded on demand.
    /// Prune old blocks from memory caches.
    /// Uses the configured `era_epoch_count` (which may be overridden by
    /// `--history-retention-hours`) instead of the hardcoded default.
    /// If `history_retention_hours` is set, the retention window is computed
    /// as an epoch count derived from the configured block time (~0.5s/epoch).
    pub fn prune_old_blocks(&self) {
        let best_epoch = self.best_epoch_number();
        let retention_epochs = if let Some(hours) = self.config.inner_conf.history_retention_hours {
            // ~0.5s per epoch = 7200 epochs/hour. Compute retention in epochs.
            std::cmp::max(ERA_DEFAULT_EPOCH_COUNT, hours * 7200)
        } else {
            self.config.inner_conf.era_epoch_count
        };

        if best_epoch < retention_epochs {
            return;
        }
        let threshold_epoch = best_epoch - retention_epochs;

        let era_genesis_height = self.inner.read().get_cur_era_genesis_height();
        if threshold_epoch <= era_genesis_height {
            return;
        }

        let mut removed = 0u64;
        let oldest_epoch = era_genesis_height + 1;
        for epoch in oldest_epoch..threshold_epoch {
            if let Some(hashes) = self.data_man.all_epoch_set_hashes_from_db(epoch) {
                for h in &hashes {
                    self.data_man.remove_block_body(h, false);
                    self.data_man.remove_block_header(h, false);
                    removed += 1;
                }
            }
        }

        if removed > 0 {
            debug!(
                "DAG pruning: removed {} blocks from memory (epochs {}..{}) retention={}",
                removed, oldest_epoch, threshold_epoch - 1, retention_epochs
            );
        }
    }
}

impl Drop for ConsensusGraph {
    fn drop(&mut self) { self.executor.stop(); }
}
