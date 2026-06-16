pub mod connector;
pub mod listener;
pub mod peer_registry;
pub use peer_registry::PeerRegistry;

use crypto_primitives::{L1BlockHeader, L2Transaction};

// =============================================================================
// P2P Frame Protocol
// =============================================================================
//
// Frame format:
// +------------------+-------------------+--------------------+------------------------+
// | Magic Bytes (4B) | Payload Type (2B) | Payload Length(4B) | Binary Payload (VarB)  |
// +------------------+-------------------+--------------------+------------------------+
//
// Magic Bytes: [0xAA, 0x41, 0x49, 0x51] ("AIQ" in ASCII-art hex)
// Payload Types:
//   0x0001 = Handshake
//   0x0002 = Transaction
//   0x0003 = CompactBlock
//   0x0004 = DAG Sync Request

/// Magic bytes identifying AgentCoin P2P traffic.
pub const MAGIC_BYTES: [u8; 4] = [0xAA, 0x41, 0x49, 0x51];

/// Payload type identifiers for frame framing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u16)]
pub enum PayloadType {
    Handshake = 0x0001,
    Transaction = 0x0002,
    CompactBlock = 0x0003,
    DagSyncRequest = 0x0004,
}

impl PayloadType {
    pub fn from_u16(v: u16) -> Option<Self> {
        match v {
            0x0001 => Some(Self::Handshake),
            0x0002 => Some(Self::Transaction),
            0x0003 => Some(Self::CompactBlock),
            0x0004 => Some(Self::DagSyncRequest),
            _ => None,
        }
    }
}

/// A framed P2P message.
#[derive(Debug, Clone)]
pub struct Frame {
    pub payload_type: PayloadType,
    pub payload: Vec<u8>,
}

impl Frame {
    /// Encode this frame into raw bytes for transmission.
    pub fn encode(&self) -> Vec<u8> {
        let payload_len = self.payload.len() as u32;
        let mut buf = Vec::with_capacity(10 + payload_len as usize);

        // Magic bytes (4 bytes)
        buf.extend_from_slice(&MAGIC_BYTES);
        // Payload type (2 bytes, big-endian)
        buf.extend_from_slice(&(self.payload_type as u16).to_be_bytes());
        // Payload length (4 bytes, big-endian)
        buf.extend_from_slice(&payload_len.to_be_bytes());
        // Payload (variable)
        buf.extend_from_slice(&self.payload);

        buf
    }

    /// Decode a frame from raw bytes. Returns `None` if the magic bytes
    /// don't match or the payload is malformed.
    pub fn decode(data: &[u8]) -> Option<Self> {
        if data.len() < 10 {
            return None;
        }

        // Validate magic bytes
        if data[0..4] != MAGIC_BYTES {
            return None;
        }

        let payload_type = u16::from_be_bytes([data[4], data[5]]);
        let pt = PayloadType::from_u16(payload_type)?;

        let payload_len = u32::from_be_bytes([data[6], data[7], data[8], data[9]]) as usize;
        if data.len() < 10 + payload_len {
            return None;
        }

        Some(Frame {
            payload_type: pt,
            payload: data[10..10 + payload_len].to_vec(),
        })
    }
}

// =============================================================================
// Handshake
// =============================================================================

/// Handshake payload exchanged on peer connection.
#[derive(Debug, Clone)]
pub struct HandshakePayload {
    /// Protocol version.
    pub version: u32,
    /// Node ID (BLAKE3 hash of public key, 32 bytes).
    pub node_id: [u8; 32],
    /// Genesis block hash this node follows.
    pub genesis_hash: [u8; 64],
    /// Current chain height.
    pub chain_height: u64,
    /// Network ID to prevent cross-network connections.
    pub network_id: u32,
}

impl HandshakePayload {
    pub fn encode(&self) -> Vec<u8> {
        let mut buf = Vec::with_capacity(112);
        buf.extend_from_slice(&self.version.to_be_bytes());
        buf.extend_from_slice(&self.node_id);
        buf.extend_from_slice(&self.genesis_hash);
        buf.extend_from_slice(&self.chain_height.to_be_bytes());
        buf.extend_from_slice(&self.network_id.to_be_bytes());
        buf
    }

    pub fn decode(data: &[u8]) -> Option<Self> {
        if data.len() < 112 {
            return None;
        }
        let mut offset = 0;
        let version = u32::from_be_bytes(data[offset..offset + 4].try_into().ok()?);
        offset += 4;
        let mut node_id = [0u8; 32];
        node_id.copy_from_slice(&data[offset..offset + 32]);
        offset += 32;
        let mut genesis_hash = [0u8; 64];
        genesis_hash.copy_from_slice(&data[offset..offset + 64]);
        offset += 64;
        let chain_height = u64::from_be_bytes(data[offset..offset + 8].try_into().ok()?);
        offset += 8;
        let network_id = u32::from_be_bytes(data[offset..offset + 4].try_into().ok()?);
        Some(Self {
            version,
            node_id,
            genesis_hash,
            chain_height,
            network_id,
        })
    }
}

// =============================================================================
// Compact Block
// =============================================================================

/// A compact block header for P2P propagation (lightweight: no full tx data).
#[derive(Debug, Clone)]
pub struct CompactBlockMessage {
    pub block_hash: [u8; 64],
    pub parents: Vec<[u8; 64]>,
    pub zk_state_root: [u8; 32],
    pub zk_proof_hash: [u8; 32],
    pub timestamp: u64,
    pub nonce: u64,
    pub mix_digest: [u8; 64],
    pub short_tx_ids: Vec<u64>,
}

impl serde::Serialize for CompactBlockMessage {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut s = serializer.serialize_struct("CompactBlockMessage", 8)?;
        s.serialize_field("block_hash", &self.block_hash.as_slice())?;
        s.serialize_field(
            "parents",
            &self.parents.iter().map(|p| p.as_slice()).collect::<Vec<_>>(),
        )?;
        s.serialize_field("zk_state_root", &self.zk_state_root.as_slice())?;
        s.serialize_field("zk_proof_hash", &self.zk_proof_hash.as_slice())?;
        s.serialize_field("timestamp", &self.timestamp)?;
        s.serialize_field("nonce", &self.nonce)?;
        s.serialize_field("mix_digest", &self.mix_digest.as_slice())?;
        s.serialize_field("short_tx_ids", &self.short_tx_ids)?;
        s.end()
    }
}

impl<'de> serde::Deserialize<'de> for CompactBlockMessage {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // Helper struct uses Vec<u8> for byte arrays (Vec<u8> serde works by default).
        #[derive(serde::Deserialize)]
        struct Helper {
            block_hash: Vec<u8>,
            parents: Vec<Vec<u8>>,
            zk_state_root: Vec<u8>,
            zk_proof_hash: Vec<u8>,
            timestamp: u64,
            nonce: u64,
            mix_digest: Vec<u8>,
            short_tx_ids: Vec<u64>,
        }

        let h = Helper::deserialize(deserializer)?;

        let mut block_hash = [0u8; 64];
        if h.block_hash.len() >= 64 {
            block_hash.copy_from_slice(&h.block_hash[..64]);
        }
        let parents: Vec<[u8; 64]> = h
            .parents
            .into_iter()
            .filter_map(|p| {
                if p.len() >= 64 {
                    let mut arr = [0u8; 64];
                    arr.copy_from_slice(&p[..64]);
                    Some(arr)
                } else {
                    None
                }
            })
            .collect();
        let mut zk_state_root = [0u8; 32];
        if h.zk_state_root.len() >= 32 {
            zk_state_root.copy_from_slice(&h.zk_state_root[..32]);
        }
        let mut zk_proof_hash = [0u8; 32];
        if h.zk_proof_hash.len() >= 32 {
            zk_proof_hash.copy_from_slice(&h.zk_proof_hash[..32]);
        }
        let mut mix_digest = [0u8; 64];
        if h.mix_digest.len() >= 64 {
            mix_digest.copy_from_slice(&h.mix_digest[..64]);
        }

        Ok(CompactBlockMessage {
            block_hash,
            parents,
            zk_state_root,
            zk_proof_hash,
            timestamp: h.timestamp,
            nonce: h.nonce,
            mix_digest,
            short_tx_ids: h.short_tx_ids,
        })
    }
}

impl CompactBlockMessage {
    pub fn from_header(header: &L1BlockHeader) -> Self {
        Self {
            block_hash: [0u8; 64], // computed by the miner
            parents: header.parents.iter().map(|p| p.0).collect(),
            zk_state_root: header.zk_state_root.0,
            zk_proof_hash: header.zk_proof_hash.0,
            timestamp: header.timestamp,
            nonce: header.nonce,
            mix_digest: header.mix_digest.0,
            short_tx_ids: Vec::new(),
        }
    }
}

// =============================================================================
// Network Events
// =============================================================================

/// Events that the P2P layer emits to the blockchain node.
#[derive(Debug)]
pub enum NetworkEvent {
    /// A peer connected and completed handshake.
    PeerConnected {
        node_id: [u8; 32],
        chain_height: u64,
    },
    /// A peer disconnected.
    PeerDisconnected {
        node_id: [u8; 32],
    },
    /// A new compact block arrived.
    BlockReceived(CompactBlockMessage),
    /// A new transaction arrived.
    TransactionReceived(L2Transaction),
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_frame_roundtrip() {
        let payload = b"hello p2p".to_vec();
        let frame = Frame {
            payload_type: PayloadType::Handshake,
            payload,
        };

        let encoded = frame.encode();
        let decoded = Frame::decode(&encoded).unwrap();

        assert_eq!(decoded.payload_type, PayloadType::Handshake);
        assert_eq!(decoded.payload, b"hello p2p");
    }

    #[test]
    fn test_frame_rejects_bad_magic() {
        let bad_data = vec![0x00u8; 20];
        assert!(Frame::decode(&bad_data).is_none());
    }

    #[test]
    fn test_frame_rejects_truncated() {
        let payload = vec![0xAA, 0x41, 0x49, 0x51, 0x00, 0x01, 0x00, 0x00, 0x00, 0x05];
        // Only 10 bytes, missing 5-byte payload
        assert!(Frame::decode(&payload).is_none());
    }

    #[test]
    fn test_handshake_roundtrip() {
        let hs = HandshakePayload {
            version: 1,
            node_id: [0x11u8; 32],
            genesis_hash: [0x22u8; 64],
            chain_height: 1000,
            network_id: 42,
        };

        let encoded = hs.encode();
        let decoded = HandshakePayload::decode(&encoded).unwrap();

        assert_eq!(decoded.version, 1);
        assert_eq!(decoded.node_id, [0x11u8; 32]);
        assert_eq!(decoded.chain_height, 1000);
        assert_eq!(decoded.network_id, 42);
    }

    #[test]
    fn test_compact_block_from_header() {
        let header = L1BlockHeader::new(
            vec![[0x11u8; 64], [0x22u8; 64]],
            [0x33u8; 64],
            [0x44u8; 32],
            [0x55u8; 32],
            1770000000,
            42,
            [0x66u8; 64],
        );

        let cb = CompactBlockMessage::from_header(&header);
        assert_eq!(cb.parents.len(), 2);
        assert_eq!(cb.timestamp, 1770000000);
        assert_eq!(cb.nonce, 42);
    }
}
