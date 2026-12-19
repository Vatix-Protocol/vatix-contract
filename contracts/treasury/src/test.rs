#![cfg(test)]

extern crate std;

use crate::{TreasuryContract, TreasuryContractClient, TreasuryError, ADDRESS_TIMELOCK_SECONDS};
use soroban_sdk::{
    testutils::{Address as _, Events as _, Ledger as _},
    token::{Client as TokenClient, StellarAssetClient},
    Address, Env, IntoVal, Map, Symbol, TryIntoVal, Val, Vec,
};

// ── helpers ───────────────────────────────────────────────────────────────────

struct Setup {
    env: Env,
    admin: Address,
    market: Address,
    token: Address,
    treasury_id: Address,
    client: TreasuryContractClient<'static>,
}

fn setup() -> Setup {
    let env = Env::default();
    env.mock_all_auths();

    let admin = Address::generate(&env);
    let market = Address::generate(&env);

    let token_admin = Address::generate(&env);
    let token = env
        .register_stellar_asset_contract_v2(token_admin)
        .address();

    let treasury_id = env.register(TreasuryContract, ());
    let client: TreasuryContractClient<'static> =
        unsafe { core::mem::transmute(TreasuryContractClient::new(&env, &treasury_id)) };

    client.initialize(&admin, &market);

    Setup {
        env,
        admin,
        market,
        token,
        treasury_id,
        client,
    }
}

fn fund_treasury_via_fee(s: &Setup, amount: i128) {
    StellarAssetClient::new(&s.env, &s.token).mint(&s.treasury_id, &amount);
    s.client.collect_fee(&s.market, &s.token, &1u32, &amount);
}

/// Deploy a Stellar Asset Contract test token, mirroring the convention used
/// in `tests/treasury_integration_test.rs`.
fn create_token(env: &Env) -> Address {
    let token_admin = Address::generate(env);
    env.register_stellar_asset_contract_v2(token_admin)
        .address()
}

fn mint(env: &Env, token: &Address, who: &Address, amount: i128) {
    StellarAssetClient::new(env, token).mint(who, &amount);
}

fn balance(env: &Env, token: &Address, who: &Address) -> i128 {
    TokenClient::new(env, token).balance(who)
}

/// Find the most recent event tagged with topic `name` among all events
/// emitted so far, returning its `(topics, data)` pair. Mirrors
/// `find_fee_collected_event` in `tests/treasury_integration_test.rs`.
fn find_event(env: &Env, name: &str) -> Option<(std::vec::Vec<Val>, Val)> {
    let target = Symbol::new(env, name);
    let all: std::vec::Vec<(Address, soroban_sdk::Vec<Val>, Val)> =
        env.events().all().iter().collect();
    for (_contract, topics, data) in all.into_iter().rev() {
        let topics: std::vec::Vec<Val> = topics.iter().collect();
        let first: Symbol = topics[0].clone().into_val(env);
        if first == target {
            return Some((topics, data));
        }
    }
    None
}

fn data_map(env: &Env, data: Val) -> Map<Symbol, Val> {
    data.try_into_val(env).expect("data must be a Map<Symbol,Val>")
}

fn data_i128(env: &Env, m: &Map<Symbol, Val>, key: &str) -> i128 {
    m.get(Symbol::new(env, key)).unwrap().into_val(env)
}

// ── Issue #1019: initialize rejects a contract address as admin, and a second call ──

/// `initialize` must reject a deployed contract address as admin with
/// `InvalidAdmin`, before any state is written.
#[test]
fn initialize_rejects_contract_address_as_admin() {
    let env = Env::default();
    env.mock_all_auths();

    // Any deployed contract address works here — register a second,
    // independent treasury instance purely to obtain a contract Address.
    let contract_admin = env.register(TreasuryContract, ());
    let market = Address::generate(&env);

    let id = env.register(TreasuryContract, ());
    let client = TreasuryContractClient::new(&env, &id);

    let err = client
        .try_initialize(&contract_admin, &market)
        .unwrap_err()
        .unwrap();
    assert_eq!(err, TreasuryError::InvalidAdmin);

    // No admin was stored by the rejected call — reading it back fails.
    assert!(client.try_admin().is_err());
}

/// `initialize` with a normal user `Address` succeeds.
#[test]
fn initialize_succeeds_with_user_admin() {
    let s = setup();
    assert_eq!(s.client.admin(), s.admin);
    assert!(s.client.is_authorized_market(&s.market));
}

/// A second `initialize` call — with any admin, including a different one —
/// must be rejected with `AlreadyInitialized`, and must not overwrite the
/// existing admin.
#[test]
fn initialize_rejects_second_call() {
    let s = setup();
    let other_admin = Address::generate(&s.env);
    let other_market = Address::generate(&s.env);

    let err = s
        .client
        .try_initialize(&other_admin, &other_market)
        .unwrap_err()
        .unwrap();
    assert_eq!(err, TreasuryError::AlreadyInitialized);

    // Original admin/market registration is untouched.
    assert_eq!(s.client.admin(), s.admin);
    assert!(s.client.is_authorized_market(&s.market));
    assert!(!s.client.is_authorized_market(&other_market));
}

// ── Issue #1402: is_authorized_market documented behavior ──

/// `is_authorized_market` returns `true` only for markets currently registered
/// as authorized to call `collect_fee`, and `false` for unknown or removed
/// markets.
#[test]
fn is_authorized_market_reflects_registry() {
    let s = setup();

    // The market registered at initialize is authorized.
    assert!(s.client.is_authorized_market(&s.market));

    // An unknown market is not authorized.
    let unknown = Address::generate(&s.env);
    assert!(!s.client.is_authorized_market(&unknown));

    // Adding a market authorizes it.
    s.client.add_market(&s.admin, &unknown);
    assert!(s.client.is_authorized_market(&unknown));

    // Removing a market revokes its authorization.
    s.client.remove_market(&s.admin, &unknown);
    assert!(!s.client.is_authorized_market(&unknown));
    assert!(s.client.is_authorized_market(&s.market));
}

// ── Issue #1022: address timelock blocks execute_market_contract/execute_stakeholders ──

/// `execute_market_contract` called before `effective_at` must return
/// `TimelockNotElapsed`; after the delay it succeeds and the new market
/// becomes authorized.
#[test]
fn execute_market_contract_respects_timelock() {
    let s = setup();
    let new_market = Address::generate(&s.env);

    s.client.propose_market_contract(&s.admin, &new_market);

    let err = s.client.try_execute_market_contract().unwrap_err().unwrap();
    assert_eq!(err, TreasuryError::TimelockNotElapsed);
    assert!(!s.client.is_authorized_market(&new_market));

    s.env.ledger().with_mut(|l| {
        l.timestamp += ADDRESS_TIMELOCK_SECONDS + 1;
    });

    let executed = s.client.execute_market_contract();
    assert_eq!(executed, new_market);
    assert!(s.client.is_authorized_market(&new_market));
    // The original market stays registered — execute appends, not replaces.
    assert!(s.client.is_authorized_market(&s.market));
}

/// `execute_stakeholders` called before `effective_at` must return
/// `TimelockNotElapsed`; after the delay it succeeds and the pending list
/// becomes the active one.
#[test]
fn execute_stakeholders_respects_timelock() {
    let s = setup();
    let holder = Address::generate(&s.env);
    let stakeholders: Vec<(Address, u32)> =
        soroban_sdk::vec![&s.env, (holder.clone(), 10_000u32)];

    s.client.propose_stakeholders(&s.admin, &stakeholders);

    let err = s.client.try_execute_stakeholders().unwrap_err().unwrap();
    assert_eq!(err, TreasuryError::TimelockNotElapsed);
    // The rejected call did not install the pending list as active.
    assert_eq!(s.client.get_stakeholders().len(), 0);

    s.env.ledger().with_mut(|l| {
        l.timestamp += ADDRESS_TIMELOCK_SECONDS + 1;
    });

    s.client.execute_stakeholders();
    let active = s.client.get_stakeholders();
    assert_eq!(active.len(), 1);
    assert_eq!(active.get(0).unwrap(), (holder, 10_000u32));
}

/// `execute_stakeholders` with nothing pending (fresh treasury) must return
/// `NoPendingStakeholderChange`.
#[test]
fn execute_stakeholders_with_no_pending_change_is_rejected() {
    let s = setup();
    let err = s.client.try_execute_stakeholders().unwrap_err().unwrap();
    assert_eq!(err, TreasuryError::NoPendingStakeholderChange);
}

// ── Issue #1018: distribute_fees / stakeholder share validation ──────────────

/// A stakeholder list whose shares sum to 9_999 (below `BPS_DENOMINATOR`) is
/// rejected at `propose_stakeholders` with `InvalidStakeholderWeights`, so it
/// can never become the active list `distribute_fees` would pay out against.
#[test]
fn propose_stakeholders_rejects_sum_below_10000() {
    let s = setup();
    let a = Address::generate(&s.env);
    let b = Address::generate(&s.env);
    let bad: Vec<(Address, u32)> =
        soroban_sdk::vec![&s.env, (a, 4_999u32), (b, 5_000u32)];

    let err = s
        .client
        .try_propose_stakeholders(&s.admin, &bad)
        .unwrap_err()
        .unwrap();
    assert_eq!(err, TreasuryError::InvalidStakeholderWeights);
    assert!(s.client.get_pending_stakeholders().is_none());
}

/// A stakeholder list whose shares sum to 10_001 (above `BPS_DENOMINATOR`) is
/// rejected at `propose_stakeholders` with `InvalidStakeholderWeights`.
#[test]
fn propose_stakeholders_rejects_sum_above_10000() {
    let s = setup();
    let a = Address::generate(&s.env);
    let b = Address::generate(&s.env);
    let bad: Vec<(Address, u32)> =
        soroban_sdk::vec![&s.env, (a, 5_001u32), (b, 5_000u32)];

    let err = s
        .client
        .try_propose_stakeholders(&s.admin, &bad)
        .unwrap_err()
        .unwrap();
    assert_eq!(err, TreasuryError::InvalidStakeholderWeights);
    assert!(s.client.get_pending_stakeholders().is_none());
}

/// An empty stakeholder list is rejected at `propose_stakeholders` with
/// `InvalidStakeholderWeights`.
#[test]
fn propose_stakeholders_rejects_empty_list() {
    let s = setup();
    let empty: Vec<(Address, u32)> = Vec::new(&s.env);

    let err = s
        .client
        .try_propose_stakeholders(&s.admin, &empty)
        .unwrap_err()
        .unwrap();
    assert_eq!(err, TreasuryError::InvalidStakeholderWeights);
}

/// `distribute_fees` on a freshly initialized treasury, before any
/// stakeholder list has ever been configured, returns
/// `NoStakeholdersConfigured`.
#[test]
fn distribute_fees_rejects_when_no_stakeholders_configured() {
    let s = setup();
    fund_treasury_via_fee(&s, 1_000_000i128);

    let err = s
        .client
        .try_distribute_fees(&s.admin, &s.token)
        .unwrap_err()
        .unwrap();
    assert_eq!(err, TreasuryError::NoStakeholdersConfigured);
}

/// Regression test (#1109): `collect_fee` must reject a zero or negative
/// `fee_amount` with `InvalidAmount` *before* mutating any balance,
/// cumulative-fee, or total-collected state. The check already exists ahead
/// of all storage writes in `collect_fee` (see `contracts/treasury/src/lib.rs`);
/// this test locks that ordering in so a future refactor cannot regress it.
#[test]
fn collect_fee_rejects_zero_and_negative_amounts_without_mutating_state() {
    let s = setup();

    let err = s
        .client
        .try_collect_fee(&s.market, &s.token, &1u32, &0i128)
        .unwrap_err()
        .unwrap();
    assert_eq!(err, TreasuryError::InvalidAmount);

    let err = s
        .client
        .try_collect_fee(&s.market, &s.token, &1u32, &-1i128)
        .unwrap_err()
        .unwrap();
    assert_eq!(err, TreasuryError::InvalidAmount);

    // No balance was recorded for the token by either rejected call.
    assert_eq!(s.client.token_balance(&s.token), 0i128);
    assert_eq!(s.client.get_cumulative_fees(&s.token), 0i128);
    assert_eq!(s.client.total_collected(), 0i128);
    // No FeeCollected event is emitted on either rejected call.
    assert!(s.env.events().all().is_empty());
}

/// A stakeholder list summing to exactly 10_000 is accepted, and once
/// executed `distribute_fees` succeeds and pays out proportionally.
#[test]
fn distribute_fees_succeeds_with_shares_summing_to_10000() {
    let s = setup();
    let a = Address::generate(&s.env);
    let b = Address::generate(&s.env);
    let good: Vec<(Address, u32)> =
        soroban_sdk::vec![&s.env, (a.clone(), 4_000u32), (b.clone(), 6_000u32)];

    s.client.propose_stakeholders(&s.admin, &good);
    s.env.ledger().with_mut(|l| {
        l.timestamp += ADDRESS_TIMELOCK_SECONDS + 1;
    });
    s.client.execute_stakeholders();

    fund_treasury_via_fee(&s, 1_000_000i128);
    s.client.distribute_fees(&s.admin, &s.token);

    assert_eq!(
        TokenClient::new(&s.env, &s.token).balance(&a),
        400_000i128
    );
    assert_eq!(
        TokenClient::new(&s.env, &s.token).balance(&b),
        600_000i128
    );
    assert_eq!(s.client.token_balance(&s.token), 0);
}

// ── Issue #1401: distribute_fees documented behavior ────────────────────────

/// `distribute_fees` is admin-only: a non-admin caller is rejected with
/// `Unauthorized` and no tokens move.
#[test]
fn distribute_fees_rejects_non_admin() {
    let s = setup();
    let a = Address::generate(&s.env);
    let b = Address::generate(&s.env);
    let stakeholders: Vec<(Address, u32)> =
        soroban_sdk::vec![&s.env, (a.clone(), 4_000u32), (b.clone(), 6_000u32)];

    s.client.propose_stakeholders(&s.admin, &stakeholders);
    s.env.ledger().with_mut(|l| {
        l.timestamp += ADDRESS_TIMELOCK_SECONDS + 1;
    });
    s.client.execute_stakeholders();

    fund_treasury_via_fee(&s, 1_000_000i128);

    let attacker = Address::generate(&s.env);
    let err = s
        .client
        .try_distribute_fees(&attacker, &s.token)
        .unwrap_err()
        .unwrap();
    assert_eq!(err, TreasuryError::Unauthorized);

    let token_client = TokenClient::new(&s.env, &s.token);
    assert_eq!(token_client.balance(&a), 0i128);
    assert_eq!(token_client.balance(&b), 0i128);
    assert_eq!(s.client.token_balance(&s.token), 1_000_000i128);
}

/// Each stakeholder receives `floor(balance * share_bps / 10_000)` and the
/// integer-division dust remainder stays in the treasury balance, rolling
/// into the next distribution.
#[test]
fn distribute_fees_floors_shares_and_keeps_dust_in_treasury() {
    let s = setup();
    let a = Address::generate(&s.env);
    let b = Address::generate(&s.env);
    let c = Address::generate(&s.env);
    // 3_333 + 3_333 + 3_334 = 10_000 bps.
    let stakeholders: Vec<(Address, u32)> = soroban_sdk::vec![
        &s.env,
        (a.clone(), 3_333u32),
        (b.clone(), 3_333u32),
        (c.clone(), 3_334u32),
    ];

    s.client.propose_stakeholders(&s.admin, &stakeholders);
    s.env.ledger().with_mut(|l| {
        l.timestamp += ADDRESS_TIMELOCK_SECONDS + 1;
    });
    s.client.execute_stakeholders();

    // 1_000 stroops: floor(1_000 * 3_333 / 10_000) = 333, floor(1_000 * 3_334
    // / 10_000) = 333 -> 999 distributed, 1 stroop of dust remains.
    fund_treasury_via_fee(&s, 1_000i128);
    s.client.distribute_fees(&s.admin, &s.token);

    let token_client = TokenClient::new(&s.env, &s.token);
    assert_eq!(token_client.balance(&a), 333i128);
    assert_eq!(token_client.balance(&b), 333i128);
    assert_eq!(token_client.balance(&c), 333i128);
    // Dust remainder stays in the treasury balance for the next distribution.
    assert_eq!(s.client.token_balance(&s.token), 1i128);
    assert_eq!(token_client.balance(&s.treasury_id), 1i128);
}

// ── #1021: add_market / remove_market idempotency + admin-only guard ────────

#[test]
fn add_market_and_remove_market_reject_non_admin() {
    let s = setup();
    let attacker = Address::generate(&s.env);
    let new_market = Address::generate(&s.env);

    let add_result = s.client.try_add_market(&attacker, &new_market);
    assert_eq!(add_result, Err(Ok(TreasuryError::Unauthorized)));

    let remove_result = s.client.try_remove_market(&attacker, &new_market);
    assert_eq!(remove_result, Err(Ok(TreasuryError::Unauthorized)));
}

#[test]
fn add_market_twice_is_idempotent() {
    let s = setup();
    let new_market = Address::generate(&s.env);

    s.client.add_market(&s.admin, &new_market);
    s.client.add_market(&s.admin, &new_market);

    let markets = s.client.list_markets();
    let occurrences = markets.iter().filter(|m| m == &new_market).count();
    assert_eq!(occurrences, 1);
    // The market registered at `initialize` is untouched.
    assert!(markets.contains(&s.market));
    assert_eq!(markets.len(), 2);
}

#[test]
fn remove_market_for_absent_address_is_a_noop() {
    let s = setup();
    let absent = Address::generate(&s.env);

    let before = s.client.list_markets();
    s.client.remove_market(&s.admin, &absent);
    let after = s.client.list_markets();

    assert_eq!(before, after);
    assert!(after.contains(&s.market));
}

// ── #1398: remove_market documented behavior ────────────────────────────────

#[test]
fn remove_market_revokes_collect_fee_authorization() {
    let s = setup();
    let extra = Address::generate(&s.env);

    s.client.add_market(&s.admin, &extra);
    assert!(s.client.is_authorized_market(&extra));

    s.client.remove_market(&s.admin, &extra);

    assert!(!s.client.is_authorized_market(&extra));
    assert!(!s.client.list_markets().contains(&extra));
    // The market registered at `initialize` is untouched.
    assert!(s.client.is_authorized_market(&s.market));

    let err = s
        .client
        .try_collect_fee(&extra, &s.token, &1u32, &1_000i128)
        .unwrap_err()
        .unwrap();
    assert_eq!(err, TreasuryError::CallerNotMarket);
}

#[test]
fn remove_market_unknown_market_preserves_registry() {
    let s = setup();
    let extra = Address::generate(&s.env);
    let absent = Address::generate(&s.env);

    s.client.add_market(&s.admin, &extra);
    let before = s.client.list_markets();

    s.client.remove_market(&s.admin, &absent);

    let after = s.client.list_markets();
    assert_eq!(before, after);
    assert!(after.contains(&s.market));
    assert!(after.contains(&extra));
    assert!(!after.contains(&absent));
}

#[test]
fn remove_market_rejects_non_admin_and_preserves_registry() {
    let s = setup();
    let attacker = Address::generate(&s.env);
    let extra = Address::generate(&s.env);

    s.client.add_market(&s.admin, &extra);
    let before = s.client.list_markets();

    let err = s
        .client
        .try_remove_market(&attacker, &extra)
        .unwrap_err()
        .unwrap();
    assert_eq!(err, TreasuryError::Unauthorized);

    assert_eq!(s.client.list_markets(), before);
    assert!(s.client.is_authorized_market(&extra));
}

// ── #1020: TotalCollected / CumulativeFees monotonicity ──────────────────────

#[test]
fn cumulative_counters_stay_monotone_across_collect_and_withdraw() {
    let s = setup();
    let token = create_token(&s.env);

    let first_fee = 1_000i128;
    let second_fee = 2_500i128;
    let withdraw_amount = 1_200i128;
    let total = first_fee + second_fee;

    // `collect_fee` only does bookkeeping (the market is assumed to have
    // already moved the real tokens in); seed the treasury's own token
    // balance so the later real `token::Client::transfer` in
    // `withdraw_fees` has something to send.
    mint(&s.env, &token, &s.treasury_id, total);

    s.client.collect_fee(&s.market, &token, &1u32, &first_fee);
    s.client.collect_fee(&s.market, &token, &1u32, &second_fee);

    assert_eq!(s.client.get_cumulative_fees(&token), total);
    assert_eq!(s.client.total_collected(), total);
    assert_eq!(s.client.token_balance(&token), total);

    let recipient = Address::generate(&s.env);
    s.client.withdraw_fees(&s.admin, &token, &recipient, &withdraw_amount);

    // CumulativeFees and TotalCollected are historical, monotone counters:
    // they must be unchanged by the withdrawal.
    assert_eq!(s.client.get_cumulative_fees(&token), total);
    assert_eq!(s.client.total_collected(), total);

    // TokenBalance is the decreasable custodied balance.
    let expected_remaining = total - withdraw_amount;
    assert_eq!(s.client.token_balance(&token), expected_remaining);
    assert_eq!(balance(&s.env, &token, &recipient), withdraw_amount);

    // NOTE: emitted `fee_collected` / `fees_withdrawn` payloads are pinned by
    // `events::tests::fee_collected_topics_and_data_shape`; no end-to-end
    // topic lookup is asserted here.
}

// ── Issue #1111: on-chain distribute_fees conservation ───────────────────────

/// `distribute_fees` on real contract storage/token state must conserve the
/// total the same way `distribute_proptest::compute_distribution` models it:
/// `sum(amounts paid to stakeholders) + remaining treasury balance == the
/// pre-distribution balance`. Uses non-divisible shares/amount so floor
/// division leaves a dust remainder, exercising the "leftover rolls back
/// into the treasury" path documented above `distribute_fees`.
#[test]
fn distribute_fees_conserves_total_like_the_proptest_model() {
    let s = setup();
    let a = Address::generate(&s.env);
    let b = Address::generate(&s.env);
    let c = Address::generate(&s.env);
    // 3333 / 3333 / 3334 bps: does not divide evenly into the funded amount,
    // so floor division produces a nonzero dust remainder.
    let shares: Vec<(Address, u32)> = soroban_sdk::vec![
        &s.env,
        (a.clone(), 3_333u32),
        (b.clone(), 3_333u32),
        (c.clone(), 3_334u32)
    ];

    s.client.propose_stakeholders(&s.admin, &shares);
    s.env.ledger().with_mut(|l| {
        l.timestamp += ADDRESS_TIMELOCK_SECONDS + 1;
    });
    s.client.execute_stakeholders();

    let pre_balance = 1_000_007i128;
    fund_treasury_via_fee(&s, pre_balance);

    s.client.distribute_fees(&s.admin, &s.token);

    let paid_a = TokenClient::new(&s.env, &s.token).balance(&a);
    let paid_b = TokenClient::new(&s.env, &s.token).balance(&b);
    let paid_c = TokenClient::new(&s.env, &s.token).balance(&c);
    let remaining = s.client.token_balance(&s.token);

    // Conservation: nothing is created or destroyed by the split.
    assert_eq!(paid_a + paid_b + paid_c + remaining, pre_balance);
    // The uneven shares must actually leave a nonzero dust remainder for
    // this test to be meaningful.
    assert!(remaining > 0, "expected a nonzero floor-division remainder");
}

// ── Issue #1110: withdraw_fees returns InsufficientBalance, not a transfer panic ──

/// Requesting more than the treasury's custodied `token` balance must be
/// rejected with `TreasuryError::InsufficientBalance` by `withdraw_fees`'s
/// own balance check, before the token transfer is ever attempted — not
/// surface as a panic from `token::Client::transfer`.
#[test]
fn withdraw_fees_rejects_amount_above_balance_with_insufficient_balance_error() {
    let s = setup();
    let funded = 1_000i128;
    fund_treasury_via_fee(&s, funded);

    let recipient = Address::generate(&s.env);
    let err = s
        .client
        .try_withdraw_fees(&s.admin, &s.token, &recipient, &(funded + 1))
        .unwrap_err()
        .unwrap();
    assert_eq!(err, TreasuryError::InsufficientBalance);

    // State and recipient balance are untouched by the rejected call.
    assert_eq!(s.client.token_balance(&s.token), funded);
    assert_eq!(balance(&s.env, &s.token, &recipient), 0);
}

/// The rejection must come from `withdraw_fees`'s own balance check, not from
/// a panic inside `token::Client::transfer`. The treasury's real token balance
/// is deliberately left at zero while the tracked balance is funded, so a
/// transfer attempt would panic; the call must still return the typed error.
#[test]
fn withdraw_fees_insufficient_balance_is_checked_before_token_transfer() {
    let s = setup();
    let funded = 1_000i128;
    // Bookkeeping only: no tokens are minted to the treasury, so any
    // `token::Client::transfer` would panic on insufficient token balance.
    s.client.collect_fee(&s.market, &s.token, &1u32, &funded);
    assert_eq!(s.client.token_balance(&s.token), funded);
    assert_eq!(balance(&s.env, &s.token, &s.treasury_id), 0);

    let recipient = Address::generate(&s.env);
    let err = s
        .client
        .try_withdraw_fees(&s.admin, &s.token, &recipient, &(funded + 1))
        .unwrap_err()
        .unwrap();
    assert_eq!(err, TreasuryError::InsufficientBalance);

    // The rejected call neither decremented the tracked balance nor moved
    // any tokens.
    assert_eq!(s.client.token_balance(&s.token), funded);
    assert_eq!(balance(&s.env, &s.token, &recipient), 0);
}

// ── Issue #1394: collect_fee records per-token balances keyed by mint ────────

/// `collect_fee` records a protocol fee from a registered market contract and
/// keeps an independent balance per `token` mint (#484), so fees paid in
/// different collateral tokens never collide. An unregistered caller is
/// rejected with `CallerNotMarket` and records nothing.
#[test]
fn collect_fee_tracks_independent_balances_per_token_mint() {
    let s = setup();
    let token_a = s.token.clone();
    let token_b = create_token(&s.env);

    let fee_a = 1_000i128;
    let fee_b = 2_500i128;

    s.client.collect_fee(&s.market, &token_a, &1u32, &fee_a);
    s.client.collect_fee(&s.market, &token_b, &2u32, &fee_b);

    // Each mint has its own custodied balance and cumulative counter.
    assert_eq!(s.client.token_balance(&token_a), fee_a);
    assert_eq!(s.client.token_balance(&token_b), fee_b);
    assert_eq!(s.client.get_cumulative_fees(&token_a), fee_a);
    assert_eq!(s.client.get_cumulative_fees(&token_b), fee_b);
    // The global counter sums both mints.
    assert_eq!(s.client.total_collected(), fee_a + fee_b);

    // Both mints are registered as fee-bearing tokens.
    let fee_tokens = s.client.list_fee_tokens();
    assert!(fee_tokens.contains(&token_a));
    assert!(fee_tokens.contains(&token_b));
    assert_eq!(fee_tokens.len(), 2);

    // A further fee in `token_a` only moves `token_a`'s balance.
    s.client.collect_fee(&s.market, &token_a, &1u32, &fee_a);
    assert_eq!(s.client.token_balance(&token_a), fee_a * 2);
    assert_eq!(s.client.token_balance(&token_b), fee_b);

    // Failure path: an unregistered caller is rejected and records nothing.
    let stranger = Address::generate(&s.env);
    let err = s
        .client
        .try_collect_fee(&stranger, &token_b, &2u32, &fee_b)
        .unwrap_err()
        .unwrap();
    assert_eq!(err, TreasuryError::CallerNotMarket);
    assert_eq!(s.client.token_balance(&token_b), fee_b);
    assert_eq!(s.client.get_cumulative_fees(&token_b), fee_b);
    assert_eq!(s.client.total_collected(), fee_a * 2 + fee_b);
}

// ── Issue #1190: withdraw_fees rejects non-admin, bad amounts, overdraw ──

/// A non-admin caller gets `Unauthorized`, a non-positive amount gets
/// `InvalidAmount`, and an amount above the balance gets
/// `InsufficientBalance`; the stored balance is unchanged after each.
#[test]
fn withdraw_fees_rejects_non_admin_invalid_amount_and_overdraw_without_changing_balance() {
    let s = setup();
    let funded = 1_000i128;
    fund_treasury_via_fee(&s, funded);

    let stranger = Address::generate(&s.env);
    let recipient = Address::generate(&s.env);

    let cases = [
        (&stranger, 100i128, TreasuryError::Unauthorized),
        (&s.admin, 0i128, TreasuryError::InvalidAmount),
        (&s.admin, -1i128, TreasuryError::InvalidAmount),
        (&s.admin, funded + 1, TreasuryError::InsufficientBalance),
    ];
    for (caller, amount, expected) in cases {
        let err = s
            .client
            .try_withdraw_fees(caller, &s.token, &recipient, &amount)
            .unwrap_err()
            .unwrap();
        assert_eq!(err, expected);
        assert_eq!(s.client.token_balance(&s.token), funded);
        assert_eq!(balance(&s.env, &s.token, &recipient), 0);
    }
}

// ── Issue #1392: get_authorized_markets documented behavior ──────────────────

/// `storage::get_authorized_markets` returns the full list of markets
/// authorized to call `collect_fee`, and an empty list (rather than erroring)
/// when nothing has been registered yet.
#[test]
fn get_authorized_markets_returns_full_list_and_empty_when_unregistered() {
    let env = Env::default();

    // Nothing registered yet: empty list, no error.
    let empty = crate::storage::get_authorized_markets(&env);
    assert_eq!(empty.len(), 0);

    // After registration: the full list is returned, in order.
    let first = Address::generate(&env);
    let second = Address::generate(&env);
    let markets: Vec<Address> = soroban_sdk::vec![&env, first.clone(), second.clone()];
    crate::storage::set_authorized_markets(&env, &markets);

    let stored = crate::storage::get_authorized_markets(&env);
    assert_eq!(stored.len(), 2);
    assert_eq!(stored.get(0).unwrap(), first);
    assert_eq!(stored.get(1).unwrap(), second);
}

// ── Issue #1399: set_market_contract admin-only registration ─────────────────

/// `set_market_contract` is documented as an admin-only update/registration of
/// the authorized market contract address: the admin registers a new market
/// (idempotently), while a non-admin caller is rejected with `Unauthorized`
/// and the registry is left untouched.
#[test]
fn set_market_contract_registers_market_for_admin_and_rejects_non_admin() {
    let s = setup();
    let new_market = Address::generate(&s.env);
    let attacker = Address::generate(&s.env);

    // Non-admin callers are rejected and nothing is registered.
    let err = s
        .client
        .try_set_market_contract(&attacker, &new_market)
        .unwrap_err()
        .unwrap();
    assert_eq!(err, TreasuryError::Unauthorized);
    assert!(!s.client.is_authorized_market(&new_market));
    assert_eq!(s.client.list_markets().len(), 1);

    // The admin registers the new market; it becomes authorized.
    s.client.set_market_contract(&s.admin, &new_market);
    assert!(s.client.is_authorized_market(&new_market));
    let markets = s.client.list_markets();
    assert!(markets.contains(&new_market));
    // The market registered at `initialize` is untouched.
    assert!(markets.contains(&s.market));
    assert_eq!(markets.len(), 2);

    // Re-registering the same market is idempotent.
    s.client.set_market_contract(&s.admin, &new_market);
    let markets = s.client.list_markets();
    let occurrences = markets.iter().filter(|m| m == &new_market).count();
    assert_eq!(occurrences, 1);
    assert_eq!(markets.len(), 2);
}

// ── Issue #1400: pause blocks collect_fee and withdraw_fees ──────────────────

/// `pause` is documented to block both `collect_fee` and `withdraw_fees` with
/// `ContractPaused` until `unpause` is called; neither call mutates state.
#[test]
fn pause_blocks_collect_fee_and_withdraw_fees() {
    let s = setup();
    let funded = 1_000i128;
    fund_treasury_via_fee(&s, funded);

    s.client.pause(&s.admin);

    let recipient = Address::generate(&s.env);
    let err = s
        .client
        .try_collect_fee(&s.market, &s.token, &1u32, &500i128)
        .unwrap_err()
        .unwrap();
    assert_eq!(err, TreasuryError::ContractPaused);

    let err = s
        .client
        .try_withdraw_fees(&s.admin, &s.token, &recipient, &100i128)
        .unwrap_err()
        .unwrap();
    assert_eq!(err, TreasuryError::ContractPaused);

    // Neither rejected call moved any tokens or changed the stored balance.
    assert_eq!(s.client.token_balance(&s.token), funded);
    assert_eq!(balance(&s.env, &s.token, &recipient), 0);

    // Unpausing restores normal operation.
    s.client.unpause(&s.admin);
    s.client.collect_fee(&s.market, &s.token, &1u32, &500i128);
    assert_eq!(s.client.token_balance(&s.token), funded + 500i128);
}

// ── Issue #1395: withdraw_fees documented behavior ───────────────────────────

/// `withdraw_fees` moves accumulated fees out of the treasury to the
/// recipient address, decrementing the custodied balance by exactly the
/// withdrawn amount, and rejects a non-admin caller with `Unauthorized`.
#[test]
fn withdraw_fees_transfers_accumulated_fees_to_recipient() {
    let s = setup();
    let funded = 5_000i128;
    let amount = 2_000i128;
    fund_treasury_via_fee(&s, funded);

    let recipient = Address::generate(&s.env);
    assert_eq!(balance(&s.env, &s.token, &recipient), 0);

    s.client
        .withdraw_fees(&s.admin, &s.token, &recipient, &amount);

    // The recipient receives the withdrawn fees and the treasury's custodied
    // balance drops by the same amount.
    assert_eq!(balance(&s.env, &s.token, &recipient), amount);
    assert_eq!(s.client.token_balance(&s.token), funded - amount);

    // Failure path named by the docs: only the admin may withdraw.
    let stranger = Address::generate(&s.env);
    let err = s
        .client
        .try_withdraw_fees(&stranger, &s.token, &recipient, &amount)
        .unwrap_err()
        .unwrap();
    assert_eq!(err, TreasuryError::Unauthorized);
    assert_eq!(balance(&s.env, &s.token, &recipient), amount);
    assert_eq!(s.client.token_balance(&s.token), funded - amount);
}

// ── Issue #1403: list_markets returns every authorized market ────────────────

/// `list_markets` must return every market contract currently authorized to
/// call `collect_fee` — the market registered at `initialize` plus each one
/// added via `add_market` — and must drop markets removed via `remove_market`.
#[test]
fn list_markets_returns_every_authorized_market() {
    let s = setup();
    let second = Address::generate(&s.env);
    let third = Address::generate(&s.env);

    // The market registered at `initialize` is authorized and listed.
    let initial = s.client.list_markets();
    assert_eq!(initial.len(), 1);
    assert!(initial.contains(&s.market));
    assert!(s.client.is_authorized_market(&s.market));

    s.client.add_market(&s.admin, &second);
    s.client.add_market(&s.admin, &third);

    let markets = s.client.list_markets();
    assert_eq!(markets.len(), 3);
    for market in [&s.market, &second, &third] {
        assert!(markets.contains(market));
        assert!(s.client.is_authorized_market(market));
    }

    // A removed market is no longer authorized and no longer listed.
    s.client.remove_market(&s.admin, &second);
    let after_removal = s.client.list_markets();
    assert_eq!(after_removal.len(), 2);
    assert!(!after_removal.contains(&second));
    assert!(!s.client.is_authorized_market(&second));
    assert!(after_removal.contains(&s.market));
    assert!(after_removal.contains(&third));
}
}
