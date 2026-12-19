#![allow(dead_code)]

//! Oracle adapter interface — feature-gated stub for issue #139.
//!
//! Provides an `OracleAdapter` trait that abstracts over the existing
//! Ed25519 single-signer path, the Reflector on-chain oracle, and Pyth.
//! The Reflector adapter is fully implemented; Pyth remains a stub.
//! See docs/adr-001-oracle-adapter.md for the design rationale and testnet
//! comparison.
//!
//! **Reviewed for #717**: "Pyth remains a stub" describes `verify_market_outcome`
//! in `oracle.rs`, which intentionally never dispatches to [`PythAdapter`]
//! (it fails closed with `UnauthorizedOracle` whenever the Pyth adapter is
//! enabled — see #680's commit message: full wiring needs the live entrypoint's
//! `proof: BytesN<64>` ABI to accept a variable-length VAA instead, tracked
//! separately). [`PythAdapter::verify_outcome`] itself, in isolation, is
//! *not* a stub: it already does the real submit-then-read VAA sequence
//! (`update_price_feeds` then `get_price`) and already rejects an empty
//! `proof` before making any cross-contract call. The test suite's
//! `MockPyth::get_price` now panics if called before `update_price_feeds`,
//! so that call-ordering guarantee — not just the final resolved outcome —
//! is regression-tested.
//!
//! # no_std / Soroban note
//! `dyn OracleAdapter` requires heap allocation and is unavailable in this
//! `#![no_std]` crate.  Callers should either monomorphise over a concrete
//! adapter type (`impl OracleAdapter`) or use the [`AnyAdapter`] enum for
//! runtime dispatch without an allocator.

use crate::error::ContractError;
use soroban_sdk::{contracttype, Address, Bytes, BytesN, Env, IntoVal, Symbol, Val, Vec};

/// Maximum age, in seconds, that a Reflector or Pyth price observation may
/// have before it is rejected as stale (#682). Both adapters read a
/// timestamp/publish_time alongside the price but previously never checked
/// it, so a disconnected or slow-to-update oracle node could have a market
/// resolve against an arbitrarily old price. One hour is a pragmatic default
/// — generous enough for normal Reflector/Pyth update cadences, tight enough
/// to block a stuck feed from silently resolving a market.
pub const MAX_PRICE_AGE_SECONDS: u64 = 3_600;

// ---------------------------------------------------------------------------
// Asset type used by Reflector (#379)
// ---------------------------------------------------------------------------

/// Identifies the asset to query from the Reflector oracle.
///
/// Matches the Reflector contract's `Asset` enum exactly so that
/// cross-contract serialisation succeeds.
///
/// **Reviewed for #716**: variant names, order, and field types were checked
/// directly against `reflector-network/reflector-contract`'s own `Asset`
/// definition (`Stellar(Address)` / `Other(Symbol)`) — this enum matches it
/// exactly, so there is no serialisation mismatch here. Soroban's
/// `#[contracttype]` derive encodes an enum variant by its `Symbol` name
/// (not positional index), so a mismatched *variant name* is what would
/// actually cause `lastprice` to always return `UnauthorizedOracle`-style
/// failures; a mismatched field type or missing variant would, respectively,
/// fail to deserialise or panic. None of those apply here.
#[contracttype]
#[derive(Clone, Debug)]
pub enum Asset {
    /// A Stellar-native SAC token identified by its issuer address.
    Stellar(Address),
    /// Any other asset identified by a 4-byte symbol (e.g. `symbol_short!("BTC")`).
    Other(soroban_sdk::Symbol),
}

// ---------------------------------------------------------------------------
// Trait
// ---------------------------------------------------------------------------

/// Adapter-agnostic interface for resolving a prediction-market outcome.
///
/// Each implementor bridges between the contract's binary `(market_id,
/// outcome)` model and a specific oracle provider's on-chain proof mechanism.
pub trait OracleAdapter {
    /// Verify that `outcome` is the correct resolution for `market_id`.
    ///
    /// `proof` carries adapter-specific evidence:
    /// - [`Ed25519Adapter`]: exactly 64 bytes — the Ed25519 signature produced
    ///   by the market's stored oracle key over
    ///   `keccak256("VATIX_ORACLE_V1" || market_id_be || outcome_byte)`.
    /// - [`ReflectorAdapter`]: empty (`Bytes::new`); the adapter fetches the
    ///   price on-chain from the Reflector contract.
    /// - [`PythAdapter`]: raw Wormhole VAA bytes containing the price
    ///   attestation; the adapter submits them to the Pyth receiver contract
    ///   before reading the verified price.
    ///
    /// # Errors
    /// Returns [`ContractError::InvalidSignature`] or
    /// [`ContractError::UnauthorizedOracle`] on verification failure.
    fn verify_outcome(
        &self,
        env: &Env,
        market_id: u32,
        outcome: bool,
        proof: &Bytes,
    ) -> Result<(), ContractError>;
}

// ---------------------------------------------------------------------------
// Ed25519 adapter — wraps the existing single-signer path
// ---------------------------------------------------------------------------

/// Wraps the existing Ed25519 single-signer path as an [`OracleAdapter`].
///
/// `proof` must be exactly 64 bytes (the Ed25519 signature).  Delegates to
/// [`crate::oracle::verify_oracle_signature`] so behaviour is identical to
/// the pre-adapter code path.
pub struct Ed25519Adapter<'a> {
    pub oracle_pubkey: &'a BytesN<32>,
}

impl<'a> OracleAdapter for Ed25519Adapter<'a> {
    fn verify_outcome(
        &self,
        env: &Env,
        market_id: u32,
        outcome: bool,
        proof: &Bytes,
    ) -> Result<(), ContractError> {
        let sig: BytesN<64> =
            BytesN::try_from(proof.clone()).map_err(|_| ContractError::InvalidSignature)?;
        crate::oracle::verify_oracle_signature(env, market_id, outcome, &sig, self.oracle_pubkey)
    }
}

// ---------------------------------------------------------------------------
// Reflector adapter
// ---------------------------------------------------------------------------

/// Adapter for the [Reflector](https://reflector.network) on-chain price oracle.
///
/// Reflector is a Stellar-native, threshold-multisig federated oracle (7
/// independent nodes).  Integration is a single synchronous cross-contract
/// call within the same ledger — no off-chain keeper is required.
///
/// # How resolution works
/// 1. `verify_outcome` calls `lastprice(asset)` on the Reflector contract.
/// 2. Reflector returns `Option<PriceData>` — `None` if no price is available.
/// 3. The fetched price is compared against `resolution_price`:
///    - `price >= resolution_price` → expected outcome is `true` (YES)
///    - `price <  resolution_price` → expected outcome is `false` (NO)
/// 4. If the passed `outcome` matches the derived result, `Ok(())` is returned;
///    otherwise `Err(ContractError::InvalidSignature)`.
///
/// # `proof` parameter
/// Must be empty (`Bytes::new`).  The adapter fetches all data it needs
/// directly from the Reflector contract; no caller-supplied proof is required.
///
/// # Stale / disconnected prices
/// When Reflector's `lastprice` returns `None` the adapter returns
/// [`ContractError::OraclePriceUnavailable`] so callers receive a typed,
/// recoverable error rather than a generic failure.
///
/// # Testnet contract (2026-06-20)
/// `CAZP4SMCQX7L6O42AT4GLLRRSFDXPXS7IH7MMHZ52QWUQBFPXFQVMGQ`
pub struct ReflectorAdapter {
    /// Address of the Reflector contract on the target network.
    pub contract_id: Address,
    /// Asset to query.  Use `Asset::Other(symbol_short!("BTC"))` for
    /// non-native assets and `Asset::Stellar(issuer_address)` for SAC tokens.
    pub asset: Asset,
    /// Price threshold in Reflector's native units (7 decimal places;
    /// 1 USD = 10_000_000).  Markets resolve YES when
    /// `lastprice >= resolution_price`.
    pub resolution_price: i128,
}

impl OracleAdapter for ReflectorAdapter {
    fn verify_outcome(
        &self,
        env: &Env,
        _market_id: u32,
        outcome: bool,
        _proof: &Bytes,
    ) -> Result<(), ContractError> {
        // Call `lastprice(asset)` on the Reflector contract.
        // Reflector returns `Option<PriceData>` where PriceData = { price: i128, timestamp: u64 }.
        // When the oracle has no recent price for the asset it returns None.
        let args: Vec<Val> = soroban_sdk::vec![env, self.asset.clone().into_val(env)];
        let price_data: Option<ReflectorPriceData> =
            env.invoke_contract(&self.contract_id, &Symbol::new(env, "lastprice"), args);

        let data = price_data.ok_or(ContractError::OraclePriceUnavailable)?;

        // Reject stale prices (#682): a price observation older than
        // `MAX_PRICE_AGE_SECONDS` must not be used to resolve a market, even
        // though Reflector returned `Some(..)` rather than `None`.
        let now = env.ledger().timestamp();
        if now.saturating_sub(data.timestamp) > MAX_PRICE_AGE_SECONDS {
            return Err(ContractError::StalePrice);
        }

        // YES when price >= threshold, NO otherwise.
        let resolved_yes = data.price >= self.resolution_price;
        if resolved_yes != outcome {
            return Err(ContractError::InvalidSignature);
        }
        Ok(())
    }
}

/// Mirror of the `PriceData` struct returned by the Reflector contract.
///
/// Field names and order must match the Reflector contract's XDR encoding so
/// that cross-contract deserialisation succeeds.
#[contracttype]
#[derive(Clone)]
pub struct ReflectorPriceData {
    /// Price in Reflector's native units (7 decimal places; 1 USD = 10_000_000).
    pub price: i128,
    /// Unix timestamp (seconds) of the price observation.
    pub timestamp: u64,
}

// ---------------------------------------------------------------------------
// Pyth adapter
// ---------------------------------------------------------------------------

/// Mirror of the `Price` contracttype returned by the Pyth Soroban receiver.
///
/// Field names and order must match the Pyth contract's XDR encoding exactly
/// so that cross-contract deserialisation succeeds. See the Pyth Network
/// Soroban receiver contract source for the canonical definition.
#[contracttype]
struct PythPrice {
    /// Raw price value. Divide by `10^abs(exp)` to get a decimal price.
    price: i64,
    /// Confidence interval around `price`, in the same fixed-point units.
    conf: u64,
    /// Exponent: number of decimal places (usually negative, e.g. `-8`).
    exp: i32,
    /// Unix timestamp (seconds) when Pyth published this price.
    publish_time: u64,
}

/// Adapter for the [Pyth Network](https://pyth.network) cross-chain price oracle.
///
/// Pyth on Soroban uses a pull model:
/// 1. The resolution caller passes raw Wormhole VAA bytes in `proof`.
/// 2. The adapter submits them to the Pyth receiver contract via
///    `update_price_feeds`, which verifies the Wormhole signatures and stores
///    the attested price on-chain.
/// 3. The adapter then reads the verified price back via `get_price` using the
///    configured `price_feed_id` and compares it against `resolution_price`.
///
/// Testnet receiver contract (Stellar testnet, 2026-06-20):
/// `HDWN46CTTXDZ5L5SWKQFUU25L5R2L6XNMCPDWP34PZMBVQJMZAPDVSN`
pub struct PythAdapter {
    /// Address of the Pyth Soroban receiver contract on the target network.
    pub contract_id: Address,
    /// 32-byte Pyth price-feed ID for the asset this market tracks.
    pub price_feed_id: BytesN<32>,
    /// Price threshold in the same fixed-point integer units as `PythPrice.price`.
    /// The outcome resolves YES when `get_price().price >= resolution_price`.
    pub resolution_price: i64,
}

impl OracleAdapter for PythAdapter {
    /// Submits the VAA in `proof` to the Pyth receiver, reads back the verified
    /// price, and checks whether `outcome` matches the price-derived resolution.
    ///
    /// Returns [`ContractError::InvalidSignature`] when:
    /// - `proof` is empty (no VAA to submit), or
    /// - the derived outcome (`price >= resolution_price`) does not match `outcome`.
    fn verify_outcome(
        &self,
        env: &Env,
        _market_id: u32,
        outcome: bool,
        proof: &Bytes,
    ) -> Result<(), ContractError> {
        if proof.is_empty() {
            return Err(ContractError::InvalidSignature);
        }

        // Step 1 — submit VAA to Pyth receiver so it stores the verified price.
        let update_args: Vec<Val> = soroban_sdk::vec![env, proof.clone().into_val(env)];
        let _: () = env.invoke_contract(
            &self.contract_id,
            &Symbol::new(env, "update_price_feeds"),
            update_args,
        );

        // Step 2 — read the verified price for this feed.
        let price_args: Vec<Val> = soroban_sdk::vec![env, self.price_feed_id.clone().into_val(env)];
        let price_data: PythPrice = env.invoke_contract(
            &self.contract_id,
            &Symbol::new(env, "get_price"),
            price_args,
        );

        // Reject stale prices (#682) — same staleness gate as Reflector,
        // using Pyth's `publish_time` field.
        let now = env.ledger().timestamp();
        if now.saturating_sub(price_data.publish_time) > MAX_PRICE_AGE_SECONDS {
            return Err(ContractError::StalePrice);
        }

        let resolved_yes = price_data.price >= self.resolution_price;
        if resolved_yes != outcome {
            return Err(ContractError::InvalidSignature);
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Runtime-dispatch enum (no heap required)
// ---------------------------------------------------------------------------

/// Runtime-dispatch wrapper over the three adapter variants.
///
/// Use this when the adapter kind is determined at runtime but `dyn
/// OracleAdapter` is unavailable (no heap in `#![no_std]`).
pub enum AnyAdapter<'a> {
    Ed25519(Ed25519Adapter<'a>),
    Reflector(ReflectorAdapter),
    Pyth(PythAdapter),
}

impl<'a> OracleAdapter for AnyAdapter<'a> {
    fn verify_outcome(
        &self,
        env: &Env,
        market_id: u32,
        outcome: bool,
        proof: &Bytes,
    ) -> Result<(), ContractError> {
        match self {
            AnyAdapter::Ed25519(a) => a.verify_outcome(env, market_id, outcome, proof),
            AnyAdapter::Reflector(a) => a.verify_outcome(env, market_id, outcome, proof),
            AnyAdapter::Pyth(a) => a.verify_outcome(env, market_id, outcome, proof),
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use soroban_sdk::{contract, contractimpl, testutils::Ledger as _, Env};

    #[test]
    fn ed25519_verify_outcome_checks_proof_length_market_outcome_and_key() {
        use ed25519_dalek::{Signer, SigningKey};

        let env = Env::default();
        let contract_id = env.register(crate::MarketContract, ());
        let market_id = 0x0102_0304;
        let key = SigningKey::from_bytes(&[42; 32]);
        let oracle_pubkey = BytesN::from_array(&env, &key.verifying_key().to_bytes());
        let digest = env.crypto().keccak256(&Bytes::from_slice(
            &env,
            b"VATIX_ORACLE_V1\x01\x02\x03\x04\x01",
        ));
        let signature = key.sign(&digest.to_array()).to_bytes();
        let proof = Bytes::from_slice(&env, &signature);
        let adapter = AnyAdapter::Ed25519(Ed25519Adapter {
            oracle_pubkey: &oracle_pubkey,
        });

        env.as_contract(&contract_id, || {
            assert_eq!(
                adapter.verify_outcome(&env, market_id, true, &proof),
                Ok(())
            );
            for invalid_proof in [
                Bytes::from_slice(&env, &signature[..63]),
                Bytes::from_slice(&env, &[0; 64]),
            ] {
                assert_eq!(
                    adapter.verify_outcome(&env, market_id, true, &invalid_proof),
                    Err(ContractError::InvalidSignature)
                );
            }
            assert_eq!(
                adapter.verify_outcome(&env, market_id + 1, true, &proof),
                Err(ContractError::InvalidSignature)
            );
            assert_eq!(
                adapter.verify_outcome(&env, market_id, false, &proof),
                Err(ContractError::InvalidSignature)
            );

            let unauthorized = Ed25519Adapter {
                oracle_pubkey: &BytesN::from_array(&env, &[0; 32]),
            };
            assert_eq!(
                unauthorized.verify_outcome(&env, market_id, true, &proof),
                Err(ContractError::UnauthorizedOracle)
            );
        });
    }

    // ---- Mock Pyth receiver contract ----

    /// A minimal mock of the Pyth Soroban receiver for unit tests.
    /// Registered in the Soroban test environment so that `invoke_contract`
    /// resolves without network I/O or Wormhole validation.
    #[contract]
    struct MockPyth;

    #[contractimpl]
    impl MockPyth {
        pub fn set_price(env: Env, price: i64) {
            env.storage()
                .instance()
                .set(&soroban_sdk::symbol_short!("price"), &price);
        }

        /// Like [`set_price`] but also controls the `publish_time` returned
        /// by `get_price`, so tests can exercise the `MAX_PRICE_AGE_SECONDS`
        /// staleness boundary (#1015).
        pub fn set_price_with_publish_time(env: Env, price: i64, publish_time: u64) {
            env.storage()
                .instance()
                .set(&soroban_sdk::symbol_short!("price"), &price);
            env.storage()
                .instance()
                .set(&soroban_sdk::symbol_short!("pubt"), &publish_time);
        }

        /// Number of times `update_price_feeds` has been invoked. Used to
        /// assert an empty proof never triggers the cross-contract call
        /// (#1014).
        pub fn update_count(env: Env) -> u32 {
            env.storage()
                .instance()
                .get(&soroban_sdk::symbol_short!("updcnt"))
                .unwrap_or(0u32)
        }

        /// Records that `update_price_feeds` ran, so tests can assert the
        /// VAA-submission step actually happened before `get_price` reads
        /// the verified price back (#717) — not just that the caller-facing
        /// outcome happened to be correct.
        pub fn update_price_feeds(env: Env, data: Bytes) {
            env.storage()
                .instance()
                .set(&soroban_sdk::symbol_short!("vaa"), &data);
            env.storage()
                .instance()
                .set(&soroban_sdk::symbol_short!("upd"), &true);
            let count: u32 = env
                .storage()
                .instance()
                .get(&soroban_sdk::symbol_short!("updcnt"))
                .unwrap_or(0u32);
            env.storage()
                .instance()
                .set(&soroban_sdk::symbol_short!("updcnt"), &(count + 1));
        }

        /// Panics if called before `update_price_feeds` — the real Pyth
        /// receiver only has a verified price to serve once the VAA has been
        /// submitted, so `get_price` reached first would mean `PythAdapter`
        /// skipped the update step (#717).
        pub fn get_price(env: Env, _feed_id: BytesN<32>) -> PythPrice {
            let updated: bool = env
                .storage()
                .instance()
                .get(&soroban_sdk::symbol_short!("upd"))
                .unwrap_or(false);
            assert!(
                updated,
                "get_price called before update_price_feeds — Pyth VAA path must \
                 submit the update before reading the verified price back (#717)"
            );
            let price: i64 = env
                .storage()
                .instance()
                .get(&soroban_sdk::symbol_short!("price"))
                .unwrap_or(0);
            let publish_time: u64 = env
                .storage()
                .instance()
                .get(&soroban_sdk::symbol_short!("pubt"))
                .unwrap_or(1_000_000);
            PythPrice {
                price,
                conf: 0,
                exp: -8,
                publish_time,
            }
        }
    }

    fn setup_mock_pyth(env: &Env) -> Address {
        env.register(MockPyth, ())
    }

    fn vaa_bytes(env: &Env) -> Bytes {
        Bytes::from_slice(env, &[0xde, 0xad, 0xbe, 0xef])
    }

    // ---- MockPyth call-ordering regression tests ----

    /// #1200 / #1419: `MockPyth::get_price` is documented to panic when reached
    /// before `update_price_feeds` — the real Pyth receiver only has a
    /// verified price to serve once the VAA has been submitted, so a first
    /// call to `get_price` would mean `PythAdapter` skipped the update step
    /// (#717). Pin that failure path directly: call `get_price` before any
    /// update and assert the mock panics rather than serving a default price.
    #[test]
    #[should_panic]
    fn pyth_get_price_panics_when_called_before_update_price_feeds() {
        let env = Env::default();
        let contract_id = setup_mock_pyth(&env);
        let mock_client = MockPythClient::new(&env, &contract_id);

        // No `set_price`/`update_price_feeds` has run — `get_price` must panic.
        let _ = mock_client.get_price(&BytesN::from_array(&env, &[0u8; 32]));
    }

    // ---- PythAdapter tests ----

    #[test]
    fn pyth_returns_ok_when_price_meets_threshold_yes() {
        let env = Env::default();
        let contract_id = setup_mock_pyth(&env);
        let mock_client = MockPythClient::new(&env, &contract_id);
        mock_client.set_price(&1_000);

        let adapter = PythAdapter {
            contract_id,
            price_feed_id: BytesN::from_array(&env, &[0u8; 32]),
            resolution_price: 1_000,
        };
        // price (1_000) >= resolution_price (1_000) → YES
        assert_eq!(
            adapter.verify_outcome(&env, 1, true, &vaa_bytes(&env)),
            Ok(())
        );
    }

    #[test]
    fn pyth_returns_ok_when_price_below_threshold_no() {
        let env = Env::default();
        let contract_id = setup_mock_pyth(&env);
        let mock_client = MockPythClient::new(&env, &contract_id);
        mock_client.set_price(&999);

        let adapter = PythAdapter {
            contract_id,
            price_feed_id: BytesN::from_array(&env, &[0u8; 32]),
            resolution_price: 1_000,
        };
        // price (999) < resolution_price (1_000) → NO
        assert_eq!(
            adapter.verify_outcome(&env, 1, false, &vaa_bytes(&env)),
            Ok(())
        );
    }

    #[test]
    fn pyth_returns_invalid_signature_on_outcome_mismatch() {
        let env = Env::default();
        let contract_id = setup_mock_pyth(&env);
        let mock_client = MockPythClient::new(&env, &contract_id);
        // price exceeds threshold but caller claims NO
        mock_client.set_price(&2_000);

        let adapter = PythAdapter {
            contract_id,
            price_feed_id: BytesN::from_array(&env, &[1u8; 32]),
            resolution_price: 1_000,
        };
        assert_eq!(
            adapter.verify_outcome(&env, 1, false, &vaa_bytes(&env)),
            Err(ContractError::InvalidSignature)
        );
    }

    #[test]
    fn pyth_returns_invalid_signature_when_proof_is_empty() {
        let env = Env::default();
        let contract_id = setup_mock_pyth(&env);

        let adapter = PythAdapter {
            contract_id: contract_id.clone(),
            price_feed_id: BytesN::from_array(&env, &[0u8; 32]),
            resolution_price: 500,
        };
        // Empty proof → no VAA to submit; must not panic
        assert_eq!(
            adapter.verify_outcome(&env, 1, true, &Bytes::new(&env)),
            Err(ContractError::InvalidSignature)
        );

        // #1014: the empty-proof check must reject *before* any
        // cross-contract call — `update_price_feeds` must never run.
        let mock_client = MockPythClient::new(&env, &contract_id);
        assert_eq!(
            mock_client.update_count(),
            0,
            "update_price_feeds must not be called when proof is empty"
        );
    }

    /// #1417: `MockPyth::update_count` is documented to count invocations of
    /// `update_price_feeds`, and an empty proof must never trigger that
    /// cross-contract call. Pin both halves of that contract directly.
    #[test]
    fn pyth_update_count_counts_update_price_feeds_and_ignores_empty_proof() {
        let env = Env::default();
        let contract_id = setup_mock_pyth(&env);
        let mock_client = MockPythClient::new(&env, &contract_id);
        mock_client.set_price(&1_000);

        let adapter = PythAdapter {
            contract_id: contract_id.clone(),
            price_feed_id: BytesN::from_array(&env, &[0u8; 32]),
            resolution_price: 1_000,
        };

        // Fresh mock: nothing has been submitted yet.
        assert_eq!(mock_client.update_count(), 0);

        // Empty proof is rejected before any cross-contract call, so the
        // counter must stay at zero.
        assert_eq!(
            adapter.verify_outcome(&env, 1, true, &Bytes::new(&env)),
            Err(ContractError::InvalidSignature)
        );
        assert_eq!(
            mock_client.update_count(),
            0,
            "empty proof must not trigger update_price_feeds"
        );

        // Each successful invocation of `update_price_feeds` bumps the count.
        assert_eq!(
            adapter.verify_outcome(&env, 1, true, &vaa_bytes(&env)),
            Ok(())
        );
        assert_eq!(mock_client.update_count(), 1);

        assert_eq!(
            adapter.verify_outcome(&env, 1, true, &vaa_bytes(&env)),
            Ok(())
        );
        assert_eq!(mock_client.update_count(), 2);
    }

    #[test]
    fn pyth_happy_path_calls_update_price_feeds_before_get_price() {
        // #1014: the happy path must submit the VAA (`update_price_feeds`)
        // before reading the verified price (`get_price`). `get_price`
        // itself panics if called first (see MockPyth::get_price), so a
        // successful, non-panicking call already proves the ordering; this
        // test additionally asserts the update actually ran exactly once.
        let env = Env::default();
        let contract_id = setup_mock_pyth(&env);
        let mock_client = MockPythClient::new(&env, &contract_id);
        mock_client.set_price(&1_000);

        let adapter = PythAdapter {
            contract_id: contract_id.clone(),
            price_feed_id: BytesN::from_array(&env, &[0u8; 32]),
            resolution_price: 1_000,
        };
        assert_eq!(
            adapter.verify_outcome(&env, 1, true, &vaa_bytes(&env)),
            Ok(())
        );
        assert_eq!(
            mock_client.update_count(),
            1,
            "update_price_feeds must run exactly once on the happy path"
        );
        env.as_contract(&contract_id, || {
            let submitted: Option<Bytes> = env
                .storage()
                .instance()
                .get(&soroban_sdk::symbol_short!("vaa"));
            assert_eq!(submitted, Some(vaa_bytes(&env)));
        });
    }

    /// #1418: `PythAdapter::verify_outcome` is documented to submit the VAA
    /// via `update_price_feeds` *before* reading the verified price back via
    /// `get_price`. Pin that documented behavior: the update step must have
    /// run (and recorded the submitted VAA) by the time the price is read.
    #[test]
    fn pyth_verify_outcome_records_vaa_submission_before_reading_price() {
        let env = Env::default();
        let contract_id = setup_mock_pyth(&env);
        let mock_client = MockPythClient::new(&env, &contract_id);
        mock_client.set_price(&1_000);

        let adapter = PythAdapter {
            contract_id: contract_id.clone(),
            price_feed_id: BytesN::from_array(&env, &[0u8; 32]),
            resolution_price: 1_000,
        };
        let proof = vaa_bytes(&env);
        assert_eq!(adapter.verify_outcome(&env, 1, true, &proof), Ok(()));

        // The VAA-submission step ran exactly once and stored the proof.
        assert_eq!(mock_client.update_count(), 1);
        env.as_contract(&contract_id, || {
            let submitted: Option<Bytes> = env
                .storage()
                .instance()
                .get(&soroban_sdk::symbol_short!("vaa"));
            assert_eq!(submitted, Some(proof));
        });
    }

    #[test]
    fn pyth_set_price_with_publish_time_controls_get_price() {
        let env = Env::default();
        let contract_id = setup_mock_pyth(&env);
        let client = MockPythClient::new(&env, &contract_id);
        let feed_id = BytesN::from_array(&env, &[0; 32]);

        client.set_price_with_publish_time(&2_000, &8_765);
        client.update_price_feeds(&vaa_bytes(&env));
        let price = client.get_price(&feed_id);
        assert_eq!(price.price, 2_000);
        assert_eq!(price.publish_time, 8_765);
    }

    #[test]
    fn mock_pyth_update_price_feeds_is_recorded_and_gates_get_price() {
        // #717: `update_price_feeds` must record that the VAA was submitted,
        // and `get_price` must fail until it has run.
        let env = Env::default();
        let contract_id = setup_mock_pyth(&env);
        let client = MockPythClient::new(&env, &contract_id);
        client.set_price(&1_000);
        let feed_id = BytesN::from_array(&env, &[0u8; 32]);

        // Failure path: reading before the update step must panic.
        assert_eq!(client.update_count(), 0);
        assert!(client.try_get_price(&feed_id).is_err());

        client.update_price_feeds(&vaa_bytes(&env));
        assert_eq!(client.update_count(), 1);
        assert_eq!(client.get_price(&feed_id).price, 1_000);

        // Each call is counted, not just the first.
        client.update_price_feeds(&vaa_bytes(&env));
        assert_eq!(client.update_count(), 2);
    }

    /// Regression test for `MockPyth::update_count` (#1198): it must report the
    /// *number of times* `update_price_feeds` has been invoked — not merely
    /// whether it has run at least once — and the empty-proof path (#1014)
    /// must reject before that counter ever moves.
    #[test]
    fn update_count_tracks_invocations_and_empty_proof_skips_call() {
        let env = Env::default();
        let contract_id = setup_mock_pyth(&env);
        let mock_client = MockPythClient::new(&env, &contract_id);

        // Fresh mock: no cross-contract call has happened yet.
        assert_eq!(mock_client.update_count(), 0);

        // Each invocation must increment the counter (a boolean "called at
        // least once" flag would fail this).
        mock_client.update_price_feeds(&vaa_bytes(&env));
        assert_eq!(mock_client.update_count(), 1);
        mock_client.update_price_feeds(&vaa_bytes(&env));
        assert_eq!(mock_client.update_count(), 2);

        // Failure path (#1014): an empty proof must reject *before* the
        // cross-contract call, so the counter must not move.
        let adapter = PythAdapter {
            contract_id: contract_id.clone(),
            price_feed_id: BytesN::from_array(&env, &[0u8; 32]),
            resolution_price: 500,
        };
        assert_eq!(
            adapter.verify_outcome(&env, 1, true, &Bytes::new(&env)),
            Err(ContractError::InvalidSignature)
        );
        assert_eq!(
            mock_client.update_count(),
            2,
            "update_price_feeds must not be called when proof is empty"
        );
    }

    // ---- MAX_PRICE_AGE_SECONDS staleness boundary (#1015) ----

    #[test]
    fn pyth_accepts_price_exactly_at_max_age() {
        let env = Env::default();
        let contract_id = setup_mock_pyth(&env);
        let mock_client = MockPythClient::new(&env, &contract_id);

        let now = 10_000_000u64;
        env.ledger().set_timestamp(now);
        // Age == MAX_PRICE_AGE_SECONDS exactly → must still be accepted.
        mock_client.set_price_with_publish_time(&1_000, &(now - MAX_PRICE_AGE_SECONDS));

        let adapter = PythAdapter {
            contract_id,
            price_feed_id: BytesN::from_array(&env, &[0u8; 32]),
            resolution_price: 1_000,
        };
        assert_eq!(
            adapter.verify_outcome(&env, 1, true, &vaa_bytes(&env)),
            Ok(())
        );
    }

    #[test]
    fn pyth_rejects_price_one_second_past_max_age() {
        let env = Env::default();
        let contract_id = setup_mock_pyth(&env);
        let mock_client = MockPythClient::new(&env, &contract_id);

        let now = 10_000_000u64;
        env.ledger().set_timestamp(now);
        // Age == MAX_PRICE_AGE_SECONDS + 1 → must be rejected as stale.
        mock_client.set_price_with_publish_time(&1_000, &(now - MAX_PRICE_AGE_SECONDS - 1));

        let adapter = PythAdapter {
            contract_id,
            price_feed_id: BytesN::from_array(&env, &[0u8; 32]),
            resolution_price: 1_000,
        };
        assert_eq!(
            adapter.verify_outcome(&env, 1, true, &vaa_bytes(&env)),
            Err(ContractError::StalePrice)
        );
    }

    #[test]
    fn pyth_any_adapter_resolves_correctly() {
        let env = Env::default();
        let contract_id = setup_mock_pyth(&env);
        let mock_client = MockPythClient::new(&env, &contract_id);
        mock_client.set_price(&300);

        let adapter = AnyAdapter::Pyth(PythAdapter {
            contract_id,
            price_feed_id: BytesN::from_array(&env, &[2u8; 32]),
            resolution_price: 500,
        });
        // price (300) < threshold (500) → NO
        assert_eq!(
            adapter.verify_outcome(&env, 5, false, &vaa_bytes(&env)),
            Ok(())
        );
    }
}

#[cfg(test)]
mod reflector_tests {
    use super::*;
    use soroban_sdk::{contract, contractimpl, testutils::Ledger as _, Env};

    // ---- Mock Reflector contract (#379) ----

    /// A minimal mock of the Reflector oracle for unit tests.
    /// `lastprice` returns a pre-seeded price or `None` to simulate unavailability.
    #[contract]
    struct MockReflector;

    #[contractimpl]
    impl MockReflector {
        /// Seed the price the mock returns.
        pub fn set_price(env: Env, price: i128) {
            env.storage()
                .instance()
                .set(&soroban_sdk::symbol_short!("price"), &price);
            env.storage()
                .instance()
                .set(&soroban_sdk::symbol_short!("has"), &true);
        }

        /// Clear the price — causes `lastprice` to return `None`.
        pub fn clear_price(env: Env) {
            env.storage()
                .instance()
                .set(&soroban_sdk::symbol_short!("has"), &false);
        }

        /// Like [`set_price`] but also controls the observation `timestamp`
        /// returned by `lastprice`, so tests can exercise the
        /// `MAX_PRICE_AGE_SECONDS` staleness boundary (#1015).
        pub fn set_price_with_timestamp(env: Env, price: i128, timestamp: u64) {
            env.storage()
                .instance()
                .set(&soroban_sdk::symbol_short!("price"), &price);
            env.storage()
                .instance()
                .set(&soroban_sdk::symbol_short!("has"), &true);
            env.storage()
                .instance()
                .set(&soroban_sdk::symbol_short!("ts"), &timestamp);
        }

        pub fn lastprice(env: Env, _asset: Asset) -> Option<ReflectorPriceData> {
            let has: bool = env
                .storage()
                .instance()
                .get(&soroban_sdk::symbol_short!("has"))
                .unwrap_or(false);
            if !has {
                return None;
            }
            let price: i128 = env
                .storage()
                .instance()
                .get(&soroban_sdk::symbol_short!("price"))
                .unwrap_or(0);
            let timestamp: u64 = env
                .storage()
                .instance()
                .get(&soroban_sdk::symbol_short!("ts"))
                .unwrap_or(1_000_000);
            Some(ReflectorPriceData { price, timestamp })
        }
    }

    fn setup_mock_reflector(env: &Env) -> Address {
        env.register(MockReflector, ())
    }

    fn dummy_asset() -> Asset {
        Asset::Other(soroban_sdk::symbol_short!("BTC"))
    }

    #[test]
    fn reflector_set_price_with_timestamp_controls_lastprice() {
        let env = Env::default();
        let contract_id = setup_mock_reflector(&env);
        let client = MockReflectorClient::new(&env, &contract_id);
        let asset = dummy_asset();

        assert!(client.lastprice(&asset).is_none());
        client.set_price_with_timestamp(&2_000_000, &8_765);
        let price = client.lastprice(&asset).unwrap();
        assert_eq!(price.price, 2_000_000);
        assert_eq!(price.timestamp, 8_765);
    }

    #[test]
    fn reflector_resolves_yes_when_price_meets_threshold() {
        let env = Env::default();
        let contract_id = setup_mock_reflector(&env);
        MockReflectorClient::new(&env, &contract_id).set_price(&1_000_000);

        let adapter = ReflectorAdapter {
            contract_id,
            asset: dummy_asset(),
            resolution_price: 1_000_000,
        };
        // price (1_000_000) >= threshold (1_000_000) → YES
        assert_eq!(
            adapter.verify_outcome(&env, 1, true, &Bytes::new(&env)),
            Ok(())
        );
        assert_eq!(
            adapter.verify_outcome(&env, 1, false, &Bytes::new(&env)),
            Err(ContractError::InvalidSignature)
        );
    }

    #[test]
    fn reflector_resolves_no_when_price_below_threshold() {
        let env = Env::default();
        let contract_id = setup_mock_reflector(&env);
        MockReflectorClient::new(&env, &contract_id).set_price(&999_999);

        let adapter = ReflectorAdapter {
            contract_id,
            asset: dummy_asset(),
            resolution_price: 1_000_000,
        };
        // price (999_999) < threshold (1_000_000) → NO
        assert_eq!(
            adapter.verify_outcome(&env, 1, false, &Bytes::new(&env)),
            Ok(())
        );
    }

    #[test]
    fn reflector_returns_invalid_signature_on_outcome_mismatch() {
        let env = Env::default();
        let contract_id = setup_mock_reflector(&env);
        MockReflectorClient::new(&env, &contract_id).set_price(&2_000_000);

        let adapter = ReflectorAdapter {
            contract_id,
            asset: dummy_asset(),
            resolution_price: 1_000_000,
        };
        // price >= threshold → YES, but caller claims NO
        assert_eq!(
            adapter.verify_outcome(&env, 1, false, &Bytes::new(&env)),
            Err(ContractError::InvalidSignature)
        );
    }

    #[test]
    fn reflector_returns_price_unavailable_when_oracle_returns_none() {
        let env = Env::default();
        let contract_id = setup_mock_reflector(&env);
        MockReflectorClient::new(&env, &contract_id).clear_price();

        let adapter = ReflectorAdapter {
            contract_id,
            asset: dummy_asset(),
            resolution_price: 1_000_000,
        };
        assert_eq!(
            adapter.verify_outcome(&env, 1, true, &Bytes::new(&env)),
            Err(ContractError::OraclePriceUnavailable)
        );
    }

    // ---- MAX_PRICE_AGE_SECONDS staleness boundary (#1015) ----

    #[test]
    fn reflector_accepts_price_exactly_at_max_age() {
        let env = Env::default();
        let contract_id = setup_mock_reflector(&env);
        let mock_client = MockReflectorClient::new(&env, &contract_id);

        let now = 10_000_000u64;
        env.ledger().set_timestamp(now);
        // Age == MAX_PRICE_AGE_SECONDS exactly → must still be accepted.
        mock_client.set_price_with_timestamp(&1_000_000, &(now - MAX_PRICE_AGE_SECONDS));

        let adapter = ReflectorAdapter {
            contract_id,
            asset: dummy_asset(),
            resolution_price: 1_000_000,
        };
        assert_eq!(
            adapter.verify_outcome(&env, 1, true, &Bytes::new(&env)),
            Ok(())
        );
    }

    #[test]
    fn reflector_rejects_price_one_second_past_max_age() {
        let env = Env::default();
        let contract_id = setup_mock_reflector(&env);
        let mock_client = MockReflectorClient::new(&env, &contract_id);

        let now = 10_000_000u64;
        env.ledger().set_timestamp(now);
        // Age == MAX_PRICE_AGE_SECONDS + 1 → must be rejected as stale.
        mock_client.set_price_with_timestamp(&1_000_000, &(now - MAX_PRICE_AGE_SECONDS - 1));

        let adapter = ReflectorAdapter {
            contract_id,
            asset: dummy_asset(),
            resolution_price: 1_000_000,
        };
        assert_eq!(
            adapter.verify_outcome(&env, 1, true, &Bytes::new(&env)),
            Err(ContractError::StalePrice)
        );
    }

    #[test]
    fn reflector_any_adapter_dispatch_works() {
        let env = Env::default();
        let contract_id = setup_mock_reflector(&env);
        MockReflectorClient::new(&env, &contract_id).set_price(&500);

        let adapter = AnyAdapter::Reflector(ReflectorAdapter {
            contract_id,
            asset: dummy_asset(),
            resolution_price: 1_000,
        });
        // price (500) < threshold (1_000) → NO
        assert_eq!(
            adapter.verify_outcome(&env, 7, false, &Bytes::new(&env)),
            Ok(())
        );
    }

    /// #1416: pins the documented `ReflectorAdapter::verify_outcome` contract
    /// — `price >= resolution_price` resolves YES, `price < resolution_price`
    /// resolves NO, a mismatched `outcome` yields `InvalidSignature`, and a
    /// `None` from `lastprice` yields `OraclePriceUnavailable`.
    #[test]
    fn reflector_verify_outcome_matches_documented_behavior() {
        let env = Env::default();
        let contract_id = setup_mock_reflector(&env);
        let mock_client = MockReflectorClient::new(&env, &contract_id);
        let adapter = ReflectorAdapter {
            contract_id,
            asset: dummy_asset(),
            resolution_price: 1_000_000,
        };

        // price >= resolution_price → YES
        mock_client.set_price(&1_000_000);
        assert_eq!(
            adapter.verify_outcome(&env, 1, true, &Bytes::new(&env)),
            Ok(())
        );
        assert_eq!(
            adapter.verify_outcome(&env, 1, false, &Bytes::new(&env)),
            Err(ContractError::InvalidSignature)
        );

        // price < resolution_price → NO
        mock_client.set_price(&999_999);
        assert_eq!(
            adapter.verify_outcome(&env, 1, false, &Bytes::new(&env)),
            Ok(())
        );
        assert_eq!(
            adapter.verify_outcome(&env, 1, true, &Bytes::new(&env)),
            Err(ContractError::InvalidSignature)
        );

        // Documented failure path: `lastprice` returns `None`.
        mock_client.clear_price();
        assert_eq!(
            adapter.verify_outcome(&env, 1, true, &Bytes::new(&env)),
            Err(ContractError::OraclePriceUnavailable)
        );
    }
}
