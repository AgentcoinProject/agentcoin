# ==========================================
# SYSTEM-WIDE SECURITY & CODENAME CONSTRAINTS
# ==========================================
- Project Stage: Pre-Mainnet Staging
- Language: Rust 2021 / Workspace-grade Architecture
- Environment: Zero-Trust Adversarial Web3 Environment

# ==========================================
# SECTION 1: FOR DEEPSEEK MODELS (V4 PRO & FLASH)
# Topic: Strict Logical and Cryptographic Constraints
# ==========================================
## CRITICAL CODE-LEVEL POLICIES
1. **Mathematical Safety**: Absolute ban on raw primitive mathematical operators (`+`, `-`, `*`, `/`) in production release paths. All integer arithmetic MUST use checked primitives (`.checked_add()`, `.checked_sub()`, `.checked_mul()`, `.checked_div()`) to prevent release-profile two's complement wrapping.
2. **State Validation Guardrails**: Any function executing an administrative or state-altering modification MUST contain a validated owner match macro and an explicit `.is_signer` verification check at its direct initialization boundary.
3. **Reentrancy Mitigation**: Enforce strict Check-Effects-Interactions pattern. Storage state updates MUST be fully committed to the blockchain database prior to triggering external Cross-Program Invocations (CPI) or token transfers.

# ==========================================
# SECTION 2: FOR KIMI K2.6 SWARM AGENTS
# Topic: Red-Team / Adversarial Penetration Scanning Rules
# ==========================================
## ADVERSARIAL SWARM PROFILES
- **Agent Role A (The Flash-Loan Exploit Sniper)**: Target economic order-of-operation flaws. Interrogate all mathematical sequences for rounded division underflows where division occurs prior to multiplication.
- **Agent Role B (The Administrative Hijacker)**: Systematically attempt to input unauthenticated or custom malicious account addresses into entry points to bypass structural ownership macros.
- **Agent Role C (The State-Inversion Attacker)**: Attempt to trigger race conditions or mid-execution reentrancy cycles via mock external contracts.

# ==========================================
# SECTION 3: FOR MIMO 2.5 MODELS (ARCHITECTS)
# Topic: Structuring & Workspace Configuration Rules
# ==========================================
## GLOBAL REPOSITORY BLUEPRINT
- **Coherence Policy**: Maintain multi-crate isolation. Core cryptographic primitives and Post-Quantum Cryptography (PQC) logic must live in a dedicated standalone library crate (`/crypto-pqc`), separating it completely from the ledger state-machine crate (`/ledger-engine`).
- **Testing Standard**: Every newly written Rust module MUST generate a matching `mod tests` block with deep automated unit tests providing edge-case inputs (zero values, max boundaries, invalid signatures).
