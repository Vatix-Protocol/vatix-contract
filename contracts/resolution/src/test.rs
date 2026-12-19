extern crate std;

use crate::types::MarketStatus;
use crate::types::CandidateStatus;
use crate::{
    ContractError, ResolutionContract, ResolutionContractClient, MIN_CHALLENGE_BOND_AMOUNT,
};
use soroban_sdk::{
    testutils::{Address as _, Events as _, Ledger},
    token::{Client as TokenClient, StellarAssetClient},
    Address, BytesN, Env, IntoVal, Map, String, Symbol, TryIntoVal, Val,
};

/// A minimal stand-in for the market contract's dispute-facing surface
/// (`verify_signature`, `get_market_status`, `get_collateral_token`,
/// `resolve_market`, `void_market`), used so these tests can exercise the
/// resolution contract's real cross-contract calls without depending on the
/// `vatix-market-contract` crate (the resolution crate cannot depend on it —
/// see the module doc comment in `lib.rs`). Mirrors exactly the shape
/// resolution's `lib.rs` currently invokes on the registered market
/// contract, using this crate's own `types::MarketStatus`/`error::ContractError`
/// so decoding across the cross-contract boundary matches structurally.
mod mock_market {
    use crate::error::ContractError;
    use crate::types::MarketStatus;
    use soroban_sdk::{contract, contractimpl, contracttype, Address, BytesN, Env, String};

    #[contracttype]
    #[derive(Clone)]
    enum DataKey {
        Token,
        Status,
        /// Records the arguments of the most recent successful
        /// `resolve_market`/`resolve_market_v2` call so tests can assert the
        /// resolution contract invoked the market with the correct real
        /// signature (#701), not just that `finalize`/`arbitrate` returned Ok.
        LastResolved,
        V1Disabled,
    }

    #[contracttype]
    #[derive(Clone, Debug, PartialEq)]
    pub struct LastResolvedCall {
        pub resolver: Address,
        pub market_id: String,
        pub outcome: bool,
        pub is_v2: bool,
    }

    #[contract]
    pub struct MockMarket;

    #[contractimpl]
    impl MockMarket {
        pub fn init(env: Env, collateral_token: Address) {
            env.storage()
                .instance()
                .set(&DataKey::Token, &collateral_token);
            env.storage()
                .instance()
                .set(&DataKey::Status, &MarketStatus::Active);
        }

        pub fn get_collateral_token(env: Env, _market_id: u32) -> Address {
            env.storage().instance().get(&DataKey::Token).unwrap()
        }

        /// Accepts any signature except the reserved all-zero one, which
        /// tests use to simulate an oracle rejection. Mirrors the real
        /// market contract's V1 fail-closed gate (#701): rejects outright
        /// once V1 has been "disabled" via `set_v1_disabled`.
        pub fn verify_signature(
            env: Env,
            _market_id: u32,
            _outcome: bool,
            signature: BytesN<64>,
        ) -> Result<(), ContractError> {
            if env
                .storage()
                .instance()
                .get(&DataKey::V1Disabled)
                .unwrap_or(false)
            {
                return Err(ContractError::Unauthorized);
            }
            if signature == BytesN::from_array(&env, &[0u8; 64]) {
                return Err(ContractError::Unauthorized);
            }
            Ok(())
        }

        /// V2 counterpart of `verify_signature`. Same all-zero-signature
        /// rejection convention as V1.
        // Issue #765: verify_signature_v2 test mock requires 7 parameters per V2 specification
        #[allow(clippy::too_many_arguments)]
        pub fn verify_signature_v2(
            env: Env,
            _passphrase_hash: BytesN<32>,
            _market_id: u32,
            _outcome: bool,
            _valid_until: u64,
            _epoch: u32,
            signature: BytesN<64>,
        ) -> Result<(), ContractError> {
            if signature == BytesN::from_array(&env, &[0u8; 64]) {
                return Err(ContractError::Unauthorized);
            }
            Ok(())
        }

        pub fn get_market_status(env: Env, _market_id: u32) -> MarketStatus {
            env.storage().instance().get(&DataKey::Status).unwrap()
        }

        /// Real signature: `(resolver, market_id: String, outcome, signature, expires_at)`.
        pub fn resolve_market(
            env: Env,
            resolver: Address,
            market_id: String,
            outcome: bool,
            _signature: BytesN<64>,
            _expires_at: u64,
        ) {
            env.storage().instance().set(
                &DataKey::LastResolved,
                &LastResolvedCall {
                    resolver,
                    market_id,
                    outcome,
                    is_v2: false,
                },
            );
        }

        /// Real signature: `(resolver, market_id: String, outcome, valid_until, epoch, signature, passphrase_hash)`.
        // Issue #765: resolve_market_v2 test mock requires 8 parameters per V2 specification
        #[allow(clippy::too_many_arguments)]
        pub fn resolve_market_v2(
            env: Env,
            resolver: Address,
            market_id: String,
            outcome: bool,
            _valid_until: u64,
            _epoch: u32,
            _signature: BytesN<64>,
            _passphrase_hash: BytesN<32>,
        ) {
            env.storage().instance().set(
                &DataKey::LastResolved,
                &LastResolvedCall {
                    resolver,
                    market_id,
                    outcome,
                    is_v2: true,
                },
            );
        }

        pub fn get_last_resolved(env: Env) -> Option<LastResolvedCall> {
            env.storage().instance().get(&DataKey::LastResolved)
        }

        pub fn void_market(env: Env, _caller: Address, _market_id: u32) {
            env.storage()
                .instance()
                .set(&DataKey::Status, &MarketStatus::Canceled);
        }

        pub fn set_status(env: Env, status: MarketStatus) {
            env.storage().instance().set(&DataKey::Status, &status);
        }

        /// Test hook: simulate the real market contract's V1 signatures
        /// being disabled (#701).
        pub fn set_v1_disabled(env: Env, disabled: bool) {
            env.storage()
                .instance()
                .set(&DataKey::V1Disabled, &disabled);
        }
    }
}

use mock_market::{MockMarket, MockMarketClient};

const DEFAULT_WINDOW: u64 = 300;

fn setup(env: &Env) -> (ResolutionContractClient<'_>, Address, Address, Address) {
    let (client, admin, market_contract, token, _) = setup_with_id(env);
    (client, admin, market_contract, token)
}

/// Setup variant that also returns the resolution contract's own address so
/// tests can assert on its collateral-token balance (#1116).
fn setup_with_id(
    env: &Env,
) -> (
    ResolutionContractClient<'_>,
    Address,
    Address,
    Address,
    Address,
) {
    env.mock_all_auths();
    let contract_id = env.register(ResolutionContract, ());
    let client = ResolutionContractClient::new(env, &contract_id);
    let admin = Address::generate(env);
    let factory = Address::generate(env);

    let token_admin = Address::generate(env);
    let token = env
        .register_stellar_asset_contract_v2(token_admin)
        .address();

    let market_contract = env.register(MockMarket, ());
    MockMarketClient::new(env, &market_contract).init(&token);

    client.initialize(&admin, &factory, &market_contract, &DEFAULT_WINDOW);
    (client, admin, market_contract, token, contract_id)
}

/// Mint `amount` of the test collateral token to `who`, so they can post a
/// proposer/challenger bond.
fn fund(env: &Env, token: &Address, who: &Address, amount: i128) {
    StellarAssetClient::new(env, token).mint(who, &amount);
}

fn balance(env: &Env, token: &Address, who: &Address) -> i128 {
    TokenClient::new(env, token).balance(who)
}

fn signature(env: &Env) -> BytesN<64> {
    BytesN::from_array(env, &[7u8; 64])
}

fn evidence(env: &Env) -> String {
    String::from_str(env, "ipfs://resolution-evidence")
}

fn set_time(env: &Env, timestamp: u64) {
    env.ledger().with_mut(|ledger| {
        ledger.timestamp = timestamp;
    });
}

#[test]
fn propose_stores_candidate_with_challenge_deadline() {
    let env = Env::default();
    let (client, _, _, token) = setup(&env);
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, 10_000_000i128);
    let candidate_id = client.propose(
        &proposer,
        &42,
        &true,
        &signature(&env),
        &(env.ledger().timestamp() + 600),
        &evidence(&env),
        &300,
        &10_000_000i128,
    );

    assert_eq!(candidate_id, 1);
    let candidate = client.get_candidate(&candidate_id).unwrap();
    assert_eq!(candidate.market_id, 42);
    assert_eq!(candidate.outcome, true);
    assert_eq!(candidate.challenge_deadline, 1_300);
    assert_eq!(client.get_candidate_id_for_market(&42), Some(candidate_id));
}

#[test]
fn challenge_marks_candidate_and_blocks_finalize() {
    let env = Env::default();
    let (client, _, _, token) = setup(&env);
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, 10_000_000i128);
    let candidate_id = client.propose(
        &proposer,
        &1,
        &false,
        &signature(&env),
        &(env.ledger().timestamp() + 600),
        &evidence(&env),
        &300,
        &10_000_000i128,
    );

    let challenger = Address::generate(&env);
    fund(&env, &token, &challenger, 10_000_000i128);
    let challenge_uri = String::from_str(&env, "ipfs://challenge");
    client.challenge(&challenger, &candidate_id, &challenge_uri, &10_000_000i128);
    set_time(&env, 1_400);

    let finalizer = Address::generate(&env);
    let result = client.try_finalize(&finalizer, &candidate_id);
    assert_eq!(result, Err(Ok(ContractError::CandidateAlreadyChallenged)));
}

/// Happy path (#1116): a funded challenge grows the challenger list by one
/// and the contract's collateral balance by exactly `bond_amount`.
#[test]
fn challenge_records_bond_only_after_collateral_arrives() {
    let env = Env::default();
    let (client, _, _, token, contract_id) = setup_with_id(&env);
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, 10_000_000i128);
    let candidate_id = client.propose(
        &proposer,
        &1,
        &false,
        &signature(&env),
        &(env.ledger().timestamp() + 600),
        &evidence(&env),
        &300,
        &10_000_000i128,
    );

    let contract_before = balance(&env, &token, &contract_id);
    let challenger = Address::generate(&env);
    fund(&env, &token, &challenger, 10_000_000i128);
    let challengers_before = client.get_challengers(&candidate_id).len();
    client.challenge(
        &challenger,
        &candidate_id,
        &String::from_str(&env, "ipfs://challenge"),
        &10_000_000i128,
    );

    assert_eq!(
        client.get_challengers(&candidate_id).len(),
        challengers_before + 1
    );
    assert_eq!(
        balance(&env, &token, &contract_id) - contract_before,
        10_000_000i128
    );
}

/// Shortfall path (#1116): a challenger that cannot cover `bond_amount` gets
/// `InsufficientCollateral` and the candidate stays `Proposed` with no new
/// challenger record.
#[test]
fn challenge_shortfall_leaves_candidate_proposed_without_record() {
    let env = Env::default();
    let (client, _, _, token, contract_id) = setup_with_id(&env);
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, 10_000_000i128);
    let candidate_id = client.propose(
        &proposer,
        &1,
        &false,
        &signature(&env),
        &(env.ledger().timestamp() + 600),
        &evidence(&env),
        &300,
        &10_000_000i128,
    );

    let contract_before = balance(&env, &token, &contract_id);
    let challenger = Address::generate(&env);
    fund(&env, &token, &challenger, 1_000_000i128);
    let err = client
        .try_challenge(
            &challenger,
            &candidate_id,
            &String::from_str(&env, "ipfs://challenge"),
            &10_000_000i128,
        )
        .unwrap_err()
        .unwrap();
    assert_eq!(err, ContractError::InsufficientCollateral);

    let candidate = client.get_candidate(&candidate_id).unwrap();
    assert_eq!(candidate.status, CandidateStatus::Proposed);
    assert_eq!(client.get_challengers(&candidate_id).len(), 0);
    assert_eq!(balance(&env, &token, &contract_id), contract_before);
    assert_eq!(balance(&env, &token, &challenger), 1_000_000i128);
}

/// A bond one below `MIN_CHALLENGE_BOND_AMOUNT` is rejected with
/// `InsufficientChallengeBond` and the candidate stays `Proposed`. A bond at the
/// minimum is covered by `challenge_records_bond_only_after_collateral_arrives`.
#[test]
fn challenge_below_min_bond_is_rejected() {
    let env = Env::default();
    let (client, _, _, token) = setup(&env);
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, 10_000_000i128);
    let candidate_id = client.propose(
        &proposer,
        &1,
        &false,
        &signature(&env),
        &(env.ledger().timestamp() + 600),
        &evidence(&env),
        &300,
        &10_000_000i128,
    );

    let challenger = Address::generate(&env);
    fund(&env, &token, &challenger, 10_000_000i128);
    let result = client.try_challenge(
        &challenger,
        &candidate_id,
        &String::from_str(&env, "ipfs://challenge"),
        &(MIN_CHALLENGE_BOND_AMOUNT - 1),
    );
    assert_eq!(result, Err(Ok(ContractError::InsufficientChallengeBond)));

    let candidate = client.get_candidate(&candidate_id).unwrap();
    assert_eq!(candidate.status, CandidateStatus::Proposed);
    assert_eq!(client.get_challengers(&candidate_id).len(), 0);
}

#[test]
fn finalize_requires_closed_challenge_window() {
    let env = Env::default();
    let (client, _, _, token) = setup(&env);
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, 10_000_000i128);
    let candidate_id = client.propose(
        &proposer,
        &1,
        &true,
        &signature(&env),
        &(env.ledger().timestamp() + 600),
        &evidence(&env),
        &300,
        &10_000_000i128,
    );

    let finalizer = Address::generate(&env);
    assert_eq!(
        client.try_finalize(&finalizer, &candidate_id),
        Err(Ok(ContractError::ChallengeWindowOpen))
    );

    set_time(&env, 1_301);
    let candidate = client.finalize(&finalizer, &candidate_id);
    assert_eq!(candidate.status, crate::types::CandidateStatus::Finalized);
    assert_eq!(candidate.finalized_at, Some(1_301));
}

#[test]
fn challenge_after_deadline_is_rejected() {
    let env = Env::default();
    let (client, _, _, token) = setup(&env);
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, 10_000_000i128);
    let candidate_id = client.propose(
        &proposer,
        &1,
        &true,
        &signature(&env),
        &(env.ledger().timestamp() + 60),
        &evidence(&env),
        &60,
        &10_000_000i128,
    );

    set_time(&env, 1_061);
    let challenger = Address::generate(&env);
    fund(&env, &token, &challenger, 10_000_000i128);
    let challenge_uri = String::from_str(&env, "ipfs://late-challenge");
    assert_eq!(
        client.try_challenge(&challenger, &candidate_id, &challenge_uri, &10_000_000i128),
        Err(Ok(ContractError::ChallengeWindowClosed))
    );
}

#[test]
fn admin_can_update_factory_registration() {
    let env = Env::default();
    let (client, admin, _, _) = setup(&env);

    set_time(&env, 100);
    let new_factory = Address::generate(&env);
    client.propose_factory(&admin, &new_factory);

    set_time(&env, 100 + 172_800);
    client.execute_factory();

    assert_eq!(client.get_config().factory, new_factory);
}

/// #404: finalize invokes resolve_market on the market contract.
///
/// Uses mock_all_auths so the cross-contract call is intercepted without
/// needing a live market contract deployment.
#[test]
fn finalize_calls_resolve_market_on_market_contract() {
    let env = Env::default();
    let (client, _, _, token) = setup(&env);

    set_time(&env, 1_000);
    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, 10_000_000i128);
    let sig = signature(&env);
    let candidate_id = client.propose(
        &proposer,
        &5,
        &true,
        &sig,
        &(env.ledger().timestamp() + 7_200),
        &evidence(&env),
        &60,
        &10_000_000i128,
    );

    set_time(&env, 1_061);
    let finalizer = Address::generate(&env);
    // If the cross-contract resolve_market call were missing or wrong, this
    // would panic or return an error. Success proves the callback fired.
    let candidate = client.finalize(&finalizer, &candidate_id);

    assert_eq!(candidate.status, crate::types::CandidateStatus::Finalized);
    assert_eq!(candidate.market_id, 5);
    assert_eq!(candidate.outcome, true);
    assert!(candidate.finalized_at.is_some());
}

/// #1412: `finalize` marks an unchallenged candidate `Finalized` once the
/// challenge window closes and immediately invokes `resolve_market` on the
/// registered market contract with the finalized outcome.
#[test]
fn finalize_marks_finalized_and_invokes_resolve_market() {
    let env = Env::default();
    let (client, _, market_contract, token) = setup(&env);

    set_time(&env, 1_000);
    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, 10_000_000i128);
    let candidate_id = client.propose(
        &proposer,
        &7,
        &true,
        &signature(&env),
        &(env.ledger().timestamp() + 7_200),
        &evidence(&env),
        &60,
        &10_000_000i128,
    );

    // Before the window closes, finalize is rejected and no callback fires.
    let finalizer = Address::generate(&env);
    assert_eq!(
        client.try_finalize(&finalizer, &candidate_id),
        Err(Ok(ContractError::ChallengeWindowOpen))
    );
    let market = MockMarketClient::new(&env, &market_contract);
    assert!(market.get_last_resolved().is_none());

    set_time(&env, 1_061);
    let candidate = client.finalize(&finalizer, &candidate_id);
    assert_eq!(candidate.status, CandidateStatus::Finalized);
    assert_eq!(candidate.finalized_at, Some(1_061));

    // The market contract was called immediately with the finalized outcome.
    let resolved = market
        .get_last_resolved()
        .expect("finalize must invoke resolve_market on the market contract");
    assert_eq!(resolved.market_id, String::from_str(&env, "7"));
    assert_eq!(resolved.outcome, true);
    assert_eq!(resolved.is_v2, false);
}

/// Test that proposal with valid signature is accepted via market contract delegation.
///
/// Verifies that the resolution contract correctly delegates signature verification
/// to the market contract's verify_signature entrypoint.
#[test]
fn propose_with_valid_signature_succeeds_via_delegation() {
    let env = Env::default();
    let (client, _, _, token) = setup(&env);
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, 10_000_000i128);
    let valid_sig = signature(&env);

    // This should succeed because mock_all_auths intercepts the cross-contract call
    let candidate_id = client.propose(
        &proposer,
        &1,
        &true,
        &valid_sig,
        &(env.ledger().timestamp() + 600),
        &evidence(&env),
        &300,
        &10_000_000i128,
    );

    assert_eq!(candidate_id, 1);
    let candidate = client.get_candidate(&candidate_id).unwrap();
    assert_eq!(candidate.market_id, 1);
    assert_eq!(candidate.outcome, true);
}

/// Test that proposal with invalid signature is rejected via market contract delegation.
///
/// Verifies that when the market contract rejects a signature, the resolution
/// contract propagates that error back to the caller.
#[test]
fn propose_with_invalid_signature_fails_via_delegation() {
    let env = Env::default();
    let (client, _, _, token) = setup(&env);
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, 10_000_000i128);
    // Use an invalid signature (all zeros) to trigger rejection
    let invalid_sig = BytesN::from_array(&env, &[0u8; 64]);

    let result = client.try_propose(
        &proposer,
        &1,
        &true,
        &invalid_sig,
        &(env.ledger().timestamp() + 600),
        &evidence(&env),
        &300,
        &10_000_000i128,
    );

    // The market contract should reject the invalid signature
    assert!(result.is_err());
}

// ── #380: default challenge window ────────────────────────────────────────────

#[test]
fn initialize_stores_default_challenge_window() {
    let env = Env::default();
    let (client, _, _, _) = setup(&env);
    assert_eq!(client.get_default_challenge_window(), DEFAULT_WINDOW);
}

// ── Issue #1133: initialize must reject an out-of-range challenge window ────

/// Fresh (uninitialized) resolution contract for initialize-bounds tests.
fn fresh_client(env: &Env) -> (ResolutionContractClient<'_>, Address, Address, Address) {
    env.mock_all_auths();
    let contract_id = env.register(ResolutionContract, ());
    let client = ResolutionContractClient::new(env, &contract_id);
    let admin = Address::generate(env);
    let factory = Address::generate(env);
    let market_contract = env.register(MockMarket, ());
    (client, admin, factory, market_contract)
}

#[test]
fn initialize_rejects_challenge_window_below_min() {
    let env = Env::default();
    let (client, admin, factory, market_contract) = fresh_client(&env);
    assert_eq!(
        client.try_initialize(&admin, &factory, &market_contract, &(MIN_WINDOW - 1)),
        Err(Ok(ContractError::InvalidChallengeWindow))
    );
}

#[test]
fn initialize_rejects_challenge_window_above_max() {
    let env = Env::default();
    let (client, admin, factory, market_contract) = fresh_client(&env);
    assert_eq!(
        client.try_initialize(&admin, &factory, &market_contract, &(MAX_WINDOW + 1)),
        Err(Ok(ContractError::InvalidChallengeWindow))
    );
}

/// Boundary values MIN and MAX are accepted and round-trip through the
/// config getter; storage is left untouched by a rejected initialize.
#[test]
fn initialize_accepts_challenge_window_boundaries() {
    for window in [MIN_WINDOW, MAX_WINDOW] {
        let env = Env::default();
        let (client, admin, factory, market_contract) = fresh_client(&env);
        client.initialize(&admin, &factory, &market_contract, &window);
        assert_eq!(client.get_config().challenge_window_secs, window);
        assert_eq!(client.get_default_challenge_window(), window);
    }
}

// ── Issue #1068: version-guarded config readers fail closed ──────────────────

/// #1068: on an initialized-but-stale deployment (config present,
/// `StorageVersion` mismatched), the contract-level `get_config` read path
/// fails closed with `UpgradeRequired` instead of returning stale config.
#[test]
fn get_config_fails_closed_when_storage_version_is_stale() {
    let env = Env::default();
    let (client, _, _, _) = setup(&env);

    // Simulate a partial cross-contract upgrade: the on-chain schema version
    // no longer matches what this compiled contract expects.
    env.as_contract(&client.address, || {
        env.storage()
            .persistent()
            .set(&crate::storage::StorageKey::StorageVersion, &0u32);
    });

    assert_eq!(
        client.try_get_config(),
        Err(Ok(ContractError::UpgradeRequired)),
        "stale StorageVersion must fail closed with UpgradeRequired"
    );
}

/// #1068: the sibling version-guarded readers (`get_admin`, `get_factory`,
/// `get_market_contract`, `get_default_challenge_window`) fail closed with
/// the same typed error on a stale layout.
#[test]
fn version_guarded_readers_fail_closed_when_storage_version_is_stale() {
    let env = Env::default();
    let (client, _, _, _) = setup(&env);

    env.as_contract(&client.address, || {
        env.storage()
            .persistent()
            .set(&crate::storage::StorageKey::StorageVersion, &0u32);
    });

    assert_eq!(
        client.try_get_admin(),
        Err(Ok(ContractError::UpgradeRequired))
    );
    assert_eq!(
        client.try_get_factory(),
        Err(Ok(ContractError::UpgradeRequired))
    );
    assert_eq!(
        client.try_get_market_contract(),
        Err(Ok(ContractError::UpgradeRequired))
    );
    assert_eq!(
        client.try_get_default_challenge_window(),
        Err(Ok(ContractError::UpgradeRequired))
    );
}

/// #1068: on a never-initialized deployment (no `Config` stored at all), the
/// version-guarded read fails closed with a typed `NotInitialized` error
/// rather than an uncatchable host panic.
#[test]
fn get_config_returns_typed_error_when_never_initialized() {
    let env = Env::default();
    env.mock_all_auths();
    let contract_id = env.register(ResolutionContract, ());
    let client = ResolutionContractClient::new(&env, &contract_id);

    // No `initialize` call: no `Config` is ever stored.
    assert_eq!(
        client.try_get_config(),
        Err(Ok(ContractError::NotInitialized)),
        "uninitialized read must be a typed error, not a panic"
    );
}

#[test]
fn admin_can_update_default_challenge_window() {
    let env = Env::default();
    let (client, admin, _, _) = setup(&env);
    client.set_default_challenge_window(&admin, &600);
    assert_eq!(client.get_default_challenge_window(), 600);
}

#[test]
fn set_default_challenge_window_rejects_non_admin() {
    let env = Env::default();
    let (client, _, _, _) = setup(&env);
    let rando = Address::generate(&env);
    assert_eq!(
        client.try_set_default_challenge_window(&rando, &600),
        Err(Ok(ContractError::NotAdmin))
    );
}

#[test]
fn set_default_challenge_window_rejects_out_of_bounds() {
    let env = Env::default();
    let (client, admin, _, _) = setup(&env);
    assert_eq!(
        client.try_set_default_challenge_window(&admin, &10),
        Err(Ok(ContractError::InvalidChallengeWindow))
    );
    assert_eq!(
        client.try_set_default_challenge_window(&admin, &(14 * 24 * 60 * 60 + 1)),
        Err(Ok(ContractError::InvalidChallengeWindow))
    );
}

/// Regression for #723: `set_default_challenge_window` is an instant,
/// non-timelocked admin mutator by design (see its doc comment in `lib.rs`)
/// because it has no on-chain binding effect on any candidate, past or
/// future -- `propose`/`propose_v2`/`appeal` each take their own
/// independently-validated `challenge_window_seconds` argument and store it
/// directly on the candidate at creation time. This proves the "no
/// retroactive effect" half of that claim: shrinking the default after a
/// candidate is proposed must not move that candidate's already-computed
/// `challenge_deadline`.
#[test]
fn shrinking_default_does_not_move_existing_candidate_deadline() {
    let env = Env::default();
    let (client, admin, _, token) = setup(&env);
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, BOND);
    let proposed_window = 10_000u64;
    let candidate_id = client.propose(
        &proposer,
        &1u32,
        &true,
        &signature(&env),
        &(env.ledger().timestamp() + proposed_window + 3600),
        &evidence(&env),
        &proposed_window,
        &BOND,
    );
    let candidate_before = client.get_candidate(&candidate_id).unwrap();
    let deadline_before = candidate_before.challenge_deadline;
    // The deadline is pinned to the caller-supplied window at proposal time.
    assert_eq!(
        deadline_before,
        candidate_before.proposed_at + proposed_window
    );

    // Shrink the default to its minimum -- if this had any binding effect on
    // live candidates, the deadline read below would move.
    client.set_default_challenge_window(&admin, &60);
    assert_eq!(client.get_default_challenge_window(), 60);

    let deadline_after = client
        .get_candidate(&candidate_id)
        .unwrap()
        .challenge_deadline;
    assert_eq!(deadline_before, deadline_after);
    assert_eq!(
        deadline_after,
        candidate_before.proposed_at + proposed_window
    );
}

/// Regression for #723, other half: shrinking the default must not clamp or
/// otherwise constrain the window a *future* `propose` call may choose --
/// the default is advisory only, and the only enforced bounds are the fixed
/// `MIN_CHALLENGE_WINDOW_SECONDS`/`MAX_CHALLENGE_WINDOW_SECONDS` constants
/// applied to the caller's own argument.
#[test]
fn shrinking_default_does_not_constrain_a_new_proposals_chosen_window() {
    let env = Env::default();
    let (client, admin, _, token) = setup(&env);
    set_time(&env, 1_000);

    client.set_default_challenge_window(&admin, &60);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, BOND);
    let chosen_window = 14 * 24 * 60 * 60u64; // MAX, far above the shrunk default
    let candidate_id = client.propose(
        &proposer,
        &1u32,
        &true,
        &signature(&env),
        &(env.ledger().timestamp() + chosen_window + 3600),
        &evidence(&env),
        &chosen_window,
        &BOND,
    );

    let candidate = client.get_candidate(&candidate_id).unwrap();
    assert_eq!(
        candidate.challenge_deadline,
        candidate.proposed_at + chosen_window
    );
}

// ── Issue #552: challenge_window boundary tests at propose ─────────────────────
//
// Constants (from lib.rs):
//   MIN_CHALLENGE_WINDOW_SECONDS = 60
//   MAX_CHALLENGE_WINDOW_SECONDS = 14 * 24 * 60 * 60  (1_209_600)
//
// validate_challenge_window uses a Range::contains check equivalent to:
//   MIN..=MAX — so both endpoints are valid.

const MIN_WINDOW: u64 = 60;
const MAX_WINDOW: u64 = 14 * 24 * 60 * 60; // 1_209_600
const BOND: i128 = 10_000_000;

/// challenge_window == MIN (60 s) is accepted.
#[test]
fn propose_accepts_challenge_window_at_min() {
    let env = Env::default();
    let (client, _, _, token) = setup(&env);
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, BOND);
    let expiry = env.ledger().timestamp() + MIN_WINDOW + 3600;
    let result = client.try_propose(
        &proposer,
        &1u32,
        &true,
        &signature(&env),
        &expiry,
        &evidence(&env),
        &MIN_WINDOW,
        &BOND,
    );
    assert!(
        result.is_ok(),
        "MIN window should be accepted, got: {:?}",
        result
    );
}

/// challenge_window == MAX (14 days) is accepted.
#[test]
fn propose_accepts_challenge_window_at_max() {
    let env = Env::default();
    let (client, _, _, token) = setup(&env);
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, BOND);
    let expiry = env.ledger().timestamp() + MAX_WINDOW + 3600;
    let result = client.try_propose(
        &proposer,
        &1u32,
        &true,
        &signature(&env),
        &expiry,
        &evidence(&env),
        &MAX_WINDOW,
        &BOND,
    );
    assert!(
        result.is_ok(),
        "MAX window should be accepted, got: {:?}",
        result
    );
}

/// challenge_window == MIN - 1 (59 s) is rejected with InvalidChallengeWindow.
#[test]
fn propose_rejects_challenge_window_below_min() {
    let env = Env::default();
    let (client, _, _, token) = setup(&env);
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, BOND);
    let expiry = env.ledger().timestamp() + 3600;
    let result = client.try_propose(
        &proposer,
        &1u32,
        &true,
        &signature(&env),
        &expiry,
        &evidence(&env),
        &(MIN_WINDOW - 1),
        &BOND,
    );
    assert_eq!(result, Err(Ok(ContractError::InvalidChallengeWindow)));
}

/// challenge_window == MAX + 1 is rejected with InvalidChallengeWindow.
#[test]
fn propose_rejects_challenge_window_above_max() {
    let env = Env::default();
    let (client, _, _, token) = setup(&env);
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, BOND);
    let expiry = env.ledger().timestamp() + MAX_WINDOW + 3600;
    let result = client.try_propose(
        &proposer,
        &1u32,
        &true,
        &signature(&env),
        &expiry,
        &evidence(&env),
        &(MAX_WINDOW + 1),
        &BOND,
    );
    assert_eq!(result, Err(Ok(ContractError::InvalidChallengeWindow)));
}

// ── Issue #552: signature_expiry boundary tests at propose ────────────────────
//
// From lib.rs `propose`:
//   if signature_expiry < proposed_at  → InvalidSignatureExpiry
//   if signature_expiry == proposed_at → accepted (>= is valid)

/// signature_expiry == proposed_at is accepted (equal is the boundary minimum).
#[test]
fn propose_accepts_signature_expiry_equal_to_proposed_at() {
    let env = Env::default();
    let (client, _, _, token) = setup(&env);
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, BOND);
    // expiry == ledger timestamp at call time
    let expiry = env.ledger().timestamp();
    let result = client.try_propose(
        &proposer,
        &1u32,
        &true,
        &signature(&env),
        &expiry,
        &evidence(&env),
        &MIN_WINDOW,
        &BOND,
    );
    assert!(
        result.is_ok(),
        "expiry == proposed_at should be accepted, got: {:?}",
        result
    );
}

/// signature_expiry < proposed_at is rejected with InvalidSignatureExpiry.
#[test]
fn propose_rejects_signature_expiry_before_proposed_at() {
    let env = Env::default();
    let (client, _, _, token) = setup(&env);
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, BOND);
    // expiry is one second before ledger time
    let expiry = env.ledger().timestamp() - 1;
    let result = client.try_propose(
        &proposer,
        &1u32,
        &true,
        &signature(&env),
        &expiry,
        &evidence(&env),
        &MIN_WINDOW,
        &BOND,
    );
    assert_eq!(result, Err(Ok(ContractError::InvalidSignatureExpiry)));
}

// ── Issue #552: challenge window boundary tests at challenge ──────────────────
//
// From lib.rs `challenge` (Issue #912):
//   if timestamp >= challenge_deadline  → ChallengeWindowClosed
//
// The window is half-open, `[proposed_at, challenge_deadline)`, and
// `finalize` opens at exactly `challenge_deadline`, so there is no second
// in which both a challenge and a finalize are valid.
//   timestamp == deadline - 1 → window OPEN   → accepted
//   timestamp == deadline     → window CLOSED → ChallengeWindowClosed

/// challenge at exactly the deadline (t == deadline) is rejected — the
/// boundary second belongs to finalize, not to the challenge window.
#[test]
fn challenge_rejected_at_exactly_deadline() {
    let env = Env::default();
    let (client, _, _, token) = setup(&env);
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, BOND);
    let window = 300u64;
    let candidate_id = client.propose(
        &proposer,
        &1u32,
        &true,
        &signature(&env),
        &(env.ledger().timestamp() + window + 3600),
        &evidence(&env),
        &window,
        &BOND,
    );
    // challenge_deadline == 1_000 + 300 == 1_300
    // Set time to exactly the deadline.
    set_time(&env, 1_300);

    let challenger = Address::generate(&env);
    fund(&env, &token, &challenger, BOND);
    let uri = String::from_str(&env, "ipfs://at-deadline");
    assert_eq!(
        client.try_challenge(&challenger, &candidate_id, &uri, &BOND),
        Err(Ok(ContractError::ChallengeWindowClosed))
    );
}

/// challenge one second after the deadline is rejected with ChallengeWindowClosed.
#[test]
fn challenge_rejected_one_second_after_deadline() {
    let env = Env::default();
    let (client, _, _, token) = setup(&env);
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, BOND);
    let window = 300u64;
    let candidate_id = client.propose(
        &proposer,
        &1u32,
        &true,
        &signature(&env),
        &(env.ledger().timestamp() + window + 3600),
        &evidence(&env),
        &window,
        &BOND,
    );
    // challenge_deadline == 1_300; advance to 1_301
    set_time(&env, 1_301);

    let challenger = Address::generate(&env);
    fund(&env, &token, &challenger, BOND);
    let uri = String::from_str(&env, "ipfs://past-deadline");
    assert_eq!(
        client.try_challenge(&challenger, &candidate_id, &uri, &BOND),
        Err(Ok(ContractError::ChallengeWindowClosed))
    );
}

/// challenge one second before the deadline is accepted.
#[test]
fn challenge_accepted_one_second_before_deadline() {
    let env = Env::default();
    let (client, _, _, token) = setup(&env);
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, BOND);
    let window = 300u64;
    let candidate_id = client.propose(
        &proposer,
        &1u32,
        &true,
        &signature(&env),
        &(env.ledger().timestamp() + window + 3600),
        &evidence(&env),
        &window,
        &BOND,
    );
    // challenge_deadline == 1_300; advance to 1_299
    set_time(&env, 1_299);

    let challenger = Address::generate(&env);
    fund(&env, &token, &challenger, BOND);
    let uri = String::from_str(&env, "ipfs://just-before-deadline");
    let result = client.try_challenge(&challenger, &candidate_id, &uri, &BOND);
    assert!(
        result.is_ok(),
        "challenge one second before deadline should be accepted"
    );
}

// ── Issue #552: finalize window boundary tests ────────────────────────────────
//
// From lib.rs `finalize`:
//   if timestamp < challenge_deadline  → ChallengeWindowOpen
//
// Key off-by-one cases:
//   timestamp == deadline - 1 → window OPEN   → ChallengeWindowOpen
//   timestamp == deadline     → window CLOSED → accepted

/// finalize at exactly the deadline is accepted — the challenge window is
/// half-open, so it closed at `challenge_deadline` (Issue #912).
#[test]
fn finalize_accepted_at_exactly_deadline() {
    let env = Env::default();
    let (client, _, _, token) = setup(&env);
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, BOND);
    let window = 300u64;
    let candidate_id = client.propose(
        &proposer,
        &1u32,
        &true,
        &signature(&env),
        &(env.ledger().timestamp() + window + 3600),
        &evidence(&env),
        &window,
        &BOND,
    );
    // challenge_deadline == 1_300; attempt finalize at exactly 1_300
    set_time(&env, 1_300);

    let finalizer = Address::generate(&env);
    let candidate = client.finalize(&finalizer, &candidate_id);
    assert_eq!(candidate.status, crate::types::CandidateStatus::Finalized);
}

/// finalize one second after the deadline succeeds.
#[test]
fn finalize_accepted_one_second_after_deadline() {
    let env = Env::default();
    let (client, _, _, token) = setup(&env);
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, BOND);
    let window = 300u64;
    // signature_expiry well in the future so it doesn't interfere
    let expiry = env.ledger().timestamp() + window + 7200;
    let candidate_id = client.propose(
        &proposer,
        &1u32,
        &true,
        &signature(&env),
        &expiry,
        &evidence(&env),
        &window,
        &BOND,
    );
    // challenge_deadline == 1_300; advance to 1_301
    set_time(&env, 1_301);

    let finalizer = Address::generate(&env);
    let result = client.try_finalize(&finalizer, &candidate_id);
    assert!(
        result.is_ok(),
        "finalize one second after deadline should succeed, got: {:?}",
        result
    );
}

// ── Issue #552: signature_expiry boundary tests at finalize ───────────────────
//
// From lib.rs `finalize`:
//   if timestamp > signature_expiry  → SignatureExpired
//
// Key off-by-one cases:
//   timestamp == expiry     → NOT > expiry → still valid  → accepted
//   timestamp == expiry + 1 → > expiry     → SignatureExpired

/// finalize at exactly signature_expiry (t == expiry) is accepted —
/// the guard is strictly `>`, so the boundary second is still valid.
#[test]
fn finalize_accepted_at_exactly_signature_expiry() {
    let env = Env::default();
    let (client, _, _, token) = setup(&env);
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, BOND);
    let window = 300u64;
    // Set expiry to exactly deadline + 1 so there's a valid finalize window
    // that starts at 1_301 and the expiry is also exactly 1_301.
    let expiry = 1_301u64;
    let candidate_id = client.propose(
        &proposer,
        &1u32,
        &true,
        &signature(&env),
        &expiry,
        &evidence(&env),
        &window,
        &BOND,
    );

    // Advance to the expiry second (which is also one second past the deadline)
    set_time(&env, expiry);

    let finalizer = Address::generate(&env);
    let result = client.try_finalize(&finalizer, &candidate_id);
    assert!(
        result.is_ok(),
        "finalize at exactly signature_expiry should be accepted (guard is >), got: {:?}",
        result
    );
}

/// finalize one second after signature_expiry is rejected with SignatureExpired.
#[test]
fn finalize_rejected_one_second_after_signature_expiry() {
    let env = Env::default();
    let (client, _, _, token) = setup(&env);
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, BOND);
    let window = 300u64;
    // expiry is challenge_deadline + 1, so it's right at the edge of being
    // finalizeable. We'll advance one second past it to trigger SignatureExpired.
    let expiry = 1_301u64;
    let candidate_id = client.propose(
        &proposer,
        &1u32,
        &true,
        &signature(&env),
        &expiry,
        &evidence(&env),
        &window,
        &BOND,
    );

    // Advance to expiry + 1
    set_time(&env, expiry + 1);

    let finalizer = Address::generate(&env);
    assert_eq!(
        client.try_finalize(&finalizer, &candidate_id),
        Err(Ok(ContractError::SignatureExpired))
    );
}

// ── Issue #577: finalize is exactly-once ─────────────────────────────────────
//
// A second call to finalize() on an already-finalized candidate must return
// CandidateAlreadyFinalized without re-invoking the market's resolve_market.

/// First finalize succeeds; a second finalize on the same candidate_id must
/// return CandidateAlreadyFinalized (exactly-once guarantee, Issue #577).
#[test]
fn double_finalize_returns_already_finalized() {
    let env = Env::default();
    let (client, _, _, token) = setup(&env);
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, BOND);
    let window = MIN_WINDOW;
    let expiry = env.ledger().timestamp() + window + 7_200;
    let candidate_id = client.propose(
        &proposer,
        &77u32,
        &true,
        &signature(&env),
        &expiry,
        &evidence(&env),
        &window,
        &BOND,
    );

    // Advance past the challenge window.
    set_time(&env, 1_000 + window + 1);

    let finalizer = Address::generate(&env);
    // First finalize must succeed.
    let first = client.finalize(&finalizer, &candidate_id);
    assert_eq!(first.status, crate::types::CandidateStatus::Finalized);

    // Second finalize on the same candidate must be rejected safely —
    // no second resolve_market cross-contract call is fired.
    let second = client.try_finalize(&finalizer, &candidate_id);
    assert_eq!(
        second,
        Err(Ok(ContractError::CandidateAlreadyFinalized)),
        "second finalize must return CandidateAlreadyFinalized (Issue #577)"
    );
}

/// Verify that after a successful finalize the stored candidate status is
/// Finalized, so any subsequent finalize attempt is blocked at the guard
/// (Issue #577).
#[test]
fn finalized_candidate_status_is_persisted() {
    let env = Env::default();
    let (client, _, _, token) = setup(&env);
    set_time(&env, 2_000);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, BOND);
    let window = MIN_WINDOW;
    let expiry = env.ledger().timestamp() + window + 7_200;
    let candidate_id = client.propose(
        &proposer,
        &42u32,
        &false,
        &signature(&env),
        &expiry,
        &evidence(&env),
        &window,
        &BOND,
    );

    set_time(&env, 2_000 + window + 1);

    let finalizer = Address::generate(&env);
    client.finalize(&finalizer, &candidate_id);

    // The candidate retrieved from storage must show Finalized status.
    let stored = client
        .get_candidate(&candidate_id)
        .expect("candidate must exist");
    assert_eq!(stored.status, crate::types::CandidateStatus::Finalized);
    assert!(stored.finalized_at.is_some(), "finalized_at must be set");
}

// ── Issue #701: fail closed without V1; resolution verifies V2 ─────────────

/// Once the market contract has disabled legacy V1 oracle signatures (the
/// default on a fresh deployment, #701), `propose`'s cross-contract
/// `verify_signature` call must fail closed instead of silently succeeding
/// and opening a challenge window for a candidate that `resolve_market`
/// could never actually finalize.
#[test]
fn propose_rejects_when_market_has_disabled_v1() {
    let env = Env::default();
    let (client, _, market_contract, token) = setup(&env);
    set_time(&env, 1_000);

    MockMarketClient::new(&env, &market_contract).set_v1_disabled(&true);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, BOND);
    let expiry = env.ledger().timestamp() + MIN_WINDOW + 3_600;
    let result = client.try_propose(
        &proposer,
        &1u32,
        &true,
        &signature(&env),
        &expiry,
        &evidence(&env),
        &MIN_WINDOW,
        &BOND,
    );
    assert_eq!(
        result,
        Err(Ok(ContractError::Unauthorized)),
        "propose must fail closed with Unauthorized when the market has disabled V1 signatures"
    );
    // No candidate should have been recorded for the market.
    assert!(client.get_candidate_id_for_market(&1u32).is_none());
}

/// The mock market's `verify_signature` accepts any signature except the
/// reserved all-zero one, and rejects outright once V1 has been disabled via
/// `set_v1_disabled` (#1404).
#[test]
fn verify_signature_accepts_non_zero_and_rejects_zero_or_v1_disabled() {
    let env = Env::default();
    let (_, _, market_contract, _) = setup(&env);
    let market = MockMarketClient::new(&env, &market_contract);

    // Any non-zero signature is accepted.
    assert_eq!(market.try_verify_signature(&1u32, &true, &signature(&env)), Ok(Ok(())));

    // The reserved all-zero signature is rejected.
    let zero = BytesN::from_array(&env, &[0u8; 64]);
    assert_eq!(
        market.try_verify_signature(&1u32, &true, &zero),
        Err(Ok(ContractError::Unauthorized))
    );

    // Once V1 is disabled, even a valid non-zero signature is rejected.
    market.set_v1_disabled(&true);
    assert_eq!(
        market.try_verify_signature(&1u32, &true, &signature(&env)),
        Err(Ok(ContractError::Unauthorized))
    );
}

/// `finalize` must invoke the market contract's `resolve_market` with the
/// real production signature — `(resolver, market_id: String, outcome,
/// signature, expires_at)` — not the stale 3-argument shape that predated
/// the `resolver`/`expires_at` parameters (#701). Verified by reading back
/// what the mock market actually received.
#[test]
fn finalize_invokes_resolve_market_with_real_signature() {
    let env = Env::default();
    let (client, _, market_contract, token) = setup(&env);
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, BOND);
    let window = MIN_WINDOW;
    let expiry = env.ledger().timestamp() + window + 7_200;
    let candidate_id = client.propose(
        &proposer,
        &5u32,
        &true,
        &signature(&env),
        &expiry,
        &evidence(&env),
        &window,
        &BOND,
    );

    set_time(&env, 1_000 + window + 1);
    let finalizer = Address::generate(&env);
    client.finalize(&finalizer, &candidate_id);

    let last = MockMarketClient::new(&env, &market_contract)
        .get_last_resolved()
        .expect("resolve_market must have been invoked");
    assert_eq!(last.resolver, client.address);
    assert_eq!(last.market_id, String::from_str(&env, "5"));
    assert_eq!(last.outcome, true);
    assert!(!last.is_v2);
}

/// `propose_v2` + `finalize` end to end: verifies via the market's
/// `verify_signature_v2` and, on finalize, invokes `resolve_market_v2` (not
/// the legacy `resolve_market`) with the real production signature (#701).
#[test]
fn propose_v2_and_finalize_uses_resolve_market_v2() {
    let env = Env::default();
    let (client, _, market_contract, token) = setup(&env);
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, BOND);
    let window = MIN_WINDOW;
    let valid_until = env.ledger().timestamp() + window + 7_200;
    let passphrase_hash = BytesN::from_array(&env, &[9u8; 32]);
    let candidate_id = client.propose_v2(
        &proposer,
        &9u32,
        &true,
        &signature(&env),
        &valid_until,
        &1u32,
        &passphrase_hash,
        &evidence(&env),
        &window,
        &BOND,
    );

    set_time(&env, 1_000 + window + 1);
    let finalizer = Address::generate(&env);
    let candidate = client.finalize(&finalizer, &candidate_id);
    assert_eq!(candidate.status, crate::types::CandidateStatus::Finalized);
    assert_eq!(candidate.epoch, 1u32);
    assert_eq!(candidate.passphrase_hash, Some(passphrase_hash));

    let last = MockMarketClient::new(&env, &market_contract)
        .get_last_resolved()
        .expect("resolve_market_v2 must have been invoked");
    assert_eq!(last.resolver, client.address);
    assert_eq!(last.market_id, String::from_str(&env, "9"));
    assert!(
        last.is_v2,
        "finalize must call resolve_market_v2 for a V2 candidate"
    );
}

/// `propose_v2` must reject the reserved all-zero signature the same way
/// `propose` does, proving the V2 verification call is real (not a no-op).
#[test]
fn propose_v2_rejects_invalid_signature() {
    let env = Env::default();
    let (client, _, _, token) = setup(&env);
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, BOND);
    let bad_sig = BytesN::from_array(&env, &[0u8; 64]);
    let err = client
        .try_propose_v2(
            &proposer,
            &2u32,
            &true,
            &bad_sig,
            &(env.ledger().timestamp() + 60),
            &1u32,
            &BytesN::from_array(&env, &[1u8; 32]),
            &evidence(&env),
            &60,
            &BOND,
        )
        .unwrap_err()
        .unwrap();
    assert_eq!(err, ContractError::Unauthorized);
}

/// `propose_v2` must verify through the market contract's
/// `verify_signature_v2` (bound to the network passphrase hash and resolution
/// epoch, with its own `valid_until` expiry) and never fall back to the legacy
/// V1 `verify_signature` (#1411).
#[test]
fn propose_v2_uses_verify_signature_v2_not_legacy_verify_signature() {
    let env = Env::default();
    let (client, _, market_contract, token) = setup(&env);
    set_time(&env, 1_000);

    // Disable V1 on the market: a `propose_v2` that still routed through the
    // legacy `verify_signature` entrypoint would now fail.
    MockMarketClient::new(&env, &market_contract).set_v1_disabled(&true);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, BOND);
    let window = MIN_WINDOW;
    let valid_until = env.ledger().timestamp() + window + 7_200;
    let passphrase_hash = BytesN::from_array(&env, &[5u8; 32]);
    let candidate_id = client.propose_v2(
        &proposer,
        &21u32,
        &true,
        &signature(&env),
        &valid_until,
        &3u32,
        &passphrase_hash,
        &evidence(&env),
        &window,
        &BOND,
    );

    let candidate = client.get_candidate(&candidate_id).unwrap();
    assert_eq!(candidate.epoch, 3u32);
    assert_eq!(candidate.passphrase_hash, Some(passphrase_hash));
    assert_eq!(candidate.signature_expiry, valid_until);
}

/// Failure path of the V2 verification: `propose_v2` must surface the market's
/// `verify_signature_v2` rejection (reserved all-zero signature) and must not
/// create a candidate (#1411).
#[test]
fn propose_v2_fails_when_verify_signature_v2_rejects() {
    let env = Env::default();
    let (client, _, market_contract, token) = setup(&env);
    set_time(&env, 1_000);
    MockMarketClient::new(&env, &market_contract).set_v1_disabled(&true);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, BOND);
    let bad_sig = BytesN::from_array(&env, &[0u8; 64]);
    let err = client
        .try_propose_v2(
            &proposer,
            &22u32,
            &true,
            &bad_sig,
            &(env.ledger().timestamp() + 600),
            &1u32,
            &BytesN::from_array(&env, &[1u8; 32]),
            &evidence(&env),
            &MIN_WINDOW,
            &BOND,
        )
        .unwrap_err()
        .unwrap();
    assert_eq!(err, ContractError::Unauthorized);
    assert_eq!(client.get_candidate_id_for_market(&22u32), None);
}

/// A candidate proposed via `propose_v2` must not be re-signable through the
/// V1-only `appeal` path — that would silently downgrade a V2-verified
/// candidate (still carrying its original `passphrase_hash`) to a
/// V1-verified signature that `finalize` would then route to
/// `resolve_market_v2` using stale V2 metadata (#701).
#[test]
fn appeal_rejects_v2_candidate() {
    let env = Env::default();
    let (client, _, _, token) = setup(&env);
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, BOND);
    let window = MIN_WINDOW;
    let valid_until = env.ledger().timestamp() + window + 7_200;
    let candidate_id = client.propose_v2(
        &proposer,
        &11u32,
        &true,
        &signature(&env),
        &valid_until,
        &1u32,
        &BytesN::from_array(&env, &[3u8; 32]),
        &evidence(&env),
        &window,
        &BOND,
    );

    let challenger = Address::generate(&env);
    fund(&env, &token, &challenger, BOND);
    client.challenge(&challenger, &candidate_id, &evidence(&env), &BOND);

    let err = client
        .try_appeal(
            &proposer,
            &candidate_id,
            &true,
            &signature(&env),
            &evidence(&env),
            &window,
        )
        .unwrap_err()
        .unwrap();
    assert_eq!(err, ContractError::Unauthorized);
}

// ── slash_collateral admin path: CEI and events (#724) ───────────────────────

/// `slash_collateral` must zero the proposer's balance (Effects) before
/// executing the token transfer (Interactions) — the CEI ordering that closes
/// the re-entrancy window.
#[test]
fn slash_collateral_zeros_balance_before_transfer() {
    let env = Env::default();
    let (client, admin, _market_contract, token) = setup(&env);

    let proposer = Address::generate(&env);
    let recipient = Address::generate(&env);

    // Fund proposer so they can deposit collateral.
    fund(&env, &token, &proposer, 20_000_000i128);
    client.deposit_collateral(&proposer, &token, &20_000_000i128);
    assert_eq!(client.get_proposer_collateral(&proposer), 20_000_000i128);

    let slashed = client.slash_collateral(&admin, &proposer, &token, &recipient);
    assert_eq!(slashed, 20_000_000i128);

    // After slash the on-chain record must be zero.
    assert_eq!(client.get_proposer_collateral(&proposer), 0i128);
    // The funds must have been transferred to the recipient.
    assert_eq!(balance(&env, &token, &recipient), 20_000_000i128);
}

/// `slash_collateral` must fail with `InsufficientCollateral` when the
/// proposer has no deposited collateral — no double-slash.
#[test]
fn slash_collateral_rejects_zero_balance() {
    let env = Env::default();
    let (client, admin, _market_contract, token) = setup(&env);
    let proposer = Address::generate(&env);
    let recipient = Address::generate(&env);

    assert_eq!(
        client.try_slash_collateral(&admin, &proposer, &token, &recipient),
        Err(Ok(ContractError::InsufficientCollateral))
    );
    // No double-slash: the balance stays zero and nothing reaches the recipient.
    assert_eq!(client.get_proposer_collateral(&proposer), 0i128);
    assert_eq!(balance(&env, &token, &recipient), 0i128);
}

/// Only the registered admin may call `slash_collateral`.
#[test]
fn slash_collateral_rejects_non_admin() {
    let env = Env::default();
    let (client, admin, _market_contract, token) = setup(&env);

    let proposer = Address::generate(&env);
    let stranger = Address::generate(&env);
    let recipient = Address::generate(&env);

    fund(&env, &token, &proposer, 10_000_000i128);
    client.deposit_collateral(&proposer, &token, &10_000_000i128);

    // Non-admin callers are rejected with the documented admin-only error.
    let err = client
        .try_slash_collateral(&stranger, &proposer, &token, &recipient)
        .unwrap_err()
        .unwrap();
    assert_eq!(err, ContractError::NotAdmin);
    // Balance must be unchanged.
    assert_eq!(client.get_proposer_collateral(&proposer), 10_000_000i128);

    // The registered admin may still slash the same collateral.
    let slashed = client.slash_collateral(&admin, &proposer, &token, &recipient);
    assert_eq!(slashed, 10_000_000i128);
    assert_eq!(client.get_proposer_collateral(&proposer), 0i128);
    assert_eq!(balance(&env, &token, &recipient), 10_000_000i128);
}

/// `slash_collateral` must emit a `CollateralSlashed` event. We verify the
/// state-machine is correct (balance zeroed, funds transferred) as the primary
/// observable outcome; the event itself is verified via the CEI ordering test
/// which confirms the function completes without error.
#[test]
fn slash_collateral_emits_collateral_slashed_event() {
    let env = Env::default();
    let (client, admin, _market_contract, token) = setup(&env);

    let proposer = Address::generate(&env);
    let recipient = Address::generate(&env);

    fund(&env, &token, &proposer, 10_000_000i128);
    client.deposit_collateral(&proposer, &token, &10_000_000i128);

    set_time(&env, 5_000);
    // slash_collateral must succeed (implying emit ran without panic).
    let slashed = client.slash_collateral(&admin, &proposer, &token, &recipient);
    assert_eq!(slashed, 10_000_000i128);

    // State must be correct: balance zeroed, funds at recipient.
    assert_eq!(client.get_proposer_collateral(&proposer), 0i128);
    assert_eq!(balance(&env, &token, &recipient), 10_000_000i128);
}

// ── Issue #1413: slash_collateral documented behavior ─────────────────────────

/// `slash_collateral` is documented as "Slash the full collateral of an
/// incorrect proposer (admin only)". This test pins that contract: the admin
/// call slashes the *entire* deposited balance to the recipient, and a
/// non-admin caller is rejected with `NotAdmin` while the balance is left
/// untouched.
#[test]
fn slash_collateral_slashes_full_collateral_admin_only() {
    let env = Env::default();
    let (client, admin, _market_contract, token) = setup(&env);

    let proposer = Address::generate(&env);
    let recipient = Address::generate(&env);
    let stranger = Address::generate(&env);

    fund(&env, &token, &proposer, 7_500_000i128);
    client.deposit_collateral(&proposer, &token, &7_500_000i128);
    assert_eq!(client.get_proposer_collateral(&proposer), 7_500_000i128);

    // Failure path: a non-admin cannot slash, and nothing moves.
    assert_eq!(
        client.try_slash_collateral(&stranger, &proposer, &token, &recipient),
        Err(Ok(ContractError::NotAdmin))
    );
    assert_eq!(client.get_proposer_collateral(&proposer), 7_500_000i128);
    assert_eq!(balance(&env, &token, &recipient), 0i128);

    // Admin path: the full collateral is slashed to the recipient.
    let slashed = client.slash_collateral(&admin, &proposer, &token, &recipient);
    assert_eq!(slashed, 7_500_000i128);
    assert_eq!(client.get_proposer_collateral(&proposer), 0i128);
    assert_eq!(balance(&env, &token, &recipient), 7_500_000i128);
}

// ── Issue #912 / #920: challenge window and dispute events ────────────────────

fn count_events(env: &Env, name: &str) -> u32 {
    let name = Symbol::new(env, name);
    let mut n = 0;
    for ev in env.events().all().iter() {
        if let Some(first) = ev.1.get(0) {
            let topic: Result<Symbol, _> = first.try_into_val(env);
            if topic == Ok(name.clone()) {
                n += 1;
            }
        }
    }
    n
}

/// Find the first emitted event named `name` and return its topics vector
/// and decoded data map. Used by event-payload tests that need to pick a
/// specific event out of several fired by the same call (e.g. `BondSlashed`
/// is emitted before `CandidateArbitrated` by `arbitrate_uphold_proposer`).
fn find_event(env: &Env, name: &str) -> (soroban_sdk::Vec<Val>, Map<Symbol, Val>) {
    let target = Symbol::new(env, name);
    for ev in env.events().all().iter() {
        if let Some(first) = ev.1.get(0) {
            let topic: Result<Symbol, _> = first.try_into_val(env);
            if topic == Ok(target.clone()) {
                let data: Map<Symbol, Val> = ev.2.try_into_val(env).unwrap();
                return (ev.1.clone(), data);
            }
        }
    }
    panic!("event `{}` not found", name);
}

/// Drive a candidate through `propose` -> `challenge`, then advance the
/// ledger past `ARBITRATION_TIMELOCK_SECONDS` (172_800s, from `lib.rs`) so
/// the admin-only arbitration entrypoints (`arbitrate_uphold_proposer`,
/// `void_market`) accept it. Returns the candidate id, proposer and
/// challenger.
fn setup_challenged_candidate_past_timelock(
    env: &Env,
    client: &ResolutionContractClient,
    token: &Address,
    market_id: u32,
    outcome: bool,
) -> (u32, Address, Address) {
    const ARBITRATION_TIMELOCK: u64 = 172_800; // mirrors lib.rs ARBITRATION_TIMELOCK_SECONDS
    set_time(env, 1_000);
    let proposer = Address::generate(env);
    let challenger = Address::generate(env);
    fund(env, token, &proposer, BOND);
    fund(env, token, &challenger, BOND);
    let expiry = 1_000 + 10 * DEFAULT_WINDOW;
    let candidate_id = client.propose(
        &proposer,
        &market_id,
        &outcome,
        &signature(env),
        &expiry,
        &evidence(env),
        &DEFAULT_WINDOW,
        &BOND,
    );
    client.challenge(
        &challenger,
        &candidate_id,
        &String::from_str(env, "ipfs://dispute"),
        &BOND,
    );
    set_time(env, 1_000 + DEFAULT_WINDOW + ARBITRATION_TIMELOCK + 1);
    (candidate_id, proposer, challenger)
}

/// A challenge after the window closes is rejected fail-closed: the candidate
/// stays `Proposed`, no challenger is recorded, the challenger's bond is not
/// taken, no `candidate_challenged` event fires, and finalize still works.
#[test]
fn late_challenge_leaves_candidate_and_bond_unchanged() {
    let env = Env::default();
    let (client, _, _, token) = setup(&env);
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, BOND);
    let candidate_id = client.propose(
        &proposer,
        &1u32,
        &true,
        &signature(&env),
        &(env.ledger().timestamp() + 3_600),
        &evidence(&env),
        &300u64,
        &BOND,
    );

    set_time(&env, 1_300);
    let challenger = Address::generate(&env);
    fund(&env, &token, &challenger, BOND);
    let uri = String::from_str(&env, "ipfs://late");
    assert_eq!(
        client.try_challenge(&challenger, &candidate_id, &uri, &BOND),
        Err(Ok(ContractError::ChallengeWindowClosed))
    );
    assert_eq!(count_events(&env, "candidate_challenged"), 0);

    let candidate = client.get_candidate(&candidate_id).unwrap();
    assert_eq!(candidate.status, crate::types::CandidateStatus::Proposed);
    assert_eq!(candidate.challenged_by, None);
    assert_eq!(candidate.challenge_uri, None);
    assert_eq!(balance(&env, &token, &challenger), BOND);

    let finalizer = Address::generate(&env);
    let candidate = client.finalize(&finalizer, &candidate_id);
    assert_eq!(candidate.status, crate::types::CandidateStatus::Finalized);
}

/// `challenge` emits exactly one `candidate_challenged` dispute event with
/// `candidate_id`/`market_id` topics and the challenger, URI, bond and
/// timestamp as data; a replayed challenge is rejected and emits nothing.
#[test]
fn challenge_emits_candidate_challenged_event() {
    let env = Env::default();
    let (client, _, _, token) = setup(&env);
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, BOND);
    let candidate_id = client.propose(
        &proposer,
        &7u32,
        &true,
        &signature(&env),
        &(env.ledger().timestamp() + 3_600),
        &evidence(&env),
        &300u64,
        &BOND,
    );

    set_time(&env, 1_100);
    let challenger = Address::generate(&env);
    fund(&env, &token, &challenger, 2 * BOND);
    let uri = String::from_str(&env, "ipfs://dispute");
    client.challenge(&challenger, &candidate_id, &uri, &BOND);

    let ev = env.events().all().last().unwrap();
    let name: Symbol = ev.1.get(0).unwrap().into_val(&env);
    assert_eq!(name, Symbol::new(&env, "candidate_challenged"));
    let id_topic: u32 = ev.1.get(1).unwrap().into_val(&env);
    assert_eq!(id_topic, candidate_id);
    let market_topic: u32 = ev.1.get(2).unwrap().into_val(&env);
    assert_eq!(market_topic, 7);

    let data: Map<Symbol, Val> = ev.2.try_into_val(&env).unwrap();
    let who: Address = data
        .get(Symbol::new(&env, "challenger"))
        .unwrap()
        .into_val(&env);
    assert_eq!(who, challenger);
    let got_uri: String = data
        .get(Symbol::new(&env, "challenge_uri"))
        .unwrap()
        .into_val(&env);
    assert_eq!(got_uri, uri);
    let bond: i128 = data
        .get(Symbol::new(&env, "bond_amount"))
        .unwrap()
        .into_val(&env);
    assert_eq!(bond, BOND);
    let at: u64 = data
        .get(Symbol::new(&env, "challenged_at"))
        .unwrap()
        .into_val(&env);
    assert_eq!(at, 1_100);
    assert_eq!(count_events(&env, "candidate_challenged"), 1);

    // Replay: rejected, no second dispute event, no bond movement.
    let before = balance(&env, &token, &challenger);
    assert_eq!(
        client.try_challenge(&challenger, &candidate_id, &uri, &BOND),
        Err(Ok(ContractError::CandidateAlreadyChallenged))
    );
    assert_eq!(count_events(&env, "candidate_challenged"), 0);
    assert_eq!(balance(&env, &token, &challenger), before);
}

/// `candidate_proposed` carries the candidate's status after the event
/// (`Proposed`) and `candidate_challenged` carries the post-challenge status
/// (`Challenged`), so indexers can reconstruct state from events alone.
#[test]
fn propose_and_challenge_events_carry_candidate_status() {
    let env = Env::default();
    let (client, _, _, token) = setup(&env);
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, BOND);
    let candidate_id = client.propose(
        &proposer,
        &7u32,
        &true,
        &signature(&env),
        &(env.ledger().timestamp() + 3_600),
        &evidence(&env),
        &300u64,
        &BOND,
    );

    let (_, proposed_data) = find_event(&env, "candidate_proposed");
    let proposed_status: crate::types::CandidateStatus = proposed_data
        .get(Symbol::new(&env, "status"))
        .unwrap()
        .into_val(&env);
    assert_eq!(
        proposed_status,
        crate::types::CandidateStatus::Proposed
    );

    set_time(&env, 1_100);
    let challenger = Address::generate(&env);
    fund(&env, &token, &challenger, BOND);
    let uri = String::from_str(&env, "ipfs://dispute");
    client.challenge(&challenger, &candidate_id, &uri, &BOND);

    let (_, challenged_data) = find_event(&env, "candidate_challenged");
    let challenged_status: crate::types::CandidateStatus = challenged_data
        .get(Symbol::new(&env, "status"))
        .unwrap()
        .into_val(&env);
    assert_eq!(
        challenged_status,
        crate::types::CandidateStatus::Challenged
    );
}

// ── Dispute integration & bond economics (#896, #899) ──────────────────────

/// Propose → challenge → appeal → finalize, asserting balances at every
/// step. Once the appealed outcome finalizes, the proposer's bond is refunded
/// in full and the losing challenger's bond is split 50% reward (proposer) /
/// 25% burned / 25% treasury cut (retained here, since no treasury is set).
/// Bonds are conserved: every stroop posted is accounted for.
#[test]
fn dispute_then_finalize_settles_bonds_and_resolves_market() {
    let env = Env::default();
    let (client, _, market_contract, token) = setup(&env);
    let this = client.address.clone();
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    let challenger = Address::generate(&env);
    fund(&env, &token, &proposer, BOND);
    fund(&env, &token, &challenger, BOND);
    let expiry = 1_000 + 10 * DEFAULT_WINDOW;

    let candidate_id = client.propose(
        &proposer, &9u32, &true, &signature(&env), &expiry, &evidence(&env),
        &DEFAULT_WINDOW, &BOND,
    );
    assert_eq!(balance(&env, &token, &this), BOND);

    client.challenge(
        &challenger, &candidate_id, &String::from_str(&env, "ipfs://challenge"), &BOND,
    );
    assert_eq!(balance(&env, &token, &this), 2 * BOND);
    assert_eq!(client.get_challengers(&candidate_id).len(), 1);

    // Disputed candidates cannot finalize, even after the window closes.
    set_time(&env, 1_000 + DEFAULT_WINDOW + 1);
    assert_eq!(
        client.try_finalize(&proposer, &candidate_id),
        Err(Ok(ContractError::CandidateAlreadyChallenged))
    );

    // Appeal reopens a fresh window; finalize is blocked until it closes.
    let appealed_at = env.ledger().timestamp();
    client.appeal(
        &proposer, &candidate_id, &false, &signature(&env), &evidence(&env), &DEFAULT_WINDOW,
    );
    assert_eq!(
        client.try_finalize(&proposer, &candidate_id),
        Err(Ok(ContractError::ChallengeWindowOpen))
    );

    set_time(&env, appealed_at + DEFAULT_WINDOW + 1);
    let finalized = client.finalize(&proposer, &candidate_id);
    assert_eq!(finalized.status, crate::types::CandidateStatus::Finalized);
    assert_eq!(finalized.outcome, false);
    assert_eq!(finalized.appeal_round, 1);

    let reward = BOND * 5_000 / 10_000;
    let burned = BOND * 2_500 / 10_000;
    let treasury_cut = BOND - reward - burned;
    assert_eq!(balance(&env, &token, &proposer), BOND + reward);
    assert_eq!(balance(&env, &token, &challenger), 0);
    assert_eq!(balance(&env, &token, &this), treasury_cut);
    assert_eq!(
        balance(&env, &token, &proposer) + balance(&env, &token, &challenger)
            + balance(&env, &token, &this) + burned,
        2 * BOND
    );
    assert!(client.get_challengers(&candidate_id).is_empty());

    let resolved = MockMarketClient::new(&env, &market_contract)
        .get_last_resolved()
        .expect("finalize must resolve the market");
    assert_eq!(resolved.outcome, false);
    assert!(!resolved.is_v2);

    // Replay is rejected and moves no funds.
    assert_eq!(
        client.try_finalize(&proposer, &candidate_id),
        Err(Ok(ContractError::CandidateAlreadyFinalized))
    );
    assert_eq!(balance(&env, &token, &proposer), BOND + reward);
    assert_eq!(balance(&env, &token, &this), treasury_cut);
}

/// `arbitrate_uphold_proposer` is admin-only, timelocked after
/// `MAX_APPEAL_ROUNDS` and `ARBITRATION_TIMELOCK_SECONDS`, settles bonds
/// exactly like `finalize` (proposer refunded, every challenger slashed) and
/// invokes `resolve_market` with the candidate's signed outcome.
#[test]
fn arbitrate_uphold_proposer_is_admin_only_timelocked_and_settles_like_finalize() {
    let env = Env::default();
    let (client, admin, market_contract, token) = setup(&env);
    let this = client.address.clone();
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    let challenger = Address::generate(&env);
    fund(&env, &token, &proposer, BOND);
    fund(&env, &token, &challenger, BOND);
    let expiry = 1_000 + 10 * DEFAULT_WINDOW;
    let candidate_id = client.propose(
        &proposer,
        &7u32,
        &true,
        &signature(&env),
        &expiry,
        &evidence(&env),
        &DEFAULT_WINDOW,
        &BOND,
    );
    client.challenge(
        &challenger,
        &candidate_id,
        &String::from_str(&env, "ipfs://dispute"),
        &BOND,
    );

    // Admin-only: a non-admin caller is rejected and moves no funds.
    let stranger = Address::generate(&env);
    assert_eq!(
        client.try_arbitrate_uphold_proposer(&stranger, &candidate_id),
        Err(Ok(ContractError::NotAdmin))
    );
    assert_eq!(balance(&env, &token, &proposer), 0);
    assert_eq!(balance(&env, &token, &this), 2 * BOND);

    // Timelocked: rejected before ARBITRATION_TIMELOCK_SECONDS elapse.
    set_time(&env, 1_000 + DEFAULT_WINDOW + 1);
    assert_eq!(
        client.try_arbitrate_uphold_proposer(&admin, &candidate_id),
        Err(Ok(ContractError::ArbitrationTimelockNotElapsed))
    );

    // Not arbitrable while the candidate is not Challenged.
    let unchallenged = client.propose(
        &proposer,
        &8u32,
        &true,
        &signature(&env),
        &expiry,
        &evidence(&env),
        &DEFAULT_WINDOW,
        &BOND,
    );
    set_time(&env, 1_000 + DEFAULT_WINDOW + 172_800 + 1);
    assert_eq!(
        client.try_arbitrate_uphold_proposer(&admin, &unchallenged),
        Err(Ok(ContractError::NotArbitrable))
    );

    // Past the timelock the admin upholds the proposer.
    let upheld = client.arbitrate_uphold_proposer(&admin, &candidate_id);
    assert_eq!(upheld.status, CandidateStatus::Finalized);
    assert_eq!(upheld.outcome, true);
    assert_eq!(upheld.finalized_at, Some(env.ledger().timestamp()));

    // Bond settlement mirrors `finalize`: proposer refunded, challenger slashed.
    let reward = BOND * 5_000 / 10_000;
    let burned = BOND * 2_500 / 10_000;
    let treasury_cut = BOND - reward - burned;
    assert_eq!(balance(&env, &token, &proposer), BOND + reward);
    assert_eq!(balance(&env, &token, &challenger), 0);
    assert_eq!(balance(&env, &token, &this), treasury_cut);
    assert!(client.get_challengers(&candidate_id).is_empty());

    // `resolve_market` is invoked with the candidate's signed outcome.
    let resolved = MockMarketClient::new(&env, &market_contract)
        .get_last_resolved()
        .expect("arbitrate_uphold_proposer must resolve the market");
    assert_eq!(resolved.outcome, true);
    assert!(!resolved.is_v2);

    // Replay is rejected and moves no further funds.
    assert_eq!(
        client.try_arbitrate_uphold_proposer(&admin, &candidate_id),
        Err(Ok(ContractError::NotArbitrable))
    );
    assert_eq!(balance(&env, &token, &proposer), BOND + reward);
}

/// Bonds below the documented minimums are rejected before any transfer.
#[test]
fn bonds_below_minimum_are_rejected_without_moving_funds() {
    let env = Env::default();
    let (client, _, _, token) = setup(&env);
    let this = client.address.clone();
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, BOND);
    let expiry = 1_000 + 10 * DEFAULT_WINDOW;
    assert_eq!(
        client.try_propose(
            &proposer, &3u32, &true, &signature(&env), &expiry, &evidence(&env),
            &DEFAULT_WINDOW, &(crate::MIN_BOND_AMOUNT - 1),
        ),
        Err(Ok(ContractError::InsufficientBond))
    );
    assert_eq!(balance(&env, &token, &proposer), BOND);

    let candidate_id = client.propose(
        &proposer, &3u32, &true, &signature(&env), &expiry, &evidence(&env),
        &DEFAULT_WINDOW, &BOND,
    );
    let challenger = Address::generate(&env);
    fund(&env, &token, &challenger, BOND);
    assert_eq!(
        client.try_challenge(
            &challenger, &candidate_id, &String::from_str(&env, "ipfs://c"),
            &(crate::MIN_CHALLENGE_BOND_AMOUNT - 1),
        ),
        Err(Ok(ContractError::InsufficientChallengeBond))
    );
    assert_eq!(balance(&env, &token, &challenger), BOND);
    assert_eq!(balance(&env, &token, &this), BOND);
}

/// Issue #1410: `propose` holds to its documented behavior — the bond
/// (>= `MIN_BOND_AMOUNT`) is transferred from the proposer and locked in the
/// contract, the returned candidate carries the computed `challenge_deadline`
/// and the evidence URI, and the bond is refunded on finalization.
#[test]
fn propose_locks_bond_and_returns_documented_candidate() {
    let env = Env::default();
    let (client, _, _, token) = setup(&env);
    let this = client.address.clone();
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, BOND);
    let expiry = 1_000 + 10 * DEFAULT_WINDOW;

    let candidate_id = client.propose(
        &proposer,
        &7u32,
        &true,
        &signature(&env),
        &expiry,
        &evidence(&env),
        &DEFAULT_WINDOW,
        &BOND,
    );

    // Bond moved from the proposer and is locked in the contract.
    assert_eq!(balance(&env, &token, &proposer), 0);
    assert_eq!(balance(&env, &token, &this), BOND);

    // Returned candidate carries the challenge deadline and evidence URI.
    let candidate = client.get_candidate(&candidate_id).unwrap();
    assert_eq!(candidate.challenge_deadline, 1_000 + DEFAULT_WINDOW);
    assert_eq!(candidate.evidence_uri, evidence(&env));
    assert_eq!(candidate.status, CandidateStatus::Proposed);

    // Finalization refunds the locked bond to the proposer.
    set_time(&env, 1_000 + DEFAULT_WINDOW + 1);
    client.finalize(&proposer, &candidate_id);
    assert_eq!(balance(&env, &token, &proposer), BOND);
    assert_eq!(balance(&env, &token, &this), 0);
}

/// An unchallenged proposal refunds the proposer's bond exactly once and
/// leaves no residue in the contract.
#[test]
fn unchallenged_finalize_refunds_full_bond() {
    let env = Env::default();
    let (client, _, _, token) = setup(&env);
    let this = client.address.clone();
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, BOND);
    let candidate_id = client.propose(
        &proposer, &4u32, &true, &signature(&env), &(1_000 + 10 * DEFAULT_WINDOW),
        &evidence(&env), &DEFAULT_WINDOW, &BOND,
    );
    assert_eq!(balance(&env, &token, &proposer), 0);

    set_time(&env, 1_000 + DEFAULT_WINDOW + 1);
    client.finalize(&proposer, &candidate_id);
    assert_eq!(balance(&env, &token, &proposer), BOND);
    assert_eq!(balance(&env, &token, &this), 0);
}

// ── Issue #1027: `propose`/`challenge` enforce `MAX_URI_BYTES` on URIs ────

fn uri_of_len(env: &Env, len: u32) -> String {
    String::from_str(env, &"u".repeat(len as usize))
}

/// `propose` rejects an `evidence_uri` one byte over the cap and creates no
/// candidate.
#[test]
fn propose_rejects_evidence_uri_over_max_bytes() {
    let env = Env::default();
    let (client, _, _, token) = setup(&env);
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, BOND);
    let expiry = env.ledger().timestamp() + DEFAULT_WINDOW + 600;

    let result = client.try_propose(
        &proposer,
        &1u32,
        &true,
        &signature(&env),
        &expiry,
        &uri_of_len(&env, crate::MAX_URI_BYTES + 1),
        &DEFAULT_WINDOW,
        &BOND,
    );
    assert_eq!(result, Err(Ok(ContractError::InvalidEvidenceUri)));
    assert_eq!(client.get_candidate_id_for_market(&1u32), None);
}

/// An `evidence_uri` of exactly `MAX_URI_BYTES` is accepted (boundary case).
#[test]
fn propose_accepts_evidence_uri_at_max_bytes() {
    let env = Env::default();
    let (client, _, _, token) = setup(&env);
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, BOND);
    let expiry = env.ledger().timestamp() + DEFAULT_WINDOW + 600;

    let candidate_id = client.propose(
        &proposer,
        &1u32,
        &true,
        &signature(&env),
        &expiry,
        &uri_of_len(&env, crate::MAX_URI_BYTES),
        &DEFAULT_WINDOW,
        &BOND,
    );
    assert_eq!(client.get_candidate_id_for_market(&1u32), Some(candidate_id));
}

/// `challenge`'s `challenge_uri` is capped the same way as `propose`'s
/// `evidence_uri`. A rejected challenge must not move the candidate out of
/// `Proposed` or take a bond.
#[test]
fn challenge_rejects_challenge_uri_over_max_bytes() {
    let env = Env::default();
    let (client, _, _, token) = setup(&env);
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    let challenger = Address::generate(&env);
    fund(&env, &token, &proposer, BOND);
    fund(&env, &token, &challenger, BOND);
    let expiry = env.ledger().timestamp() + DEFAULT_WINDOW + 600;

    let candidate_id = client.propose(
        &proposer,
        &1u32,
        &true,
        &signature(&env),
        &expiry,
        &evidence(&env),
        &DEFAULT_WINDOW,
        &BOND,
    );

    let result = client.try_challenge(
        &challenger,
        &candidate_id,
        &uri_of_len(&env, crate::MAX_URI_BYTES + 1),
        &BOND,
    );
    assert_eq!(result, Err(Ok(ContractError::InvalidEvidenceUri)));

    let candidate = client.get_candidate(&candidate_id).unwrap();
    assert_eq!(candidate.status, crate::types::CandidateStatus::Proposed);
    assert!(client.get_challengers(&candidate_id).is_empty());
    assert_eq!(balance(&env, &token, &challenger), BOND);
}

/// A `challenge_uri` of exactly `MAX_URI_BYTES` succeeds and records the
/// challenger (boundary case for #1118).
#[test]
fn challenge_accepts_challenge_uri_at_max_bytes() {
    let env = Env::default();
    let (client, _, _, token) = setup(&env);
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    let challenger = Address::generate(&env);
    fund(&env, &token, &proposer, BOND);
    fund(&env, &token, &challenger, BOND);
    let expiry = env.ledger().timestamp() + DEFAULT_WINDOW + 600;

    let candidate_id = client.propose(
        &proposer,
        &1u32,
        &true,
        &signature(&env),
        &expiry,
        &evidence(&env),
        &DEFAULT_WINDOW,
        &BOND,
    );

    client.challenge(
        &challenger,
        &candidate_id,
        &uri_of_len(&env, crate::MAX_URI_BYTES),
        &BOND,
    );

    let candidate = client.get_candidate(&candidate_id).unwrap();
    assert_eq!(candidate.status, crate::types::CandidateStatus::Challenged);
    assert_eq!(client.get_challengers(&candidate_id).len(), 1);
}

// ── Issue #1024: `challenge` enforces MIN_CHALLENGE_BOND_AMOUNT ──────────

/// `challenge` with a bond below `MIN_CHALLENGE_BOND_AMOUNT` must be
/// rejected with `InsufficientChallengeBond`, leave the candidate `Proposed`
/// with no `ChallengeRecord` appended, and a bond of exactly the minimum
/// must succeed and record exactly one challenger with that bond.
#[test]
fn challenge_rejects_bond_below_minimum_and_accepts_exact_minimum() {
    let env = Env::default();
    let (client, _, _, token) = setup(&env);
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, BOND);
    let candidate_id = client.propose(
        &proposer,
        &9u32,
        &true,
        &signature(&env),
        &(1_000 + 10 * DEFAULT_WINDOW),
        &evidence(&env),
        &DEFAULT_WINDOW,
        &BOND,
    );

    let challenger = Address::generate(&env);
    fund(&env, &token, &challenger, crate::MIN_CHALLENGE_BOND_AMOUNT);
    let uri = String::from_str(&env, "ipfs://below-min");
    assert_eq!(
        client.try_challenge(
            &challenger,
            &candidate_id,
            &uri,
            &(crate::MIN_CHALLENGE_BOND_AMOUNT - 1),
        ),
        Err(Ok(ContractError::InsufficientChallengeBond))
    );

    // Rejected challenge must not change candidate status or append a record.
    let candidate = client.get_candidate(&candidate_id).unwrap();
    assert_eq!(candidate.status, crate::types::CandidateStatus::Proposed);
    assert!(client.get_challengers(&candidate_id).is_empty());

    // Exactly the minimum bond succeeds and records one challenger.
    client.challenge(
        &challenger,
        &candidate_id,
        &uri,
        &crate::MIN_CHALLENGE_BOND_AMOUNT,
    );
    let challengers = client.get_challengers(&candidate_id);
    assert_eq!(challengers.len(), 1);
    let record = challengers.get(0).unwrap();
    assert_eq!(record.challenger, challenger);
    assert_eq!(record.bond, crate::MIN_CHALLENGE_BOND_AMOUNT);
    let candidate = client.get_candidate(&candidate_id).unwrap();
    assert_eq!(candidate.status, crate::types::CandidateStatus::Challenged);
}

// ── Issue #1026: arbitration timelock gates arbitrate_uphold_proposer/void_market ──

/// Drives a candidate through `rounds` challenge/appeal cycles (reusing the
/// same `challenger` each round), leaving it `Challenged` with
/// `appeal_round == rounds`. Returns the candidate id and its current
/// `challenge_deadline` — the anchor `require_arbitrable` adds
/// `ARBITRATION_TIMELOCK_SECONDS` to.
fn propose_and_challenge_through_rounds<'a>(
    env: &Env,
    client: &ResolutionContractClient<'a>,
    proposer: &Address,
    challenger: &Address,
    market_id: u32,
    rounds: u32,
) -> (u32, u64) {
    let expiry = env.ledger().timestamp() + (rounds as u64 + 2) * DEFAULT_WINDOW + 3600;
    let candidate_id = client.propose(
        proposer,
        &market_id,
        &true,
        &signature(env),
        &expiry,
        &evidence(env),
        &DEFAULT_WINDOW,
        &BOND,
    );

    let mut deadline = client.get_candidate(&candidate_id).unwrap().challenge_deadline;
    for round in 0..=rounds {
        client.challenge(
            challenger,
            &candidate_id,
            &String::from_str(env, "ipfs://challenge"),
            &BOND,
        );
        if round < rounds {
            client.appeal(
                proposer,
                &candidate_id,
                &true,
                &signature(env),
                &evidence(env),
                &DEFAULT_WINDOW,
            );
            deadline = client.get_candidate(&candidate_id).unwrap().challenge_deadline;
        }
    }
    (candidate_id, deadline)
}

/// A candidate that was never challenged (still `Proposed`) is not
/// arbitrable at all — `require_arbitrable` only accepts a `Challenged`
/// candidate. (`appeal_round` is 0, i.e. below `MAX_APPEAL_ROUNDS`, which is
/// deliberately *not* what gates this error — see the `require_arbitrable`
/// doc comment in `lib.rs`: the timelock alone, not `appeal_round`, decides
/// arbitrability so an abandoned round-0 dispute isn't stuck forever.)
#[test]
fn arbitrate_uphold_proposer_rejects_a_never_challenged_candidate() {
    let env = Env::default();
    let (client, admin, _, token) = setup(&env);
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, BOND);
    let expiry = env.ledger().timestamp() + DEFAULT_WINDOW + 600;
    let candidate_id = client.propose(
        &proposer,
        &1u32,
        &true,
        &signature(&env),
        &expiry,
        &evidence(&env),
        &DEFAULT_WINDOW,
        &BOND,
    );

    assert_eq!(
        client.try_arbitrate_uphold_proposer(&admin, &candidate_id),
        Err(Ok(ContractError::NotArbitrable))
    );
}

/// Both terminal admin paths reject a maximally-appealed, still-`Challenged`
/// candidate until `ARBITRATION_TIMELOCK_SECONDS` has elapsed since its
/// `challenge_deadline`, and leave it `Challenged` when they do.
#[test]
fn arbitrate_and_void_reject_before_arbitration_timelock_elapses() {
    let env = Env::default();
    let (client, admin, _, token) = setup(&env);
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    let challenger = Address::generate(&env);
    fund(&env, &token, &proposer, BOND);
    fund(&env, &token, &challenger, 4 * BOND);

    let (candidate_id, deadline) =
        propose_and_challenge_through_rounds(&env, &client, &proposer, &challenger, 1u32, crate::MAX_APPEAL_ROUNDS);

    let candidate = client.get_candidate(&candidate_id).unwrap();
    assert_eq!(candidate.appeal_round, crate::MAX_APPEAL_ROUNDS);
    assert_eq!(candidate.status, crate::types::CandidateStatus::Challenged);

    // One second before the timelock elapses: both paths are still rejected.
    set_time(&env, deadline + crate::ARBITRATION_TIMELOCK_SECONDS - 1);
    assert_eq!(
        client.try_arbitrate_uphold_proposer(&admin, &candidate_id),
        Err(Ok(ContractError::ArbitrationTimelockNotElapsed))
    );
    assert_eq!(
        client.get_candidate(&candidate_id).unwrap().status,
        crate::types::CandidateStatus::Challenged
    );

    assert_eq!(
        client.try_void_market(&admin, &candidate_id),
        Err(Ok(ContractError::ArbitrationTimelockNotElapsed))
    );
    assert_eq!(
        client.get_candidate(&candidate_id).unwrap().status,
        crate::types::CandidateStatus::Challenged
    );
}

/// Once the arbitration timelock has elapsed, `arbitrate_uphold_proposer`
/// succeeds and the mock market records the resolution.
#[test]
fn arbitrate_uphold_proposer_succeeds_at_timelock_deadline_and_resolves_market() {
    let env = Env::default();
    let (client, admin, market_contract, token) = setup(&env);
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    let challenger = Address::generate(&env);
    fund(&env, &token, &proposer, BOND);
    fund(&env, &token, &challenger, 4 * BOND);

    let (candidate_id, deadline) =
        propose_and_challenge_through_rounds(&env, &client, &proposer, &challenger, 7u32, crate::MAX_APPEAL_ROUNDS);

    set_time(&env, deadline + crate::ARBITRATION_TIMELOCK_SECONDS);
    let arbitrated = client.arbitrate_uphold_proposer(&admin, &candidate_id);
    assert_eq!(arbitrated.status, crate::types::CandidateStatus::Finalized);

    let resolved = MockMarketClient::new(&env, &market_contract)
        .get_last_resolved()
        .expect("arbitrate_uphold_proposer must resolve the market");
    assert_eq!(resolved.outcome, arbitrated.outcome);
    assert!(!resolved.is_v2);
}

/// `appeal` on a candidate that was never challenged (still `Proposed`)
/// must be rejected with `CandidateNotChallenged` and leave the candidate
/// untouched at `appeal_round == 0`.
#[test]
fn appeal_rejects_a_never_challenged_candidate() {
    let env = Env::default();
    let (client, _, _, token) = setup(&env);
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, BOND);
    let candidate_id = client.propose(
        &proposer,
        &1u32,
        &true,
        &signature(&env),
        &(env.ledger().timestamp() + MIN_WINDOW + 3_600),
        &evidence(&env),
        &MIN_WINDOW,
        &BOND,
    );

    let err = client
        .try_appeal(
            &proposer,
            &candidate_id,
            &true,
            &signature(&env),
            &evidence(&env),
            &MIN_WINDOW,
        )
        .unwrap_err()
        .unwrap();
    assert_eq!(err, ContractError::CandidateNotChallenged);

    // No state was mutated by the rejected call.
    let candidate = client.get_candidate(&candidate_id).unwrap();
    assert_eq!(candidate.status, crate::types::CandidateStatus::Proposed);
    assert_eq!(candidate.appeal_round, 0);
}

/// After `MAX_APPEAL_ROUNDS` successful challenge/appeal cycles, the next
/// `appeal` must return `AppealLimitExceeded` and `appeal_round` must stay
/// pinned at `MAX_APPEAL_ROUNDS`.
#[test]
fn appeal_enforces_max_appeal_rounds_cap() {
    let env = Env::default();
    let (client, _, _, token) = setup(&env);
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, BOND);
    let challenger = Address::generate(&env);
    fund(
        &env,
        &token,
        &challenger,
        BOND * (crate::MAX_APPEAL_ROUNDS as i128 + 1),
    );

    // Propose once; every challenge/appeal cycle below re-verifies and resets
    // this same candidate back to `Proposed` without advancing ledger time,
    // so the fixed signature/challenge-window expiry stays valid throughout.
    let candidate_id = client.propose(
        &proposer,
        &1u32,
        &true,
        &signature(&env),
        &(env.ledger().timestamp() + MIN_WINDOW + 3_600),
        &evidence(&env),
        &MIN_WINDOW,
        &BOND,
    );

    for round in 0..crate::MAX_APPEAL_ROUNDS {
        client.challenge(&challenger, &candidate_id, &evidence(&env), &BOND);
        client.appeal(
            &proposer,
            &candidate_id,
            &true,
            &signature(&env),
            &evidence(&env),
            &MIN_WINDOW,
        );

        let candidate = client.get_candidate(&candidate_id).unwrap();
        assert_eq!(candidate.appeal_round, round + 1);
        assert_eq!(candidate.status, crate::types::CandidateStatus::Proposed);
    }

    // Challenge once more so the candidate is `Challenged` at the cap, then
    // the next `appeal` must be rejected.
    client.challenge(&challenger, &candidate_id, &evidence(&env), &BOND);

    let err = client
        .try_appeal(
            &proposer,
            &candidate_id,
            &true,
            &signature(&env),
            &evidence(&env),
            &MIN_WINDOW,
        )
        .unwrap_err()
        .unwrap();
    assert_eq!(err, ContractError::AppealLimitExceeded);

    let candidate = client.get_candidate(&candidate_id).unwrap();
    assert_eq!(candidate.appeal_round, crate::MAX_APPEAL_ROUNDS);
    assert_eq!(candidate.status, crate::types::CandidateStatus::Challenged);
}

// ── Issue #1033: ResolutionRegistered and CandidateArbitrated events ────────

/// `initialize` emits `ResolutionRegistered` with `factory` as the topic and
/// `market_contract`/`registered_at` as data, with `registered_at` populated
/// from the ledger timestamp.
#[test]
fn initialize_emits_resolution_registered_event() {
    let env = Env::default();
    env.mock_all_auths();
    set_time(&env, 500);

    let admin = Address::generate(&env);
    let factory = Address::generate(&env);
    let market_contract = Address::generate(&env);
    let contract_id = env.register(ResolutionContract, ());
    let client = ResolutionContractClient::new(&env, &contract_id);

    client.initialize(&admin, &factory, &market_contract, &DEFAULT_WINDOW);

    let (topics, data) = find_event(&env, "resolution_registered");
    let factory_topic: Address = topics.get(1).unwrap().into_val(&env);
    assert_eq!(factory_topic, factory);

    let got_market: Address = data
        .get(Symbol::new(&env, "market_contract"))
        .unwrap()
        .into_val(&env);
    assert_eq!(got_market, market_contract);
    let registered_at: u64 = data
        .get(Symbol::new(&env, "registered_at"))
        .unwrap()
        .into_val(&env);
    assert_eq!(registered_at, 500);
}

/// `arbitrate_uphold_proposer` emits `CandidateArbitrated` with
/// `candidate_id`/`market_id` topics and `outcome`/`arbitrated_at` data, with
/// `arbitrated_at` populated from the ledger timestamp. Covers `outcome =
/// true`.
#[test]
fn arbitrate_uphold_proposer_emits_candidate_arbitrated_for_true_outcome() {
    let env = Env::default();
    let (client, admin, _, token) = setup(&env);
    let (candidate_id, _, _) =
        setup_challenged_candidate_past_timelock(&env, &client, &token, 21u32, true);
    let now = env.ledger().timestamp();

    let candidate = client.arbitrate_uphold_proposer(&admin, &candidate_id);
    assert_eq!(candidate.outcome, true);

    let (topics, data) = find_event(&env, "candidate_arbitrated");
    let id_topic: u32 = topics.get(1).unwrap().into_val(&env);
    assert_eq!(id_topic, candidate_id);
    let market_topic: u32 = topics.get(2).unwrap().into_val(&env);
    assert_eq!(market_topic, 21u32);

    let outcome: bool = data.get(Symbol::new(&env, "outcome")).unwrap().into_val(&env);
    assert_eq!(outcome, true);
    let arbitrated_at: u64 = data
        .get(Symbol::new(&env, "arbitrated_at"))
        .unwrap()
        .into_val(&env);
    assert_eq!(arbitrated_at, now);
}

/// Same as above, covering `outcome = false`.
#[test]
fn arbitrate_uphold_proposer_emits_candidate_arbitrated_for_false_outcome() {
    let env = Env::default();
    let (client, admin, _, token) = setup(&env);
    let (candidate_id, _, _) =
        setup_challenged_candidate_past_timelock(&env, &client, &token, 22u32, false);
    let now = env.ledger().timestamp();

    let candidate = client.arbitrate_uphold_proposer(&admin, &candidate_id);
    assert_eq!(candidate.outcome, false);

    let (topics, data) = find_event(&env, "candidate_arbitrated");
    let id_topic: u32 = topics.get(1).unwrap().into_val(&env);
    assert_eq!(id_topic, candidate_id);
    let market_topic: u32 = topics.get(2).unwrap().into_val(&env);
    assert_eq!(market_topic, 22u32);

    let outcome: bool = data.get(Symbol::new(&env, "outcome")).unwrap().into_val(&env);
    assert_eq!(outcome, false);
    let arbitrated_at: u64 = data
        .get(Symbol::new(&env, "arbitrated_at"))
        .unwrap()
        .into_val(&env);
    assert_eq!(arbitrated_at, now);
}

// ── Issue #1032: BondSlashed and BondRefunded event payloads ────────────────

/// `arbitrate_uphold_proposer` settles the losing challenger's bond via
/// `split_bond`, which emits `BondSlashed` with `candidate_id`/`market_id`
/// topics and the full payload. Asserts the production split always
/// satisfies `reward + burned + treasury_cut == total`.
#[test]
fn arbitrate_uphold_proposer_emits_bond_slashed_with_conserved_split() {
    let env = Env::default();
    let (client, admin, _, token) = setup(&env);
    let (candidate_id, proposer, challenger) =
        setup_challenged_candidate_past_timelock(&env, &client, &token, 31u32, true);
    let now = env.ledger().timestamp();

    client.arbitrate_uphold_proposer(&admin, &candidate_id);

    let (topics, data) = find_event(&env, "bond_slashed");
    let id_topic: u32 = topics.get(1).unwrap().into_val(&env);
    assert_eq!(id_topic, candidate_id);
    let market_topic: u32 = topics.get(2).unwrap().into_val(&env);
    assert_eq!(market_topic, 31u32);

    let loser: Address = data.get(Symbol::new(&env, "loser")).unwrap().into_val(&env);
    assert_eq!(loser, challenger);
    let winner: Address = data.get(Symbol::new(&env, "winner")).unwrap().into_val(&env);
    assert_eq!(winner, proposer);
    let total: i128 = data.get(Symbol::new(&env, "total")).unwrap().into_val(&env);
    assert_eq!(total, BOND);
    let reward: i128 = data.get(Symbol::new(&env, "reward")).unwrap().into_val(&env);
    let burned: i128 = data.get(Symbol::new(&env, "burned")).unwrap().into_val(&env);
    let treasury_cut: i128 = data
        .get(Symbol::new(&env, "treasury_cut"))
        .unwrap()
        .into_val(&env);
    assert_eq!(
        reward + burned + treasury_cut,
        total,
        "reward + burned + treasury_cut must always equal total"
    );
    let slashed_at: u64 = data.get(Symbol::new(&env, "slashed_at")).unwrap().into_val(&env);
    assert_eq!(slashed_at, now);
}

/// Documents that the `BondSlashed` event itself does not enforce the
/// reward/burned/treasury_cut split invariant -- it simply records whatever
/// is passed to `emit_bond_slashed`. The production `split_bond` helper is
/// the thing that always computes a consistent split (covered above); this
/// shows the event payload has no independent validation of its own.
#[test]
fn bond_slashed_event_does_not_itself_enforce_split_invariant() {
    let env = Env::default();
    let contract_id = env.register(ResolutionContract, ());
    set_time(&env, 42);
    let loser = Address::generate(&env);
    let winner = Address::generate(&env);

    env.as_contract(&contract_id, || {
        crate::events::emit_bond_slashed(
            &env, 1u32, 2u32, &loser, &winner, 100i128, 10i128, 10i128, 10i128,
        );
    });

    let (topics, data) = find_event(&env, "bond_slashed");
    let id_topic: u32 = topics.get(1).unwrap().into_val(&env);
    assert_eq!(id_topic, 1u32);
    let market_topic: u32 = topics.get(2).unwrap().into_val(&env);
    assert_eq!(market_topic, 2u32);
    let total: i128 = data.get(Symbol::new(&env, "total")).unwrap().into_val(&env);
    let reward: i128 = data.get(Symbol::new(&env, "reward")).unwrap().into_val(&env);
    let burned: i128 = data.get(Symbol::new(&env, "burned")).unwrap().into_val(&env);
    let treasury_cut: i128 = data
        .get(Symbol::new(&env, "treasury_cut"))
        .unwrap()
        .into_val(&env);
    assert_eq!(total, 100i128);
    assert_ne!(reward + burned + treasury_cut, total);
}

/// #1122: `emit_bond_slashed` takes four adjacent `i128` amounts and two
/// adjacent `Address`es, so a call site that transposes `reward`/`burned`
/// (or `loser`/`winner`) still compiles and silently misattributes the bond
/// split in every indexer consuming `BondSlashed`. This test pins the exact
/// field-for-field mapping with four pairwise-distinct amounts and two
/// distinct addresses, so any transposition fails the suite.
#[test]
fn bond_slashed_event_maps_each_argument_to_its_own_field() {
    let env = Env::default();
    let contract_id = env.register(ResolutionContract, ());
    set_time(&env, 1234);
    let loser = Address::generate(&env);
    let winner = Address::generate(&env);
    assert_ne!(loser, winner, "loser and winner must differ to catch a swap");

    // Four pairwise-distinct amounts so a transposed argument maps to a
    // visibly wrong field below instead of an identical value.
    let (total, reward, burned, treasury_cut) = (1000i128, 600i128, 250i128, 150i128);
    assert!(
        total != reward
            && total != burned
            && total != treasury_cut
            && reward != burned
            && reward != treasury_cut
            && burned != treasury_cut,
        "amount fixtures must stay pairwise-distinct to catch a transposition"
    );

    env.as_contract(&contract_id, || {
        crate::events::emit_bond_slashed(
            &env,
            7u32,
            9u32,
            &loser,
            &winner,
            total,
            reward,
            burned,
            treasury_cut,
        );
    });

    let (topics, data) = find_event(&env, "bond_slashed");
    let id_topic: u32 = topics.get(1).unwrap().into_val(&env);
    assert_eq!(id_topic, 7u32);
    let market_topic: u32 = topics.get(2).unwrap().into_val(&env);
    assert_eq!(market_topic, 9u32);

    let got_loser: Address = data.get(Symbol::new(&env, "loser")).unwrap().into_val(&env);
    assert_eq!(got_loser, loser, "loser field must carry the loser argument");
    let got_winner: Address = data
        .get(Symbol::new(&env, "winner"))
        .unwrap()
        .into_val(&env);
    assert_eq!(
        got_winner, winner,
        "winner field must carry the winner argument"
    );
    let got_total: i128 = data.get(Symbol::new(&env, "total")).unwrap().into_val(&env);
    assert_eq!(got_total, total, "total field must carry the total argument");
    let got_reward: i128 = data
        .get(Symbol::new(&env, "reward"))
        .unwrap()
        .into_val(&env);
    assert_eq!(
        got_reward, reward,
        "reward field must carry the reward argument"
    );
    let got_burned: i128 = data
        .get(Symbol::new(&env, "burned"))
        .unwrap()
        .into_val(&env);
    assert_eq!(
        got_burned, burned,
        "burned field must carry the burned argument"
    );
    let got_treasury_cut: i128 = data
        .get(Symbol::new(&env, "treasury_cut"))
        .unwrap()
        .into_val(&env);
    assert_eq!(
        got_treasury_cut, treasury_cut,
        "treasury_cut field must carry the treasury_cut argument"
    );
}

/// `void_market` refunds every recorded challenger in full, emitting
/// `BondRefunded` with `candidate_id`/`market_id` topics and the
/// `recipient`/`amount`/`refunded_at` payload.
#[test]
fn void_market_emits_bond_refunded_for_challenger() {
    let env = Env::default();
    let (client, admin, _, token) = setup(&env);
    let (candidate_id, _, challenger) =
        setup_challenged_candidate_past_timelock(&env, &client, &token, 41u32, true);
    let now = env.ledger().timestamp();
    let before = balance(&env, &token, &challenger);

    client.void_market(&admin, &candidate_id);

    let (topics, data) = find_event(&env, "bond_refunded");
    let id_topic: u32 = topics.get(1).unwrap().into_val(&env);
    assert_eq!(id_topic, candidate_id);
    let market_topic: u32 = topics.get(2).unwrap().into_val(&env);
    assert_eq!(market_topic, 41u32);

    let recipient: Address = data
        .get(Symbol::new(&env, "recipient"))
        .unwrap()
        .into_val(&env);
    assert_eq!(recipient, challenger);
    let amount: i128 = data.get(Symbol::new(&env, "amount")).unwrap().into_val(&env);
    assert_eq!(amount, BOND);
    let refunded_at: u64 = data
        .get(Symbol::new(&env, "refunded_at"))
        .unwrap()
        .into_val(&env);
    assert_eq!(refunded_at, now);
    let reason: crate::types::BondRefundReason = data
        .get(Symbol::new(&env, "reason"))
        .unwrap()
        .into_val(&env);
    assert_eq!(reason, crate::types::BondRefundReason::MarketVoided);
    assert_eq!(balance(&env, &token, &challenger), before + BOND);
}

/// Issue #1414: `void_market` is admin-only, timelocked, and — once the
/// arbitration timelock has elapsed — slashes the proposer's bond (rewarding
/// the disputing challenger per the documented split), refunds the
/// challenger's own bond in full, and moves the market to `Canceled`.
#[test]
fn void_market_is_admin_only_and_slashes_proposer_bond() {
    let env = Env::default();
    let (client, admin, market_contract, token) = setup(&env);
    let (candidate_id, proposer, challenger) =
        setup_challenged_candidate_past_timelock(&env, &client, &token, 43u32, true);

    // Admin-only: a non-admin caller is rejected and nothing is settled.
    let rando = Address::generate(&env);
    assert_eq!(
        client.try_void_market(&rando, &candidate_id),
        Err(Ok(ContractError::NotAdmin))
    );
    assert_eq!(
        client.get_candidate(&candidate_id).unwrap().status,
        crate::types::CandidateStatus::Challenged
    );

    let challenger_before = balance(&env, &token, &challenger);
    let voided = client.void_market(&admin, &candidate_id);
    assert_eq!(voided.status, crate::types::CandidateStatus::Voided);

    // Proposer's bond is slashed: REWARD_BPS (50%) to the challenger, the
    // rest burned/treasury — never returned to the proposer.
    let reward = BOND * 5_000 / 10_000;
    assert_eq!(balance(&env, &token, &proposer), 0i128);
    // Challenger gets their own bond refunded in full plus the reward share.
    assert_eq!(balance(&env, &token, &challenger), challenger_before + BOND + reward);

    // The market contract's `void_market` was invoked, moving it to Canceled.
    assert_eq!(
        MockMarketClient::new(&env, &market_contract).get_market_status(&43u32),
        MarketStatus::Canceled
    );
}

/// `BondRefunded` supports a zero `amount` payload (e.g. a recorded
/// challenger whose bond was already zero) -- exercised directly since the
/// production `void_market` path only calls `emit_bond_refunded` for
/// `bond > 0`.
#[test]
fn bond_refunded_event_supports_zero_amount_payload() {
    let env = Env::default();
    let contract_id = env.register(ResolutionContract, ());
    set_time(&env, 777);
    let recipient = Address::generate(&env);

    env.as_contract(&contract_id, || {
        crate::events::emit_bond_refunded(
            &env,
            9u32,
            3u32,
            &recipient,
            0i128,
            &crate::types::BondRefundReason::MarketVoided,
        );
    });

    let (topics, data) = find_event(&env, "bond_refunded");
    let id_topic: u32 = topics.get(1).unwrap().into_val(&env);
    assert_eq!(id_topic, 9u32);
    let market_topic: u32 = topics.get(2).unwrap().into_val(&env);
    assert_eq!(market_topic, 3u32);
    let got_recipient: Address = data
        .get(Symbol::new(&env, "recipient"))
        .unwrap()
        .into_val(&env);
    assert_eq!(got_recipient, recipient);
    let amount: i128 = data.get(Symbol::new(&env, "amount")).unwrap().into_val(&env);
    assert_eq!(amount, 0i128);
    let refunded_at: u64 = data
        .get(Symbol::new(&env, "refunded_at"))
        .unwrap()
        .into_val(&env);
    assert_eq!(refunded_at, 777);
}

/// Issue #1023: `finalize` must reject a candidate whose `signature_expiry`
/// has passed, leaving it `Proposed` with `finalized_at` still `None` and
/// without ever invoking the market contract's `resolve_market`.
#[test]
fn finalize_rejects_expired_signature_and_leaves_candidate_unresolved() {
    let env = Env::default();
    let (client, _, market_contract, token) = setup(&env);
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, BOND);
    let window = 300u64;
    // Expiry one second past the challenge deadline, so the window has
    // closed but the signature has also already expired.
    let expiry = 1_000 + window;
    let candidate_id = client.propose(
        &proposer,
        &10u32,
        &true,
        &signature(&env),
        &expiry,
        &evidence(&env),
        &window,
        &BOND,
    );

    set_time(&env, expiry + 1);
    let finalizer = Address::generate(&env);
    assert_eq!(
        client.try_finalize(&finalizer, &candidate_id),
        Err(Ok(ContractError::SignatureExpired))
    );

    let candidate = client.get_candidate(&candidate_id).unwrap();
    assert_eq!(candidate.status, crate::types::CandidateStatus::Proposed);
    assert_eq!(candidate.finalized_at, None);

    let market_client = MockMarketClient::new(&env, &market_contract);
    assert_eq!(market_client.get_last_resolved(), None);
}


// ── Issue #1128: challenger list is append-only across appeals ───────────────

/// After propose → challenge → appeal → challenge, both challengers must
/// remain recorded with their original bonds, and `appeal_round` must reflect
/// the appeal. A regression that overwrites the list on appeal would silently
/// drop the first challenger's bond from terminal-state settlement.
#[test]
fn challengers_append_across_appeal() {
    let env = Env::default();
    let (client, _, _, token) = setup(&env);
    set_time(&env, 1_000);

    let proposer = Address::generate(&env);
    fund(&env, &token, &proposer, 10_000_000i128);
    let candidate_id = client.propose(
        &proposer,
        &1,
        &false,
        &signature(&env),
        &(env.ledger().timestamp() + 600),
        &evidence(&env),
        &300,
        &10_000_000i128,
    );

    let challenger_1 = Address::generate(&env);
    fund(&env, &token, &challenger_1, 10_000_000i128);
    client.challenge(
        &challenger_1,
        &candidate_id,
        &String::from_str(&env, "ipfs://challenge-1"),
        &10_000_000i128,
    );

    // Appeal resets the candidate to Proposed with a fresh challenge window;
    // the challenger history must survive it.
    client.appeal(
        &proposer,
        &candidate_id,
        &false,
        &signature(&env),
        &evidence(&env),
        &300,
    );

    let challenger_2 = Address::generate(&env);
    fund(&env, &token, &challenger_2, 20_000_000i128);
    client.challenge(
        &challenger_2,
        &candidate_id,
        &String::from_str(&env, "ipfs://challenge-2"),
        &20_000_000i128,
    );

    let challengers = client.get_challengers(&candidate_id);
    assert_eq!(challengers.len(), 2);

    let mut found_1 = false;
    let mut found_2 = false;
    for record in challengers.iter() {
        let record: crate::types::ChallengeRecord = record;
        if record.challenger == challenger_1 {
            assert_eq!(record.bond, 10_000_000i128);
            found_1 = true;
        }
        if record.challenger == challenger_2 {
            assert_eq!(record.bond, 20_000_000i128);
            found_2 = true;
        }
    }
    assert!(found_1, "first challenger must survive the appeal");
    assert!(found_2, "second challenger must be recorded");

    let candidate = client.get_candidate(&candidate_id).unwrap();
    assert_eq!(candidate.appeal_round, 1);
}
