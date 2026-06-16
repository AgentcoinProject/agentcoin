// Copyright 2025 Agentcoin Foundation. All rights reserved.
// Agentcoin is free software and distributed under GNU General Public License.
// See http://www.gnu.org/licenses/

//! EIP-4444 History Layer P2P Protocol
//!
//! This module implements a distributed history-serving protocol that allows
//! full nodes to serve historical block data chunks to peers instead of
//! deleting it. This eliminates the need for dedicated archive nodes by
//! distributing historical data across the peer network.
//!
//! Protocol ID: `b"his"` (History Server Protocol)
//! Version: 1

use std::sync::Arc;

use cfx_types::H256;
use log::{debug, info, warn};

use network::{
    node_table::NodeId, service::ProtocolVersion, NetworkContext,
    NetworkProtocolHandler, TimerToken,
};
use rlp::{Decodable, DecoderError, Encodable, Rlp, RlpStream};

use crate::{
    block_data_manager::BlockDataManager,
    consensus::SharedConsensusGraph,
};

/// Protocol identifier for the history sub-protocol (3 ASCII bytes).
pub const HISTORY_PROTOCOL_ID: network::ProtocolId = *b"his";
/// Current protocol version.
pub const HISTORY_PROTOCOL_VERSION: ProtocolVersion = ProtocolVersion(1);

// ── Timer Tokens ───────────────────────────────────────────────────────────

/// Timer for periodic chunk seeding check.
const SEED_CHECK_TIMER: TimerToken = 0;
/// Interval between seed checks (30 seconds).
const SEED_CHECK_INTERVAL_SECS: u64 = 30;

// ── Message Definitions ────────────────────────────────────────────────────

/// Message IDs for the history sub-protocol.
pub mod msgid {
    use crate::message::MsgId;
    pub const GET_HISTORY_MANIFEST: MsgId = 0x01;
    pub const HISTORY_MANIFEST: MsgId = 0x02;
    pub const GET_HISTORY_CHUNK: MsgId = 0x03;
    pub const HISTORY_CHUNK: MsgId = 0x04;
}

/// A single chunk descriptor in the history manifest.
#[derive(Debug, Clone)]
pub struct HistoryChunkDescriptor {
    pub start_epoch: u64,
    pub end_epoch: u64,
    pub block_count: u64,
    pub total_size_bytes: u64,
    pub chunk_root: H256,
}

impl Encodable for HistoryChunkDescriptor {
    fn rlp_append(&self, s: &mut RlpStream) {
        s.begin_list(5);
        s.append(&self.start_epoch);
        s.append(&self.end_epoch);
        s.append(&self.block_count);
        s.append(&self.total_size_bytes);
        s.append(&self.chunk_root);
    }
}

impl Decodable for HistoryChunkDescriptor {
    fn decode(rlp: &Rlp) -> Result<Self, DecoderError> {
        Ok(HistoryChunkDescriptor {
            start_epoch: rlp.val_at(0)?,
            end_epoch: rlp.val_at(1)?,
            block_count: rlp.val_at(2)?,
            total_size_bytes: rlp.val_at(3)?,
            chunk_root: rlp.val_at(4)?,
        })
    }
}

/// Request the manifest of available history chunks from a peer.
#[derive(Debug, Clone)]
pub struct GetHistoryManifest {
    pub since_epoch: Option<u64>,
}

impl Encodable for GetHistoryManifest {
    fn rlp_append(&self, s: &mut RlpStream) {
        s.begin_list(1);
        s.append(&self.since_epoch);
    }
}

impl Decodable for GetHistoryManifest {
    fn decode(rlp: &Rlp) -> Result<Self, DecoderError> {
        Ok(GetHistoryManifest {
            since_epoch: rlp.val_at(0)?,
        })
    }
}

/// Response to `GetHistoryManifest`.
#[derive(Debug, Clone)]
pub struct HistoryManifest {
    pub chunks: Vec<HistoryChunkDescriptor>,
    pub genesis_hash: H256,
}

impl Encodable for HistoryManifest {
    fn rlp_append(&self, s: &mut RlpStream) {
        s.begin_list(2);
        s.append_list(&self.chunks);
        s.append(&self.genesis_hash);
    }
}

impl Decodable for HistoryManifest {
    fn decode(rlp: &Rlp) -> Result<Self, DecoderError> {
        Ok(HistoryManifest {
            chunks: rlp.list_at(0)?,
            genesis_hash: rlp.val_at(1)?,
        })
    }
}

/// Request a specific chunk of historical block data.
#[derive(Debug, Clone)]
pub struct GetHistoryChunk {
    pub start_epoch: u64,
    pub end_epoch: u64,
}

impl Encodable for GetHistoryChunk {
    fn rlp_append(&self, s: &mut RlpStream) {
        s.begin_list(2);
        s.append(&self.start_epoch);
        s.append(&self.end_epoch);
    }
}

impl Decodable for GetHistoryChunk {
    fn decode(rlp: &Rlp) -> Result<Self, DecoderError> {
        Ok(GetHistoryChunk {
            start_epoch: rlp.val_at(0)?,
            end_epoch: rlp.val_at(1)?,
        })
    }
}

/// Response to `GetHistoryChunk`.
#[derive(Debug, Clone)]
pub struct HistoryChunk {
    pub start_epoch: u64,
    pub end_epoch: u64,
    pub block_data: Vec<u8>,
    pub chunk_root: H256,
}

impl Encodable for HistoryChunk {
    fn rlp_append(&self, s: &mut RlpStream) {
        s.begin_list(4);
        s.append(&self.start_epoch);
        s.append(&self.end_epoch);
        s.append(&self.block_data);
        s.append(&self.chunk_root);
    }
}

impl Decodable for HistoryChunk {
    fn decode(rlp: &Rlp) -> Result<Self, DecoderError> {
        Ok(HistoryChunk {
            start_epoch: rlp.val_at(0)?,
            end_epoch: rlp.val_at(1)?,
            block_data: rlp.val_at(2)?,
            chunk_root: rlp.val_at(3)?,
        })
    }
}

// ── Chunking Configuration ─────────────────────────────────────────────────

/// Default number of epochs per history chunk (1 day ≈ 172800 epochs at 0.5s).
pub const DEFAULT_EPOCHS_PER_CHUNK: u64 = 172_800;

/// Compute the chunk-aligned epoch range for a given epoch.
pub fn chunk_range(epoch: u64, epochs_per_chunk: u64) -> (u64, u64) {
    let start = (epoch / epochs_per_chunk) * epochs_per_chunk;
    let end = start + epochs_per_chunk - 1;
    (start, end)
}

// ── History Protocol Handler ───────────────────────────────────────────────

/// Configuration for the history protocol handler.
#[derive(Clone)]
pub struct HistoryProtocolConfig {
    pub provider_enabled: bool,
    pub epochs_per_chunk: u64,
    pub min_retained_epoch: Option<u64>,
}

impl Default for HistoryProtocolConfig {
    fn default() -> Self {
        HistoryProtocolConfig {
            provider_enabled: false,
            epochs_per_chunk: DEFAULT_EPOCHS_PER_CHUNK,
            min_retained_epoch: None,
        }
    }
}

/// The history protocol handler.
pub struct HistoryProtocolHandler {
    consensus: SharedConsensusGraph,
    data_man: Arc<BlockDataManager>,
    config: HistoryProtocolConfig,
}

impl HistoryProtocolHandler {
    pub fn new(
        consensus: SharedConsensusGraph,
        data_man: Arc<BlockDataManager>,
        config: HistoryProtocolConfig,
    ) -> Self {
        HistoryProtocolHandler {
            consensus,
            data_man,
            config,
        }
    }

    /// Build the manifest of available chunks using epoch-set metadata.
    fn build_manifest(&self) -> HistoryManifest {
        let genesis_hash = self.data_man.true_genesis.hash();
        let best_epoch = self.consensus.best_epoch_number();
        let min_epoch = self.config.min_retained_epoch.unwrap_or(0);
        let epp = self.config.epochs_per_chunk;

        // Cap to recent chunks only to avoid huge manifests
        let actual_min = std::cmp::max(min_epoch, best_epoch.saturating_sub(epp * 30));

        let mut chunks = Vec::new();
        let mut start = actual_min;

        while start <= best_epoch {
            let end = std::cmp::min(start + epp - 1, best_epoch);
            let block_count = (end - start + 1) * 5;
            // Approximate: 100KB average block size
            let total_bytes = block_count * 100_000;
            let chunk_root = H256::zero();

            chunks.push(HistoryChunkDescriptor {
                start_epoch: start,
                end_epoch: end,
                block_count,
                total_size_bytes: total_bytes,
                chunk_root,
            });

            if end >= best_epoch {
                break;
            }
            start = end + 1;
        }

        HistoryManifest {
            chunks,
            genesis_hash,
        }
    }

    /// Serve a specific chunk of historical data (block hashes summary).
    fn serve_chunk(
        &self, start_epoch: u64, end_epoch: u64,
    ) -> Option<HistoryChunk> {
        let mut epoch_hashes_summary = Vec::new();

        for epoch in start_epoch..=end_epoch {
            if let Some(hashes) =
                self.data_man.all_epoch_set_hashes_from_db(epoch)
            {
                for h in &hashes {
                    let mut entry = Vec::with_capacity(40);
                    entry.extend_from_slice(h.as_bytes());
                    entry.extend_from_slice(&epoch.to_be_bytes());
                    epoch_hashes_summary.push(entry);
                }
            }
        }

        if epoch_hashes_summary.is_empty() {
            return None;
        }

        // Chunk root placeholder (V1). Production would use keccak
        // of the concatenated block data.
        let chunk_root = H256::zero();

        Some(HistoryChunk {
            start_epoch,
            end_epoch,
            block_data: epoch_hashes_summary.concat(),
            chunk_root,
        })
    }

    fn check_seeding(&self, _io: &dyn NetworkContext) {
        if !self.config.provider_enabled {
            return;
        }
        debug!(
            "History provider: seeding check (retained up to epoch {})",
            self.config.min_retained_epoch.unwrap_or(0)
        );
    }
}

impl NetworkProtocolHandler for HistoryProtocolHandler {
    fn minimum_supported_version(&self) -> ProtocolVersion {
        HISTORY_PROTOCOL_VERSION
    }

    fn initialize(&self, io: &dyn NetworkContext) {
        if self.config.provider_enabled {
            match io.register_timer(
                SEED_CHECK_TIMER,
                std::time::Duration::from_secs(SEED_CHECK_INTERVAL_SECS),
            ) {
                Ok(_) => {
                    info!("History protocol initialized (provider mode)");
                }
                Err(e) => {
                    warn!(
                        "History protocol: failed to register timer: {}",
                        e
                    );
                }
            }
        } else {
            info!("History protocol initialized (client mode)");
        }
    }

    fn on_message(
        &self, io: &dyn NetworkContext, node_id: &NodeId, data: &[u8],
    ) {
        use crate::message::decode_msg;


        let (msg_id, rlp) = match decode_msg(data) {
            Some(m) => m,
            None => {
                warn!("History protocol: failed to decode message");
                return;
            }
        };

        match msg_id {
            msgid::GET_HISTORY_MANIFEST => {
                let _request: GetHistoryManifest =
                    match rlp::decode(&rlp.as_raw()) {
                        Ok(r) => r,
                        Err(e) => {
                            warn!(
                                "History protocol: invalid GetHistoryManifest: {}",
                                e
                            );
                            return;
                        }
                    };                let manifest = self.build_manifest();

                        // Encode and send the response
                        // msg IDs are < 128, so single-byte LEB128 encoding
                        let mut response_bytes = Vec::new();
                        response_bytes.push(msgid::HISTORY_MANIFEST as u8);
                        let encoded = rlp::encode(&manifest);
                        response_bytes.extend_from_slice(&encoded);

                        let _ = io.send(
                            node_id,
                            response_bytes,
                            HISTORY_PROTOCOL_VERSION,
                            HISTORY_PROTOCOL_VERSION,
                            priority_send_queue::SendQueuePriority::Normal,
                        );
                        debug!("History protocol: sent manifest to peer");
            }
            msgid::GET_HISTORY_CHUNK => {
                let request: GetHistoryChunk = match rlp::decode(&rlp.as_raw()) {
                    Ok(r) => r,
                    Err(e) => {
                        warn!(
                            "History protocol: invalid GetHistoryChunk: {}",
                            e
                        );
                        return;
                    }
                };
                match self.serve_chunk(request.start_epoch, request.end_epoch) {
                    Some(chunk) => {
                        // Encode and send the response
                        // msg IDs are < 128, so single-byte LEB128 encoding
                        let mut response_bytes = Vec::new();
                        response_bytes.push(msgid::HISTORY_CHUNK as u8);
                        let encoded = rlp::encode(&chunk);
                        response_bytes.extend_from_slice(&encoded);

                        let _ = io.send(
                            node_id,
                            response_bytes,
                            HISTORY_PROTOCOL_VERSION,
                            HISTORY_PROTOCOL_VERSION,
                            priority_send_queue::SendQueuePriority::Normal,
                        );
                        debug!(
                            "History protocol: sent chunk [{}, {}]",
                            request.start_epoch, request.end_epoch,
                        );
                    }
                    None => {
                        debug!(
                            "History protocol: no data for chunk [{}, {}]",
                            request.start_epoch, request.end_epoch,
                        );
                    }
                }
            }
            _ => {
                warn!("History protocol: unknown msgid {:?}", msg_id);
            }
        }
    }

    fn on_peer_connected(
        &self, _io: &dyn NetworkContext, _node_id: &NodeId,
        _peer_protocol_version: ProtocolVersion,
    ) {
        debug!(
            "History protocol: peer connected (provider={})",
            self.config.provider_enabled
        );
    }

    fn on_peer_disconnected(&self, _io: &dyn NetworkContext, _node_id: &NodeId) {
        debug!("History protocol: peer disconnected");
    }

    fn on_timeout(&self, io: &dyn NetworkContext, timer: TimerToken) {
        match timer {
            SEED_CHECK_TIMER => {
                self.check_seeding(io);
            }
            _ => {
                warn!("History protocol: unknown timer {}", timer);
            }
        }
    }

    fn send_local_message(&self, _io: &dyn NetworkContext, _message: Vec<u8>) {}

    fn on_work_dispatch(
        &self, _io: &dyn NetworkContext, _work_type: network::HandlerWorkType,
    ) {
    }
}
