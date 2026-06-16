use crate::{
    listener::read_frame, peer_registry::PeerInfo, Frame, HandshakePayload, NetworkEvent,
    PayloadType, PeerRegistry,
};
use std::time::Instant;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio::sync::mpsc;

/// Connect to a bootnode, perform the handshake, and start relaying frames.
///
/// Returns when the connection is established or fails. The caller should
/// spawn this as a background task.
pub async fn connect_to_bootnode(
    bootnode_addr: String,
    _our_p2p_addr: String,
    our_node_id: [u8; 32],
    our_genesis_hash: [u8; 64],
    our_chain_height: u64,
    our_network_id: u32,
    peer_registry: PeerRegistry,
    event_tx: mpsc::Sender<NetworkEvent>,
) {
    log::info!("Connecting to bootnode at {}...", bootnode_addr);

    let stream = match TcpStream::connect(&bootnode_addr).await {
        Ok(s) => s,
        Err(e) => {
            log::error!(
                "Failed to connect to bootnode {}: {}",
                bootnode_addr,
                e
            );
            return;
        }
    };

    log::info!("Connected to bootnode {}", bootnode_addr);

    let mut stream = stream;

    // ---- Step 1: Send our handshake ----
    let handshake = HandshakePayload {
        version: 1,
        node_id: our_node_id,
        genesis_hash: our_genesis_hash,
        chain_height: our_chain_height,
        network_id: our_network_id,
    };
    let handshake_frame = Frame {
        payload_type: PayloadType::Handshake,
        payload: handshake.encode(),
    };
    if let Err(e) = send_frame_internal(&mut stream, &handshake_frame).await {
        log::error!("Failed to send handshake: {}", e);
        return;
    }

    // ---- Step 2: Receive the bootnode's handshake response ----
    let response_frame = match read_frame(&mut stream).await {
        Ok(f) => f,
        Err(e) => {
            log::error!("Failed to read handshake response: {}", e);
            return;
        }
    };

    if response_frame.payload_type != PayloadType::Handshake {
        log::error!(
            "Expected handshake response, got {:?}",
            response_frame.payload_type
        );
        return;
    }

    let remote_hs = match HandshakePayload::decode(&response_frame.payload) {
        Some(h) => h,
        None => {
            log::error!("Failed to decode bootnode handshake");
            return;
        }
    };

    // Validate genesis hash and network ID.
    if remote_hs.genesis_hash != our_genesis_hash {
        log::error!(
            "Bootnode genesis hash mismatch — different chain! Expected {:?}, got {:?}",
            &our_genesis_hash[..4],
            &remote_hs.genesis_hash[..4]
        );
        return;
    }

    if remote_hs.network_id != our_network_id {
        log::error!(
            "Bootnode network ID mismatch: expected {}, got {}",
            our_network_id,
            remote_hs.network_id
        );
        return;
    }

    // Register the bootnode as a peer.
    let bootnode_info = PeerInfo {
        node_id: remote_hs.node_id,
        address: bootnode_addr.clone(),
        chain_height: remote_hs.chain_height,
        is_bootnode: true,
        connected_at: Instant::now(),
    };
    peer_registry.register(bootnode_info).await;

    let _ = event_tx
        .send(NetworkEvent::PeerConnected {
            node_id: remote_hs.node_id,
            chain_height: remote_hs.chain_height,
        })
        .await;

    log::info!(
        "Handshake with bootnode complete — {:?} peers",
        peer_registry.len().await
    );

    // ---- Step 3: Read incoming frames in a loop ----
    loop {
        let frame = match read_frame(&mut stream).await {
            Ok(f) => f,
            Err(e) => {
                log::info!("Bootnode connection lost: {}", e);
                let _ = event_tx
                    .send(NetworkEvent::PeerDisconnected {
                        node_id: remote_hs.node_id,
                    })
                    .await;
                peer_registry.unregister(&remote_hs.node_id).await;
                return;
            }
        };

        match frame.payload_type {
            PayloadType::Transaction => {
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
                // Re-handshake is informational
            }
            PayloadType::DagSyncRequest => {
                log::debug!("DAG sync request from bootnode");
            }
        }
    }
}

/// Send a frame over a TCP stream.
///
/// Encodes the frame and writes it to the stream. Used both by the
/// listener (for sending handshake responses) and the connector
/// (for sending the initial handshake).
pub(crate) async fn send_frame_internal(
    stream: &mut TcpStream,
    frame: &Frame,
) -> Result<(), String> {
    let encoded = frame.encode();
    stream
        .write_all(&encoded)
        .await
        .map_err(|e| format!("Failed to send frame: {}", e))
}
