// Copyright 2019 Conflux Foundation. All rights reserved.
// Conflux is free software and distributed under GNU General Public License.
// See http://www.gnu.org/licenses/

use super::{
    Error, SharedSynchronizationGraph, SynchronizationProtocolHandler,
};
use crate::{
    light_protocol::Provider as LightProvider,
    sync::{
        request_manager::RequestManager, synchronization_phases::SyncPhaseType,
        synchronization_protocol_handler::ProtocolConfiguration,
        StateSyncConfiguration, SynchronizationPhaseTrait,
    },
    ConsensusGraph, NodeType,
};
use cfx_types::H256;
use log::info;
use malloc_size_of_derive::MallocSizeOf as DeriveMallocSizeOf;
use network::{NetworkService, ProtocolId};
use primitives::{transaction::SignedTransaction, Block};
use std::{
    sync::Arc,
    time::Instant,
};

#[derive(DeriveMallocSizeOf)]
pub struct SynchronizationService {
    #[ignore_malloc_size_of = "channels are not handled in MallocSizeOf"]
    pub network: Arc<NetworkService>,
    protocol_handler: Arc<SynchronizationProtocolHandler>,
    #[ignore_malloc_size_of = "insignificant"]
    protocol: ProtocolId,
}

impl SynchronizationService {
    pub fn new(
        node_type: NodeType, network: Arc<NetworkService>,
        sync_graph: SharedSynchronizationGraph,
        protocol_config: ProtocolConfiguration,
        state_sync_config: StateSyncConfiguration,
        initial_sync_phase: SyncPhaseType, light_provider: Arc<LightProvider>,
        consensus: Arc<ConsensusGraph>,
    ) -> Self {
        let sync_handler = Arc::new(SynchronizationProtocolHandler::new(
            node_type,
            protocol_config,
            state_sync_config,
            initial_sync_phase,
            sync_graph.clone(),
            light_provider,
            consensus,
        ));

        assert_eq!(sync_handler.is_consortium(), sync_graph.is_consortium());

        SynchronizationService {
            network,
            protocol_handler: sync_handler,
            protocol: *b"cfx",
        }
    }

    pub fn catch_up_mode(&self) -> bool {
        self.protocol_handler.catch_up_mode()
    }

    pub fn is_dev_mode(&self) -> bool {
        self.protocol_handler.protocol_config.dev_mode
    }

    pub fn get_synchronization_graph(&self) -> SharedSynchronizationGraph {
        self.protocol_handler.get_synchronization_graph()
    }

    pub fn get_request_manager(&self) -> Arc<RequestManager> {
        self.protocol_handler.get_request_manager()
    }

    pub fn current_sync_phase(&self) -> Arc<dyn SynchronizationPhaseTrait> {
        self.protocol_handler.phase_manager.get_current_phase()
    }

    pub fn append_received_transactions(
        &self, transactions: Vec<Arc<SignedTransaction>>,
    ) {
        self.protocol_handler
            .append_received_transactions(transactions);
    }

    pub fn register(&self) -> Result<(), Error> {
        self.network.register_protocol(
            self.protocol_handler.clone(),
            self.protocol,
            self.protocol_handler.protocol_version,
        )?;
        Ok(())
    }

    fn relay_blocks(&self, need_to_relay: Vec<H256>) -> Result<(), Error> {
        self.network.with_context(
            self.protocol_handler.clone(),
            self.protocol,
            |io| self.protocol_handler.relay_blocks(io, need_to_relay),
        )?
    }

    fn broadcast_block_hashes(&self, hashes: Vec<H256>) -> Result<(), Error> {
        self.network.with_context(
            self.protocol_handler.clone(),
            self.protocol,
            |io| self.protocol_handler.broadcast_block_hashes(io, hashes),
        )?
    }

    pub fn on_mined_block(&self, block: Block) -> Result<(), Error> {
        let hash = block.hash();
        let t0 = Instant::now();

        // Step 1: Broadcast block hash to peers IMMEDIATELY, before insertion.
        // This gives all peers an instant notification (~32 bytes) without
        // waiting for block execution (which can take 6ms avg, up to 222ms).
        // The hash broadcast bypasses the bandwidth ceiling.
        if let Err(e) = self.broadcast_block_hashes(vec![hash]) {
            debug!("Pre-insert block hash broadcast failed: {:?}", e);
        }
        let t_hash = Instant::now();

        // Step 2: Insert block header + body into sync graph.
        // This includes storing header (fast) + body (fast) + enqueuing
        // epoch execution (async, but may block briefly on consensus lock).
        self.protocol_handler.on_mined_block(block);
        let t_insert = Instant::now();

        // Step 3: Relay compact blocks to peers (bandwidth-gated).
        // The hash was already sent in Step 1; relay_blocks will send it
        // again (duplicate, harmless). The main purpose now is to send
        // the compact block body now that the block is in the graph.
        self.relay_blocks(vec![hash])?;
        let t_relay = Instant::now();

        let hash_dur = t_hash.duration_since(t0);
        let insert_dur = t_insert.duration_since(t_hash);
        let relay_dur = t_relay.duration_since(t_insert);
        let total_dur = t_relay.duration_since(t0);

        info!(
            "Block mining relay timing: hash={:?} hash_to_first_peer={:?} insert={:?} relay={:?} total={:?}",
            hash, hash_dur, insert_dur, relay_dur, total_dur
        );

        Ok(())
    }

    pub fn expire_block_gc(&self, timeout: u64) {
        let _res = self.network.with_context(
            self.protocol_handler.clone(),
            self.protocol,
            |io| self.protocol_handler.expire_block_gc(io, timeout),
        );
    }
}

pub type SharedSynchronizationService = Arc<SynchronizationService>;
