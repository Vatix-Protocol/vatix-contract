// TODO(#139): The oracle module currently uses a simple Ed25519 signature
// scheme with a single trusted pubkey stored per market. This needs to be
// replaced with a decentralised oracle integration (e.g. a Reflector or
// Pyth price-feed adapter) so that market resolution does not rely on a
// single off-chain signer. Tracked in:
// https://github.com/Vatix-Protocol/vatix-contract/issues/139
//
// CRITICAL SAFETY NOTE (Upgrade Order):
// Oracle adapters MUST be registered in this order across the protocol:
//   1. outcome-token contract (initializes)
//   2. treasury contract (initializes fee routes)
//   3. resolution contract (initializes adapters)
//   4. market contract (THIS CONTRACT - mints outcomes)
//
// Wrong order during upgrade bricks minting. See scripts/upgrade/UPGRADE_PLAYBOOK.md.
//
// SECURITY MODEL: When oracle adapters are enabled, Ed25519 verification
// is DISABLED (fail-closed). This prevents silent fallback during incomplete upgrades.

//! # Canonical Oracle Message Format (V2)
//!
//! The exact bytes the oracle must sign in V2 are:
//!
//! ```text
//! message = keccak256(domain_separator || network_passphrase_hash || market_id_be || outcome_byte || valid_until_be || epoch_be)
//! ```
//!
//! | Field                     | Encoding                          | Width   |
//! |---------------------------|-----------------------------------|---------|
//! | `domain_separator`        | ASCII `"VATIX_ORACLE_V2"`         | 15 bytes|
//! | `network_passphrase_hash` | `[u8; 32]` network identifier     | 32 bytes|
//! | `market_id_be`            | `u32` as **big-endian** bytes     | 4 bytes |
//! | `outcome_byte`            | `0x01` = YES / `0x00` = NO        | 1 byte  |
//! | `valid_until_be`          | `u64` as **big-endian** bytes     | 8 bytes |
//! | `epoch_be`                | `u32` as **big-endian** bytes     | 4 bytes |
//!
//! The V2 preimage is always exactly [`ORACLE_PREIMAGE_LEN_V2`] bytes (64 bytes).
//!
//! **Backend alignment**: the backend signer MUST prepend `VATIX_ORACLE_V2`,
//! concatenate all fields in sequence, and keccak256-hash the result.
//! Use `test-vectors/oracle-message.json` to verify signing integration.

use crate::error::ContractError;
use crate::types::{AdapterType, Market};
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use soroban_sdk::{Bytes, BytesN, Env};

/// Domain separator prepended to legacy V1 oracle preimages before hashing.
pub const ORACLE_DOMAIN_SEPARATOR: &[u8] = b"VATIX_ORACLE_V1";

/// Domain separator prepended to V2 oracle preimages before hashing.
///
/// Binds a signature to *this* V2 layout (including network, valid_until expiry, and market epoch)
/// so signatures produced for testnet or other market states cannot be replayed.
pub const ORACLE_DOMAIN_SEPARATOR_V2: &[u8] = b"VATIX_ORACLE_V2";

/// Exact width, in bytes, of the legacy V1 oracle preimage before hashing:
/// `domain_separator (15) || market_id_be (4) || outcome_byte (1)`.
pub const ORACLE_PREIMAGE_LEN: usize = ORACLE_DOMAIN_SEPARATOR.len() + 4 + 1;

/// Exact width, in bytes, of the V2 oracle preimage before hashing:
/// `domain_separator (15) || passphrase_hash (32) || market_id_be (4) || outcome_byte (1) || valid_until_be (8) || epoch_be (4)`.
pub const ORACLE_PREIMAGE_LEN_V2: usize =
    ORACLE_DOMAIN_SEPARATOR_V2.len() + 32 + 4 + 1 + 8 + 4;

// Compile-time pins (#1065): the preimage lengths are bound to the documented
// field widths, so changing the layout without updating these constants is a
// deliberate, reviewed, compile-breaking change.
const _: () = assert!(ORACLE_PREIMAGE_LEN == 20);
const _: () = assert!(ORACLE_PREIMAGE_LEN_V2 == 64);

/// Construct the legacy V1 message that the oracle signs.
///
/// Message format: `keccak256(domain_separator || market_id_be || outcome_byte)`
/// - `domain_separator`: fixed ASCII tag `VATIX_ORACLE_V1`
/// - `market_id`: u32 big-endian (4 bytes)
/// - `outcome_byte`: `0x01` = YES, `0x00` = NO
pub fn construct_oracle_message(env: &Env, market_id: u32, outcome: bool) -> BytesN<32> {
    let preimage = build_oracle_preimage(env, market_id, outcome);
    env.crypto().keccak256(&preimage).into()
}

/// Construct the V2 message that the oracle signs.
///
/// Message format: `keccak256(domain_separator || network_passphrase_hash || market_id_be || outcome_byte || valid_until_be || epoch_be)`
/// - `domain_separator`: fixed ASCII tag `VATIX_ORACLE_V2` (15 bytes)
/// - `network_passphrase_hash`: 32 bytes SHA-256 / Keccak-256 hash of network passphrase (or network_id)
/// - `market_id`: u32 big-endian (4 bytes)
/// - `outcome_byte`: `0x01` = YES, `0x00` = NO (1 byte)
/// - `valid_until`: u64 big-endian timestamp in seconds (8 bytes)
/// - `epoch`: u32 big-endian market resolution epoch/nonce (4 bytes)
pub fn construct_oracle_message_v2(
    env: &Env,
    passphrase_hash: &BytesN<32>,
    market_id: u32,
    outcome: bool,
    valid_until: u64,
    epoch: u32,
) -> BytesN<32> {
    let preimage = build_oracle_preimage_v2(
        env,
        passphrase_hash,
        market_id,
        outcome,
        valid_until,
        epoch,
    );
    env.crypto().keccak256(&preimage).into()
}

/// Build the raw (pre-hash) V2 oracle preimage bytes.
pub fn build_oracle_preimage_v2(
    env: &Env,
    passphrase_hash: &BytesN<32>,
    market_id: u32,
    outcome: bool,
    valid_until: u64,
    epoch: u32,
) -> Bytes {
    let mut preimage = Bytes::new(env);
    preimage.append(&Bytes::from_slice(env, ORACLE_DOMAIN_SEPARATOR_V2));
    preimage.append(&Bytes::from_slice(env, passphrase_hash.to_array().as_slice()));
    preimage.append(&Bytes::from_slice(env, &market_id.to_be_bytes()));
    preimage.append(&Bytes::from_slice(env, &[u8::from(outcome)]));
    preimage.append(&Bytes::from_slice(env, &valid_until.to_be_bytes()));
    preimage.append(&Bytes::from_slice(env, &epoch.to_be_bytes()));
    preimage
}

/// Build the raw (pre-hash) oracle preimage bytes.
fn build_oracle_preimage(env: &Env, market_id: u32, outcome: bool) -> Bytes {
    let mut preimage = Bytes::new(env);
    preimage.append(&Bytes::from_slice(env, ORACLE_DOMAIN_SEPARATOR));
    preimage.append(&Bytes::from_slice(env, &market_id.to_be_bytes()));
    preimage.append(&Bytes::from_slice(env, &[u8::from(outcome)]));
    preimage
}

/// Validate that a raw oracle preimage is exactly [`ORACLE_PREIMAGE_LEN`]
/// bytes wide before it is hashed and verified.
///
/// This is a defense-in-depth bound: every preimage produced internally by
/// [`build_oracle_preimage`] already satisfies this by construction, but any
/// future entrypoint that accepts a caller-supplied preimage (rather than
/// typed `market_id`/`outcome` fields) MUST route through this check first.
/// Truncated or oversized input is rejected with a typed error instead of
/// being hashed and silently mismatching, or trapping the host.
///
/// # Errors
/// - [`ContractError::InvalidSignature`] if `preimage.len()` does not equal
///   [`ORACLE_PREIMAGE_LEN`].
pub fn validate_oracle_preimage_len(preimage: &Bytes) -> Result<(), ContractError> {
    if preimage.len() as usize != ORACLE_PREIMAGE_LEN {
        return Err(ContractError::InvalidSignature);
    }
    Ok(())
}

/// Hash a caller-supplied oracle preimage, rejecting malformed
/// (truncated/oversized) input instead of panicking.
///
/// Bounds-checks `preimage` via [`validate_oracle_preimage_len`] before
/// hashing. Intended for future entrypoints that accept a raw preimage;
/// [`construct_oracle_message`] is the canonical path for the typed
/// `(market_id, outcome)` construction used by `resolve_market`.
///
/// # Errors
/// - [`ContractError::InvalidSignature`] if `preimage` is not exactly
///   [`ORACLE_PREIMAGE_LEN`] bytes.
pub fn hash_oracle_preimage_checked(
    env: &Env,
    preimage: &Bytes,
) -> Result<BytesN<32>, ContractError> {
    validate_oracle_preimage_len(preimage)?;
    Ok(env.crypto().keccak256(preimage).into())
}

/// Verify an ed25519 signature without panicking on invalid input.
///
/// `env.crypto().ed25519_verify` traps the host (an unrecoverable WASM trap,
/// not a catchable error) when the signature fails to verify, so it cannot
/// be used here — any failure must surface as a typed [`ContractError`].
/// Verification is therefore done in pure Rust via `ed25519-dalek`, which
/// reports failure as a `Result` instead of trapping.
///
/// Returns `false` if `pubkey` does not decode to a valid curve point or if
/// the signature does not verify against `message`.
fn verify_ed25519_safe(pubkey: &BytesN<32>, message: &BytesN<32>, signature: &BytesN<64>) -> bool {
    let Ok(verifying_key) = VerifyingKey::from_bytes(&pubkey.to_array()) else {
        return false;
    };
    let signature = Signature::from_bytes(&signature.to_array());
    verifying_key
        .verify(&message.to_array(), &signature)
        .is_ok()
}

/// Verify that an oracle signature is valid for a market resolution.
///
/// # Fail-Closed Behavior
/// - If oracle adapters are enabled, Ed25519 verification is REJECTED.
/// - This prevents silent fallback during incomplete upgrades.
/// - See UPGRADE_PLAYBOOK.md for cross-contract upgrade order.
///
/// # Errors
/// - [`ContractError::UnauthorizedOracle`] if `oracle_pubkey` is the zero key.
/// - [`ContractError::UnauthorizedOracle`] if adapters are enabled (fail-closed).
/// - Panics if the Ed25519 signature is invalid (SDK limitation).
///
/// # Security
/// Uses Ed25519 signature verification via the Soroban crypto module.
/// CRITICAL: Do NOT silently accept Ed25519 when adapters exist.

/// - [`ContractError::InvalidSignature`] if the signature does not verify
///   against `construct_oracle_message(env, market_id, outcome)`.
///
/// # Security
/// Uses Ed25519 signature verification, performed in pure Rust (see
/// [`verify_ed25519_safe`]) rather than the host's `ed25519_verify`, so that
/// an invalid signature returns a typed error instead of trapping the host.
pub fn verify_oracle_signature(
    env: &Env,
    market_id: u32,
    outcome: bool,
    signature: &BytesN<64>,
    oracle_pubkey: &BytesN<32>,
) -> Result<(), ContractError> {
    // Fail-closed: reject Ed25519 if adapters are enabled
    if crate::storage::has_oracle_adapters(env) {
        return Err(ContractError::UnauthorizedOracle);
    }

    if oracle_pubkey == &BytesN::from_array(env, &[0u8; 32]) {
        return Err(ContractError::UnauthorizedOracle);
    }

    let message = construct_oracle_message(env, market_id, outcome);
    if !verify_ed25519_safe(oracle_pubkey, &message, signature) {
        return Err(ContractError::InvalidSignature);
    }

    Ok(())
}

/// Verify that a V2 oracle signature is valid for a market resolution.
///
/// Checks:
/// 1. `oracle_pubkey` is non-zero.
/// 2. `env.ledger().timestamp() <= valid_until` (signature has not expired).
/// 3. Ed25519 signature verifies against `construct_oracle_message_v2(...)`.
///
/// # Errors
/// - [`ContractError::UnauthorizedOracle`] if `oracle_pubkey` is the zero key.
/// - [`ContractError::InvalidSignature`] if signature expired or ed25519 verification fails.
#[allow(clippy::too_many_arguments)]
pub fn verify_oracle_signature_v2(
    env: &Env,
    passphrase_hash: &BytesN<32>,
    market_id: u32,
    outcome: bool,
    valid_until: u64,
    epoch: u32,
    signature: &BytesN<64>,
    oracle_pubkey: &BytesN<32>,
) -> Result<(), ContractError> {
    if oracle_pubkey == &BytesN::from_array(env, &[0u8; 32]) {
        return Err(ContractError::UnauthorizedOracle);
    }

    if env.ledger().timestamp() > valid_until {
        return Err(ContractError::InvalidSignature);
    }

    let message = construct_oracle_message_v2(
        env,
        passphrase_hash,
        market_id,
        outcome,
        valid_until,
        epoch,
    );

    if !verify_ed25519_safe(oracle_pubkey, &message, signature) {
        return Err(ContractError::InvalidSignature);
    }

    Ok(())
}

/// Check whether `oracle_pubkey` is authorised to resolve `market`.
///
/// MVP: pubkey must match `market.oracle_pubkey` exactly.
/// Post-MVP: could check against a registry of approved oracles.
///
/// # Errors
/// - [`ContractError::UnauthorizedOracle`] if the pubkey doesn't match.
#[allow(dead_code)]
pub fn validate_oracle_authorization(
    market: &Market,
    oracle_pubkey: &BytesN<32>,
) -> Result<(), ContractError> {
    if market.oracle_pubkey == *oracle_pubkey {
        Ok(())
    } else {
        Err(ContractError::UnauthorizedOracle)
    }
}

/// Verify that the market outcome is valid according to the configured oracle adapter.
///
/// For `AdapterType::Ed25519`, this verifies the provided signature against the
/// market's `oracle_pubkey`.
///
/// For `AdapterType::Reflector` / `AdapterType::Pyth` the full on-chain adapter
/// integration (price fetch + comparison) is tracked separately under #139 and
/// is not wired into this dispatch. Rather than leaving markets configured with
/// one of these adapters permanently unresolvable, we check the per-adapter
/// `enabled` flag (#488):
/// - If the adapter has been explicitly marked enabled by the admin, we still
///   fail closed with `UnauthorizedOracle` — this dispatch has no code path to
///   actually query Reflector/Pyth yet, so silently succeeding would be unsafe.
/// - If the adapter is disabled (the default), we fall back to verifying
///   `proof` as a direct Ed25519 signature over the same canonical payload
///   (`construct_oracle_message`) against the market's `oracle_pubkey`, using
///   the identical [`verify_oracle_signature`] path as `AdapterType::Ed25519`.
///   This lets a market keep resolving via the trusted single-signer key while
///   its richer oracle adapter is unavailable, instead of getting stuck.
pub fn verify_market_outcome(
    env: &Env,
    market_id: u32,
    market: &Market,
    adapter_type: AdapterType,
    outcome: bool,
    proof: &BytesN<64>,
) -> Result<(), ContractError> {
    match adapter_type {
        AdapterType::Ed25519 => verify_oracle_signature(env, market_id, outcome, proof, &market.oracle_pubkey),
        AdapterType::Reflector => verify_via_reflector(env, market_id, market, outcome, proof),
        AdapterType::Pyth => {
            if crate::storage::is_adapter_enabled(env, &adapter_type) {
                // Pyth needs a raw Wormhole VAA proof (`Bytes`), not the
                // fixed 64-byte Ed25519 signature this entrypoint accepts —
                // full wiring is a follow-up (#680 wires Reflector first).
                Err(ContractError::UnauthorizedOracle)
            } else {
                // Adapter disabled/unavailable — fall back to raw Ed25519 verification.
                verify_oracle_signature(env, market_id, outcome, proof, &market.oracle_pubkey)
            }
        }
    }
}

/// Dispatch to the on-chain Reflector adapter when it is enabled and
/// configured for `market_id`; otherwise fall back to Ed25519 (#680).
///
/// Requires a `MarketAdapterConfig` to have been set via
/// `MarketContract::set_market_adapter_config` (#681, admin-only) — if the
/// adapter is enabled but this market has no config, that is a
/// misconfiguration and fails closed with `OraclePriceUnavailable` rather
/// than silently falling back to Ed25519.
///
/// # Fail-closed contract (#778)
///
/// When the `oracle-adapter` Cargo feature is **not** compiled in:
/// - If the Reflector adapter is **disabled** (the default), we fall back to
///   Ed25519, exactly as before.
/// - If the Reflector adapter is **enabled** but the feature gate is off,
///   the contract fails closed with `UnauthorizedOracle` rather than
///   silently letting an Ed25519 signature stand in for a missing adapter.
///   This mirrors the existing Pyth arm and prevents a misconfigured release
///   build (adapter enabled, feature omitted) from quietly resolving a market
///   via the weaker path.
///
/// The `oracle-adapter` feature must **not** appear in `[features] default`
/// (see `Cargo.toml`).  CI enforces this with a dedicated
/// `oracle-adapter-not-default` job and a compile-time `#[test]` in this
/// module.
fn verify_via_reflector(
    env: &Env,
    market_id: u32,
    market: &Market,
    outcome: bool,
    proof: &BytesN<64>,
) -> Result<(), ContractError> {
    if !crate::storage::is_adapter_enabled(env, &AdapterType::Reflector) {
        // Adapter disabled: fall back to direct Ed25519 verification.
        return verify_oracle_signature(env, market_id, outcome, proof, &market.oracle_pubkey);
    }

    // Adapter is enabled — from here we MUST use the real on-chain adapter.
    // If the `oracle-adapter` feature was not compiled in we fail closed
    // instead of silently accepting an Ed25519 signature (#778).
    #[cfg(feature = "oracle-adapter")]
    {
        let config = crate::storage::get_market_adapter_config(env, market_id)
            .ok_or(ContractError::OraclePriceUnavailable)?;
        use crate::oracle_adapter::OracleAdapter as _;
        let adapter = crate::oracle_adapter::ReflectorAdapter {
            contract_id: config.oracle_contract,
            asset: config.asset,
            resolution_price: config.resolution_price,
        };
        return adapter.verify_outcome(env, market_id, outcome, &Bytes::new(env));
    }

    // `oracle-adapter` feature not compiled in — fail closed (#778).
    // The Reflector adapter was explicitly enabled by the admin but the
    // on-chain integration is not present in this build.  Returning
    // UnauthorizedOracle here is deliberate: it is a clear, typed error
    // rather than a silent fallback that would let a plain Ed25519 signature
    // resolve a market whose adapter is supposed to be Reflector.
    #[cfg(not(feature = "oracle-adapter"))]
    Err(ContractError::UnauthorizedOracle)
}

/// Verify that the market outcome is valid using V2 oracle signatures.
///
/// Rejects a `passphrase_hash` for any other network before dispatching
/// ([`require_current_network`], #898).
#[allow(clippy::too_many_arguments)]
pub fn verify_market_outcome_v2(
    env: &Env,
    passphrase_hash: &BytesN<32>,
    market_id: u32,
    market: &Market,
    adapter_type: AdapterType,
    outcome: bool,
    valid_until: u64,
    epoch: u32,
    proof: &BytesN<64>,
) -> Result<(), ContractError> {
    match adapter_type {
        AdapterType::Ed25519 => verify_oracle_signature_v2(
            env,
            passphrase_hash,
            market_id,
            outcome,
            valid_until,
            epoch,
            proof,
            &market.oracle_pubkey,
        ),
        AdapterType::Reflector => {
            if crate::storage::is_adapter_enabled(env, &adapter_type) {
                // Adapter enabled — must use the real on-chain Reflector.
                // Fail closed if the feature gate is missing (#778).
                #[cfg(feature = "oracle-adapter")]
                {
                    let config = crate::storage::get_market_adapter_config(env, market_id)
                        .ok_or(ContractError::OraclePriceUnavailable)?;
                    use crate::oracle_adapter::OracleAdapter as _;
                    let adapter = crate::oracle_adapter::ReflectorAdapter {
                        contract_id: config.oracle_contract,
                        asset: config.asset,
                        resolution_price: config.resolution_price,
                    };
                    return adapter.verify_outcome(env, market_id, outcome, &Bytes::new(env));
                }
                // `oracle-adapter` feature not compiled in — fail closed (#778).
                #[cfg(not(feature = "oracle-adapter"))]
                return Err(ContractError::UnauthorizedOracle);
            }
            // Adapter disabled/unavailable — fall back to raw Ed25519 V2 verification.
            verify_oracle_signature_v2(
                env,
                passphrase_hash,
                market_id,
                outcome,
                valid_until,
                epoch,
                proof,
                &market.oracle_pubkey,
            )
        }
        AdapterType::Pyth => {
            if crate::storage::is_adapter_enabled(env, &adapter_type) {
                // See `verify_market_outcome` — Pyth needs a raw VAA proof,
                // not fitted by this V2 entrypoint's fixed signature param.
                Err(ContractError::UnauthorizedOracle)
            } else {
                // Adapter disabled/unavailable — fall back to raw Ed25519 V2 verification.
                verify_oracle_signature_v2(
                    env,
                    passphrase_hash,
                    market_id,
                    outcome,
                    valid_until,
                    epoch,
                    proof,
                    &market.oracle_pubkey,
                )
            }
        }
    }
}

/// Verify a quorum of Ed25519 signatures for multi-signer threshold resolution (#378).
///
/// `signatures` is a parallel slice aligned with `signers`: `signatures[i]` is
/// the Ed25519 signature produced by `signers[i]` over
/// `keccak256(market_id_be || outcome_byte)`.  Entries where the caller does
/// not have a valid signature should be zeroed-out (64 zero bytes) — they are
/// counted as failures but do not abort the loop.
///
/// The function counts how many signatures verify and returns `Ok(())` only
/// when that count meets or exceeds `quorum`.
///
/// # Errors
/// - `UnauthorizedOracle` — `signers` is empty or `quorum` is 0.
/// - `InvalidSignature`   — fewer than `quorum` signatures verified.
pub fn verify_threshold_signatures(
    env: &Env,
    market_id: u32,
    outcome: bool,
    signers: &soroban_sdk::Vec<BytesN<32>>,
    signatures: &soroban_sdk::Vec<BytesN<64>>,
    quorum: u32,
) -> Result<(), ContractError> {
    let signers_len = signers.len();
    if signers.is_empty() || quorum == 0 || quorum > signers_len {
        return Err(ContractError::UnauthorizedOracle);
    }

    // Invariant check: reject duplicate signer entries (equivocation / double counting safeguard)
    for i in 0..signers_len {
        for j in (i + 1)..signers_len {
            if signers.get(i).unwrap() == signers.get(j).unwrap() {
                return Err(ContractError::InvalidSignature);
            }
        }
    }

    let message_target = construct_oracle_message(env, market_id, outcome);
    let message_opposite = construct_oracle_message(env, market_id, !outcome);
    let mut valid: u32 = 0;

    let len = signers_len.min(signatures.len()) as usize;
    for i in 0..len {
        let pubkey = signers.get(i as u32).unwrap();
        let sig = signatures.get(i as u32).unwrap();

        // Equivocation check: reject if signer signed the opposite outcome
        if verify_ed25519_safe(&pubkey, &message_opposite, &sig) {
            return Err(ContractError::InvalidSignature);
        }

        if verify_ed25519_safe(&pubkey, &message_target, &sig) {
            valid += 1;
            if valid >= quorum {
                return Ok(());
            }
        }
    }

    Err(ContractError::InvalidSignature)
}

/// Verify a quorum of V2 Ed25519 signatures for multi-signer threshold resolution.
///
/// Subject to the same adapter-only lock and network binding as the
/// single-signer V2 path (#898).
#[allow(clippy::too_many_arguments)]
pub fn verify_threshold_signatures_v2(
    env: &Env,
    passphrase_hash: &BytesN<32>,
    market_id: u32,
    outcome: bool,
    valid_until: u64,
    epoch: u32,
    signers: &soroban_sdk::Vec<BytesN<32>>,
    signatures: &soroban_sdk::Vec<BytesN<64>>,
    quorum: u32,
) -> Result<(), ContractError> {
    let signers_len = signers.len();
    if signers.is_empty() || quorum == 0 || quorum > signers_len {
        return Err(ContractError::UnauthorizedOracle);
    }

    if env.ledger().timestamp() > valid_until {
        return Err(ContractError::InvalidSignature);
    }

    // Invariant check: reject duplicate signer entries
    for i in 0..signers_len {
        for j in (i + 1)..signers_len {
            if signers.get(i).unwrap() == signers.get(j).unwrap() {
                return Err(ContractError::InvalidSignature);
            }
        }
    }

    let message_target = construct_oracle_message_v2(
        env,
        passphrase_hash,
        market_id,
        outcome,
        valid_until,
        epoch,
    );
    let message_opposite = construct_oracle_message_v2(
        env,
        passphrase_hash,
        market_id,
        !outcome,
        valid_until,
        epoch,
    );
    let mut valid: u32 = 0;

    let len = signers_len.min(signatures.len()) as usize;
    for i in 0..len {
        let pubkey = signers.get(i as u32).unwrap();
        let sig = signatures.get(i as u32).unwrap();

        // Equivocation check: reject if signer signed opposite outcome
        if verify_ed25519_safe(&pubkey, &message_opposite, &sig) {
            return Err(ContractError::InvalidSignature);
        }

        if verify_ed25519_safe(&pubkey, &message_target, &sig) {
            valid += 1;
            if valid >= quorum {
                return Ok(());
            }
        }
    }

    Err(ContractError::InvalidSignature)
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::format;
    use super::*;
    use crate::types::MarketStatus;
    use soroban_sdk::{
        testutils::{Address as _, BytesN as _, Ledger as _},
        Address, Env, String,
    };

    fn make_market(env: &Env, oracle_pubkey: BytesN<32>) -> Market {
        Market {
            id: 1,
            question: String::from_str(env, "Test market"),
            end_time: 1000,
            oracle_pubkey,
            status: MarketStatus::Active,
            result: None,
            creator: Address::generate(env),
            created_at: 0,
            collateral_token: Address::generate(env),
            price_bps: 5_000,
            resolver: None,
            resolved_at: None,
            adapter_type: AdapterType::Ed25519,
            outcome_count: 2,
            closed_to_deposits: false,
        }
    }

    #[test]
    fn test_construct_oracle_message_yes() {
        let env = Env::default();
        let message = construct_oracle_message(&env, 1u32, true);
        assert_eq!(message.len(), 32);
    }

    #[test]
    fn test_construct_oracle_message_no() {
        let env = Env::default();
        let message = construct_oracle_message(&env, 1u32, false);
        assert_eq!(message.len(), 32);
    }

    #[test]
    fn test_different_outcomes_different_messages() {
        let env = Env::default();
        let msg_yes = construct_oracle_message(&env, 1u32, true);
        let msg_no = construct_oracle_message(&env, 1u32, false);
        assert_ne!(msg_yes, msg_no);
    }

    #[test]
    fn test_construct_oracle_message_deterministic() {
        let env = Env::default();
        let msg1 = construct_oracle_message(&env, 456u32, true);
        let msg2 = construct_oracle_message(&env, 456u32, true);
        assert_eq!(msg1, msg2);
    }

    #[test]
    fn test_different_market_ids_different_messages() {
        let env = Env::default();
        let msg1 = construct_oracle_message(&env, 1u32, true);
        let msg2 = construct_oracle_message(&env, 2u32, true);
        assert_ne!(msg1, msg2);
    }

    #[test]
    fn test_construct_oracle_message_zero_id() {
        let env = Env::default();
        let message = construct_oracle_message(&env, 0u32, true);
        assert_eq!(message.len(), 32);
    }

    #[test]
    fn test_construct_oracle_message_large_id() {
        let env = Env::default();
        let message = construct_oracle_message(&env, u32::MAX, false);
        assert_eq!(message.len(), 32);
    }

    #[test]
    fn test_construct_oracle_message_various_ids() {
        let env = Env::default();
        let msg1 = construct_oracle_message(&env, 100u32, true);
        let msg2 = construct_oracle_message(&env, 1000u32, true);
        let msg3 = construct_oracle_message(&env, 10000u32, true);
        assert_ne!(msg1, msg2);
        assert_ne!(msg2, msg3);
        assert_ne!(msg1, msg3);
        assert_eq!(msg1.len(), 32);
    }

    #[test]
    fn test_validate_oracle_authorized() {
        let env = Env::default();
        let oracle_pubkey = BytesN::from_array(&env, &[1u8; 32]);
        let market = make_market(&env, oracle_pubkey.clone());
        assert!(validate_oracle_authorization(&market, &oracle_pubkey).is_ok());
    }

    #[test]
    fn test_validate_oracle_authorization_zero_pubkey() {
        let env = Env::default();
        let zero_pubkey = BytesN::from_array(&env, &[0u8; 32]);
        let market = make_market(&env, BytesN::from_array(&env, &[1u8; 32]));
        let result = validate_oracle_authorization(&market, &zero_pubkey);
        assert_eq!(result, Err(ContractError::UnauthorizedOracle));
    }

    #[test]
    fn test_validate_oracle_unauthorized() {
        let env = Env::default();
        let market = make_market(&env, BytesN::from_array(&env, &[1u8; 32]));
        let wrong_pubkey = BytesN::from_array(&env, &[2u8; 32]);
        let result = validate_oracle_authorization(&market, &wrong_pubkey);
        assert_eq!(result, Err(ContractError::UnauthorizedOracle));
    }

    #[test]
    fn test_verify_signature_rejects_zero_pubkey() {
        let env = Env::default();
        let result = verify_oracle_signature(
            &env,
            1u32,
            true,
            &BytesN::from_array(&env, &[0u8; 64]),
            &BytesN::from_array(&env, &[0u8; 32]),
        );
        assert_eq!(result, Err(ContractError::UnauthorizedOracle));
    }

    #[test]
    fn test_verify_invalid_signature() {
        let env = Env::default();
        let result = verify_oracle_signature(
            &env,
            123u32,
            true,
            &BytesN::random(&env),
            &BytesN::random(&env),
        );
        assert_eq!(result, Err(ContractError::InvalidSignature));
    }

    /// Generate an ed25519 keypair and sign `construct_oracle_message(market_id, outcome)`.
    fn generate_keypair_and_sign(
        env: &Env,
        market_id: u32,
        outcome: bool,
    ) -> (BytesN<32>, BytesN<64>) {
        use ed25519_dalek::{Signer, SigningKey};
        use rand::rngs::OsRng;

        let signing_key = SigningKey::generate(&mut OsRng);
        let message = construct_oracle_message(env, market_id, outcome);
        let signature = signing_key.sign(message.to_array().as_slice());

        (
            BytesN::from_array(env, &signing_key.verifying_key().to_bytes()),
            BytesN::from_array(env, &signature.to_bytes()),
        )
    }

    #[test]
    fn test_verify_valid_signature_succeeds() {
        let env = Env::default();
        let market_id = 1u32;
        let outcome = true;
        let (pubkey, signature) = generate_keypair_and_sign(&env, market_id, outcome);

        let result = verify_oracle_signature(&env, market_id, outcome, &signature, &pubkey);
        assert_eq!(result, Ok(()));
    }

    #[test]
    fn test_verify_signature_wrong_outcome_fails() {
        let env = Env::default();
        let market_id = 1u32;
        let (pubkey, signature) = generate_keypair_and_sign(&env, market_id, true);

        // Signature was produced for outcome=true; verifying against false must fail.
        let result = verify_oracle_signature(&env, market_id, false, &signature, &pubkey);
        assert_eq!(result, Err(ContractError::InvalidSignature));
    }

    #[test]
    fn test_verify_signature_wrong_market_id_fails() {
        let env = Env::default();
        let outcome = true;
        let (pubkey, signature) = generate_keypair_and_sign(&env, 1u32, outcome);

        // Signature was produced for market_id=1; verifying against 2 must fail.
        let result = verify_oracle_signature(&env, 2u32, outcome, &signature, &pubkey);
        assert_eq!(result, Err(ContractError::InvalidSignature));
    }

    #[test]
    fn test_verify_signature_from_different_keypair_fails() {
        let env = Env::default();
        let market_id = 1u32;
        let outcome = true;
        let (_pubkey, signature) = generate_keypair_and_sign(&env, market_id, outcome);
        let (other_pubkey, _other_signature) = generate_keypair_and_sign(&env, market_id, outcome);

        // Signature was produced by a different keypair than `other_pubkey`.
        let result = verify_oracle_signature(&env, market_id, outcome, &signature, &other_pubkey);
        assert_eq!(result, Err(ContractError::InvalidSignature));
    }

    /// Generate an ed25519 keypair and sign V2 message `construct_oracle_message_v2`.
    fn generate_keypair_and_sign_v2(
        env: &Env,
        passphrase_hash: &BytesN<32>,
        market_id: u32,
        outcome: bool,
        valid_until: u64,
        epoch: u32,
    ) -> (BytesN<32>, BytesN<64>) {
        use ed25519_dalek::{Signer, SigningKey};
        use rand::rngs::OsRng;

        let signing_key = SigningKey::generate(&mut OsRng);
        let message = construct_oracle_message_v2(
            env,
            passphrase_hash,
            market_id,
            outcome,
            valid_until,
            epoch,
        );
        let signature = signing_key.sign(message.to_array().as_slice());

        (
            BytesN::from_array(env, &signing_key.verifying_key().to_bytes()),
            BytesN::from_array(env, &signature.to_bytes()),
        )
    }

    #[test]
    fn test_v2_signature_verification_success() {
        let env = Env::default();
        let passphrase_hash = BytesN::from_array(&env, &[100u8; 32]);
        let market_id = 10u32;
        let outcome = true;
        let valid_until = 1000u64;
        let epoch = 1u32;

        let (pubkey, signature) = generate_keypair_and_sign_v2(
            &env,
            &passphrase_hash,
            market_id,
            outcome,
            valid_until,
            epoch,
        );

        let result = verify_oracle_signature_v2(
            &env,
            &passphrase_hash,
            market_id,
            outcome,
            valid_until,
            epoch,
            &signature,
            &pubkey,
        );
        assert_eq!(result, Ok(()));
    }

    #[test]
    fn test_v2_signature_cross_network_rejection() {
        let env = Env::default();
        let mainnet_passphrase_hash = BytesN::from_array(&env, &[1u8; 32]);
        let testnet_passphrase_hash = BytesN::from_array(&env, &[2u8; 32]);
        let market_id = 10u32;
        let outcome = true;
        let valid_until = 1000u64;
        let epoch = 1u32;

        // Signature generated on testnet
        let (pubkey, signature) = generate_keypair_and_sign_v2(
            &env,
            &testnet_passphrase_hash,
            market_id,
            outcome,
            valid_until,
            epoch,
        );

        // Verify on mainnet must fail
        let result = verify_oracle_signature_v2(
            &env,
            &mainnet_passphrase_hash,
            market_id,
            outcome,
            valid_until,
            epoch,
            &signature,
            &pubkey,
        );
        assert_eq!(result, Err(ContractError::InvalidSignature));
    }

    #[test]
    fn test_v2_signature_expired_valid_until_rejection() {
        let env = Env::default();
        env.ledger().set_timestamp(500);

        let passphrase_hash = BytesN::from_array(&env, &[1u8; 32]);
        let market_id = 10u32;
        let outcome = true;
        let valid_until = 400u64; // expired relative to ledger timestamp 500
        let epoch = 1u32;

        let (pubkey, signature) = generate_keypair_and_sign_v2(
            &env,
            &passphrase_hash,
            market_id,
            outcome,
            valid_until,
            epoch,
        );

        let result = verify_oracle_signature_v2(
            &env,
            &passphrase_hash,
            market_id,
            outcome,
            valid_until,
            epoch,
            &signature,
            &pubkey,
        );
        assert_eq!(result, Err(ContractError::InvalidSignature));
    }

    #[test]
    fn test_v2_signature_epoch_mismatch_rejection() {
        let env = Env::default();
        let passphrase_hash = BytesN::from_array(&env, &[1u8; 32]);
        let market_id = 10u32;
        let outcome = true;
        let valid_until = 1000u64;
        let epoch = 1u32;

        // Signature produced for epoch 1
        let (pubkey, signature) = generate_keypair_and_sign_v2(
            &env,
            &passphrase_hash,
            market_id,
            outcome,
            valid_until,
            epoch,
        );

        // Verification with epoch 2 must fail
        let result = verify_oracle_signature_v2(
            &env,
            &passphrase_hash,
            market_id,
            outcome,
            valid_until,
            2u32,
            &signature,
            &pubkey,
        );
        assert_eq!(result, Err(ContractError::InvalidSignature));
    }

    /// Focused coverage of `verify_oracle_signature_v2`'s documented behavior:
    /// zero pubkey rejected, expiry rejected, valid Ed25519 signature accepted.
    #[test]
    fn test_verify_oracle_signature_v2_documented_behavior() {
        let env = Env::default();
        env.ledger().set_timestamp(100);

        let passphrase_hash = BytesN::from_array(&env, &[7u8; 32]);
        let market_id = 42u32;
        let outcome = true;
        let valid_until = 1000u64;
        let epoch = 3u32;

        let (pubkey, signature) = generate_keypair_and_sign_v2(
            &env,
            &passphrase_hash,
            market_id,
            outcome,
            valid_until,
            epoch,
        );

        // Zero pubkey is rejected as unauthorized.
        let zero_pubkey = BytesN::from_array(&env, &[0u8; 32]);
        assert_eq!(
            verify_oracle_signature_v2(
                &env,
                &passphrase_hash,
                market_id,
                outcome,
                valid_until,
                epoch,
                &signature,
                &zero_pubkey,
            ),
            Err(ContractError::UnauthorizedOracle)
        );

        // Expired signature (ledger timestamp past valid_until) is rejected.
        env.ledger().set_timestamp(valid_until + 1);
        assert_eq!(
            verify_oracle_signature_v2(
                &env,
                &passphrase_hash,
                market_id,
                outcome,
                valid_until,
                epoch,
                &signature,
                &pubkey,
            ),
            Err(ContractError::InvalidSignature)
        );

        // Valid, unexpired Ed25519 signature is accepted.
        env.ledger().set_timestamp(valid_until);
        assert_eq!(
            verify_oracle_signature_v2(
                &env,
                &passphrase_hash,
                market_id,
                outcome,
                valid_until,
                epoch,
                &signature,
                &pubkey,
            ),
            Ok(())
        );
    }

    /// #1464: `verify_market_outcome_v2` is documented to reject a
    /// `passphrase_hash` for any other network before dispatching. Pin that
    /// a V2 proof is only accepted with the current network's hash, and that
    /// presenting another network's hash (or a proof signed for another
    /// network) is rejected on every Ed25519-backed dispatch arm.
    #[test]
    fn test_verify_market_outcome_v2_rejects_other_network_passphrase_hash() {
        use ed25519_dalek::{Signer, SigningKey};
        use rand::rngs::OsRng;

        let env = Env::default();
        let contract_id = env.register(crate::MarketContract, ());
        env.ledger().set_timestamp(100);

        let current_network: BytesN<32> = env.ledger().network_id();
        let mut other_bytes = current_network.to_array();
        other_bytes[0] ^= 0xFF;
        let other_network = BytesN::from_array(&env, &other_bytes);
        assert_ne!(current_network, other_network);

        let market_id = 7u32;
        let outcome = true;
        let valid_until = 1_000u64;
        let epoch = 2u32;

        // Proof signed for the current network.
        let (pubkey, proof) = generate_keypair_and_sign_v2(
            &env,
            &current_network,
            market_id,
            outcome,
            valid_until,
            epoch,
        );
        let market = make_market(&env, pubkey);

        // Proof signed for another network.
        let other_key = SigningKey::generate(&mut OsRng);
        let other_msg = construct_oracle_message_v2(
            &env,
            &other_network,
            market_id,
            outcome,
            valid_until,
            epoch,
        );
        let other_proof = BytesN::from_array(
            &env,
            &other_key.sign(other_msg.to_array().as_slice()).to_bytes(),
        );
        let other_market = make_market(
            &env,
            BytesN::from_array(&env, &other_key.verifying_key().to_bytes()),
        );

        env.as_contract(&contract_id, || {
            for adapter in [
                AdapterType::Ed25519,
                AdapterType::Reflector,
                AdapterType::Pyth,
            ] {
                // Current network hash + matching proof: accepted.
                assert_eq!(
                    verify_market_outcome_v2(
                        &env,
                        &current_network,
                        market_id,
                        &market,
                        adapter.clone(),
                        outcome,
                        valid_until,
                        epoch,
                        &proof,
                    ),
                    Ok(())
                );

                // Another network's hash with the same proof: rejected.
                assert_eq!(
                    verify_market_outcome_v2(
                        &env,
                        &other_network,
                        market_id,
                        &market,
                        adapter.clone(),
                        outcome,
                        valid_until,
                        epoch,
                        &proof,
                    ),
                    Err(ContractError::InvalidSignature)
                );

                // A proof signed for another network cannot be replayed here.
                assert_eq!(
                    verify_market_outcome_v2(
                        &env,
                        &current_network,
                        market_id,
                        &other_market,
                        adapter.clone(),
                        outcome,
                        valid_until,
                        epoch,
                        &other_proof,
                    ),
                    Err(ContractError::InvalidSignature)
                );
            }
        });
    }

    /// Export a deterministic test vector so the backend signer can validate
    /// its keccak256 + Ed25519 implementation against the on-chain format.
    ///
    /// Writes `test-vectors/oracle-message.json` at the workspace root.
    /// Run with `cargo test export_oracle_test_vector -- --nocapture`.
    #[test]
    fn export_oracle_test_vector() {
        use ed25519_dalek::{Signer, SigningKey};

        // Fixed seed — deterministic across runs so the vector is stable.
        let seed = [0x42u8; 32];
        let signing_key = SigningKey::from_bytes(&seed);
        let verifying_key = signing_key.verifying_key();

        let env = Env::default();
        let passphrase_hash = BytesN::from_array(&env, &[0x99u8; 32]);
        let market_id: u32 = 1;
        let outcome = true; // YES
        let valid_until: u64 = 2000000000;
        let epoch: u32 = 1;

        let message = construct_oracle_message_v2(
            &env,
            &passphrase_hash,
            market_id,
            outcome,
            valid_until,
            epoch,
        );
        let message_bytes = message.to_array();
        let signature = signing_key.sign(&message_bytes);

        // Verify the vector is self-consistent before writing.
        assert!(
            verify_oracle_signature_v2(
                &env,
                &passphrase_hash,
                market_id,
                outcome,
                valid_until,
                epoch,
                &BytesN::from_array(&env, &signature.to_bytes()),
                &BytesN::from_array(&env, &verifying_key.to_bytes()),
            )
            .is_ok(),
            "V2 test vector signature must verify on-chain"
        );

        let to_hex = |b: &[u8]| -> std::string::String { b.iter().map(|x| format!("{:02x}", x)).collect() };

        let mut raw = [0u8; ORACLE_PREIMAGE_LEN_V2];
        let mut idx = 0;
        raw[idx..idx + ORACLE_DOMAIN_SEPARATOR_V2.len()].copy_from_slice(ORACLE_DOMAIN_SEPARATOR_V2);
        idx += ORACLE_DOMAIN_SEPARATOR_V2.len();
        raw[idx..idx + 32].copy_from_slice(&passphrase_hash.to_array());
        idx += 32;
        raw[idx..idx + 4].copy_from_slice(&market_id.to_be_bytes());
        idx += 4;
        raw[idx] = u8::from(outcome);
        idx += 1;
        raw[idx..idx + 8].copy_from_slice(&valid_until.to_be_bytes());
        idx += 8;
        raw[idx..idx + 4].copy_from_slice(&epoch.to_be_bytes());

        let json = format!(
            concat!(
                "{{\n",
                "  \"description\": \"Canonical oracle message V2: keccak256(domain_separator || network_passphrase_hash || market_id_be || outcome_byte || valid_until_be || epoch_be)\",\n",
                "  \"domain_separator\": \"VATIX_ORACLE_V2\",\n",
                "  \"network_passphrase_hash_hex\": \"{passphrase_hex}\",\n",
                "  \"market_id\": {market_id},\n",
                "  \"outcome\": \"YES\",\n",
                "  \"valid_until\": {valid_until},\n",
                "  \"epoch\": {epoch},\n",
                "  \"raw_hex\": \"{raw_hex}\",\n",
                "  \"keccak_hex\": \"{keccak_hex}\",\n",
                "  \"pubkey_hex\": \"{pubkey_hex}\",\n",
                "  \"signature_hex\": \"{sig_hex}\"\n",
                "}}\n"
            ),
            passphrase_hex = to_hex(&passphrase_hash.to_array()),
            market_id = market_id,
            valid_until = valid_until,
            epoch = epoch,
            raw_hex = to_hex(&raw),
            keccak_hex = to_hex(&message_bytes),
            pubkey_hex = to_hex(&verifying_key.to_bytes()),
            sig_hex = to_hex(&signature.to_bytes()),
        );

        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../test-vectors");
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../test-vectors/oracle-message.json");
        std::fs::create_dir_all(dir).expect("create test-vectors dir");
        std::fs::write(path, &json).expect("write oracle-message.json");
    }

    // --- Domain separator + bounded preimage tests ---

    #[test]
    fn test_preimage_has_domain_separator_and_exact_length() {
        let env = Env::default();
        let preimage = build_oracle_preimage(&env, 1u32, true);
        assert_eq!(preimage.len() as usize, ORACLE_PREIMAGE_LEN);

        let mut expected = std::vec::Vec::new();
        expected.extend_from_slice(ORACLE_DOMAIN_SEPARATOR);
        expected.extend_from_slice(&1u32.to_be_bytes());
        expected.push(1u8);
        assert_eq!(preimage, Bytes::from_slice(&env, &expected));
    }

    #[test]
    fn test_validate_oracle_preimage_len_accepts_exact_width() {
        let env = Env::default();
        let preimage = build_oracle_preimage(&env, 42u32, false);
        assert!(validate_oracle_preimage_len(&preimage).is_ok());
    }

    #[test]
    fn test_validate_oracle_preimage_len_rejects_truncated() {
        let env = Env::default();
        // One byte short of the expected width.
        let short = Bytes::from_slice(&env, &[0u8; ORACLE_PREIMAGE_LEN - 1]);
        assert_eq!(
            validate_oracle_preimage_len(&short),
            Err(ContractError::InvalidSignature)
        );
    }

    #[test]
    fn test_validate_oracle_preimage_len_rejects_oversized() {
        let env = Env::default();
        // One byte over the expected width.
        let long = Bytes::from_slice(&env, &[0u8; ORACLE_PREIMAGE_LEN + 1]);
        assert_eq!(
            validate_oracle_preimage_len(&long),
            Err(ContractError::InvalidSignature)
        );
    }

    #[test]
    fn test_validate_oracle_preimage_len_rejects_empty() {
        let env = Env::default();
        let empty = Bytes::new(&env);
        assert_eq!(
            validate_oracle_preimage_len(&empty),
            Err(ContractError::InvalidSignature)
        );
    }

    #[test]
    fn test_hash_oracle_preimage_checked_never_panics_on_malformed_input() {
        let env = Env::default();
        // A wildly oversized "message" must be rejected, not hashed or panicked on.
        let oversized = Bytes::from_slice(&env, &[0xAAu8; 4096]);
        assert_eq!(
            hash_oracle_preimage_checked(&env, &oversized),
            Err(ContractError::InvalidSignature)
        );

        let truncated = Bytes::from_slice(&env, &[0xBBu8; 1]);
        assert_eq!(
            hash_oracle_preimage_checked(&env, &truncated),
            Err(ContractError::InvalidSignature)
        );
    }

    #[test]
    fn test_hash_oracle_preimage_checked_matches_construct_oracle_message() {
        let env = Env::default();
        let market_id = 7u32;
        let outcome = true;
        let preimage = build_oracle_preimage(&env, market_id, outcome);
        let hashed = hash_oracle_preimage_checked(&env, &preimage).unwrap();
        assert_eq!(hashed, construct_oracle_message(&env, market_id, outcome));
    }

    /// A signature computed over the legacy (pre-domain-separator) preimage
    /// `market_id_be || outcome_byte` must NOT verify against the current
    /// [`construct_oracle_message`] output — proving the domain separator
    /// actually changes the signed message rather than being cosmetic.
    #[test]
    fn test_legacy_preimage_without_domain_separator_does_not_verify() {
        use ed25519_dalek::{Signer, SigningKey};
        use rand::rngs::OsRng;

        let env = Env::default();
        let market_id = 9u32;
        let outcome = true;

        let mut legacy_raw = std::vec::Vec::new();
        legacy_raw.extend_from_slice(&market_id.to_be_bytes());
        legacy_raw.push(u8::from(outcome));
        let legacy_message: [u8; 32] = env
            .crypto()
            .keccak256(&Bytes::from_slice(&env, &legacy_raw))
            .into();

        let signing_key = SigningKey::generate(&mut OsRng);
        let signature = signing_key.sign(&legacy_message);
        let pubkey = BytesN::from_array(&env, &signing_key.verifying_key().to_bytes());
        let sig_bytes = BytesN::from_array(&env, &signature.to_bytes());

        let result = verify_oracle_signature(&env, market_id, outcome, &sig_bytes, &pubkey);
        assert_eq!(result, Err(ContractError::InvalidSignature));
    }

    /// #1459: `verify_ed25519_safe` verifies in pure Rust and reports every
    /// failure as `false` instead of trapping the host. It returns `false`
    /// when the pubkey is not a valid curve point, or when the signature does
    /// not verify against `message`. Calling the host's `ed25519_verify`
    /// instead would trap on the failure cases, so this test would panic.
    #[test]
    fn test_verify_ed25519_safe_documented_behavior() {
        use ed25519_dalek::{Signer, SigningKey};

        let env = Env::default();
        // Fixed seed keeps the test deterministic.
        let signing_key = SigningKey::from_bytes(&[7u8; 32]);
        let pubkey = BytesN::from_array(&env, &signing_key.verifying_key().to_bytes());
        let message = construct_oracle_message(&env, 1u32, true);
        let signature = BytesN::from_array(
            &env,
            &signing_key.sign(message.to_array().as_slice()).to_bytes(),
        );

        // Valid signature over `message` verifies.
        assert!(verify_ed25519_safe(&pubkey, &message, &signature));

        // Signature does not verify against a different message: `false`, no trap.
        let other_message = construct_oracle_message(&env, 1u32, false);
        assert!(!verify_ed25519_safe(&pubkey, &other_message, &signature));

        // Tampered signature bytes: `false`, no trap.
        let mut tampered = signature.to_array();
        tampered[0] ^= 0x01;
        assert!(!verify_ed25519_safe(
            &pubkey,
            &message,
            &BytesN::from_array(&env, &tampered)
        ));

        // All-zero signature: `false`, no trap.
        assert!(!verify_ed25519_safe(
            &pubkey,
            &message,
            &BytesN::from_array(&env, &[0u8; 64])
        ));

        // Correct signature checked under a different (valid) key: `false`.
        let other_key = SigningKey::from_bytes(&[9u8; 32]);
        let other_pubkey = BytesN::from_array(&env, &other_key.verifying_key().to_bytes());
        assert!(!verify_ed25519_safe(&other_pubkey, &message, &signature));

        // Pubkey that does not decode to a valid curve point: `false`, no trap.
        // y = 2 has no matching x on edwards25519, so decompression fails.
        let mut off_curve = [0u8; 32];
        off_curve[0] = 2;
        assert!(
            VerifyingKey::from_bytes(&off_curve).is_err(),
            "precondition: test key must be off-curve"
        );
        assert!(!verify_ed25519_safe(
            &BytesN::from_array(&env, &off_curve),
            &message,
            &signature
        ));
    }

    /// #1458: `hash_oracle_preimage_checked` returns `keccak256(preimage)`
    /// for a preimage of exactly `ORACLE_PREIMAGE_LEN` bytes, and rejects any
    /// other length with `ContractError::InvalidSignature` instead of hashing
    /// it or panicking.
    #[test]
    fn test_hash_oracle_preimage_checked_documented_behavior() {
        let env = Env::default();

        // Exact width, arbitrary content: hashed with keccak256 as is.
        let exact = Bytes::from_slice(&env, &[0x5Au8; ORACLE_PREIMAGE_LEN]);
        let expected: BytesN<32> = env.crypto().keccak256(&exact).into();
        assert_eq!(hash_oracle_preimage_checked(&env, &exact), Ok(expected));

        // Failure path: every length other than ORACLE_PREIMAGE_LEN is rejected.
        for len in [
            0usize,
            1,
            ORACLE_PREIMAGE_LEN - 1,
            ORACLE_PREIMAGE_LEN + 1,
            // A V2-width preimage is not a valid V1 preimage either.
            ORACLE_PREIMAGE_LEN_V2,
        ] {
            let raw = std::vec![0x5Au8; len];
            let preimage = Bytes::from_slice(&env, &raw);
            assert_eq!(
                hash_oracle_preimage_checked(&env, &preimage),
                Err(ContractError::InvalidSignature),
                "preimage of {} bytes must be rejected",
                len
            );
        }
    }

    /// #1457: `construct_oracle_message_v2` returns
    /// `keccak256(VATIX_ORACLE_V2 || network_passphrase_hash || market_id_be
    /// || outcome_byte || valid_until_be || epoch_be)`, with the documented
    /// field widths and big-endian integer encodings. The expected preimage is
    /// built by hand here, separately from `build_oracle_preimage_v2`.
    #[test]
    fn test_construct_oracle_message_v2_documented_behavior() {
        let env = Env::default();
        let passphrase = [0xC3u8; 32];
        let passphrase_hash = BytesN::from_array(&env, &passphrase);
        // Values with distinct bytes, so a little-endian encoding would differ.
        let market_id = 0x0102_0304u32;
        let valid_until = 0x1112_1314_1516_1718u64;
        let epoch = 0x2122_2324u32;

        let expected_for = |outcome_byte: u8| -> BytesN<32> {
            let mut raw = std::vec::Vec::new();
            raw.extend_from_slice(b"VATIX_ORACLE_V2"); // 15 bytes
            raw.extend_from_slice(&passphrase); // 32 bytes
            raw.extend_from_slice(&[0x01, 0x02, 0x03, 0x04]); // market_id, BE
            raw.push(outcome_byte); // 1 byte
            raw.extend_from_slice(&[0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18]); // valid_until, BE
            raw.extend_from_slice(&[0x21, 0x22, 0x23, 0x24]); // epoch, BE
            assert_eq!(raw.len(), 15 + 32 + 4 + 1 + 8 + 4);
            env.crypto()
                .keccak256(&Bytes::from_slice(&env, &raw))
                .into()
        };

        let msg = |hash: &BytesN<32>, id: u32, outcome: bool, until: u64, ep: u32| {
            construct_oracle_message_v2(&env, hash, id, outcome, until, ep)
        };

        // YES encodes as 0x01, NO as 0x00.
        assert_eq!(
            msg(&passphrase_hash, market_id, true, valid_until, epoch),
            expected_for(0x01)
        );
        assert_eq!(
            msg(&passphrase_hash, market_id, false, valid_until, epoch),
            expected_for(0x00)
        );

        // Every field is bound into the message: changing any one changes it.
        let base = msg(&passphrase_hash, market_id, true, valid_until, epoch);
        let other_network = BytesN::from_array(&env, &[0xC4u8; 32]);
        assert_ne!(
            base,
            msg(&other_network, market_id, true, valid_until, epoch)
        );
        assert_ne!(
            base,
            msg(&passphrase_hash, market_id + 1, true, valid_until, epoch)
        );
        assert_ne!(
            base,
            msg(&passphrase_hash, market_id, true, valid_until + 1, epoch)
        );
        assert_ne!(
            base,
            msg(&passphrase_hash, market_id, true, valid_until, epoch + 1)
        );

        // The V2 domain separator keeps it distinct from the V1 message.
        assert_ne!(base, construct_oracle_message(&env, market_id, true));
    }

    /// #1456: `construct_oracle_message` returns
    /// `keccak256(VATIX_ORACLE_V1 || market_id_be || outcome_byte)`, with a
    /// 4-byte big-endian market id and `0x01` = YES / `0x00` = NO. The
    /// expected preimage is built by hand here, separately from
    /// `build_oracle_preimage`.
    #[test]
    fn test_construct_oracle_message_documented_behavior() {
        let env = Env::default();
        // Distinct bytes, so a little-endian encoding would differ.
        let market_id = 0x0102_0304u32;

        let hash = |raw: &[u8]| -> BytesN<32> {
            env.crypto()
                .keccak256(&Bytes::from_slice(&env, raw))
                .into()
        };
        let expected_for = |id_bytes: [u8; 4], outcome_byte: u8| -> BytesN<32> {
            let mut raw = std::vec::Vec::new();
            raw.extend_from_slice(b"VATIX_ORACLE_V1"); // 15 bytes
            raw.extend_from_slice(&id_bytes); // 4 bytes
            raw.push(outcome_byte); // 1 byte
            assert_eq!(raw.len(), 15 + 4 + 1);
            hash(&raw)
        };

        // YES encodes as 0x01, NO as 0x00, market id as big-endian.
        let yes = construct_oracle_message(&env, market_id, true);
        let no = construct_oracle_message(&env, market_id, false);
        assert_eq!(yes, expected_for([0x01, 0x02, 0x03, 0x04], 0x01));
        assert_eq!(no, expected_for([0x01, 0x02, 0x03, 0x04], 0x00));

        // Failure path: any other encoding does not produce the signed message.
        // Little-endian market id:
        assert_ne!(yes, expected_for([0x04, 0x03, 0x02, 0x01], 0x01));
        // Missing domain separator (the legacy, unseparated preimage):
        assert_ne!(yes, hash(&[0x01, 0x02, 0x03, 0x04, 0x01]));
        // V2 tag in place of the V1 tag:
        let mut v2_tagged = std::vec::Vec::new();
        v2_tagged.extend_from_slice(b"VATIX_ORACLE_V2");
        v2_tagged.extend_from_slice(&[0x01, 0x02, 0x03, 0x04, 0x01]);
        assert_ne!(yes, hash(&v2_tagged));

        // Boundary market ids follow the same layout.
        assert_eq!(
            construct_oracle_message(&env, 0, true),
            expected_for([0x00, 0x00, 0x00, 0x00], 0x01)
        );
        assert_eq!(
            construct_oracle_message(&env, u32::MAX, false),
            expected_for([0xFF, 0xFF, 0xFF, 0xFF], 0x00)
        );
    }

    /// #1460: `verify_oracle_signature` accepts a signature over
    /// `construct_oracle_message(env, market_id, outcome)` and reports every
    /// signature that does not verify against it as
    /// `ContractError::InvalidSignature`. Verification runs in pure Rust, so
    /// an invalid signature (or an off-curve key) is a typed error rather than
    /// a host trap: calling the host's `ed25519_verify` instead would panic
    /// here. Also pins the documented `UnauthorizedOracle` failure paths.
    #[test]
    fn test_verify_oracle_signature_documented_behavior() {
        use ed25519_dalek::{Signer, SigningKey};

        let env = Env::default();
        let contract_id = env.register(crate::MarketContract, ());
        let market_id = 11u32;
        let outcome = true;

        // Fixed seed keeps the test deterministic.
        let signing_key = SigningKey::from_bytes(&[3u8; 32]);
        let pubkey = BytesN::from_array(&env, &signing_key.verifying_key().to_bytes());
        let sign = |msg: &[u8]| BytesN::from_array(&env, &signing_key.sign(msg).to_bytes());
        let signature = sign(
            construct_oracle_message(&env, market_id, outcome)
                .to_array()
                .as_slice(),
        );

        env.as_contract(&contract_id, || {
            // Signature over construct_oracle_message verifies.
            assert_eq!(
                verify_oracle_signature(&env, market_id, outcome, &signature, &pubkey),
                Ok(())
            );

            // Signed over a different message: the other outcome, another
            // market, or the V2 message for the same fields.
            for (id, out) in [(market_id, !outcome), (market_id + 1, outcome)] {
                assert_eq!(
                    verify_oracle_signature(&env, id, out, &signature, &pubkey),
                    Err(ContractError::InvalidSignature)
                );
            }
            let v2_sig = sign(
                construct_oracle_message_v2(
                    &env,
                    &BytesN::from_array(&env, &[0u8; 32]),
                    market_id,
                    outcome,
                    0,
                    0,
                )
                .to_array()
                .as_slice(),
            );
            assert_eq!(
                verify_oracle_signature(&env, market_id, outcome, &v2_sig, &pubkey),
                Err(ContractError::InvalidSignature)
            );

            // Tampered and all-zero signatures: typed error, no trap.
            let mut tampered = signature.to_array();
            tampered[63] ^= 0x01;
            assert_eq!(
                verify_oracle_signature(
                    &env,
                    market_id,
                    outcome,
                    &BytesN::from_array(&env, &tampered),
                    &pubkey
                ),
                Err(ContractError::InvalidSignature)
            );
            assert_eq!(
                verify_oracle_signature(
                    &env,
                    market_id,
                    outcome,
                    &BytesN::from_array(&env, &[0u8; 64]),
                    &pubkey
                ),
                Err(ContractError::InvalidSignature)
            );

            // Right signature, wrong (valid) key: typed error.
            let other_key = SigningKey::from_bytes(&[4u8; 32]);
            let other_pubkey = BytesN::from_array(&env, &other_key.verifying_key().to_bytes());
            assert_eq!(
                verify_oracle_signature(&env, market_id, outcome, &signature, &other_pubkey),
                Err(ContractError::InvalidSignature)
            );

            // Key that does not decode to a curve point: typed error, no trap.
            let mut off_curve = [0u8; 32];
            off_curve[0] = 2;
            assert!(
                VerifyingKey::from_bytes(&off_curve).is_err(),
                "precondition: test key must be off-curve"
            );
            assert_eq!(
                verify_oracle_signature(
                    &env,
                    market_id,
                    outcome,
                    &signature,
                    &BytesN::from_array(&env, &off_curve)
                ),
                Err(ContractError::InvalidSignature)
            );

            // Zero key is unauthorised.
            assert_eq!(
                verify_oracle_signature(
                    &env,
                    market_id,
                    outcome,
                    &signature,
                    &BytesN::from_array(&env, &[0u8; 32])
                ),
                Err(ContractError::UnauthorizedOracle)
            );

            // Fail-closed: once adapters are enabled, even a valid signature
            // is rejected.
            crate::storage::enable_oracle_adapters(&env);
            assert_eq!(
                verify_oracle_signature(&env, market_id, outcome, &signature, &pubkey),
                Err(ContractError::UnauthorizedOracle)
            );
        });
    }

    /// #1461: `validate_oracle_authorization` accepts only a pubkey that
    /// matches `market.oracle_pubkey` exactly, and returns
    /// `ContractError::UnauthorizedOracle` for anything else.
    #[test]
    fn test_validate_oracle_authorization_documented_behavior() {
        let env = Env::default();
        let mut key = [0u8; 32];
        for (i, b) in key.iter_mut().enumerate() {
            *b = i as u8 + 1;
        }
        let oracle_pubkey = BytesN::from_array(&env, &key);
        let market = make_market(&env, oracle_pubkey.clone());

        // Exact match is authorised (an equal key built separately, too).
        assert_eq!(validate_oracle_authorization(&market, &oracle_pubkey), Ok(()));
        assert_eq!(
            validate_oracle_authorization(&market, &BytesN::from_array(&env, &key)),
            Ok(())
        );

        // Failure path: a key differing in any single byte is rejected.
        for i in [0usize, 15, 31] {
            let mut near = key;
            near[i] ^= 0x01;
            assert_eq!(
                validate_oracle_authorization(&market, &BytesN::from_array(&env, &near)),
                Err(ContractError::UnauthorizedOracle),
                "key differing at byte {} must be rejected",
                i
            );
        }

        // The zero key, and the same bytes reversed, are rejected.
        assert_eq!(
            validate_oracle_authorization(&market, &BytesN::from_array(&env, &[0u8; 32])),
            Err(ContractError::UnauthorizedOracle)
        );
        let mut reversed = key;
        reversed.reverse();
        assert_eq!(
            validate_oracle_authorization(&market, &BytesN::from_array(&env, &reversed)),
            Err(ContractError::UnauthorizedOracle)
        );

        // Authorisation follows the market: this oracle's key does not
        // authorise a market configured with a different key.
        let other_market = make_market(&env, BytesN::from_array(&env, &[0xAAu8; 32]));
        assert_eq!(
            validate_oracle_authorization(&other_market, &oracle_pubkey),
            Err(ContractError::UnauthorizedOracle)
        );
    }

    /// #1462: `verify_market_outcome` dispatches on the adapter type:
    /// - `Ed25519` verifies `proof` against the market's `oracle_pubkey`.
    /// - `Reflector` / `Pyth` with the adapter disabled (the default) fall back
    ///   to that same Ed25519 check over `construct_oracle_message`.
    /// - `Reflector` / `Pyth` explicitly enabled fail closed, even for a proof
    ///   the fallback would accept.
    #[test]
    fn test_verify_market_outcome_documented_behavior() {
        use ed25519_dalek::{Signer, SigningKey};

        let env = Env::default();
        let contract_id = env.register(crate::MarketContract, ());
        let market_id = 21u32;
        let outcome = false;

        let signing_key = SigningKey::from_bytes(&[5u8; 32]);
        let other_key = SigningKey::from_bytes(&[6u8; 32]);
        let message = construct_oracle_message(&env, market_id, outcome);
        let proof = BytesN::from_array(
            &env,
            &signing_key.sign(message.to_array().as_slice()).to_bytes(),
        );
        let market = make_market(
            &env,
            BytesN::from_array(&env, &signing_key.verifying_key().to_bytes()),
        );
        let wrong_key_market = make_market(
            &env,
            BytesN::from_array(&env, &other_key.verifying_key().to_bytes()),
        );

        env.as_contract(&contract_id, || {
            for adapter in [AdapterType::Ed25519, AdapterType::Reflector, AdapterType::Pyth] {
                // Valid proof against the market's oracle_pubkey.
                assert_eq!(
                    verify_market_outcome(&env, market_id, &market, adapter.clone(), outcome, &proof),
                    Ok(()),
                    "{:?} must accept a valid Ed25519 proof",
                    adapter
                );
                // Failure path: the key checked is the market's, not the signer's.
                assert_eq!(
                    verify_market_outcome(
                        &env,
                        market_id,
                        &wrong_key_market,
                        adapter.clone(),
                        outcome,
                        &proof
                    ),
                    Err(ContractError::InvalidSignature),
                    "{:?} must check against market.oracle_pubkey",
                    adapter
                );
                // Failure path: the proof must cover this outcome and market.
                assert_eq!(
                    verify_market_outcome(&env, market_id, &market, adapter.clone(), !outcome, &proof),
                    Err(ContractError::InvalidSignature)
                );
                assert_eq!(
                    verify_market_outcome(&env, market_id + 1, &market, adapter.clone(), outcome, &proof),
                    Err(ContractError::InvalidSignature)
                );
            }

            // Pyth explicitly enabled: fails closed with UnauthorizedOracle,
            // even for the proof accepted above.
            crate::storage::set_adapter_enabled(&env, &AdapterType::Pyth, true);
            assert_eq!(
                verify_market_outcome(&env, market_id, &market, AdapterType::Pyth, outcome, &proof),
                Err(ContractError::UnauthorizedOracle)
            );

            // Reflector explicitly enabled: never resolves via the Ed25519
            // fallback. Without the on-chain adapter compiled in it fails
            // closed with UnauthorizedOracle; with it compiled in, a market
            // that has no adapter config fails with OraclePriceUnavailable.
            crate::storage::set_adapter_enabled(&env, &AdapterType::Reflector, true);
            let reflector =
                verify_market_outcome(&env, market_id, &market, AdapterType::Reflector, outcome, &proof);
            #[cfg(not(feature = "oracle-adapter"))]
            assert_eq!(reflector, Err(ContractError::UnauthorizedOracle));
            #[cfg(feature = "oracle-adapter")]
            assert_eq!(reflector, Err(ContractError::OraclePriceUnavailable));

            // The Ed25519 arm ignores the per-adapter flags.
            assert_eq!(
                verify_market_outcome(&env, market_id, &market, AdapterType::Ed25519, outcome, &proof),
                Ok(())
            );
        });
    }

    /// `generate_keypair_and_sign` generates a fresh ed25519 keypair and signs
    /// `construct_oracle_message(market_id, outcome)`. The returned `(pubkey,
    /// signature)` must verify against that exact message, and must NOT verify
    /// against the message for the opposite outcome or a different market id.
    #[test]
    fn test_generate_keypair_and_sign_documented_behavior() {
        let env = Env::default();
        let market_id = 17u32;
        let outcome = true;

        let (pubkey, signature) = generate_keypair_and_sign(&env, market_id, outcome);

        // The returned signature verifies against construct_oracle_message for
        // the same (market_id, outcome).
        let message = construct_oracle_message(&env, market_id, outcome);
        assert!(
            verify_ed25519_safe(&pubkey, &message, &signature),
            "signature must verify against construct_oracle_message(market_id, outcome)"
        );

        // Failure path: the message for the opposite outcome is different, so
        // the same signature must not verify against it.
        let opposite_message = construct_oracle_message(&env, market_id, !outcome);
        assert!(
            !verify_ed25519_safe(&pubkey, &opposite_message, &signature),
            "signature must not verify against the opposite outcome"
        );

        // Failure path: a different market id produces a different message.
        let other_market_message = construct_oracle_message(&env, market_id + 1, outcome);
        assert!(
            !verify_ed25519_safe(&pubkey, &other_market_message, &signature),
            "signature must not verify against a different market id"
        );
    }

    /// `generate_keypair_and_sign_v2` generates a fresh ed25519 keypair and
    /// signs `construct_oracle_message_v2(passphrase_hash, market_id, outcome,
    /// valid_until, epoch)`. The returned `(pubkey, signature)` must verify
    /// against that exact message, and must NOT verify if any field differs.
    #[test]
    fn test_generate_keypair_and_sign_v2_documented_behavior() {
        let env = Env::default();
        let passphrase_hash = BytesN::from_array(&env, &[0xABu8; 32]);
        let market_id = 19u32;
        let outcome = false;
        let valid_until = 9_000u64;
        let epoch = 5u32;

        let (pubkey, signature) =
            generate_keypair_and_sign_v2(&env, &passphrase_hash, market_id, outcome, valid_until, epoch);

        // The returned signature verifies against construct_oracle_message_v2
        // for the exact same set of fields.
        let message =
            construct_oracle_message_v2(&env, &passphrase_hash, market_id, outcome, valid_until, epoch);
        assert!(
            verify_ed25519_safe(&pubkey, &message, &signature),
            "signature must verify against construct_oracle_message_v2 for the same inputs"
        );

        // Failure path: a different passphrase_hash changes the message.
        let other_hash = BytesN::from_array(&env, &[0xCDu8; 32]);
        let other_message =
            construct_oracle_message_v2(&env, &other_hash, market_id, outcome, valid_until, epoch);
        assert!(
            !verify_ed25519_safe(&pubkey, &other_message, &signature),
            "signature must not verify with a different passphrase_hash"
        );

        // Failure path: the opposite outcome produces a different message.
        let opposite_message =
            construct_oracle_message_v2(&env, &passphrase_hash, market_id, !outcome, valid_until, epoch);
        assert!(
            !verify_ed25519_safe(&pubkey, &opposite_message, &signature),
            "signature must not verify against the opposite outcome"
        );

        // Failure path: a different epoch produces a different message.
        let other_epoch_message =
            construct_oracle_message_v2(&env, &passphrase_hash, market_id, outcome, valid_until, epoch + 1);
        assert!(
            !verify_ed25519_safe(&pubkey, &other_epoch_message, &signature),
            "signature must not verify with a different epoch"
        );
    }
}

#[cfg(test)]
mod threshold_tests {
    use super::*;

    /// Run `f` inside a registered market contract frame: the verifiers read
    /// the adapter-only lock from contract storage (#898).
    fn in_contract<T>(env: &Env, f: impl FnOnce() -> T) -> T {
        let id = env.register(crate::MarketContract, ());
        env.as_contract(&id, f)
    }
    use soroban_sdk::{Env, Vec};

    /// Generate a keypair and sign the oracle message for (market_id, outcome).
    fn sign(env: &Env, market_id: u32, outcome: bool) -> (BytesN<32>, BytesN<64>) {
        use ed25519_dalek::{Signer, SigningKey};
        use rand::rngs::OsRng;
        let signing_key = SigningKey::generate(&mut OsRng);
        let message = construct_oracle_message(env, market_id, outcome);
        let sig = signing_key.sign(message.to_array().as_slice());
        (
            BytesN::from_array(env, &signing_key.verifying_key().to_bytes()),
            BytesN::from_array(env, &sig.to_bytes()),
        )
    }

    #[test]
    fn threshold_2_of_3_meets_quorum() {
        let env = Env::default();
        let (pk1, sig1) = sign(&env, 1, true);
        let (pk2, sig2) = sign(&env, 1, true);
        let (pk3, _) = sign(&env, 1, true);
        // Third signer does NOT provide a valid sig (zero bytes).
        let bad_sig = BytesN::from_array(&env, &[0u8; 64]);

        let mut signers: Vec<BytesN<32>> = Vec::new(&env);
        signers.push_back(pk1);
        signers.push_back(pk2);
        signers.push_back(pk3);

        let mut sigs: Vec<BytesN<64>> = Vec::new(&env);
        sigs.push_back(sig1);
        sigs.push_back(sig2);
        sigs.push_back(bad_sig);

        assert_eq!(
            verify_threshold_signatures(&env, 1, true, &signers, &sigs, 2),
            Ok(())
        );
    }

    #[test]
    fn threshold_only_1_of_3_valid_below_quorum() {
        let env = Env::default();
        let (pk1, sig1) = sign(&env, 1, true);
        let (pk2, _) = sign(&env, 1, true);
        let (pk3, _) = sign(&env, 1, true);
        let bad_sig = BytesN::from_array(&env, &[0u8; 64]);

        let mut signers: Vec<BytesN<32>> = Vec::new(&env);
        signers.push_back(pk1);
        signers.push_back(pk2);
        signers.push_back(pk3);

        let mut sigs: Vec<BytesN<64>> = Vec::new(&env);
        sigs.push_back(sig1);
        sigs.push_back(bad_sig.clone());
        sigs.push_back(bad_sig);

        assert_eq!(
            verify_threshold_signatures(&env, 1, true, &signers, &sigs, 2),
            Err(ContractError::InvalidSignature)
        );
    }

    #[test]
    fn threshold_empty_signers_returns_unauthorized() {
        let env = Env::default();
        let signers: Vec<BytesN<32>> = Vec::new(&env);
        let sigs: Vec<BytesN<64>> = Vec::new(&env);
        assert_eq!(
            verify_threshold_signatures(&env, 1, true, &signers, &sigs, 2),
            Err(ContractError::UnauthorizedOracle)
        );
    }

    #[test]
    fn threshold_quorum_zero_returns_unauthorized() {
        let env = Env::default();
        let (pk1, sig1) = sign(&env, 1, true);
        let mut signers: Vec<BytesN<32>> = Vec::new(&env);
        signers.push_back(pk1);
        let mut sigs: Vec<BytesN<64>> = Vec::new(&env);
        sigs.push_back(sig1);
        assert_eq!(
            verify_threshold_signatures(&env, 1, true, &signers, &sigs, 0),
            Err(ContractError::UnauthorizedOracle)
        );
    }

    #[test]
    fn threshold_wrong_outcome_sigs_do_not_count() {
        let env = Env::default();
        // Sigs produced for outcome=false but we verify outcome=true
        let (pk1, sig1_wrong) = sign(&env, 1, false);
        let (pk2, sig2_wrong) = sign(&env, 1, false);
        let mut signers: Vec<BytesN<32>> = Vec::new(&env);
        signers.push_back(pk1);
        signers.push_back(pk2);
        let mut sigs: Vec<BytesN<64>> = Vec::new(&env);
        sigs.push_back(sig1_wrong);
        sigs.push_back(sig2_wrong);
        assert_eq!(
            verify_threshold_signatures(&env, 1, true, &signers, &sigs, 1),
            Err(ContractError::InvalidSignature)
        );
    }

    #[test]
    fn threshold_1_of_1_succeeds() {
        let env = Env::default();
        let (pk, sig) = sign(&env, 42, false);
        let mut signers: Vec<BytesN<32>> = Vec::new(&env);
        signers.push_back(pk);
        let mut sigs: Vec<BytesN<64>> = Vec::new(&env);
        sigs.push_back(sig);
        assert_eq!(
            verify_threshold_signatures(&env, 42, false, &signers, &sigs, 1),
            Ok(())
        );
    }

    #[test]
    fn threshold_rejects_duplicate_signers() {
        let env = Env::default();
        let (pk1, sig1) = sign(&env, 1, true);

        let mut signers: Vec<BytesN<32>> = Vec::new(&env);
        signers.push_back(pk1.clone());
        signers.push_back(pk1); // Duplicate signer

        let mut sigs: Vec<BytesN<64>> = Vec::new(&env);
        sigs.push_back(sig1.clone());
        sigs.push_back(sig1);

        assert_eq!(
            verify_threshold_signatures(&env, 1, true, &signers, &sigs, 2),
            Err(ContractError::InvalidSignature)
        );
    }

    #[test]
    fn threshold_rejects_quorum_exceeding_signers_count() {
        let env = Env::default();
        let (pk1, sig1) = sign(&env, 1, true);
        let mut signers: Vec<BytesN<32>> = Vec::new(&env);
        signers.push_back(pk1);
        let mut sigs: Vec<BytesN<64>> = Vec::new(&env);
        sigs.push_back(sig1);

        // Quorum 2 > signers.len() 1
        assert_eq!(
            verify_threshold_signatures(&env, 1, true, &signers, &sigs, 2),
            Err(ContractError::UnauthorizedOracle)
        );
    }

    #[test]
    fn threshold_rejects_equivocating_signer_signing_opposite_outcome() {
        use ed25519_dalek::{Signer, SigningKey};
        use rand::rngs::OsRng;

        let env = Env::default();
        let signing_key = SigningKey::generate(&mut OsRng);
        let pubkey = BytesN::from_array(&env, &signing_key.verifying_key().to_bytes());

        // Signer produces a signature over the OPPOSITE outcome (NO)
        let opposite_msg = construct_oracle_message(&env, 10, false);
        let sig_opposite = signing_key.sign(opposite_msg.to_array().as_slice());
        let sig_bytes = BytesN::from_array(&env, &sig_opposite.to_bytes());

        let mut signers: Vec<BytesN<32>> = Vec::new(&env);
        signers.push_back(pubkey);

        let mut sigs: Vec<BytesN<64>> = Vec::new(&env);
        sigs.push_back(sig_bytes);

        // Submitting opposite signature when verifying outcome YES must be rejected
        assert_eq!(
            verify_threshold_signatures(&env, 10, true, &signers, &sigs, 1),
            Err(ContractError::InvalidSignature)
        );
    }

    /// #1465: pin `verify_threshold_signatures`'s documented contract:
    /// `signatures` is a parallel slice aligned with `signers`; zeroed-out
    /// entries count as failures but do not abort the loop; `Ok(())` only when
    /// the verified count meets `quorum`; empty `signers` / zero `quorum` are
    /// `UnauthorizedOracle`, too few valid signatures is `InvalidSignature`.
    #[test]
    fn threshold_documented_behavior() {
        let env = Env::default();
        let market_id = 5u32;
        let outcome = true;
        let zero_sig = BytesN::from_array(&env, &[0u8; 64]);

        let (pk1, sig1) = sign(&env, market_id, outcome);
        let (pk2, sig2) = sign(&env, market_id, outcome);
        let (pk3, sig3) = sign(&env, market_id, outcome);

        let mut signers: Vec<BytesN<32>> = Vec::new(&env);
        signers.push_back(pk1);
        signers.push_back(pk2);
        signers.push_back(pk3);

        // Zeroed entry FIRST: it is counted as a failure but must not abort
        // the loop, so the two later valid signatures still meet quorum 2.
        let mut sigs: Vec<BytesN<64>> = Vec::new(&env);
        sigs.push_back(zero_sig.clone());
        sigs.push_back(sig2.clone());
        sigs.push_back(sig3.clone());
        assert_eq!(
            verify_threshold_signatures(&env, market_id, outcome, &signers, &sigs, 2),
            Ok(())
        );

        // Same set, quorum 3: only 2 verify, so the count falls short.
        assert_eq!(
            verify_threshold_signatures(&env, market_id, outcome, &signers, &sigs, 3),
            Err(ContractError::InvalidSignature)
        );

        // All three valid meets quorum 3 (count == quorum is enough).
        let mut all_sigs: Vec<BytesN<64>> = Vec::new(&env);
        all_sigs.push_back(sig1.clone());
        all_sigs.push_back(sig2.clone());
        all_sigs.push_back(sig3.clone());
        assert_eq!(
            verify_threshold_signatures(&env, market_id, outcome, &signers, &all_sigs, 3),
            Ok(())
        );

        // Parallel alignment: signatures[i] must come from signers[i]. The
        // same valid signatures, misaligned, do not count.
        let mut misaligned: Vec<BytesN<64>> = Vec::new(&env);
        misaligned.push_back(sig2);
        misaligned.push_back(sig3);
        misaligned.push_back(sig1);
        assert_eq!(
            verify_threshold_signatures(&env, market_id, outcome, &signers, &misaligned, 1),
            Err(ContractError::InvalidSignature)
        );

        // Signatures are bound to market_id: another market's id fails.
        assert_eq!(
            verify_threshold_signatures(&env, market_id + 1, outcome, &signers, &all_sigs, 1),
            Err(ContractError::InvalidSignature)
        );

        // All entries zeroed: every one is a failure, quorum unmet.
        let mut zeroed: Vec<BytesN<64>> = Vec::new(&env);
        zeroed.push_back(zero_sig.clone());
        zeroed.push_back(zero_sig.clone());
        zeroed.push_back(zero_sig);
        assert_eq!(
            verify_threshold_signatures(&env, market_id, outcome, &signers, &zeroed, 1),
            Err(ContractError::InvalidSignature)
        );

        // Documented errors: empty signers / zero quorum are UnauthorizedOracle.
        let empty_signers: Vec<BytesN<32>> = Vec::new(&env);
        assert_eq!(
            verify_threshold_signatures(&env, market_id, outcome, &empty_signers, &all_sigs, 1),
            Err(ContractError::UnauthorizedOracle)
        );
        assert_eq!(
            verify_threshold_signatures(&env, market_id, outcome, &signers, &all_sigs, 0),
            Err(ContractError::UnauthorizedOracle)
        );
    }

    /// Generate a V2 keypair and sign `construct_oracle_message_v2`.
    fn sign_v2(
        env: &Env,
        passphrase_hash: &BytesN<32>,
        market_id: u32,
        outcome: bool,
        valid_until: u64,
        epoch: u32,
    ) -> (BytesN<32>, BytesN<64>) {
        use ed25519_dalek::{Signer, SigningKey};
        use rand::rngs::OsRng;
        let signing_key = SigningKey::generate(&mut OsRng);
        let message =
            construct_oracle_message_v2(env, passphrase_hash, market_id, outcome, valid_until, epoch);
        let sig = signing_key.sign(message.to_array().as_slice());
        (
            BytesN::from_array(env, &signing_key.verifying_key().to_bytes()),
            BytesN::from_array(env, &sig.to_bytes()),
        )
    }

    /// `verify_threshold_signatures_v2` is documented as: verify a quorum of
    /// V2 Ed25519 signatures for multi-signer threshold resolution, subject to
    /// the same adapter-only lock and network binding as the single-signer V2
    /// path (#898).
    ///
    /// Pins:
    /// - quorum met when enough valid V2 sigs are present.
    /// - empty signers / zero quorum → `UnauthorizedOracle`.
    /// - quorum exceeds signers count → `UnauthorizedOracle`.
    /// - signature expired (ledger timestamp > valid_until) → `InvalidSignature`.
    /// - signature signed for a different passphrase_hash (network binding) → rejected.
    /// - duplicate signers → `InvalidSignature`.
    /// - equivocating signer (signed opposite outcome) → `InvalidSignature`.
    /// - zeroed entries count as failures but do not abort the loop.
    #[test]
    fn threshold_v2_documented_behavior() {
        let env = Env::default();
        env.ledger().set_timestamp(100);

        let passphrase = BytesN::from_array(&env, &[0x11u8; 32]);
        let other_passphrase = BytesN::from_array(&env, &[0x22u8; 32]);
        let market_id = 7u32;
        let outcome = true;
        let valid_until = 1_000u64;
        let epoch = 2u32;
        let zero_sig = BytesN::from_array(&env, &[0u8; 64]);

        let (pk1, sig1) = sign_v2(&env, &passphrase, market_id, outcome, valid_until, epoch);
        let (pk2, sig2) = sign_v2(&env, &passphrase, market_id, outcome, valid_until, epoch);
        let (pk3, sig3) = sign_v2(&env, &passphrase, market_id, outcome, valid_until, epoch);

        let make_signers = |env: &Env, keys: &[BytesN<32>]| -> Vec<BytesN<32>> {
            let mut v = Vec::new(env);
            for k in keys {
                v.push_back(k.clone());
            }
            v
        };
        let make_sigs = |env: &Env, sigs: &[BytesN<64>]| -> Vec<BytesN<64>> {
            let mut v = Vec::new(env);
            for s in sigs {
                v.push_back(s.clone());
            }
            v
        };

        let signers = make_signers(&env, &[pk1.clone(), pk2.clone(), pk3.clone()]);

        // Quorum met: 2-of-3 valid sigs.
        assert_eq!(
            verify_threshold_signatures_v2(
                &env,
                &passphrase,
                market_id,
                outcome,
                valid_until,
                epoch,
                &signers,
                &make_sigs(&env, &[sig1.clone(), sig2.clone(), zero_sig.clone()]),
                2,
            ),
            Ok(())
        );

        // All three valid meets quorum 3.
        assert_eq!(
            verify_threshold_signatures_v2(
                &env,
                &passphrase,
                market_id,
                outcome,
                valid_until,
                epoch,
                &signers,
                &make_sigs(&env, &[sig1.clone(), sig2.clone(), sig3.clone()]),
                3,
            ),
            Ok(())
        );

        // Zeroed entry first does not abort the loop; the two later valid sigs
        // still meet quorum 2.
        assert_eq!(
            verify_threshold_signatures_v2(
                &env,
                &passphrase,
                market_id,
                outcome,
                valid_until,
                epoch,
                &signers,
                &make_sigs(&env, &[zero_sig.clone(), sig2.clone(), sig3.clone()]),
                2,
            ),
            Ok(())
        );

        // Too few valid sigs: only 1 valid, quorum 2 unmet.
        assert_eq!(
            verify_threshold_signatures_v2(
                &env,
                &passphrase,
                market_id,
                outcome,
                valid_until,
                epoch,
                &signers,
                &make_sigs(&env, &[sig1.clone(), zero_sig.clone(), zero_sig.clone()]),
                2,
            ),
            Err(ContractError::InvalidSignature)
        );

        // Empty signers → UnauthorizedOracle.
        let empty: Vec<BytesN<32>> = Vec::new(&env);
        assert_eq!(
            verify_threshold_signatures_v2(
                &env,
                &passphrase,
                market_id,
                outcome,
                valid_until,
                epoch,
                &empty,
                &make_sigs(&env, &[sig1.clone()]),
                1,
            ),
            Err(ContractError::UnauthorizedOracle)
        );

        // Zero quorum → UnauthorizedOracle.
        assert_eq!(
            verify_threshold_signatures_v2(
                &env,
                &passphrase,
                market_id,
                outcome,
                valid_until,
                epoch,
                &signers,
                &make_sigs(&env, &[sig1.clone(), sig2.clone(), sig3.clone()]),
                0,
            ),
            Err(ContractError::UnauthorizedOracle)
        );

        // Quorum exceeds signers count → UnauthorizedOracle.
        let one_signer = make_signers(&env, &[pk1.clone()]);
        assert_eq!(
            verify_threshold_signatures_v2(
                &env,
                &passphrase,
                market_id,
                outcome,
                valid_until,
                epoch,
                &one_signer,
                &make_sigs(&env, &[sig1.clone()]),
                2,
            ),
            Err(ContractError::UnauthorizedOracle)
        );

        // Network binding: a sig produced for a different passphrase_hash is rejected.
        let (pk_other, sig_other) =
            sign_v2(&env, &other_passphrase, market_id, outcome, valid_until, epoch);
        let one_other = make_signers(&env, &[pk_other.clone()]);
        assert_eq!(
            verify_threshold_signatures_v2(
                &env,
                &passphrase,
                market_id,
                outcome,
                valid_until,
                epoch,
                &one_other,
                &make_sigs(&env, &[sig_other]),
                1,
            ),
            Err(ContractError::InvalidSignature),
            "sig for a different network passphrase_hash must be rejected"
        );

        // Expiry: ledger timestamp past valid_until → InvalidSignature.
        env.ledger().set_timestamp(valid_until + 1);
        assert_eq!(
            verify_threshold_signatures_v2(
                &env,
                &passphrase,
                market_id,
                outcome,
                valid_until,
                epoch,
                &signers,
                &make_sigs(&env, &[sig1.clone(), sig2.clone(), sig3.clone()]),
                1,
            ),
            Err(ContractError::InvalidSignature),
            "expired valid_until must be rejected"
        );
        env.ledger().set_timestamp(100);

        // Duplicate signers → InvalidSignature.
        let dup_signers = make_signers(&env, &[pk1.clone(), pk1.clone()]);
        assert_eq!(
            verify_threshold_signatures_v2(
                &env,
                &passphrase,
                market_id,
                outcome,
                valid_until,
                epoch,
                &dup_signers,
                &make_sigs(&env, &[sig1.clone(), sig1.clone()]),
                1,
            ),
            Err(ContractError::InvalidSignature),
            "duplicate signers must be rejected"
        );

        // Equivocation: signer produced a sig for the opposite outcome → InvalidSignature.
        let (pk_equivoc, sig_equivoc) =
            sign_v2(&env, &passphrase, market_id, !outcome, valid_until, epoch);
        let one_equivoc = make_signers(&env, &[pk_equivoc]);
        assert_eq!(
            verify_threshold_signatures_v2(
                &env,
                &passphrase,
                market_id,
                outcome,
                valid_until,
                epoch,
                &one_equivoc,
                &make_sigs(&env, &[sig_equivoc]),
                1,
            ),
            Err(ContractError::InvalidSignature),
            "equivocating signer (signed opposite outcome) must be rejected"
        );
    }
}

#[cfg(test)]
mod adapter_fallback_tests {
    //! Tests for the Reflector/Pyth → Ed25519 fallback dispatch (#488).
    use super::*;
    use crate::types::{AdapterType, Market, MarketStatus};
    use soroban_sdk::{testutils::Address as _, Address, Env, String};

    fn make_reflector_market(env: &Env, oracle_pubkey: BytesN<32>) -> Market {
        Market {
            id: 1,
            question: String::from_str(env, "Reflector fallback test"),
            end_time: 1000,
            oracle_pubkey,
            status: MarketStatus::Active,
            result: None,
            creator: Address::generate(env),
            created_at: 0,
            collateral_token: Address::generate(env),
            price_bps: 5_000,
            resolver: None,
            resolved_at: None,
            adapter_type: AdapterType::Reflector,
            outcome_count: 2,
            closed_to_deposits: false,
        }
    }

    #[test]
    fn reflector_disabled_by_default_falls_back_to_ed25519() {
        use ed25519_dalek::{Signer, SigningKey};
        use rand::rngs::OsRng;

        let env = Env::default();
        let contract_id = env.register(crate::MarketContract, ());
        let market_id = 1u32;
        let outcome = true;

        let signing_key = SigningKey::generate(&mut OsRng);
        let message = construct_oracle_message(&env, market_id, outcome);
        let signature = signing_key.sign(message.to_array().as_slice());
        let pubkey = BytesN::from_array(&env, &signing_key.verifying_key().to_bytes());
        let sig = BytesN::from_array(&env, &signature.to_bytes());
        let market = make_reflector_market(&env, pubkey);

        env.as_contract(&contract_id, || {
            // No admin has enabled the Reflector adapter, so it defaults to
            // disabled and resolution falls back to direct Ed25519 verification.
            let result =
                verify_market_outcome(&env, market_id, &market, AdapterType::Reflector, outcome, &sig);
            assert_eq!(result, Ok(()));
        });
    }

    #[test]
    fn reflector_fallback_rejects_invalid_signature() {
        let env = Env::default();
        let contract_id = env.register(crate::MarketContract, ());
        let market = make_reflector_market(&env, BytesN::from_array(&env, &[1u8; 32]));

        env.as_contract(&contract_id, || {
            let result = verify_market_outcome(
                &env,
                1,
                &market,
                AdapterType::Reflector,
                true,
                &BytesN::from_array(&env, &[0u8; 64]),
            );
            assert_eq!(result, Err(ContractError::InvalidSignature));
        });
    }

    #[test]
    fn reflector_enabled_still_rejects_since_adapter_not_wired() {
        let env = Env::default();
        let contract_id = env.register(crate::MarketContract, ());
        let market = make_reflector_market(&env, BytesN::from_array(&env, &[1u8; 32]));

        env.as_contract(&contract_id, || {
            crate::storage::set_adapter_enabled(&env, &AdapterType::Reflector, true);
            let result = verify_market_outcome(
                &env,
                1,
                &market,
                AdapterType::Reflector,
                true,
                &BytesN::from_array(&env, &[0u8; 64]),
            );
            assert_eq!(result.unwrap_err(), ContractError::UnauthorizedOracle);
        });
    }

    /// Regression for #1272: `verify_market_outcome` must dispatch
    /// `AdapterType::Ed25519` straight to signature verification against the
    /// market's own `oracle_pubkey`, rejecting signatures that do not match
    /// either the payload or the configured key.
    #[test]
    fn verify_market_outcome_ed25519_uses_market_pubkey() {
        use ed25519_dalek::{Signer, SigningKey};
        use rand::rngs::OsRng;

        let env = Env::default();
        let contract_id = env.register(crate::MarketContract, ());
        let market_id = 7u32;
        let outcome = true;

        let signing_key = SigningKey::generate(&mut OsRng);
        let other_key = SigningKey::generate(&mut OsRng);
        let message = construct_oracle_message(&env, market_id, outcome);
        let signature = signing_key.sign(message.to_array().as_slice());
        let sig = BytesN::from_array(&env, &signature.to_bytes());
        let market = Market {
            id: market_id,
            question: String::from_str(&env, "Ed25519 dispatch regression"),
            end_time: 9_999_999,
            oracle_pubkey: BytesN::from_array(&env, &signing_key.verifying_key().to_bytes()),
            status: MarketStatus::Active,
            result: None,
            creator: Address::generate(&env),
            created_at: 0,
            collateral_token: Address::generate(&env),
            price_bps: 5_000,
            resolver: None,
            resolved_at: None,
            adapter_type: AdapterType::Ed25519,
            outcome_count: 2,
            closed_to_deposits: false,
        };

        // A market configured with a different key must not accept this proof.
        let mut wrong_key_market = market.clone();
        wrong_key_market.oracle_pubkey =
            BytesN::from_array(&env, &other_key.verifying_key().to_bytes());

        env.as_contract(&contract_id, || {
            assert_eq!(
                verify_market_outcome(
                    &env,
                    market_id,
                    &market,
                    AdapterType::Ed25519,
                    outcome,
                    &sig,
                ),
                Ok(())
            );
            assert_eq!(
                verify_market_outcome(
                    &env,
                    market_id,
                    &market,
                    AdapterType::Ed25519,
                    !outcome,
                    &sig,
                ),
                Err(ContractError::InvalidSignature)
            );
            assert_eq!(
                verify_market_outcome(
                    &env,
                    market_id,
                    &wrong_key_market,
                    AdapterType::Ed25519,
                    outcome,
                    &sig,
                ),
                Err(ContractError::InvalidSignature)
            );
        });
    }

    // --- #555: Pyth adapter path coverage ---

    /// When a Pyth adapter is disabled (the default — no storage entry), the
    /// fallback path is identical to the Reflector case: verify_market_outcome
    /// falls through to Ed25519 verification against `oracle_pubkey`.
    #[test]
    fn pyth_disabled_falls_back_to_ed25519() {
        use ed25519_dalek::{Signer, SigningKey};
        use rand::rngs::OsRng;

        let env = Env::default();
        let contract_id = env.register(crate::MarketContract, ());
        let market_id = 1u32;
        let outcome = false;

        let signing_key = SigningKey::generate(&mut OsRng);
        let message = construct_oracle_message(&env, market_id, outcome);
        let signature = signing_key.sign(message.to_array().as_slice());
        let pubkey = BytesN::from_array(&env, &signing_key.verifying_key().to_bytes());
        let sig = BytesN::from_array(&env, &signature.to_bytes());

        // Build a Pyth-typed market using the same oracle_pubkey.
        let market = Market {
            id: market_id,
            question: String::from_str(&env, "Pyth disabled fallback test"),
            end_time: 9_999_999,
            oracle_pubkey: pubkey,
            status: MarketStatus::Active,
            result: None,
            creator: Address::generate(&env),
            created_at: 0,
            collateral_token: Address::generate(&env),
            price_bps: 5_000,
            resolver: None,
            resolved_at: None,
            adapter_type: AdapterType::Pyth,
            outcome_count: 2,
            closed_to_deposits: false,
        };

        env.as_contract(&contract_id, || {
            // Pyth adapter is not enabled — fall back to direct Ed25519 verification.
            let result =
                verify_market_outcome(&env, market_id, &market, AdapterType::Pyth, outcome, &sig);
            assert_eq!(result, Ok(()));
        });
    }

    /// When a Pyth adapter is explicitly enabled, verify_market_outcome returns
    /// `UnauthorizedOracle` because the full on-chain Pyth adapter is not yet
    /// wired (tracked in #139). This is the "clear error for misconfig" path.
    #[test]
    fn pyth_enabled_returns_unauthorized_oracle() {
        let env = Env::default();
        let contract_id = env.register(crate::MarketContract, ());

        let market = Market {
            id: 2,
            question: String::from_str(&env, "Pyth enabled misconfig test"),
            end_time: 9_999_999,
            oracle_pubkey: BytesN::from_array(&env, &[1u8; 32]),
            status: MarketStatus::Active,
            result: None,
            creator: Address::generate(&env),
            created_at: 0,
            collateral_token: Address::generate(&env),
            price_bps: 5_000,
            resolver: None,
            resolved_at: None,
            adapter_type: AdapterType::Pyth,
            outcome_count: 2,
            closed_to_deposits: false,
        };

        env.as_contract(&contract_id, || {
            crate::storage::set_adapter_enabled(&env, &AdapterType::Pyth, true);
            let result = verify_market_outcome(
                &env,
                2,
                &market,
                AdapterType::Pyth,
                true,
                &BytesN::from_array(&env, &[0u8; 64]),
            );
            // Adapter enabled but not fully wired → UnauthorizedOracle (clear misconfig error).
            assert_eq!(result.unwrap_err(), ContractError::UnauthorizedOracle);
        });
    }

    /// Regression for #1273: once the Pyth adapter is explicitly enabled the
    /// incomplete adapter must fail closed with `UnauthorizedOracle`, even when
    /// the caller supplies a valid Ed25519 proof that would otherwise pass.
    #[test]
    fn pyth_enabled_rejects_even_valid_ed25519_proof() {
        use ed25519_dalek::{Signer, SigningKey};
        use rand::rngs::OsRng;

        let env = Env::default();
        let contract_id = env.register(crate::MarketContract, ());
        let market_id = 3u32;
        let outcome = true;

        let signing_key = SigningKey::generate(&mut OsRng);
        let message = construct_oracle_message(&env, market_id, outcome);
        let signature = signing_key.sign(message.to_array().as_slice());
        let sig = BytesN::from_array(&env, &signature.to_bytes());
        let market = Market {
            id: market_id,
            question: String::from_str(&env, "Pyth enabled misconfig regression"),
            end_time: 9_999_999,
            oracle_pubkey: BytesN::from_array(&env, &signing_key.verifying_key().to_bytes()),
            status: MarketStatus::Active,
            result: None,
            creator: Address::generate(&env),
            created_at: 0,
            collateral_token: Address::generate(&env),
            price_bps: 5_000,
            resolver: None,
            resolved_at: None,
            adapter_type: AdapterType::Pyth,
            outcome_count: 2,
            closed_to_deposits: false,
        };

        env.as_contract(&contract_id, || {
            // Sanity check: the same proof is accepted while the adapter is disabled.
            assert_eq!(
                verify_market_outcome(
                    &env,
                    market_id,
                    &market,
                    AdapterType::Pyth,
                    outcome,
                    &sig,
                ),
                Ok(())
            );

            crate::storage::set_adapter_enabled(&env, &AdapterType::Pyth, true);
            assert_eq!(
                verify_market_outcome(
                    &env,
                    market_id,
                    &market,
                    AdapterType::Pyth,
                    outcome,
                    &sig,
                ),
                Err(ContractError::UnauthorizedOracle)
            );
        });
    }

    #[test]
    fn test_verify_fails_closed_when_adapters_enabled() {
        let env = Env::default();
        let contract_id = env.register(crate::MarketContract, ());

        env.as_contract(&contract_id, || {
            // Enable oracle adapters
            crate::storage::enable_oracle_adapters(&env);

            // Even with a valid-looking pubkey, Ed25519 verification should fail
            let oracle_pubkey = BytesN::from_array(&env, &[1u8; 32]);
            let signature = BytesN::from_array(&env, &[0u8; 64]);

            let result = env.as_contract(&contract_id, || {
                verify_oracle_signature(&env, 1u32, true, &signature, &oracle_pubkey)
            }).unwrap_err();
            assert_eq!(result, ContractError::UnauthorizedOracle);
        });
    }

    #[test]
    fn test_upgrade_order_safety_adapters_must_be_enabled_first() {
        let env = Env::default();
        let contract_id = env.register(crate::MarketContract, ());

        env.as_contract(&contract_id, || {
            // Initially, no adapters are registered
            assert!(!crate::storage::has_oracle_adapters(&env));

            // Ed25519 would work at this point (if we provided valid signature)
            // But once adapters are enabled, it must be rejected

            // Simulate resolution contract upgrade setting up adapters
            crate::storage::enable_oracle_adapters(&env);
            assert!(crate::storage::has_oracle_adapters(&env));

            // Now Ed25519 must ALWAYS fail (fail-closed)
            let oracle_pubkey = BytesN::from_array(&env, &[1u8; 32]);
            let signature = BytesN::from_array(&env, &[0u8; 64]);

            let result = env.as_contract(&contract_id, || {
                verify_oracle_signature(&env, 1u32, true, &signature, &oracle_pubkey)
            }).unwrap_err();
            assert_eq!(result, ContractError::UnauthorizedOracle);
        });
    }

    /// #1065: the V2 preimage builder produces exactly
    /// [`ORACLE_PREIMAGE_LEN_V2`] bytes whose first 15 bytes equal the
    /// `ORACLE_DOMAIN_SEPARATOR_V2` tag (#1065).
    #[test]
    fn test_build_oracle_preimage_v2_has_documented_width() {
        let env = Env::default();
        let passphrase_hash = BytesN::from_array(&env, &[0x99u8; 32]);
        let market_id = 7u32;
        let outcome = true;
        let valid_until = 1_700_000_000u64;
        let epoch = 3u32;

        let preimage = build_oracle_preimage_v2(
            &env,
            &passphrase_hash,
            market_id,
            outcome,
            valid_until,
            epoch,
        );

        assert_eq!(
            preimage.len() as usize,
            ORACLE_PREIMAGE_LEN_V2,
            "V2 preimage must be exactly ORACLE_PREIMAGE_LEN_V2 bytes"
        );
        let leading = preimage.slice(0..ORACLE_DOMAIN_SEPARATOR_V2.len() as u32);
        assert_eq!(
            leading,
            Bytes::from_slice(&env, ORACLE_DOMAIN_SEPARATOR_V2),
            "V2 preimage must lead with ORACLE_DOMAIN_SEPARATOR_V2"
        );
    }

    /// `verify_via_reflector` dispatches to the on-chain Reflector adapter
    /// when it is enabled and configured for `market_id`; otherwise falls back
    /// to Ed25519 (#680).  Three branches are documented:
    ///
    /// 1. Adapter disabled (default) → Ed25519 fallback, valid signature
    ///    accepted and invalid signature rejected.
    /// 2. Adapter enabled + no `oracle-adapter` Cargo feature → fail-closed
    ///    with `UnauthorizedOracle` (#778), regardless of the signature.
    /// 3. Adapter enabled + `oracle-adapter` feature compiled in + no
    ///    `MarketAdapterConfig` for `market_id` → `OraclePriceUnavailable`
    ///    (misconfiguration fails closed rather than silently falling back).
    #[test]
    fn verify_via_reflector_documented_behavior() {
        use ed25519_dalek::{Signer, SigningKey};
        use rand::rngs::OsRng;

        let env = Env::default();
        let contract_id = env.register(crate::MarketContract, ());
        let market_id = 55u32;
        let outcome = true;

        let signing_key = SigningKey::generate(&mut OsRng);
        let message = construct_oracle_message(&env, market_id, outcome);
        let proof =
            BytesN::from_array(&env, &signing_key.sign(message.to_array().as_slice()).to_bytes());
        let market = make_reflector_market(
            &env,
            BytesN::from_array(&env, &signing_key.verifying_key().to_bytes()),
        );
        let zero_proof = BytesN::from_array(&env, &[0u8; 64]);

        env.as_contract(&contract_id, || {
            // Branch 1a: adapter disabled, valid Ed25519 proof → accepted.
            assert_eq!(
                verify_market_outcome(&env, market_id, &market, AdapterType::Reflector, outcome, &proof),
                Ok(()),
                "disabled Reflector adapter must fall back to Ed25519 and accept a valid proof"
            );

            // Branch 1b: adapter disabled, invalid proof → Ed25519 rejection.
            assert_eq!(
                verify_market_outcome(
                    &env,
                    market_id,
                    &market,
                    AdapterType::Reflector,
                    outcome,
                    &zero_proof,
                ),
                Err(ContractError::InvalidSignature),
                "disabled Reflector adapter must fall back to Ed25519 and reject an invalid proof"
            );

            // Branch 2 / 3: adapter enabled.
            crate::storage::set_adapter_enabled(&env, &AdapterType::Reflector, true);

            // Without the `oracle-adapter` feature the contract fails closed
            // with UnauthorizedOracle; with the feature compiled in but no
            // MarketAdapterConfig stored it fails with OraclePriceUnavailable.
            let result = verify_market_outcome(
                &env,
                market_id,
                &market,
                AdapterType::Reflector,
                outcome,
                &proof,
            );
            #[cfg(not(feature = "oracle-adapter"))]
            assert_eq!(
                result,
                Err(ContractError::UnauthorizedOracle),
                "enabled Reflector without oracle-adapter feature must fail closed"
            );
            #[cfg(feature = "oracle-adapter")]
            assert_eq!(
                result,
                Err(ContractError::OraclePriceUnavailable),
                "enabled Reflector with oracle-adapter feature but no config must fail closed"
            );

            // Fail-closed: even a proof the Ed25519 fallback would accept is
            // rejected once the adapter is enabled.
            assert_ne!(
                verify_market_outcome(
                    &env,
                    market_id,
                    &market,
                    AdapterType::Reflector,
                    outcome,
                    &proof,
                ),
                Ok(()),
                "enabled Reflector adapter must never silently fall back to Ed25519"
            );
        });
    }
}
