// Copyright 2019 Conflux Foundation. All rights reserved.
// Conflux is free software and distributed under GNU General Public License.
// See http://www.gnu.org/licenses/

use crate::sync::{
    message::{Context, Handleable},
    Error,
};
use cfx_parameters::block::MAX_BLOCK_SIZE_IN_BYTES;
use primitives::block::CompactBlock;
use rlp::{Decodable, DecoderError, Encodable, Rlp, RlpStream};

#[derive(Debug, PartialEq)]
pub struct NewCompactBlock {
    pub compact_block: CompactBlock,
}

impl Encodable for NewCompactBlock {
    fn rlp_append(&self, s: &mut RlpStream) {
        s.append_internal(&self.compact_block);
    }
}

impl Decodable for NewCompactBlock {
    fn decode(d: &Rlp) -> Result<Self, DecoderError> {
        let compact_block = d.as_val()?;
        Ok(NewCompactBlock { compact_block })
    }
}

impl Handleable for NewCompactBlock {
    fn handle(self, ctx: &Context) -> Result<(), Error> {
        if ctx.manager.is_block_queue_full() {
            warn!("recover_public_queue is full, discard NewCompactBlock");
            return Ok(());
        }

        let mut cmpct = self.compact_block;
        let hash = cmpct.hash();

        // ── Validate compact block structure ──────────────────────────
        // 1. Transaction count must be non-zero and within reasonable bounds.
        let tx_count = cmpct.reconstructed_txns.len();
        if tx_count > MAX_BLOCK_SIZE_IN_BYTES / 50 {
            // More transactions than could possibly fit in a block
            // (assuming ~50 bytes minimum per tx)
            return Err(Error::InvalidCompactBlock(format!(
                "compact block {:?}: tx_count={} exceeds max possible",
                hash, tx_count
            )));
        }
        // 2. Block hash must not be the null hash (uninitialized).
        if hash.is_zero() {
            return Err(Error::InvalidCompactBlock(format!(
                "compact block has zero hash"
            )));
        }
        // 3. Short IDs count must match tx count.
        let short_id_bytes = cmpct.tx_short_ids.len();
        let short_id_count = short_id_bytes / CompactBlock::SHORT_ID_SIZE_IN_BYTES;
        if short_id_count > tx_count {
            return Err(Error::InvalidCompactBlock(format!(
                "compact block {:?}: short_id_count={} > tx_count={}",
                hash, short_id_count, tx_count
            )));
        }
        // 4. Short IDs bytes must be a multiple of SHORT_ID_SIZE_IN_BYTES
        if short_id_bytes % CompactBlock::SHORT_ID_SIZE_IN_BYTES != 0 {
            return Err(Error::InvalidCompactBlock(format!(
                "compact block {:?}: short_ids byte length {} is not a multiple of {}",
                hash, short_id_bytes, CompactBlock::SHORT_ID_SIZE_IN_BYTES
            )));
        }

        if ctx.manager.graph.contains_block(&hash) {
            debug!(
                "Get cmpct block, but full block already received, hash={}",
                hash
            );
            return Ok(());
        }

        let header = match ctx.manager.graph.block_header_by_hash(&hash) {
            Some(header) => header,
            None => {
                debug!(
                    "Get cmpct block, but header not received, hash={}, request header",
                    hash
                );
                ctx.manager.request_block_headers(
                    ctx.io,
                    Some(ctx.node_id.clone()),
                    vec![hash],
                    true, /* ignore_db */
                );
                return Ok(());
            }
        };

        if ctx.manager.graph.data_man.contains_compact_block(&hash) {
            debug!("Cmpct block already received, hash={}", hash);
            return Ok(());
        }

        debug!("Cmpct block Processing, hash={:?}", hash);

        let missing = ctx.manager
            .graph
            .data_man
            .find_missing_tx_indices_encoded(&mut cmpct);

        if !missing.is_empty() {
            debug!("Request {} missing tx in {}", missing.len(), hash);
            ctx.manager.graph.data_man.insert_compact_block(cmpct);
            ctx.manager.request_manager.request_blocktxn(
                ctx.io,
                ctx.node_id.clone(),
                hash,
                missing,
                None,
            );
        } else {
            // Reconstruct the block from the compact representation.
            // If any transactions are missing (None), return an error.
            let txns: Vec<_> = cmpct
                .reconstructed_txns
                .into_iter()
                .map(|tx_opt| {
                    tx_opt.ok_or_else(|| {
                        Error::InvalidCompactBlock(format!(
                            "compact block {:?}: missing transaction in reconstructed_txns",
                            hash
                        ))
                    })
                })
                .collect::<Result<Vec<_>, _>>()?;
            let block = primitives::Block::new(header, txns);

            debug!(
                "new block received via compact: block_header={:?}, tx_count={}, block_size={}",
                block.block_header,
                block.transactions.len(),
                block.size(),
            );

            let insert_result = ctx.manager.graph.insert_block(
                block,
                true,  /* need_to_verify */
                true,  /* persistent */
                false, /* recover_from_db */
            );

            let mut to_relay = Vec::new();
            if insert_result.should_relay() {
                to_relay.push(hash);
            }

            ctx.manager.blocks_received(
                ctx.io,
                [hash].iter().cloned().collect(),
                std::collections::HashSet::new(),
                true,
                Some(ctx.node_id.clone()),
                None, /* delay */
                None, /* preferred_node_type_for_block_request */
            );

            ctx.manager.relay_blocks(ctx.io, to_relay)?;
        }

        Ok(())
    }
}
