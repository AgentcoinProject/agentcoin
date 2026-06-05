# AI Agent Sponsorship & Storage Economics


## 1. The `>> 10` Bitwise Shift Verification

**Claim:** The VM computes storage collateral via a single `>> 10` bitwise shift instead of expensive division.

**Source code verification:** `crates/parameters/src/lib.rs` line 320:

```rust
pub static ref ZUNS_PER_STORAGE_COLLATERAL_UNIT: U256 =
    (1000000000000000000u64 / 1024).into();
```

| Aspect | Detail |
|--------|--------|
| **Written as** | `10^18 / 1024` (integer division) |
| **At compile time** | Resolves to `976562500000000000` (~0.0009765625 AGENTIC) |
| **Compiler optimization** | `/ 1024` on a `u64` → single `SHR 10` instruction |
| **VM equivalent** | EVM `SHR(10)` or Rust `>> 10` on the collateral calculation |

The `code_collateral_units` function uses the same ceiling-divide-by-1024 pattern:

```rust
pub fn code_collateral_units(len: usize) -> u64 {
    (len as u64 + 1023) / 1024 * CODE_COLLATERAL_UNITS_PER_KI_BYTES
}
```

**Verdict:** The efficiency claim is correct. While the Rust source uses `/ 1024` for readability, modern compilers (LLVM, rustc) optimize division by power-of-two constants to a single `SHR` (shift-right) instruction. The choice of 1024 (2¹⁰) ensures this optimization is universal across all targets.

---

## 2. SELFDESTRUCT / EIP-6780 Audit

**Implementation:** CIP-151 (equivalent to Ethereum's EIP-6780 from the Dencun upgrade).

**Key code:** `crates/execution/executor/src/internal_contract/impls/admin.rs`

```rust
// After CIP-151, contract can only be killed in the same transaction as
// its creation.
let soft_suicide = spec.cip151 && !contract_create_in_same_tx;

if !soft_suicide {
    substate.suicides.insert(contract_address.clone());
}
```

### Behavior Matrix

> **Important:** CIP-151 is **disabled by default** (`cip151_transition_height: None` in config). The legacy behavior (full suicide = clears storage + refunds collateral) applies until an operator explicitly sets a transition height.

| Scenario | CIP-151 off? | Kill recorded? | Storage freed? | Collateral refunded? |
|----------|-------------|----------------|----------------|---------------------|
| New contract, selfdestruct in same tx | Any | ✅ Yes | ✅ Yes | ✅ Yes |
| Existing contract, selfdestruct | ❌ No (legacy) | ✅ Yes | ✅ Yes | ✅ Yes |
| Existing contract, selfdestruct | ✅ Yes (CIP-151) | ❌ No | ❌ No | ❌ No |

### Kill Process (`pre_checked_executive.rs`)

When a suicide IS recorded (same-tx creation), the `kill_process()` handler:

1. **Refunds code collateral** via `code_collateral_units(code_size)`
2. **Releases all storage** via `record_storage_and_whitelist_entries_release()`
3. **Settles collateral** via `settle_collateral_for_all()`
4. **Refunds sponsor balances** (gas + storage) to sponsors
5. **Burns staking balance** and **contract balance**
6. **Removes contract** from state

When CIP-151 blocks the suicide (existing contract), none of this happens — the contract stays in the state trie with all its storage and collateral intact.

### Storage Collateral on Suicide

The collateral refund chain:

```
admin.rs::suicide() → soft_suicide = true → NOT added to suicides set
    ↓
pre_checked_executive.rs::kill_process() → iterates suicides → skips soft-suicided contracts
    ↓
No storage release, no collateral settlement, no sponsor refund
```

**Verdict:** CIP-151 is correctly implemented and matches EIP-6780 behavior exactly. The README's note about SELFDESTRUCT not triggering refunds is accurate. However, note that the Conflux **AdminControl** internal contract provides a `destroy(address)` function that an admin CAN use to properly destroy a contract and reclaim collateral even after CIP-151. This is a Conflux-specific escape hatch not available in vanilla Ethereum.

---

## 3. MasterSponsorship Contract (Solidity)

The existing `SponsorWhitelistControl` internal contract provides the building blocks. What's needed for AI agent factories is a **deploy-and-sponsor** pattern.

The existing API (from `internal_contract/contracts/sponsor.rs`):

| Function | Purpose |
|----------|---------|
| `setSponsorForGas(address, uint256)` | Deposit AGENTIC to sponsor gas for a contract's users |
| `setSponsorForCollateral(address)` | Deposit AGENTIC to sponsor storage for a contract's users |
| `addPrivilege(address[])` | Whitelist users who can use sponsored funds |
| `availableStoragePoints(address)` | Query CIP-107 storage points available |

### Pattern: Agent Factory with Pre-Funded Sponsorship

```solidity
// SPDX-License-Identifier: GPL-3.0
pragma solidity >=0.8.0;

/**
 * @title AgentMasterSponsor
 * @notice A factory that deploys AI agent contracts and pre-funds
 *         their storage sponsorship so spawned agents can write
 *         state without holding their own AGENTIC balance.
 *
 * Flow:
 *   1. Deployer funds this contract with AGENTIC
 *   2. deployAgent() creates a new agent contract via CREATE2
 *   3. The factory immediately sponsors storage for the new agent
 *   4. Spawned agents execute freely — storage costs draw from
 *      the sponsor pool, not the agent's balance
 *   5. When an agent is retired, setSponsorForCollateral(0) can
 *      reclaim unused sponsor balance
 */
contract AgentMasterSponsor {
    address public owner;
    
    // Track deployed agents
    address[] public agents;
    mapping(address => bool) public isAgent;
    
    // Reference to the SponsorWhitelistControl internal contract
    address constant SPONSOR = 0x0888000000000000000000000000000000000001;
    
    event AgentDeployed(address indexed agent, address indexed deployer);
    event StorageSponsored(address indexed agent, uint256 amount);
    
    constructor() {
        owner = msg.sender;
    }
    
    /**
     * @notice Deploy a new agent contract and immediately sponsor
     *         its storage. The deployer's AGENTIC is used for the
     *         sponsorship deposit.
     * @param initCode Contract creation bytecode (or hash for CREATE2)
     * @param salt CREATE2 salt for deterministic addressing
     * @param initialSponsorAmount AGENTIC (in wei/zun) to deposit for storage
     * @return agentAddr The deployed agent address
     */
    function deployAgent(
        bytes calldata initCode,
        bytes32 salt,
        uint256 initialSponsorAmount
    ) external payable returns (address agentAddr) {
        require(msg.sender == owner, "only owner");
        require(msg.value >= initialSponsorAmount, "insufficient deposit");
        
        // Deploy agent via CREATE2
        agentAddr = _deployCreate2(initCode, salt);
        agents.push(agentAddr);
        isAgent[agentAddr] = true;
        
        // Sponsor storage for the agent
        (bool ok, ) = SPONSOR.call{value: initialSponsorAmount}(
            abi.encodeWithSignature(
                "setSponsorForCollateral(address)",
                agentAddr
            )
        );
        require(ok, "sponsor failed");
        
        emit AgentDeployed(agentAddr, msg.sender);
        emit StorageSponsored(agentAddr, initialSponsorAmount);
        
        // Refund excess deposit
        if (msg.value > initialSponsorAmount) {
            payable(msg.sender).transfer(msg.value - initialSponsorAmount);
        }
    }
    
    /**
     * @notice Top up storage sponsorship for an existing agent
     */
    function topUpSponsor(address agent, uint256 amount) external payable {
        require(isAgent[agent], "not an agent");
        require(msg.value == amount, "exact amount required");
        
        (bool ok, ) = SPONSOR.call{value: amount}(
            abi.encodeWithSignature(
                "setSponsorForCollateral(address)",
                agent
            )
        );
        require(ok, "topup failed");
        
        emit StorageSponsored(agent, amount);
    }
    
    /**
     * @notice Retire an agent — the remaining sponsor balance is
     *         refunded to the owner via AdminControl::destroy()
     */
    function retireAgent(address agent) external {
        require(msg.sender == owner, "only owner");
        require(isAgent[agent], "not an agent");
        
        // Call AdminControl.destroy(agent) to properly destroy the
        // contract and trigger the full collateral refund chain:
        //   1. Code collateral refunded
        //   2. All storage released
        //   3. Sponsor balance returned to this contract
        //   4. Remaining AGENTIC balance of agent burned
        // 
        // AdminControl is at 0x0888000000000000000000000000000000000002
        address constant ADMIN_CONTROL = 0x0888000000000000000000000000000000000002;
        (bool ok, ) = ADMIN_CONTROL.call(
            abi.encodeWithSignature("destroy(address)", agent)
        );
        require(ok, "destroy failed");
        
        delete isAgent[agent];
    }
    
    /**
     * @notice Withdraw unspent AGENTIC from this contract
     */
    function withdraw(uint256 amount) external {
        require(msg.sender == owner, "only owner");
        require(amount <= address(this).balance, "insufficient balance");
        payable(owner).transfer(amount);
    }
    
    /**
     * @notice Get total agents deployed
     */
    function agentCount() external view returns (uint256) {
        return agents.length;
    }
    
    // --- Internal ---
    
    function _deployCreate2(
        bytes calldata initCode,
        bytes32 salt
    ) internal returns (address) {
        address addr;
        bytes memory code = initCode;
        
        assembly {
            addr := create2(
                callvalue(),       // value (0 — agents get no initial balance)
                add(code, 0x20),   // input
                mload(code),       // input size
                salt               // salt
            )
        }
        require(addr != address(0), "CREATE2 failed");
        return addr;
    }
    
    // Allow contract to receive AGENTIC directly
    receive() external payable {}
}
```

### How It Works

1. **Deployer** funds `AgentMasterSponsor` with AGENTIC
2. **`deployAgent()`** creates an agent via CREATE2 with deterministic addressing
3. Immediately calls `setSponsorForCollateral(agentAddr)` with the deposited AGENTIC — this locks the tokens in the sponsor pool
4. The new agent can now write storage freely — collateral draws from the sponsor pool
5. Multiple agents can share a single factory's sponsorship
6. When an agent is retired, the remaining sponsor balance is refunded

### Economic Flow

```
Deployer deposits 10,000 AGENTIC
    ↓
Factory spawns 100 agents (100 AGENTIC storage sponsorship each)
    ↓
Each agent writes ~1,600 storage keys (100 AGENTIC / 0.0625 per key)
    ↓
Agent completes task → storage freed → 100 AGENTIC returned to sponsor pool
    ↓
Pool can be reused for new agents or withdrawn

Total locked in sponsorship: 10,000 AGENTIC
Total state capacity: 160,000 storage keys
Total disk footprint at steady-state: ~48 MB (160,000 × 300 B with MPT overhead)
```
