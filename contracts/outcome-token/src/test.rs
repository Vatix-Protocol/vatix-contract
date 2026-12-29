#![cfg(test)]

use soroban_sdk::{testutils::Address as _, testutils::Events as _, Address, Env, IntoVal, String};

use crate::error::ContractError;
use crate::types::{MarketStatus, TokenKind};
use crate::{OutcomeTokenContract, OutcomeTokenContractClient};

/// Minimal stand-in for the market contract's `get_market_status` surface
/// (mirrors the equivalent `mock_market` module in
/// `contracts/resolution/src/test.rs`), so `transfer`'s real cross-contract
/// call has a deployed address to invoke instead of a bare generated one.
mod mock_market {
    use crate::types::MarketStatus;
    use soroban_sdk::{contract, contractimpl, contracttype, Env};

    #[contracttype]
    #[derive(Clone)]
    enum DataKey {
        Status,
    }

    #[contract]
    pub struct MockMarket;

    #[contractimpl]
    impl MockMarket {
        pub fn init(env: Env) {
            env.storage()
                .instance()
                .set(&DataKey::Status, &MarketStatus::Active);
        }

        pub fn get_market_status(env: Env, _market_id: u32) -> MarketStatus {
            env.storage().instance().get(&DataKey::Status).unwrap()
        }

        pub fn set_status(env: Env, status: MarketStatus) {
            env.storage().instance().set(&DataKey::Status, &status);
        }
    }
}

use mock_market::{MockMarket, MockMarketClient};

fn setup<'a>(env: &'a Env) -> (OutcomeTokenContractClient<'a>, Address, Address) {
    env.mock_all_auths();
    let admin = Address::generate(env);
    let market_contract = env.register(MockMarket, ());
    MockMarketClient::new(env, &market_contract).init();
    let contract_id = env.register(OutcomeTokenContract, ());
    let client = OutcomeTokenContractClient::new(env, &contract_id);
    client.initialize(
        &admin,
        &market_contract,
        &String::from_str(env, "Vatix Outcome Token"),
        &String::from_str(env, "vOUT"),
    );
    (client, admin, market_contract)
}

#[test]
fn metadata_defaults_are_stable() {
    let env = Env::default();
    let (client, _admin, _market) = setup(&env);

    assert_eq!(client.name(), String::from_str(&env, "Vatix Outcome Token"));
    assert_eq!(client.symbol(), String::from_str(&env, "vOUT"));
    assert_eq!(client.decimals(), 7);
}

#[test]
fn admin_can_update_metadata() {
    let env = Env::default();
    let (client, admin, _market) = setup(&env);

    client.set_metadata(
        &admin,
        &String::from_str(&env, "Vatix Outcome YES"),
        &String::from_str(&env, "vYES"),
    );

    assert_eq!(client.name(), String::from_str(&env, "Vatix Outcome YES"));
    assert_eq!(client.symbol(), String::from_str(&env, "vYES"));
    // Decimals is a compile-time constant; it cannot be changed by
    // `set_metadata` and always reports 7 (Issue #929).
    assert_eq!(client.decimals(), 7);
}

#[test]
fn metadata_update_is_idempotent() {
    let env = Env::default();
    let (client, admin, _market) = setup(&env);

    let name = String::from_str(&env, "Vatix Outcome YES");
    let symbol = String::from_str(&env, "vYES");

    client.set_metadata(&admin, &name, &symbol);
    client.set_metadata(&admin, &name, &symbol);

    assert_eq!(client.name(), name);
    assert_eq!(client.symbol(), symbol);
}

#[test]
fn non_admin_cannot_update_metadata() {
    let env = Env::default();
    let (client, _admin, _market) = setup(&env);

    // Drop the blanket auth mock so the missing admin auth is enforced.
    env.mock_auths(&[]);

    let attacker = Address::generate(&env);
    let result = client.try_set_metadata(
        &attacker,
        &String::from_str(&env, "Hijacked"),
        &String::from_str(&env, "HJK"),
    );
    assert_eq!(result, Err(Ok(ContractError::Unauthorized)));
}

#[test]
fn wrong_admin_cannot_update_metadata() {
    let env = Env::default();
    let (client, _admin, _market) = setup(&env);

    // Only a different, non-admin address authorizes the call; the stored
    // admin check must still reject it (deny-by-default).
    let attacker = Address::generate(&env);
    env.mock_auths(&[soroban_sdk::testutils::MockAuth {
        address: &attacker,
        invoke: &soroban_sdk::testutils::MockAuthInvoke {
            contract: &client.address,
            fn_name: "set_metadata",
            args: (
                attacker.clone(),
                String::from_str(&env, "Hijacked"),
                String::from_str(&env, "HJK"),
            )
                .into_val(&env),
            sub_invokes: &[],
        },
    }]);

    let result = client.try_set_metadata(
        &attacker,
        &String::from_str(&env, "Hijacked"),
        &String::from_str(&env, "HJK"),
    );
    assert_eq!(result, Err(Ok(ContractError::Unauthorized)));
}

#[test]
fn metadata_rejects_empty_name() {
    let env = Env::default();
    let (client, admin, _market) = setup(&env);

    let result = client.try_set_metadata(
        &admin,
        &String::from_str(&env, ""),
        &String::from_str(&env, "vYES"),
    );
    assert_eq!(result, Err(Ok(ContractError::EmptyMetadata)));
}

#[test]
fn metadata_rejects_empty_symbol() {
    let env = Env::default();
    let (client, admin, _market) = setup(&env);

    let result = client.try_set_metadata(
        &admin,
        &String::from_str(&env, "Vatix Outcome YES"),
        &String::from_str(&env, ""),
    );
    assert_eq!(result, Err(Ok(ContractError::EmptyMetadata)));
}

#[test]
fn metadata_accepts_name_at_cap() {
    let env = Env::default();
    let (client, admin, _market) = setup(&env);

    // Exactly at the maximum allowed name length must be accepted.
    let name = String::from_str(&env, &"N".repeat(crate::MAX_NAME_LEN as usize));
    let symbol = String::from_str(&env, "vYES");

    client.set_metadata(&admin, &name, &symbol);

    assert_eq!(client.name(), name);
    assert_eq!(client.symbol(), symbol);
}

#[test]
fn metadata_accepts_symbol_at_cap() {
    let env = Env::default();
    let (client, admin, _market) = setup(&env);

    // Exactly at the maximum allowed symbol length must be accepted.
    let name = String::from_str(&env, "Vatix Outcome YES");
    let symbol = String::from_str(&env, &"S".repeat(crate::MAX_SYMBOL_LEN as usize));

    client.set_metadata(&admin, &name, &symbol);

    assert_eq!(client.name(), name);
    assert_eq!(client.symbol(), symbol);
}

#[test]
fn metadata_rejects_name_over_cap() {
    let env = Env::default();
    let (client, admin, _market) = setup(&env);

    // One byte over the cap must fail closed with a stable error code.
    let name = String::from_str(&env, &"N".repeat(crate::MAX_NAME_LEN as usize + 1));
    let result = client.try_set_metadata(
        &admin,
        &name,
        &String::from_str(&env, "vYES"),
    );
    assert_eq!(result, Err(Ok(ContractError::MetadataTooLong)));
}

#[test]
fn metadata_rejects_symbol_over_cap() {
    let env = Env::default();
    let (client, admin, _market) = setup(&env);

    // One byte over the cap must fail closed with a stable error code.
    let symbol = String::from_str(&env, &"S".repeat(crate::MAX_SYMBOL_LEN as usize + 1));
    let result = client.try_set_metadata(
        &admin,
        &String::from_str(&env, "Vatix Outcome YES"),
        &symbol,
    );
    assert_eq!(result, Err(Ok(ContractError::MetadataTooLong)));
}

#[test]
fn metadata_over_cap_does_not_mutate_state() {
    let env = Env::default();
    let (client, admin, _market) = setup(&env);

    let original_name = client.name();
    let original_symbol = client.symbol();

    let name = String::from_str(&env, &"N".repeat(crate::MAX_NAME_LEN as usize + 1));
    let result = client.try_set_metadata(
        &admin,
        &name,
        &String::from_str(&env, "vYES"),
    );
    assert_eq!(result, Err(Ok(ContractError::MetadataTooLong)));

    // Fail-closed: rejected updates must not partially apply.
    assert_eq!(client.name(), original_name);
    assert_eq!(client.symbol(), original_symbol);
}

// ── #1285: set_metadata regression for admin-only, idempotent policy ─────

#[test]
fn set_metadata_regression_covers_admin_idempotency_and_fail_closed_validation() {
    let env = Env::default();
    let (client, admin, _market) = setup(&env);
    let attacker = Address::generate(&env);

    let events_before_change = env.events().all().len();

    let name = String::from_str(&env, "Vatix Outcome YES");
    let symbol = String::from_str(&env, "vYES");
    client.set_metadata(&admin, &name, &symbol);

    let events_after_change = env.events().all().len();
    assert!(
        events_after_change > events_before_change,
        "a real metadata change must emit a change event"
    );
    assert_eq!(client.name(), name);
    assert_eq!(client.symbol(), symbol);

    // Idempotent replay succeeds without a state write or change event.
    env.events().all(); // drain the change event before the replay
    client.set_metadata(&admin, &name, &symbol);
    assert_eq!(client.name(), name);
    assert_eq!(client.symbol(), symbol);
    assert_eq!(
        env.events().all().len(),
        0,
        "re-submitting the current metadata must not emit a change event"
    );

    // Deny-by-default: the stored admin check runs before any state write.
    assert_eq!(
        client.try_set_metadata(
            &attacker,
            &String::from_str(&env, "Hijacked"),
            &String::from_str(&env, "HJK"),
        ),
        Err(Ok(ContractError::Unauthorized))
    );

    // Empty values and values over the #958 caps are rejected fail-closed.
    let over_name = String::from_str(&env, &"N".repeat(crate::MAX_NAME_LEN as usize + 1));
    let over_symbol = String::from_str(&env, &"S".repeat(crate::MAX_SYMBOL_LEN as usize + 1));
    assert_eq!(
        client.try_set_metadata(&admin, &String::from_str(&env, ""), &symbol),
        Err(Ok(ContractError::EmptyMetadata))
    );
    assert_eq!(
        client.try_set_metadata(&admin, &name, &String::from_str(&env, "")),
        Err(Ok(ContractError::EmptyMetadata))
    );
    assert_eq!(
        client.try_set_metadata(&admin, &over_name, &symbol),
        Err(Ok(ContractError::MetadataTooLong))
    );
    assert_eq!(
        client.try_set_metadata(&admin, &name, &over_symbol),
        Err(Ok(ContractError::MetadataTooLong))
    );
    assert_eq!(client.name(), name);
    assert_eq!(client.symbol(), symbol);

    // Missing config fails closed with the documented typed error.
    let uninitialized_id = env.register(OutcomeTokenContract, ());
    let uninitialized = OutcomeTokenContractClient::new(&env, &uninitialized_id);
    env.as_contract(&uninitialized_id, || {
        env.storage().persistent().set(
            &crate::storage::StorageKey::StorageVersion,
            &crate::storage::STORAGE_VERSION,
        );
    });
    assert_eq!(
        uninitialized.try_set_metadata(&admin, &name, &symbol),
        Err(Ok(ContractError::NotInitialized))
    );
}

#[test]
fn non_admin_cannot_bypass_length_caps() {
    let env = Env::default();
    let (client, _admin, _market) = setup(&env);

    // Drop the blanket auth mock so the missing admin auth is enforced.
    env.mock_auths(&[]);

    let attacker = Address::generate(&env);
    let name = String::from_str(&env, &"N".repeat(crate::MAX_NAME_LEN as usize + 1));
    let result = client.try_set_metadata(
        &attacker,
        &name,
        &String::from_str(&env, "vYES"),
    );
    // Authz is checked before length validation: untrusted callers are
    // rejected outright and cannot probe or bypass the caps.
    assert_eq!(result, Err(Ok(ContractError::Unauthorized)));
}

#[test]
fn mint_increases_balance_and_supply() {
    let env = Env::default();
    let (client, _admin, market) = setup(&env);
    let user = Address::generate(&env);

    client.mint(&1u32, &user, &TokenKind::Yes, &100i128);

    assert_eq!(client.balance(&1u32, &user, &TokenKind::Yes), 100i128);
    assert_eq!(client.total_supply(&1u32, &TokenKind::Yes), 100i128);
    let _ = market;
}

#[test]
fn burn_decreases_balance_and_supply() {
    let env = Env::default();
    let (client, _admin, _market) = setup(&env);
    let user = Address::generate(&env);

    client.mint(&1u32, &user, &TokenKind::Yes, &100i128);
    client.burn(&1u32, &user, &TokenKind::Yes, &40i128);

    assert_eq!(client.balance(&1u32, &user, &TokenKind::Yes), 60i128);
    assert_eq!(client.total_supply(&1u32, &TokenKind::Yes), 60i128);
}

#[test]
fn burn_rejects_insufficient_balance() {
    let env = Env::default();
    let (client, _admin, _market) = setup(&env);
    let user = Address::generate(&env);

    let result = client.try_burn(&1u32, &user, &TokenKind::Yes, &1i128);
    assert_eq!(result, Err(Ok(ContractError::InsufficientBalance)));
}

#[test]
#[should_panic]
fn mint_rejects_non_market_contract_caller() {
    let env = Env::default();
    let (client, _admin, _market) = setup(&env);
    let user = Address::generate(&env);

    // Drop the blanket auth mock so only the real market contract could
    // satisfy `config.market_contract.require_auth()`.
    env.mock_auths(&[]);

    client.mint(&1u32, &user, &TokenKind::Yes, &100i128);
}

/// #1123: `initialize` persists `market_contract` (the sole mint/burn
/// authority) inside `OutcomeTokenConfig`, and `get_config` reads back that
/// same shape — so the stored authority is observable, not folklore.
#[test]
fn initialize_persists_market_contract_authority() {
    let env = Env::default();
    let (client, _admin, market) = setup(&env);

    let config = client.get_config();
    assert_eq!(
        config.market_contract, market,
        "get_config must return the market_contract passed to initialize"
    );
}

#[test]
#[should_panic]
fn burn_rejects_non_market_contract_caller() {
    let env = Env::default();
    let (client, _admin, _market) = setup(&env);
    let user = Address::generate(&env);

    // Drop the blanket auth mock so only the real market contract could
    // satisfy `config.market_contract.require_auth()`.
    env.mock_auths(&[]);

    client.burn(&1u32, &user, &TokenKind::Yes, &100i128);
}

// ── Issue #1037: is_paused / set_paused must share one storage domain ──────

#[test]
fn pause_blocks_mint_burn_and_transfer_then_unpause_restores_mint_and_burn() {
    let env = Env::default();
    let (client, admin, _market) = setup(&env);
    let user = Address::generate(&env);
    let other = Address::generate(&env);

    // Give the user a starting balance so burn/transfer have something to
    // act on once we start toggling the pause flag.
    client.mint(&1u32, &user, &TokenKind::Yes, &100i128);
    assert!(!client.is_paused());

    client.pause(&admin);
    assert!(client.is_paused());

    // All three token-mutating entrypoints must observe the same pause flag
    // that `pause` just set — this is the fix for #1037 (is_paused reading
    // a different storage domain than set_paused writes).
    assert_eq!(
        client.try_mint(&1u32, &user, &TokenKind::Yes, &10i128),
        Err(Ok(ContractError::ContractPaused))
    );
    assert_eq!(
        client.try_burn(&1u32, &user, &TokenKind::Yes, &10i128),
        Err(Ok(ContractError::ContractPaused))
    );
    assert_eq!(
        client.try_transfer(&1u32, &user, &other, &TokenKind::Yes, &10i128),
        Err(Ok(ContractError::ContractPaused))
    );
    // Rejected calls must not mutate balances.
    assert_eq!(client.balance(&1u32, &user, &TokenKind::Yes), 100i128);

    client.unpause(&admin);
    assert!(!client.is_paused());

    // mint/burn succeed again once unpaused.
    client.mint(&1u32, &user, &TokenKind::Yes, &10i128);
    assert_eq!(client.balance(&1u32, &user, &TokenKind::Yes), 110i128);
    client.burn(&1u32, &user, &TokenKind::Yes, &10i128);
    assert_eq!(client.balance(&1u32, &user, &TokenKind::Yes), 100i128);

    // `transfer` is permanently non-transferable by design (see the
    // module-level docs): once unpaused it fails with the ordinary
    // business-rule error instead of `ContractPaused`, proving the pause
    // gate — not the unrelated non-transferable policy — was what blocked
    // it above.
    assert_eq!(
        client.try_transfer(&1u32, &user, &other, &TokenKind::Yes, &10i128),
        Err(Ok(ContractError::TransfersDisabled))
    );
}

// Regression (#1283): `pause` is admin-only and sets the pause flag checked by
// token-mutating entrypoints until `unpause` restores normal operation.
#[test]
fn pause_rejects_non_admin_and_sets_pause_flag() {
    let env = Env::default();
    let (client, admin, _market) = setup(&env);
    let stranger = Address::generate(&env);
    let user = Address::generate(&env);

    client.mint(&1u32, &user, &TokenKind::Yes, &10i128);

    assert_eq!(
        client.try_pause(&stranger),
        Err(Ok(ContractError::Unauthorized))
    );
    assert!(!client.is_paused());

    client.pause(&admin);
    assert!(client.is_paused());
    assert_eq!(
        client.try_mint(&1u32, &user, &TokenKind::Yes, &1i128),
        Err(Ok(ContractError::ContractPaused))
    );

    client.unpause(&admin);
    assert!(!client.is_paused());
}

// ── #1483: Hold `pause` to its documented behavior ──────────────────────────

#[test]
fn pause_holds_to_documented_behavior() {
    let env = Env::default();
    let (client, admin, _market) = setup(&env);
    let stranger = Address::generate(&env);
    let user = Address::generate(&env);
    let other = Address::generate(&env);

    // Seed balance so `burn` and `transfer` reach the pause gate.
    client.mint(&1u32, &user, &TokenKind::Yes, &100i128);
    assert!(!client.is_paused());

    // Documented error path: non-admin caller is rejected with Unauthorized
    // and leaves the contract unpaused.
    assert_eq!(
        client.try_pause(&stranger),
        Err(Ok(ContractError::Unauthorized))
    );
    assert!(!client.is_paused());

    // Stored admin sets the pause flag, rejecting all token-mutating
    // entrypoints (`mint`, `burn`, `transfer`) with `ContractPaused`.
    client.pause(&admin);
    assert!(client.is_paused());
    assert_eq!(
        client.try_mint(&1u32, &user, &TokenKind::Yes, &10i128),
        Err(Ok(ContractError::ContractPaused))
    );
    assert_eq!(
        client.try_burn(&1u32, &user, &TokenKind::Yes, &10i128),
        Err(Ok(ContractError::ContractPaused))
    );
    assert_eq!(
        client.try_transfer(&1u32, &user, &other, &TokenKind::Yes, &10i128),
        Err(Ok(ContractError::ContractPaused))
    );

    // Pause remains active until the stored admin calls `unpause`.
    client.unpause(&admin);
    assert!(!client.is_paused());
    client.mint(&1u32, &user, &TokenKind::Yes, &10i128);
    assert_eq!(client.balance(&1u32, &user, &TokenKind::Yes), 110i128);
    client.burn(&1u32, &user, &TokenKind::Yes, &10i128);
    assert_eq!(client.balance(&1u32, &user, &TokenKind::Yes), 100i128);
    assert_eq!(
        client.try_transfer(&1u32, &user, &other, &TokenKind::Yes, &10i128),
        Err(Ok(ContractError::TransfersDisabled))
    );
}

// ── #1284: unpause must stay admin-only and restore token operations ──────

#[test]
fn unpause_is_admin_only_and_restores_normal_operations() {
    let env = Env::default();
    let (client, admin, _market) = setup(&env);
    let user = Address::generate(&env);

    client.mint(&1u32, &user, &TokenKind::Yes, &100i128);
    client.pause(&admin);
    assert!(client.is_paused());

    // The documented failure path: a caller that is not the stored admin
    // gets `Unauthorized`, and the pause flag must remain set.
    let attacker = Address::generate(&env);
    assert_eq!(
        client.try_unpause(&attacker),
        Err(Ok(ContractError::Unauthorized))
    );
    assert!(client.is_paused());
    assert_eq!(
        client.try_mint(&1u32, &user, &TokenKind::Yes, &10i128),
        Err(Ok(ContractError::ContractPaused))
    );

    // The stored admin can unpause, which restores normal token operations.
    client.unpause(&admin);
    assert!(!client.is_paused());
    client.mint(&1u32, &user, &TokenKind::Yes, &10i128);
    assert_eq!(client.balance(&1u32, &user, &TokenKind::Yes), 110i128);

    // `transfer` is permanently non-transferable by design (see the
    // module-level docs): once unpaused it fails with the ordinary
    // business-rule error instead of `ContractPaused`, proving the pause
    // gate — not the unrelated non-transferable policy — was what blocked
    // it above.
    let other = Address::generate(&env);
    assert_eq!(
        client.try_transfer(&1u32, &user, &other, &TokenKind::Yes, &10i128),
        Err(Ok(ContractError::TransfersDisabled))
    );
}

// ── Issue #1036: transfer must assert_version before touching storage ─────

#[test]
fn transfer_fails_closed_when_storage_version_is_stale() {
    let env = Env::default();
    let (client, _admin, _market) = setup(&env);
    let user = Address::generate(&env);
    let other = Address::generate(&env);

    client.mint(&1u32, &user, &TokenKind::Yes, &50i128);

    // Simulate a partial cross-contract upgrade: the on-chain schema version
    // no longer matches what this compiled contract expects.
    env.as_contract(&client.address, || {
        env.storage()
            .persistent()
            .set(&crate::storage::StorageKey::StorageVersion, &0u32);
    });

    let result = client.try_transfer(&1u32, &user, &other, &TokenKind::Yes, &10i128);
    assert_eq!(result, Err(Ok(ContractError::UpgradeRequired)));

    // The rejected transfer must leave balances untouched.
    assert_eq!(client.balance(&1u32, &user, &TokenKind::Yes), 50i128);
}

#[test]
fn transfer_fails_closed_when_storage_version_is_missing() {
    let env = Env::default();
    let (client, _admin, _market) = setup(&env);
    let user = Address::generate(&env);
    let other = Address::generate(&env);

    client.mint(&1u32, &user, &TokenKind::Yes, &50i128);

    env.as_contract(&client.address, || {
        env.storage()
            .persistent()
            .remove(&crate::storage::StorageKey::StorageVersion);
    });

    let result = client.try_transfer(&1u32, &user, &other, &TokenKind::Yes, &10i128);
    assert_eq!(result, Err(Ok(ContractError::UpgradeRequired)));
    assert_eq!(client.balance(&1u32, &user, &TokenKind::Yes), 50i128);
}

// ── Issue #1069: state-mutating pub fn without a mutating-guarded layout ──

/// #1069 audit coverage: `cancel_market_contract` clears pending rotation
/// state, so it must call `assert_version` before touching storage and fail
/// closed with `UpgradeRequired` on a stale layout.
// ── #1286: transfer stays fail-closed before and after resolution ────────

#[test]
fn transfer_regression_rejects_direct_transfers_before_and_after_resolution() {
    let env = Env::default();
    let (client, admin, market) = setup(&env);
    let user = Address::generate(&env);
    let other = Address::generate(&env);
    let market_client = MockMarketClient::new(&env, &market);

    client.mint(&1u32, &user, &TokenKind::Yes, &100i128);
    assert_eq!(market_client.get_market_status(&1u32), MarketStatus::Active);

    // Invalid amounts are rejected before the market status is consulted.
    assert_eq!(
        client.try_transfer(&1u32, &user, &other, &TokenKind::Yes, &0i128),
        Err(Ok(ContractError::InvalidAmount))
    );

    // Before resolution, direct peer-to-peer transfers are disabled so the
    // price-discovery phase cannot create secondary-market claims.
    assert_eq!(
        client.try_transfer(&1u32, &user, &other, &TokenKind::Yes, &10i128),
        Err(Ok(ContractError::TransfersDisabled))
    );
    assert_eq!(client.balance(&1u32, &user, &TokenKind::Yes), 100i128);
    assert_eq!(client.balance(&1u32, &other, &TokenKind::Yes), 0i128);

    // After resolution, transfers are still blocked, now with the dedicated
    // code that protects settlement payouts to the original depositor.
    market_client.set_status(&MarketStatus::Resolved);
    assert_eq!(market_client.get_market_status(&1u32), MarketStatus::Resolved);
    assert_eq!(
        client.try_transfer(&1u32, &user, &other, &TokenKind::Yes, &10i128),
        Err(Ok(ContractError::TransferBlockedAfterResolve))
    );
    assert_eq!(client.balance(&1u32, &user, &TokenKind::Yes), 100i128);
    assert_eq!(client.balance(&1u32, &other, &TokenKind::Yes), 0i128);

    // The pause gate runs before the settlement-status check.
    client.pause(&admin);
    assert_eq!(
        client.try_transfer(&1u32, &user, &other, &TokenKind::Yes, &10i128),
        Err(Ok(ContractError::ContractPaused))
    );
}

#[test]
fn cancel_market_contract_fails_closed_when_storage_version_is_stale() {
    let env = Env::default();
    let (client, admin, _market) = setup(&env);

    // Simulate a partial cross-contract upgrade: the on-chain schema version
    // no longer matches what this compiled contract expects.
    env.as_contract(&client.address, || {
        env.storage()
            .persistent()
            .set(&crate::storage::StorageKey::StorageVersion, &0u32);
    });

    let result = client.try_cancel_market_contract(&admin);
    assert_eq!(result, Err(Ok(ContractError::UpgradeRequired)));
}

// ── Issue #1119: single canonical error enum with unique discriminants ──

/// Every variant of the canonical [`ContractError`] must carry a unique
/// discriminant so clients decoding a numeric error code cannot confuse two
/// error kinds.
#[test]
fn contract_error_discriminants_are_unique() {
    let discriminants = [
        ContractError::AlreadyInitialized as u32,
        ContractError::NotInitialized as u32,
        ContractError::Unauthorized as u32,
        ContractError::InsufficientBalance as u32,
        ContractError::InvalidAmount as u32,
        ContractError::Overflow as u32,
        ContractError::MarketNotResolved as u32,
        ContractError::UpgradeRequired as u32,
        ContractError::NoPendingMarketContractChange as u32,
        ContractError::TimelockNotElapsed as u32,
        ContractError::TransferBlockedAfterResolve as u32,
        ContractError::ContractPaused as u32,
        ContractError::EmptyMetadata as u32,
        ContractError::InvalidDecimals as u32,
        ContractError::MetadataTooLong as u32,
        ContractError::NotAdmin as u32,
        ContractError::SymbolTooLong as u32,
        ContractError::NameTooLong as u32,
    ];
    let mut seen = discriminants.to_vec();
    seen.sort_unstable();
    seen.dedup();
    assert_eq!(seen.len(), discriminants.len());
}

// ── Issue #1126: uninitialized reads return NotInitialized ─────────────────

/// `name()`, `symbol()`, and `get_config()` on a never-initialized deployment
/// must return the typed [`ContractError::NotInitialized`] — not
/// `Unauthorized` and not a host panic — so indexers can distinguish
/// "not initialized" from "caller rejected".
#[test]
fn uninitialized_metadata_reads_return_not_initialized() {
    let env = Env::default();
    env.mock_all_auths();
    let contract_id = env.register(OutcomeTokenContract, ());
    let client = OutcomeTokenContractClient::new(&env, &contract_id);

    assert_eq!(client.try_name(), Err(Ok(ContractError::NotInitialized)));
    assert_eq!(client.try_symbol(), Err(Ok(ContractError::NotInitialized)));
    assert_eq!(
        client.try_get_config(),
        Err(Ok(ContractError::NotInitialized))
    );
}

/// `set_metadata` on a never-initialized deployment must fail closed before
/// any auth or state touch (version guard fires first), so an untrusted
/// caller can never probe or bypass metadata policy pre-init.
#[test]
fn uninitialized_set_metadata_fails_closed() {
    let env = Env::default();
    env.mock_all_auths();
    let contract_id = env.register(OutcomeTokenContract, ());
    let client = OutcomeTokenContractClient::new(&env, &contract_id);

    let attacker = Address::generate(&env);
    let result = client.try_set_metadata(
        &attacker,
        &String::from_str(&env, "Hijacked"),
        &String::from_str(&env, "HJK"),
    );
    // No version was ever written, so the storage-version guard fires before
    // the not-initialized check; with a config present, the same caller gets
    // Unauthorized (covered by `non_admin_cannot_update_metadata` and
    // `wrong_admin_cannot_update_metadata`).
    assert_eq!(result, Err(Ok(ContractError::UpgradeRequired)));
}

// ── Issue #1127: storage-version guard coverage ─────────────────────────────

/// `initialize` must persist the current storage version.
#[test]
fn initialize_persists_storage_version() {
    let env = Env::default();
    let (client, _admin, _market) = setup(&env);

    let version: Option<u32> = env.as_contract(&client.address, || {
        env.storage()
            .persistent()
            .get(&crate::storage::StorageKey::StorageVersion)
    });
    assert_eq!(version, Some(crate::storage::STORAGE_VERSION));
}

/// A mismatched on-chain version must make `set_metadata` fail closed with
/// `UpgradeRequired` without mutating name/symbol.
#[test]
fn set_metadata_fails_closed_when_storage_version_is_stale() {
    let env = Env::default();
    let (client, admin, _market) = setup(&env);

    let original_name = client.name();
    let original_symbol = client.symbol();

    env.as_contract(&client.address, || {
        env.storage()
            .persistent()
            .set(&crate::storage::StorageKey::StorageVersion, &0u32);
    });

    let result = client.try_set_metadata(
        &admin,
        &String::from_str(&env, "Hijacked"),
        &String::from_str(&env, "HJK"),
    );
    assert_eq!(result, Err(Ok(ContractError::UpgradeRequired)));

    // Fail-closed: rejected updates must not partially apply. Restore the
    // version (plain `name()`/`symbol()` fail closed while it is stale) and
    // confirm the metadata is untouched.
    env.as_contract(&client.address, || {
        crate::storage::set_version(&env);
    });
    assert_eq!(client.name(), original_name);
    assert_eq!(client.symbol(), original_symbol);
}

// ── Issue #1129: initialize is single-shot ──────────────────────────────────

/// A second `initialize` with a different admin must return
/// `AlreadyInitialized` and leave the stored admin and metadata untouched.
#[test]
fn reinitialize_returns_already_initialized_without_overwriting() {
    let env = Env::default();
    let (client, admin, market) = setup(&env);

    let original_name = client.name();
    let original_symbol = client.symbol();

    let attacker_admin = Address::generate(&env);
    let result = client.try_initialize(
        &attacker_admin,
        &market,
        &String::from_str(&env, "Hijacked"),
        &String::from_str(&env, "HJK"),
    );
    assert_eq!(result, Err(Ok(ContractError::AlreadyInitialized)));

    // The stored admin and metadata must be unchanged.
    assert_eq!(client.get_config().admin, admin);
    assert_eq!(client.name(), original_name);
    assert_eq!(client.symbol(), original_symbol);
}

/// The first `initialize` on a fresh deployment still succeeds.
#[test]
fn first_initialize_succeeds() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let market = Address::generate(&env);
    let contract_id = env.register(OutcomeTokenContract, ());
    let client = OutcomeTokenContractClient::new(&env, &contract_id);

    client.initialize(
        &admin,
        &market,
        &String::from_str(&env, "Vatix Outcome Token"),
        &String::from_str(&env, "vOUT"),
    );

    assert_eq!(client.get_config().admin, admin);
    assert_eq!(client.name(), String::from_str(&env, "Vatix Outcome Token"));
}

#[test]
fn initialize_cannot_run_twice() {
    let env = Env::default();
    let (client, admin, market) = setup(&env);

    let other = Address::generate(&env);
    let result = client.try_initialize(
        &other,
        &market,
        &String::from_str(&env, "Other"),
        &String::from_str(&env, "OTH"),
    );
    assert_eq!(result, Err(Ok(ContractError::AlreadyInitialized)));
    assert_eq!(client.get_config().admin, admin);
}

#[test]
fn initialize_rejects_empty_and_oversized_metadata_before_writing_config() {
    let env = Env::default();
    env.mock_all_auths();
    let admin = Address::generate(&env);
    let market = Address::generate(&env);
    let contract_id = env.register(OutcomeTokenContract, ());
    let client = OutcomeTokenContractClient::new(&env, &contract_id);

    let long_name = String::from_bytes(&env, &[b'n'; 65]);
    let long_symbol = String::from_bytes(&env, &[b's'; 13]);
    let ok_name = String::from_str(&env, "Name");
    let ok_symbol = String::from_str(&env, "SYM");
    let empty = String::from_str(&env, "");

    assert_eq!(
        client.try_initialize(&admin, &market, &empty, &ok_symbol),
        Err(Ok(ContractError::EmptyMetadata))
    );
    assert_eq!(
        client.try_initialize(&admin, &market, &ok_name, &empty),
        Err(Ok(ContractError::EmptyMetadata))
    );
    assert_eq!(
        client.try_initialize(&admin, &market, &long_name, &ok_symbol),
        Err(Ok(ContractError::MetadataTooLong))
    );
    assert_eq!(
        client.try_initialize(&admin, &market, &ok_name, &long_symbol),
        Err(Ok(ContractError::MetadataTooLong))
    );
    // No failed call wrote config.
    assert_eq!(
        client.try_get_config(),
        Err(Ok(ContractError::NotInitialized))
    );
}
