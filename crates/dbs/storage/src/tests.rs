// Copyright 2020 Conflux Foundation. All rights reserved.
// Conflux is free software and distributed under GNU General Public License.
// See http://www.gnu.org/licenses/

//! Minimal stubs for types used in MptMerger API and SimpleMpt.
//!
//! DumpedMptKvIterator is a simple key-value iterator used by both
//! mpt_merger.rs (production) and simple_mpt.rs (production).
//!
//! FakeSnapshotMptDb is a minimal in-memory implementation of
//! SnapshotMptTraitRw, aliased as SimpleMpt for use in verification
//! and proof computation.

use std::collections::HashMap;

use crate::{
    impls::{
        errors::*,
        merkle_patricia_trie::{
            CompressedPathRaw, CompressedPathTrait, KVInserter, MptKeyValue,
        },
        storage_db::snapshot_mpt::mpt_node_path_to_db_key,
    },
    storage_db::{
        SnapshotMptIteraterTrait, SnapshotMptNode, SnapshotMptTraitRw,
        SnapshotMptTraitRead, SnapshotMptTraitReadAndIterate,
    },
};
use primitives::MerkleHash;
use rlp::*;

/// Iterator over a dumped MPT key-value store.
/// Iterates through the key-value pairs and pushes them to an inserter.
pub struct DumpedMptKvIterator {
    pub kv: Vec<MptKeyValue>,
}

impl DumpedMptKvIterator {
    pub fn iterate(
        &self, inserter: &mut impl KVInserter<MptKeyValue>,
    ) -> Result<()> {
        for (key, value) in &self.kv {
            inserter.push((key.clone(), value.clone()))?;
        }
        Ok(())
    }
}

/// A minimal in-memory snapshot MPT database used as SimpleMpt.
///
/// Stores nodes in a HashMap keyed by the db key (mpt_node_path_to_db_key).
/// This is a lightweight implementation that supports all operations
/// needed for verification: node insertion, retrieval, deletion, and
/// merkle root tracking.
#[derive(Default)]
pub struct FakeSnapshotMptDb {
    nodes: HashMap<Vec<u8>, Vec<u8>>,
    merkle_root: MerkleHash,
}

impl FakeSnapshotMptDb {
    pub fn new_discard_write() -> Self {
        Self::default()
    }
}

impl SnapshotMptTraitRead for FakeSnapshotMptDb {
    fn get_merkle_root(&self) -> MerkleHash {
        self.merkle_root
    }

    fn load_node(
        &mut self, path: &dyn CompressedPathTrait,
    ) -> Result<Option<SnapshotMptNode>> {
        let key = mpt_node_path_to_db_key(path);
        match self.nodes.get(&key) {
            Some(rlp_bytes) => {
                let node =
                    SnapshotMptNode::load_rlp_and_check(rlp_bytes, path)?;
                Ok(Some(node))
            }
            None => Ok(None),
        }
    }
}

impl SnapshotMptTraitReadAndIterate for FakeSnapshotMptDb {
    fn iterate_subtree_trie_nodes_without_root(
        &mut self, _path: &dyn CompressedPathTrait,
    ) -> Result<Box<dyn SnapshotMptIteraterTrait + '_>> {
        // Return empty iterator for the in-memory fake
        let empty: Vec<
            std::result::Result<(CompressedPathRaw, SnapshotMptNode), Error>,
        > = vec![];
        Ok(Box::new(fallible_iterator::convert(empty.into_iter())))
    }
}

impl SnapshotMptTraitRw for FakeSnapshotMptDb {
    fn delete_node(&mut self, path: &dyn CompressedPathTrait) -> Result<()> {
        let key = mpt_node_path_to_db_key(path);
        self.nodes.remove(&key);
        Ok(())
    }

    fn write_node(
        &mut self, path: &dyn CompressedPathTrait,
        trie_node: &SnapshotMptNode,
    ) -> Result<()> {
        let key = mpt_node_path_to_db_key(path);
        self.nodes
            .insert(key, trie_node.rlp_bytes().to_vec());
        self.merkle_root = *trie_node.get_merkle();
        Ok(())
    }
}
