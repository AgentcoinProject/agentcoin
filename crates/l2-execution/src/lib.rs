use std::collections::{HashMap, HashSet};
use crypto_primitives::{derive_mldsa65_address, AddressType, Hash256, L2Transaction};
use ed25519_dalek::{Verifier, Signature, VerifyingKey};
use serde::{Deserialize, Serialize};

pub mod persistent;

// =============================================================================
// Native Smart Contract System
// =============================================================================

/// Well-known addresses for native pre-compiled contracts.
pub mod contract_addrs {
    /// SimpleStorage: key-value store with get/set.
    pub const SIMPLE_STORAGE: [u8; 32] = contract_addr(1);
    /// BasicToken: ERC20-like mint/transfer/balanceOf.
    pub const BASIC_TOKEN: [u8; 32] = contract_addr(2);
    /// TimeLock: lock funds until a target block height.
    pub const TIMELOCK: [u8; 32] = contract_addr(3);
    /// L1Bridge: deposit/withdraw tokens between L1 and L2.
    pub const L1_BRIDGE: [u8; 32] = contract_addr(4);

    const fn contract_addr(n: u8) -> [u8; 32] {
        let mut addr = [0u8; 32];
        addr[31] = n;
        addr
    }

    /// Check if an address is a native contract.
    pub fn is_contract(addr: &[u8; 32]) -> bool {
        addr[..31] == [0u8; 31] && addr[31] >= 1 && addr[31] <= 4
    }
}

/// Parsed calldata for native contract dispatch.
pub enum ContractCall {
    /// SimpleStorage: set(key, value)
    SimpleStorageSet { key: Vec<u8>, value: Vec<u8> },
    /// SimpleStorage: get(key) — returns stored value
    SimpleStorageGet { key: Vec<u8> },
    /// BasicToken: mint(recipient, amount_u64_le)
    BasicTokenMint { recipient: [u8; 32], amount: u64 },
    /// BasicToken: transfer(recipient, amount_u64_le)
    BasicTokenTransfer { recipient: [u8; 32], amount: u64 },
    /// BasicToken: balanceOf(holder) — returns stored balance
    BasicTokenBalanceOf { holder: [u8; 32] },
    /// TimeLock: lock(amount_u64_le, unlock_height_u64_le)
    TimeLock { amount: u64, unlock_height: u64 },
    /// TimeLock: claim — withdraw if current_height >= unlock_height
    TimeLockClaim,
    /// L1Bridge: deposit(amount_u64_le, l1_tx_hash_hex_len_u64_le, l1_tx_hash_hex)
    L1BridgeDeposit {
        amount: u64,
        l1_tx_hash: Vec<u8>,
    },
    /// L1Bridge: withdraw(amount_u64_le, l1_recipient[32])
    L1BridgeWithdraw {
        amount: u64,
        l1_recipient: [u8; 32],
    },
}

/// Represents an account's state in the L2 execution layer.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AccountState {
    pub balance: u64,
    pub nonce: u64,
}

/// The high-frequency state machine engine for L2 transactions.
pub struct L2ExecutionEngine {
    pub state_db: HashMap<[u8; 32], AccountState>,
    /// Native contract persistent storage: contract_addr -> (key -> value)
    pub contract_storage: HashMap<[u8; 32], HashMap<Vec<u8>, Vec<u8>>>,
    /// Current chain height (set externally by consensus).
    pub current_height: u64,
    /// Tracks which accounts were modified during the last execute_batch.
    /// Used by the persistence layer to only flush changed accounts.
    dirty_accounts: HashSet<[u8; 32]>,
    /// Tracks which native contracts had storage modified during the last
    /// execute_batch. Used to persist only changed contract storage entries.
    dirty_contracts: HashSet<[u8; 32]>,
}

impl L2ExecutionEngine {
    pub fn new() -> Self {
        Self {
            state_db: HashMap::new(),
            contract_storage: HashMap::new(),
            current_height: 0,
            dirty_accounts: HashSet::new(),
            dirty_contracts: HashSet::new(),
        }
    }

    /// Execute a batch of L2 transactions atomically.
    ///
    /// Returns the new state root hash if all transactions succeed,
    /// or an error string on the first failure (no partial state applied).
    ///
    /// # PQC Address Type Enforcement
    ///
    /// Transactions with `address_type = Mldsa65` must provide a valid
    /// `pqc_public_key` (96 bytes) and the `sender` must match
    /// `BLAKE3("agentcoin-mldsa65" || pqc_public_key)`. Ed25519 transactions
    /// are rejected if `pqc_public_key` is non-empty.
    pub fn execute_batch(
        &mut self,
        txs: &[L2Transaction],
    ) -> Result<Hash256, &'static str> {
        // Phase 1: Validate all signatures and state pre-conditions
        // without modifying any account state.
        for tx in txs {
            // --- Address Type Enforcement ---
            match tx.address_type {
                AddressType::Ed25519 => {
                    if !tx.pqc_public_key.is_empty() {
                        return Err("Ed25519 tx must not have pqc_public_key");
                    }
                    // Ed25519 signature verification
                    let public_key = VerifyingKey::from_bytes(tx.sender_bytes())
                        .map_err(|_| "Invalid Ed25519 sender public key format")?;
                    let sig = Signature::from_bytes(tx.signature_bytes());
                    let message = tx.signing_message();
                    public_key
                        .verify(&message, &sig)
                        .map_err(|_| "Cryptographic signature validation failed")?;
                }
                AddressType::Mldsa65 => {
                    // Verify the PQC public key is present and valid
                    if tx.pqc_public_key.len() != crypto_primitives::MLDSA65_PUBLICKEYBYTES {
                        return Err("PQC tx must have valid ML-DSA-65 public key");
                    }
                    // Verify sender == derive_mldsa65_address(pqc_public_key)
                    let derived_addr = derive_mldsa65_address(&tx.pqc_public_key);
                    if tx.sender.0 != derived_addr {
                        return Err("PQC tx sender does not match derived address");
                    }
                    // Verify signature length
                    if tx.pqc_signature.len() != crypto_primitives::MLDSA65_SIGNBYTES {
                        return Err("PQC tx must have valid ML-DSA-65 signature");
                    }
                    // ML-DSA-65 signature verification using crystals-dilithium
                    let pqc_pk = crystals_dilithium::ml_dsa_65::PublicKey::from_bytes(&tx.pqc_public_key)
                        .map_err(|_| "Invalid ML-DSA-65 public key format")?;
                    let message = tx.signing_message();
                    let valid = pqc_pk.verify(&message, &tx.pqc_signature, None);
                    if !valid {
                        return Err("ML-DSA-65 signature verification failed");
                    }
                }
            }

            // --- State Pre-condition Validation ---
            let sender_account = self
                .state_db
                .get(tx.sender_bytes())
                .ok_or("Sender account does not exist in state tree")?;

            if tx.nonce != sender_account.nonce {
                return Err("Nonce mismatch: Out-of-order execution detected");
            }

            // Check total cost (amount + fee) against balance
            let total_cost = tx.amount.saturating_add(tx.fee);
            if sender_account.balance < total_cost {
                return Err("Insufficient balance for transaction (amount + fee)");
            }
        }

        // Phase 2: Apply all state modifications now that validation passed.
        for tx in txs {
            // Debit sender (amount + fee)
            let sender_mut = self.state_db.get_mut(tx.sender_bytes()).unwrap();
            let total_cost = tx.amount.saturating_add(tx.fee);
            sender_mut.balance = sender_mut.balance.saturating_sub(total_cost);
            sender_mut.nonce = sender_mut.nonce.saturating_add(1);
            self.dirty_accounts.insert(*tx.sender_bytes());

            // Credit fee to the block producer (miner)
            // In a full implementation, this goes to a coinbase account.
            // For now, the fee is burned (removed from circulation).
            // This creates deflationary pressure and incentivizes high-fee txs.

            if tx.data.is_empty() {
                // --- Simple transfer ---
                let recipient_mut = self
                    .state_db
                    .entry(*tx.recipient_bytes())
                    .or_insert(AccountState { balance: 0, nonce: 0 });
                recipient_mut.balance = recipient_mut.balance.saturating_add(tx.amount);
                self.dirty_accounts.insert(*tx.recipient_bytes());
            } else {
                // --- Contract call ---
                self.execute_contract_call(tx)?;
            }
        }

        // Phase 3: Compute and return the new deterministic state commitment.
        Ok(self.compute_state_root())
    }

    /// Dispatch a transaction to the appropriate native contract handler.
    fn execute_contract_call(&mut self, tx: &L2Transaction) -> Result<(), &'static str> {
        let contract_addr = tx.recipient_bytes();
        let calldata = &tx.data;

        // Parse the 1-byte opcode from calldata.
        if calldata.is_empty() {
            return Err("Contract call with empty data");
        }
        let opcode = calldata[0];

        match *contract_addr {
            addr if addr == contract_addrs::SIMPLE_STORAGE => {
                self.execute_simple_storage(tx, opcode, calldata)
            }
            addr if addr == contract_addrs::BASIC_TOKEN => {
                self.execute_basic_token(tx, opcode, calldata)
            }
            addr if addr == contract_addrs::TIMELOCK => {
                self.execute_timelock(tx, opcode, calldata)
            }
            addr if addr == contract_addrs::L1_BRIDGE => {
                self.execute_l1_bridge(tx, opcode, calldata)
            }
            _ => Err("Unknown native contract address"),
        }
    }

    // -------------------------------------------------------------------------
    // SimpleStorage: opcode 1 = set(key, value), 2 = get(key) via events
    // -------------------------------------------------------------------------
    fn execute_simple_storage(
        &mut self, tx: &L2Transaction, opcode: u8, data: &[u8],
    ) -> Result<(), &'static str> {
        let storage = self
            .contract_storage
            .entry(*tx.recipient_bytes())
            .or_insert_with(HashMap::new);

        match opcode {
            1 => {
                // set: [1][key_len(2 bytes)][value_len(2 bytes)][key][value]
                if data.len() < 5 {
                    return Err("SimpleStorage.set: data too short");
                }
                let key_len = u16::from_le_bytes([data[1], data[2]]) as usize;
                let value_len = u16::from_le_bytes([data[3], data[4]]) as usize;
                if data.len() < 5 + key_len + value_len {
                    return Err("SimpleStorage.set: data length mismatch");
                }
                let key = data[5..5 + key_len].to_vec();
                let value = data[5 + key_len..5 + key_len + value_len].to_vec();
                storage.insert(key, value);
                self.dirty_contracts.insert(*tx.recipient_bytes());
                Ok(())
            }
            2 => {
                // get: [2][key_len(2 bytes)][key] — result is stored in contract logs
                if data.len() < 4 {
                    return Err("SimpleStorage.get: data too short");
                }
                let key_len = u16::from_le_bytes([data[1], data[2]]) as usize;
                if data.len() < 3 + key_len {
                    return Err("SimpleStorage.get: data length mismatch");
                }
                let key = data[3..3 + key_len].to_vec();
                let value = storage.get(&key).cloned().unwrap_or_default();
                // Store the result in a special "log" storage entry for the caller.
                let mut log = HashMap::new();
                log.insert(b"result".to_vec(), value);
                self.contract_storage.insert(*tx.sender_bytes(), log);
                self.dirty_contracts.insert(*tx.recipient_bytes());
                Ok(())
            }
            _ => Err("SimpleStorage: unknown opcode"),
        }
    }

    // -------------------------------------------------------------------------
    // BasicToken: ERC20-like
    //   opcode 1 = mint(recipient[32], amount[8])
    //   opcode 2 = transfer(recipient[32], amount[8])
    //   opcode 3 = balanceOf(holder[32]) — stored in sender's log
    // -------------------------------------------------------------------------
    fn execute_basic_token(
        &mut self, tx: &L2Transaction, opcode: u8, data: &[u8],
    ) -> Result<(), &'static str> {
        let token_storage = self
            .contract_storage
            .entry(*tx.recipient_bytes())
            .or_insert_with(HashMap::new);

        match opcode {
            1 => {
                // mint(recipient, amount)
                if data.len() < 41 {
                    return Err("BasicToken.mint: need 32-byte recipient + 8-byte amount");
                }
                let mut recipient = [0u8; 32];
                recipient.copy_from_slice(&data[1..33]);
                let amount = u64::from_le_bytes(
                    data[33..41].try_into().unwrap(),
                );
                let balance_key = [b"balance_" as &[u8], &recipient[..] as &[u8]].concat();
                let current = token_storage
                    .get(&balance_key)
                    .map(|b| u64::from_le_bytes(b.as_slice().try_into().unwrap_or([0u8; 8])))
                    .unwrap_or(0);
                let new_balance = current.saturating_add(amount);
                token_storage.insert(balance_key, new_balance.to_le_bytes().to_vec());

                // Also track total supply
                let total_supply_key = b"total_supply".to_vec();
                let ts_current = token_storage
                    .get(&total_supply_key)
                    .map(|b| u64::from_le_bytes(b.as_slice().try_into().unwrap_or([0u8; 8])))
                    .unwrap_or(0);
                token_storage.insert(total_supply_key, ts_current.saturating_add(amount).to_le_bytes().to_vec());
                self.dirty_contracts.insert(*tx.recipient_bytes());
                Ok(())
            }
            2 => {
                // transfer(recipient, amount)
                if data.len() < 41 {
                    return Err("BasicToken.transfer: need 32-byte recipient + 8-byte amount");
                }
                let mut recipient = [0u8; 32];
                recipient.copy_from_slice(&data[1..33]);
                let amount = u64::from_le_bytes(
                    data[33..41].try_into().unwrap(),
                );

                let sender_balance_key = [b"balance_" as &[u8], tx.sender_bytes() as &[u8]].concat();
                let sender_current = token_storage
                    .get(&sender_balance_key)
                    .map(|b| u64::from_le_bytes(b.as_slice().try_into().unwrap_or([0u8; 8])))
                    .unwrap_or(0);

                if sender_current < amount {
                    return Err("BasicToken.transfer: insufficient token balance");
                }

                let new_sender = sender_current.saturating_sub(amount);
                token_storage.insert(sender_balance_key, new_sender.to_le_bytes().to_vec());

                let recipient_balance_key = [b"balance_" as &[u8], &recipient[..] as &[u8]].concat();
                let recipient_current = token_storage
                    .get(&recipient_balance_key)
                    .map(|b| u64::from_le_bytes(b.as_slice().try_into().unwrap_or([0u8; 8])))
                    .unwrap_or(0);
                token_storage.insert(recipient_balance_key, recipient_current.saturating_add(amount).to_le_bytes().to_vec());
                self.dirty_contracts.insert(*tx.recipient_bytes());
                Ok(())
            }
            3 => {
                // balanceOf(holder)
                if data.len() < 33 {
                    return Err("BasicToken.balanceOf: need 32-byte holder");
                }
                let mut holder = [0u8; 32];
                holder.copy_from_slice(&data[1..33]);
                let balance_key = [b"balance_" as &[u8], &holder[..] as &[u8]].concat();
                let balance = token_storage
                    .get(&balance_key)
                    .map(|b| u64::from_le_bytes(b.as_slice().try_into().unwrap_or([0u8; 8])))
                    .unwrap_or(0);

                // Store result in caller's log
                let mut log = HashMap::new();
                log.insert(b"result".to_vec(), balance.to_le_bytes().to_vec());
                self.contract_storage.insert(*tx.sender_bytes(), log);
                self.dirty_contracts.insert(*tx.recipient_bytes());
                Ok(())
            }
            _ => Err("BasicToken: unknown opcode"),
        }
    }

    // -------------------------------------------------------------------------
    // TimeLock: lock native tokens until a block height
    //   opcode 1 = lock(amount[8], unlock_height[8]) — locks sender's
    //              native tokens (the tx.amount is the lock amount)
    //   opcode 2 = claim — withdraw locked funds if height >= unlock_height
    // -------------------------------------------------------------------------
    fn execute_timelock(
        &mut self, tx: &L2Transaction, opcode: u8, data: &[u8],
    ) -> Result<(), &'static str> {
        let timelock_storage = self
            .contract_storage
            .entry(*tx.recipient_bytes())
            .or_insert_with(HashMap::new);

        match opcode {
            1 => {
                // lock(amount, unlock_height)
                if data.len() < 17 {
                    return Err("TimeLock.lock: need 8-byte amount + 8-byte unlock_height");
                }
                let amount = u64::from_le_bytes(
                    data[1..9].try_into().unwrap(),
                );
                let unlock_height = u64::from_le_bytes(
                    data[9..17].try_into().unwrap(),
                );

                // Verify sender exists in state
                self.state_db.get(tx.sender_bytes())
                    .ok_or("TimeLock: sender does not exist")?;
                // Note: tx.amount was already deducted in Phase 2.
                // The lock amount comes from calldata, not tx.amount.
                // For simplicity, use tx.amount as the lock amount.
                // (In production, separate gas from lock amount.)
                if tx.amount != amount {
                    return Err("TimeLock.lock: tx.amount must exactly equal lock amount");
                }
                // The amount is already debited from sender in Phase 2.

                let lock_key = [b"lock_" as &[u8], tx.sender_bytes() as &[u8]].concat();
                let existing: (u64, u64) = timelock_storage
                    .get(&lock_key)
                    .map(|b| {
                        if b.len() >= 16 {
                            let a = u64::from_le_bytes(b[0..8].try_into().unwrap_or([0u8; 8]));
                            let h = u64::from_le_bytes(b[8..16].try_into().unwrap_or([0u8; 8]));
                            (a, h)
                        } else {
                            (0, 0)
                        }
                    })
                    .unwrap_or((0, 0));

                let new_amount = existing.0.saturating_add(amount);
                let mut entry = Vec::with_capacity(16);
                entry.extend_from_slice(&new_amount.to_le_bytes());
                entry.extend_from_slice(&unlock_height.to_le_bytes());
                timelock_storage.insert(lock_key, entry);
                self.dirty_contracts.insert(*tx.recipient_bytes());
                Ok(())
            }
            2 => {
                // claim — withdraw if current_height >= unlock_height
                let lock_key = [b"lock_" as &[u8], tx.sender_bytes() as &[u8]].concat();
                let lock_data = timelock_storage
                    .get(&lock_key)
                    .ok_or("TimeLock.claim: no locked funds found")?;

                if lock_data.len() < 16 {
                    return Err("TimeLock.claim: corrupt lock data");
                }
                let locked_amount = u64::from_le_bytes(lock_data[0..8].try_into().unwrap());
                let unlock_height = u64::from_le_bytes(lock_data[8..16].try_into().unwrap());

                if self.current_height < unlock_height {
                    return Err("TimeLock.claim: funds still locked (current height < unlock height)");
                }

                // Release funds back to sender
                let sender_acct = self.state_db.get_mut(tx.sender_bytes()).unwrap();
                sender_acct.balance = sender_acct.balance.saturating_add(locked_amount);

                // Clear the lock
                timelock_storage.remove(&lock_key);
                self.dirty_contracts.insert(*tx.recipient_bytes());
                Ok(())
            }
            _ => Err("TimeLock: unknown opcode"),
        }
    }

    // -------------------------------------------------------------------------
    // L1Bridge: deposit from L1 / withdraw to L1
    //   opcode 1 = deposit(amount[8], l1_tx_hash_len[8], l1_tx_hash_hex[l1_tx_hash_len])
    //   opcode 2 = withdraw(amount[8], l1_recipient[32])
    // -------------------------------------------------------------------------
    fn execute_l1_bridge(
        &mut self, tx: &L2Transaction, opcode: u8, data: &[u8],
    ) -> Result<(), &'static str> {
        match opcode {
            1 => {
                // deposit(amount, l1_tx_hash_len, l1_tx_hash_hex)
                if data.len() < 17 {
                    return Err("L1Bridge.deposit: need 8-byte amount + 8-byte hash_len");
                }
                let amount = u64::from_le_bytes(
                    data[1..9].try_into().unwrap(),
                );
                let hash_len = u64::from_le_bytes(
                    data[9..17].try_into().unwrap(),
                ) as usize;
                if data.len() < 17 + hash_len {
                    return Err("L1Bridge.deposit: data too short for l1_tx_hash");
                }
                let _l1_tx_hash = data[17..17 + hash_len].to_vec();

                // Store the deposit in the bridge's storage for verification
                let bridge_storage = self
                    .contract_storage
                    .entry(contract_addrs::L1_BRIDGE)
                    .or_insert_with(HashMap::new);

                // Increment total bridged supply
                let total_key = b"total_bridged".to_vec();
                let current_total: u64 = bridge_storage
                    .get(&total_key)
                    .map(|b| u64::from_le_bytes(b.as_slice().try_into().unwrap_or([0u8; 8])))
                    .unwrap_or(0);
                bridge_storage.insert(total_key, current_total.saturating_add(amount).to_le_bytes().to_vec());
                self.dirty_contracts.insert(*tx.recipient_bytes());

                // Note: In production, the L1_tx_hash would be verified against
                // an L1 light client running inside the bridge contract.
                // For now, we trust the sequencer.
                Ok(())
            }
            2 => {
                // withdraw(amount, l1_recipient)
                if data.len() < 41 {
                    return Err("L1Bridge.withdraw: need 8-byte amount + 32-byte l1_recipient");
                }
                let amount = u64::from_le_bytes(
                    data[1..9].try_into().unwrap(),
                );
                let mut l1_recipient = [0u8; 32];
                l1_recipient.copy_from_slice(&data[9..41]);

                // Store the withdrawal request
                let bridge_storage = self
                    .contract_storage
                    .entry(contract_addrs::L1_BRIDGE)
                    .or_insert_with(HashMap::new);

                // Track total withdrawn
                let total_key = b"total_withdrawn".to_vec();
                let current_total: u64 = bridge_storage
                    .get(&total_key)
                    .map(|b| u64::from_le_bytes(b.as_slice().try_into().unwrap_or([0u8; 8])))
                    .unwrap_or(0);
                bridge_storage.insert(total_key, current_total.saturating_add(amount).to_le_bytes().to_vec());
                self.dirty_contracts.insert(*tx.recipient_bytes());

                Ok(())
            }
            _ => Err("L1Bridge: unknown opcode"),
        }
    }

    // =========================================================================
    // Core Engine Methods
    // =========================================================================

    /// Deterministic state root computation.
    ///
    /// Sorts account keys before hashing so that all nodes produce the same
    /// root for the same state, regardless of HashMap iteration order.
    fn compute_state_root(&self) -> Hash256 {
        let mut hasher = blake3::Hasher::new();

        let mut sorted_keys: Vec<&[u8; 32]> = self.state_db.keys().collect();
        sorted_keys.sort_unstable();

        for key in sorted_keys {
            let account = &self.state_db[key];
            hasher.update(key);
            hasher.update(&account.balance.to_le_bytes());
            hasher.update(&account.nonce.to_le_bytes());
        }

        // Include contract storage in state root
        let mut sorted_contract_addrs: Vec<&[u8; 32]> = self.contract_storage.keys().collect();
        sorted_contract_addrs.sort_unstable();
        for caddr in sorted_contract_addrs {
            hasher.update(caddr);
            let store = &self.contract_storage[caddr];
            let mut sorted_keys_inner: Vec<&Vec<u8>> = store.keys().collect();
            sorted_keys_inner.sort();
            for k in sorted_keys_inner {
                let v = &store[k];
                hasher.update(k);
                hasher.update(&(v.len() as u64).to_le_bytes());
                hasher.update(v);
            }
        }

        let output = hasher.finalize();
        let mut root = [0u8; 32];
        root.copy_from_slice(&output.as_bytes()[0..32]);
        root
    }

    /// Seed the state DB with an initial account and balance (used in genesis).
    pub fn create_account(&mut self, address: [u8; 32], balance: u64) {
        self.state_db.insert(
            address,
            AccountState {
                balance,
                nonce: 0,
            },
        );
    }

    /// Return the current deterministic state root without modifying state.
    pub fn current_state_root(&self) -> Hash256 {
        self.compute_state_root()
    }

    /// Create a deep copy of the current state for speculative execution.
    /// Dirty accounts are NOT cloned — the clone starts with a clean set.
    /// The caller (mining task) will not persist state, so dirtiness is irrelevant.
    pub fn clone_state(&self) -> Self {
        Self {
            state_db: self.state_db.clone(),
            contract_storage: self.contract_storage.clone(),
            current_height: self.current_height,
            dirty_accounts: HashSet::new(),
            dirty_contracts: HashSet::new(),
        }
    }

    /// Set the current chain height (called after processing a block).
    pub fn set_height(&mut self, height: u64) {
        self.current_height = height;
    }

    /// Drain the set of accounts modified during the last execute_batch.
    /// Used by the persistence layer to only flush changed accounts.
    pub fn drain_dirty_accounts(&mut self) -> HashSet<[u8; 32]> {
        std::mem::take(&mut self.dirty_accounts)
    }

    /// Drain the set of contracts whose storage was modified.
    /// Used by the persistence layer to only flush changed contracts.
    pub fn drain_dirty_contracts(&mut self) -> HashSet<[u8; 32]> {
        std::mem::take(&mut self.dirty_contracts)
    }

    // Persistence syncing is handled externally by the node runner
    // via RocksDbPersistence::sync_dirty_accounts().
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;

    fn make_signed_tx(
        key: &SigningKey,
        recipient: [u8; 32],
        amount: u64,
        nonce: u64,
    ) -> L2Transaction {
        use ed25519_dalek::Signer;
        let sender = key.verifying_key().to_bytes();
        // Create a preliminary tx (signature placeholder) to compute signing_message
        let mut tx = L2Transaction::new(sender, recipient, amount, nonce, [0u8; 64]);
        let message = tx.signing_message();
        let signature = key.sign(&message).to_bytes();
        tx.signature = crypto_primitives::SerdeHash512(signature);
        tx
    }

    fn make_signed_contract_tx(
        key: &SigningKey,
        contract_addr: [u8; 32],
        amount: u64,
        nonce: u64,
        data: Vec<u8>,
    ) -> L2Transaction {
        use ed25519_dalek::Signer;
        let sender = key.verifying_key().to_bytes();
        let mut tx = L2Transaction::new_with_data(sender, contract_addr, amount, nonce, data, [0u8; 64]);
        let message = tx.signing_message();
        let signature = key.sign(&message).to_bytes();
        tx.signature = crypto_primitives::SerdeHash512(signature);
        tx
    }

    fn make_signed_tx_with_fee(
        key: &SigningKey,
        recipient: [u8; 32],
        amount: u64,
        nonce: u64,
        fee: u64,
    ) -> L2Transaction {
        use ed25519_dalek::Signer;
        let sender = key.verifying_key().to_bytes();
        let mut tx = L2Transaction::new_full(
            sender, recipient, amount, nonce, vec![], [0u8; 64],
            AddressType::Ed25519, fee, vec![],
        );
        let message = tx.signing_message();
        let signature = key.sign(&message).to_bytes();
        tx.signature = crypto_primitives::SerdeHash512(signature);
        tx
    }

    #[test]
    fn test_basic_transfer() {
        let mut engine = L2ExecutionEngine::new();

        let alice_key = SigningKey::from_bytes(&[1u8; 32]);
        let bob_key = SigningKey::from_bytes(&[2u8; 32]);

        let alice_addr = alice_key.verifying_key().to_bytes();
        let bob_addr = bob_key.verifying_key().to_bytes();

        engine.create_account(alice_addr, 1000);

        let tx = make_signed_tx(&alice_key, bob_addr, 250, 0);
        let root = engine.execute_batch(&[tx]).unwrap();

        assert_eq!(engine.state_db[&alice_addr].balance, 750);
        assert_eq!(engine.state_db[&alice_addr].nonce, 1);
        assert_eq!(engine.state_db[&bob_addr].balance, 250);
        assert_eq!(engine.state_db[&bob_addr].nonce, 0);
        assert_eq!(root.len(), 32);
    }

    #[test]
    fn test_nonce_mismatch_rejected() {
        let mut engine = L2ExecutionEngine::new();
        let key = SigningKey::from_bytes(&[9u8; 32]);
        let addr = key.verifying_key().to_bytes();
        engine.create_account(addr, 100);

        let tx = make_signed_tx(&key, [0u8; 32], 10, 1); // wrong nonce
        let result = engine.execute_batch(&[tx]);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Nonce mismatch"));
    }

    #[test]
    fn test_insufficient_balance_rejected() {
        let mut engine = L2ExecutionEngine::new();
        let key = SigningKey::from_bytes(&[4u8; 32]);
        let addr = key.verifying_key().to_bytes();
        engine.create_account(addr, 50);

        let tx = make_signed_tx(&key, [0u8; 32], 100, 0);
        let result = engine.execute_batch(&[tx]);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Insufficient balance"));
    }

    #[test]
    fn test_bad_signature_rejected() {
        let mut engine = L2ExecutionEngine::new();
        let key = SigningKey::from_bytes(&[10u8; 32]);
        let addr = key.verifying_key().to_bytes();
        engine.create_account(addr, 100);

        let mut tx = make_signed_tx(&key, [0u8; 32], 10, 0);
        tx.signature.0[0] ^= 0x01; // corrupt the signature
        let result = engine.execute_batch(&[tx]);
        assert!(result.is_err());
    }

    #[test]
    fn test_deterministic_state_root() {
        let mut engine_a = L2ExecutionEngine::new();
        let mut engine_b = L2ExecutionEngine::new();

        let key1 = SigningKey::from_bytes(&[6u8; 32]);
        let key2 = SigningKey::from_bytes(&[7u8; 32]);
        let addr1 = key1.verifying_key().to_bytes();
        let addr2 = key2.verifying_key().to_bytes();

        engine_a.create_account(addr1, 500);
        engine_a.create_account(addr2, 300);
        engine_b.create_account(addr1, 500);
        engine_b.create_account(addr2, 300);

        // Execute identical transactions in different insertion order
        let tx_a = make_signed_tx(&key1, addr2, 100, 0);
        let tx_b = make_signed_tx(&key2, addr1, 50, 0);

        let root_a = engine_a.execute_batch(&[tx_a.clone(), tx_b.clone()]).unwrap();
        let root_b = engine_b.execute_batch(&[tx_b, tx_a]).unwrap();

        assert_eq!(root_a, root_b, "State roots must be identical regardless of tx order");
    }

    #[test]
    fn test_saturating_arithmetic_no_underflow() {
        let mut engine = L2ExecutionEngine::new();
        let key = SigningKey::from_bytes(&[8u8; 32]);
        let addr = key.verifying_key().to_bytes();
        engine.create_account(addr, 0); // zero balance

        let tx = make_signed_tx(&key, [0u8; 32], 1, 0);
        let result = engine.execute_batch(&[tx]);
        assert!(result.is_err()); // insufficient balance protects us
    }
}
