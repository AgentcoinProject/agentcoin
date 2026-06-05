use crate::{
    connector::send_frame_internal, peer_registry::PeerInfo, Frame, HandshakePayload,
    NetworkEvent, PayloadType, PeerRegistry, MAGIC_BYTES,
};
use std::time::Instant;
use tokio::io::AsyncReadExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

/// Start a P2P TCP listener that accepts incoming peer connections.
///
/// For each connection:
/// 1. Reads and validates the handshake frame
/// 2. Verifies genesis_hash and network_id match
/// 3. Registers the peer in the registry
/// 4. Sends back our own handshake
/// 5. Relays incoming frames as NetworkEvents on the provided channel
///
/// Spawn this as a background task.
pub async fn start_listener(
    listen_addr: String,
    our_node_id: [u8; 32],
    our_genesis_hash: [u8; 64],
    our_chain_height: u64,
    our_network_id: u32,
    peer_registry: PeerRegistry,
    event_tx: mpsc::Sender<NetworkEvent>,
) {
    let listener = match TcpListener::bind(&listen_addr).await {
        Ok(l) => l,
        Err(e) => {
            log::error!("P2P listener failed to bind to {}: {}", listen_addr, e);
            return;
        }
    };

    log::info!("P2P listener started on {}", listen_addr);

    loop {
        let (stream, peer_addr) = match listener.accept().await {
            Ok(conn) => conn,
            Err(e) => {
                log::warn!("P2P accept error: {}", e);
                continue;
            }
        };

        log::info!("Incoming connection from {}", peer_addr);

        let our_node_id_clone = our_node_id;
        let our_genesis_hash_clone = our_genesis_hash;
        let our_chain_height_clone = our_chain_height;
        let our_network_id_clone = our_network_id;
        let registry_clone = peer_registry.clone();
        let event_tx_clone = event_tx.clone();

        tokio::spawn(async move {
            if let Err(e) = handle_incoming_connection(
                stream,
                peer_addr.to_string(),
                our_node_id_clone,
                our_genesis_hash_clone,
                our_chain_height_clone,
                our_network_id_clone,
                &registry_clone,
                &event_tx_clone,
            )
            .await
            {
                log::debug!("Peer {} disconnected: {}", peer_addr, e);
            }
        });
    }
}

/// Handle a single incoming connection: handshake + frame relay.
async fn handle_incoming_connection(
    mut stream: TcpStream,
    peer_addr: String,
    our_node_id: [u8; 32],
    our_genesis_hash: [u8; 64],
    our_chain_height: u64,
    our_network_id: u32,
    peer_registry: &PeerRegistry,
    event_tx: &mpsc::Sender<NetworkEvent>,
) -> Result<(), String> {
    // ---- Step 1: Read and validate the peer's handshake ----
    let (peer_node_id, peer_height) =
        receive_and_validate_handshake(&mut stream, our_genesis_hash, our_network_id).await?;
    let peer_node_id_clone = peer_node_id;

    // ---- Step 2: Send our own handshake ----
    let our_handshake = HandshakePayload {
        version: 1,
        node_id: our_node_id,
        genesis_hash: our_genesis_hash,
        chain_height: our_chain_height,
        network_id: our_network_id,
    };
    let handshake_frame = Frame {
        payload_type: PayloadType::Handshake,
        payload: our_handshake.encode(),
    };
    send_frame_internal(&mut stream, &handshake_frame).await?;

    // ---- Step 3: Register the peer ----
    let peer_info = PeerInfo {
        node_id: peer_node_id,
        address: peer_addr.clone(),
        chain_height: peer_height,
        is_bootnode: false,
        connected_at: Instant::now(),
    };
    peer_registry.register(peer_info).await;

    // Notify the node that a peer connected.
    let _ = event_tx
        .send(NetworkEvent::PeerConnected {
            node_id: peer_node_id_clone,
            chain_height: peer_height,
        })
        .await;

    log::info!(
        "Handshake complete with peer {:?} (height: {})",
        &peer_node_id_clone[..4],
        peer_height
    );

    // ---- Step 4: Read incoming frames in a loop ----
    loop {
        let frame = read_frame(&mut stream).await?;
        match frame.payload_type {
            PayloadType::Transaction => {
                // Deserialize and relay as NetworkEvent
                if let Ok(tx) =
                    bincode::deserialize::<crypto_primitives::L2Transaction>(&frame.payload)
                {
                    let _ = event_tx
                        .send(NetworkEvent::TransactionReceived(tx))
                        .await;
                }
            }
            PayloadType::CompactBlock => {
                if let Ok(block) =
                    bincode::deserialize::<crate::CompactBlockMessage>(&frame.payload)
                {
                    let _ = event_tx
                        .send(NetworkEvent::BlockReceived(block))
                        .await;
                }
            }
            PayloadType::Handshake => {
                // Re-handshake is ignored (already connected)
            }
            PayloadType::DagSyncRequest => {
                // DAG sync requests handled separately
                log::debug!("Received DAG sync request from peer");
            }
        }
    }
}

/// Read a handshake from the peer, validate genesis and network ID.
/// Returns (peer_node_id, peer_chain_height) on success.
async fn receive_and_validate_handshake(
    stream: &mut TcpStream,
    expected_genesis_hash: [u8; 64],
    expected_network_id: u32,
) -> Result<([u8; 32], u64), String> {
    let frame = read_frame(stream).await?;

    if frame.payload_type != PayloadType::Handshake {
        return Err(format!(
            "Expected handshake, got {:?}",
            frame.payload_type
        ));
    }

    let handshake = HandshakePayload::decode(&frame.payload)
        .ok_or_else(|| "Failed to decode handshake payload".to_string())?;

    // Validate genesis hash — must match exactly.
    if handshake.genesis_hash != expected_genesis_hash {
        return Err(format!(
            "Genesis hash mismatch: peer follows different chain"
        ));
    }

    // Validate network ID — prevents cross-network connections.
    if handshake.network_id != expected_network_id {
        return Err(format!(
            "Network ID mismatch: expected {}, got {}",
            expected_network_id, handshake.network_id
        ));
    }

    Ok((handshake.node_id, handshake.chain_height))
}

/// Read one complete frame from a TCP stream.
///
/// 1. Reads exactly 10 bytes for the frame header
/// 2. Validates magic bytes
/// 3. Reads the payload based on payload length
pub(crate) async fn read_frame(stream: &mut TcpStream) -> Result<Frame, String> {
    // Read the 10-byte header
    let mut header_buf = [0u8; 10];
    stream
        .read_exact(&mut header_buf)
        .await
        .map_err(|e| format!("Failed to read frame header: {}", e))?;

    // Decode header to get payload length
    let payload_type_raw = u16::from_be_bytes([header_buf[4], header_buf[5]]);
    let payload_type =
        PayloadType::from_u16(payload_type_raw).ok_or_else(|| "Unknown payload type".to_string())?;
    let payload_len =
        u32::from_be_bytes([header_buf[6], header_buf[7], header_buf[8], header_buf[9]]) as usize;

    // Validate magic bytes
    if header_buf[0..4] != MAGIC_BYTES {
        return Err("Invalid magic bytes — not an AgentCoin peer".to_string());
    }

    // Read the payload
    let mut payload = vec![0u8; payload_len];
    if payload_len > 0 {
        stream
            .read_exact(&mut payload)
            .await
            .map_err(|e| format!("Failed to read frame payload: {}", e))?;
    }

    Ok(Frame {
        payload_type,
        payload,
    })
}
