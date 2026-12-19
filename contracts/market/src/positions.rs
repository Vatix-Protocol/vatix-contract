use crate::events::{emit_position_limit_exceeded, emit_position_updated, emit_trade_executed};
use crate::types::{Market, Position};
use crate::validation;
use soroban_sdk::{contracterror, Address, Env};

const BASIS_POINTS: i128 = 10_000;
pub const STROOPS_PER_USDC: i128 = 10_000_000;

/// Errors returned by position validation and update operations.
#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
#[repr(u32)]
pub enum PositionError {
    /// Proposed YES or NO share change would reduce that side below zero
    ShareBalanceBelowZero = 1,
    /// Market price is outside the valid basis-point range (0–10_000)
    InvalidMarketPrice = 2,
    /// The user's protocol-wide collateral balance cannot cover this
    /// market's prospective lock once collateral already locked in the
    /// user's other markets is accounted for (ADR-002, issue #685).
    InsufficientProtocolCollateral = 3,
    /// The updated position could not be persisted to storage.
    StorageError = 4,
}

/// Scale `amount` by `price_bps` basis points (i.e. `amount * price_bps / 10_000`).
///
/// Uses checked arithmetic to avoid silent overflow. For valid share/price
/// values within the i128 range used by this contract overflow should not occur,
/// but we defensively cap at i128::MAX if it would.
fn scale_by_bps(amount: i128, price_bps: i128) -> i128 {
    let product = amount.saturating_mul(price_bps);
    let result = product.checked_div(BASIS_POINTS).unwrap_or(i128::MAX);
    result
}

/// Calculate required locked collateral based on net position.
///
/// # Arguments
/// * `yes_shares` - Number of YES shares held
/// * `no_shares` - Number of NO shares held
/// * `market_price` - Current market price in basis points (0–10_000)
///
/// # Returns
/// Collateral that must remain locked, in the same unit as the share values.
///
/// # Logic
/// - Net YES  => lock `net_yes * price / 10_000`
/// - Net NO   => lock `net_no * (10_000 - price) / 10_000`
/// - Hedged   => lock `0`
///
/// # Example
/// ```
/// // 100 YES shares at a 60% price => 60 units locked
/// let locked = calculate_locked_collateral(100, 0, 6_000);
/// assert_eq!(locked, 60);
/// ```
pub fn calculate_locked_collateral(yes_shares: i128, no_shares: i128, market_price: i128) -> i128 {
    if yes_shares == no_shares {
        return 0;
    }

    if yes_shares > no_shares {
        scale_by_bps(yes_shares - no_shares, market_price)
    } else {
        scale_by_bps(no_shares - yes_shares, BASIS_POINTS - market_price)
    }
}

/// Validate whether a proposed position change is allowed.
///
/// # Errors
/// Returns [`PositionError::ShareBalanceBelowZero`] when `yes_delta` or
/// `no_delta` would leave either share balance negative, or
/// [`PositionError::ArithmeticOverflow`] when the addition would overflow i128.
pub fn validate_position_change(
    current_position: &Position,
    yes_delta: i128,
    no_delta: i128,
) -> Result<(), PositionError> {
    let new_yes = current_position
        .yes_shares
        .checked_add(yes_delta)
        .ok_or(PositionError::ArithmeticOverflow)?;
    let new_no = current_position
        .no_shares
        .checked_add(no_delta)
        .ok_or(PositionError::ArithmeticOverflow)?;

    if new_yes < 0 || new_no < 0 {
        return Err(PositionError::ShareBalanceBelowZero);
    }

    Ok(())
}

/// Check whether a user's protocol-wide collateral balance (ADR-002, issue
/// #685) can cover a prospective locked-collateral amount for one market,
/// once collateral already locked in the user's *other* markets is taken
/// into account.
///
/// Replaces the old per-market check against `Position.total_deposited`:
/// `collateral_balance` is the user's single balance shared across every
/// market (see `storage::CollateralBalance`), and `locked_elsewhere` is the
/// sum of `locked_collateral` across every *other* market the user holds a
/// position in (see `storage::TotalLockedCollateral`). A trade that would
/// only keep this market's lock flat or reduce it is never rejected by this
/// check — callers should only invoke it when the lock is increasing.
///
/// # Errors
/// Returns [`PositionError::InsufficientProtocolCollateral`] when
/// `prospective_locked + locked_elsewhere > collateral_balance`.
pub fn check_protocol_collateral(
    prospective_locked: i128,
    collateral_balance: i128,
    locked_elsewhere: i128,
) -> Result<(), PositionError> {
    if prospective_locked.saturating_add(locked_elsewhere) > collateral_balance {
        return Err(PositionError::InsufficientProtocolCollateral);
    }
    Ok(())
}

/// Determine which side exceeded the allowed position limits.
///
/// Returns `true` when the YES side would underflow or overflow, or `false`
/// when the NO side would underflow or overflow instead.
fn position_limit_exceeded_side(
    current_position: &Position,
    yes_delta: i128,
    no_delta: i128,
) -> bool {
    let yes_exceeded = current_position
        .yes_shares
        .checked_add(yes_delta)
        .map_or(true, |new_yes| new_yes < 0);
    let no_exceeded = current_position
        .no_shares
        .checked_add(no_delta)
        .map_or(true, |new_no| new_no < 0);

    #[allow(clippy::nonminimal_bool)]
    let result = yes_exceeded || (no_exceeded && !yes_exceeded);
    result
}

/// Calculate net position from YES and NO shares.
///
/// # Arguments
/// * `yes_shares` - Number of YES shares held
/// * `no_shares` - Number of NO shares held
///
/// # Returns
/// Positive value => net long YES, negative => net long NO, zero => hedged.
///
/// # Example
/// ```
/// assert_eq!(calculate_net_position(100, 30), 70);  // net long YES
/// assert_eq!(calculate_net_position(30, 100), -70); // net long NO
/// ```
pub fn calculate_net_position(yes_shares: i128, no_shares: i128) -> i128 {
    yes_shares - no_shares
}

/// Check if a position is eligible for settlement.
///
/// Returns `true` only when the market is `Resolved` and the position has not
/// already been settled.
///
/// # Arguments
/// * `position` - The user's position to check
/// * `market` - The market the position belongs to
///
/// # Example
/// ```
/// // Returns false if position.is_settled == true, even on a resolved market.
/// assert!(!can_settle(&settled_position, &resolved_market));
/// ```
pub fn can_settle(position: &Position, market: &Market) -> bool {
    use crate::types::MarketStatus;
    matches!(market.status, MarketStatus::Resolved) && !position.is_settled
}

/// Authorize a position transfer/merge request.
///
/// Deny-by-default: the caller must be the position owner, or an operator
/// explicitly approved by the owner (see `storage::is_operator`). Any other
/// caller is rejected with [`PositionError::Unauthorized`].
///
/// # Errors
/// Returns [`PositionError::Unauthorized`] when `caller` is neither the owner
/// nor an approved operator for `owner`.
pub fn authorize_position_operator(
    env: &Env,
    owner: &Address,
    caller: &Address,
) -> Result<(), PositionError> {
    if caller == owner {
        return Ok(());
    }
    if crate::storage::is_operator(env, owner, caller) {
        return Ok(());
    }
    Err(PositionError::Unauthorized)
}

/// Guard against replay of a transfer/merge request.
///
/// Each request carries a caller-supplied `request_id`; the first successful
/// use of an id is recorded and any subsequent use is rejected with
/// [`PositionError::DuplicateRequest`]. This makes transfer/merge idempotent
/// under retries and concurrent submission.
///
/// # Errors
/// Returns [`PositionError::DuplicateRequest`] when `request_id` was already
/// consumed for `owner`.
pub fn consume_request_id(
    env: &Env,
    owner: &Address,
    request_id: u64,
) -> Result<(), PositionError> {
    if crate::storage::is_request_consumed(env, owner, request_id) {
        return Err(PositionError::DuplicateRequest);
    }
    crate::storage::mark_request_consumed(env, owner, request_id);
    Ok(())
}

/// Transfer a position (or a share slice of it) from `from` to `to`.
///
/// Moves `yes_shares`/`no_shares` out of the source position and into the
/// destination position within the same market, then recomputes locked
/// collateral on both sides from the current `market_price`. The caller must
/// be the source owner or an approved operator, and `request_id` must be
/// unused (replay protection). All validation happens before any state is
/// written, so a failure leaves both positions untouched (fail-closed).
///
/// # Errors
/// - [`PositionError::Unauthorized`] caller is not owner/operator
/// - [`PositionError::DuplicateRequest`] `request_id` already consumed
/// - [`PositionError::InvalidMarketPrice`] price outside 0–10_000
/// - [`PositionError::InvalidPositionState`] source is settled or empty
/// - [`PositionError::ShareBalanceBelowZero`] transfer exceeds source shares
pub fn transfer_position(
    env: &Env,
    market_id: u32,
    from: &Address,
    to: &Address,
    caller: &Address,
    yes_shares: i128,
    no_shares: i128,
    market_price: i128,
    request_id: u64,
) -> Result<(), PositionError> {
    validation::validate_market_price(market_price)
        .map_err(|_| PositionError::InvalidMarketPrice)?;
    authorize_position_operator(env, from, caller)?;
    consume_request_id(env, from, request_id)?;

    if yes_shares < 0 || no_shares < 0 {
        return Err(PositionError::ShareBalanceBelowZero);
    }

    let mut source = crate::storage::get_position(env, market_id, from)
        .unwrap_or_else(|_| None)
        .ok_or(PositionError::InvalidPositionState)?;
    if source.is_settled {
        return Err(PositionError::InvalidPositionState);
    }

    validate_position_change(&source, -yes_shares, -no_shares)?;

    let mut dest = crate::storage::get_position(env, market_id, to)
        .unwrap_or_else(|_| None)
        .unwrap_or_else(|| Position {
            market_id,
            user: to.clone(),
            yes_shares: 0,
            no_shares: 0,
            locked_collateral: 0,
            total_deposited: 0,
            is_settled: false,
        });
    if dest.is_settled {
        return Err(PositionError::InvalidPositionState);
    }

    source.yes_shares -= yes_shares;
    source.no_shares -= no_shares;
    dest.yes_shares += yes_shares;
    dest.no_shares += no_shares;

    source.locked_collateral =
        calculate_locked_collateral(source.yes_shares, source.no_shares, market_price);
    dest.locked_collateral =
        calculate_locked_collateral(dest.yes_shares, dest.no_shares, market_price);

    crate::storage::set_position(env, market_id, from, &source).unwrap_or_default();
    crate::storage::set_position(env, market_id, to, &dest).unwrap_or_default();

    emit_position_updated(
        env,
        market_id,
        from,
        source.yes_shares,
        source.no_shares,
        source.locked_collateral,
    );
    emit_position_updated(
        env,
        market_id,
        to,
        dest.yes_shares,
        dest.no_shares,
        dest.locked_collateral,
    );
    Ok(())
}

/// Merge two positions held by the same owner in the same market.
///
/// Combines `other` into `primary` (netting YES/NO shares and summing
/// `total_deposited`), recomputes locked collateral from `market_price`, and
/// zeroes out the merged position. The caller must be the owner or an
/// approved operator, and `request_id` must be unused. Validation precedes
/// all writes so a failure leaves both positions untouched (fail-closed).
///
/// # Errors
/// - [`PositionError::Unauthorized`] caller is not owner/operator
/// - [`PositionError::DuplicateRequest`] `request_id` already consumed
/// - [`PositionError::InvalidMarketPrice`] price outside 0–10_000
/// - [`PositionError::InvalidPositionState`] either position is settled
pub fn merge_positions(
    env: &Env,
    market_id: u32,
    owner: &Address,
    primary: &Address,
    other: &Address,
    caller: &Address,
    market_price: i128,
    request_id: u64,
) -> Result<(), PositionError> {
    validation::validate_market_price(market_price)
        .map_err(|_| PositionError::InvalidMarketPrice)?;
    authorize_position_operator(env, owner, caller)?;
    consume_request_id(env, owner, request_id)?;

    let mut primary_pos = crate::storage::get_position(env, market_id, primary)
        .unwrap_or_else(|_| None)
        .ok_or(PositionError::InvalidPositionState)?;
    let mut other_pos = crate::storage::get_position(env, market_id, other)
        .unwrap_or_else(|_| None)
        .ok_or(PositionError::InvalidPositionState)?;

    if primary_pos.is_settled || other_pos.is_settled {
        return Err(PositionError::InvalidPositionState);
    }

    primary_pos.yes_shares += other_pos.yes_shares;
    primary_pos.no_shares += other_pos.no_shares;
    primary_pos.total_deposited += other_pos.total_deposited;
    primary_pos.locked_collateral = calculate_locked_collateral(
        primary_pos.yes_shares,
        primary_pos.no_shares,
        market_price,
    );

    other_pos.yes_shares = 0;
    other_pos.no_shares = 0;
    other_pos.locked_collateral = 0;
    other_pos.total_deposited = 0;

    crate::storage::set_position(env, market_id, primary, &primary_pos).unwrap_or_default();
    crate::storage::set_position(env, market_id, other, &other_pos).unwrap_or_default();

    emit_position_updated(
        env,
        market_id,
        primary,
        primary_pos.yes_shares,
        primary_pos.no_shares,
        primary_pos.locked_collateral,
    );
    emit_position_updated(
        env,
        market_id,
        other,
        other_pos.yes_shares,
        other_pos.no_shares,
        other_pos.locked_collateral,
    );
    Ok(())
}

/// Update a user's position with new share deltas
///
/// # Arguments
/// * `env` - Contract environment
/// * `market_id` - Market identifier
/// * `user` - User address
/// * `yes_delta` - Change in YES shares (can be negative)
/// * `no_delta` - Change in NO shares (can be negative)
/// * `market_price` - Current market price for collateral calculation
///
/// # Returns
/// Updated Position struct
///
/// # Errors
/// - [`PositionError::ShareBalanceBelowZero`] if deltas would make shares negative
/// - [`PositionError::ShareBalanceBelowZero`] if deltas would make shares negative
/// - [`PositionError::ArithmeticOverflow`] if applying a delta would overflow i128
/// - [`PositionError::StorageError`] if the updated position cannot be persisted
pub fn update_position(
    env: &Env,
    market_id: u32,
    user: &Address,
    yes_delta: i128,
    no_delta: i128,
    market_price: i128,
) -> Result<Position, PositionError> {
    // 0. Validate market price
    validation::validate_market_price(market_price)
        .map_err(|_| PositionError::InvalidMarketPrice)?;

    // 1. Load or initialize position
    let mut position =
        crate::storage::get_position(env, market_id, user)
            .unwrap_or_else(|_| None)
            .unwrap_or_else(|| Position {
                market_id,
                user: user.clone(),
                yes_shares: 0,
                no_shares: 0,
                locked_collateral: 0,
                total_deposited: 0,
                is_settled: false,
            });

    // 2. Validate deltas
    let side_yes = position_limit_exceeded_side(&position, yes_delta, no_delta);
    if let Err(e) = validate_position_change(&position, yes_delta, no_delta) {
        emit_position_limit_exceeded(env, market_id, user, side_yes);
        return Err(e);
    }

    // 3. Apply deltas
    position.yes_shares = position
        .yes_shares
        .checked_add(yes_delta)
        .ok_or(PositionError::ArithmeticOverflow)?;
    position.no_shares = position
        .no_shares
        .checked_add(no_delta)
        .ok_or(PositionError::ArithmeticOverflow)?;

    // 4. Recalculate locked collateral
    let new_locked =
        calculate_locked_collateral(position.yes_shares, position.no_shares, market_price);
    position.locked_collateral = new_locked;

    // 5. Persist. Propagate storage failures (e.g. a failed `assert_version`)
    //    so a position that was not written is never reported as a success and
    //    no trade events are emitted for it.
    crate::storage::set_position(env, market_id, user, &position)
        .map_err(|_| PositionError::StorageError)?;

    // 6. Emit position_updated event
    emit_position_updated(
        env,
        market_id,
        user,
        position.yes_shares,
        position.no_shares,
        position.locked_collateral,
    );

    // 7. Emit trade_executed event(s) for the actual trades
    if yes_delta > 0 {
        emit_trade_executed(
            env,
            market_id,
            user,
            yes_delta,
            market_price,
            true,
            env.ledger().timestamp(),
        );
    } else if yes_delta < 0 {
        emit_trade_executed(
            env,
            market_id,
            user,
            -yes_delta,
            market_price,
            true,
            env.ledger().timestamp(),
        );
    }

    if no_delta > 0 {
        emit_trade_executed(
            env,
            market_id,
            user,
            no_delta,
            market_price,
            false,
            env.ledger().timestamp(),
        );
    } else if no_delta < 0 {
        emit_trade_executed(
            env,
            market_id,
            user,
            -no_delta,
            market_price,
            false,
            env.ledger().timestamp(),
        );
    }

    Ok(position)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{self, AdapterType};
    use soroban_sdk::{testutils::Address as TestAddress, Address, BytesN, Env, String};

    fn setup_env() -> Env {
        Env::default()
    }

    /// Create a sample user address for testing
    fn sample_user(env: &Env, _id: u8) -> Address {
        <Address as TestAddress>::generate(env)
    }

    /// Create a sample market for testing
    fn sample_market(env: &Env) -> Market {
        Market {
            id: 1,
            question: String::from_str(env, "Will it rain tomorrow?"),
            end_time: 0,
            oracle_pubkey: BytesN::from_array(env, &[0u8; 32]),
            status: types::MarketStatus::Resolved,
            result: None,
            creator: <Address as TestAddress>::generate(env),
            created_at: 0,
            collateral_token: <Address as TestAddress>::generate(env),
            price_bps: 5_000,
            resolver: None,
            resolved_at: None,
            adapter_type: AdapterType::Ed25519,
            outcome_count: 2,
            closed_to_deposits: false,
        }
    }

    #[test]
    fn test_calculate_locked_collateral_net_yes() {
        let locked = calculate_locked_collateral(100 * STROOPS_PER_USDC, 0, 6000);
        assert_eq!(locked, 60 * STROOPS_PER_USDC);

        let locked =
            calculate_locked_collateral(100 * STROOPS_PER_USDC, 30 * STROOPS_PER_USDC, 5000);
        assert_eq!(locked, 35 * STROOPS_PER_USDC);
    }

    #[test]
    fn test_calculate_locked_collateral_net_no() {
        let locked = calculate_locked_collateral(0, 100 * STROOPS_PER_USDC, 6000);
        assert_eq!(locked, 40 * STROOPS_PER_USDC);
    }

    #[test]
    fn test_calculate_locked_collateral_hedged() {
        let locked =
            calculate_locked_collateral(100 * STROOPS_PER_USDC, 100 * STROOPS_PER_USDC, 6000);
        assert_eq!(locked, 0);
    }

    #[test]
    fn test_calculate_locked_collateral_hedged_vs_net_at_same_price() {
        let shares = 100 * STROOPS_PER_USDC;
        assert_eq!(calculate_locked_collateral(shares, shares, 6_000), 0);
        assert_eq!(calculate_locked_collateral(shares, 0, 6_000), 60 * STROOPS_PER_USDC);
        assert_eq!(calculate_locked_collateral(0, shares, 6_000), 40 * STROOPS_PER_USDC);
    }

    #[test]
    fn test_validate_position_change() {
        let env = setup_env();
        let position = Position {
            market_id: 1,
            user: sample_user(&env, 1),
            yes_shares: 50,
            no_shares: 50,
            locked_collateral: 0,
            total_deposited: 0,
            is_settled: false,
        };

        assert!(validate_position_change(&position, 10, -20).is_ok());
        assert_eq!(
            validate_position_change(&position, -60, 0),
            Err(PositionError::ShareBalanceBelowZero)
        );
        assert_eq!(
            validate_position_change(&position, 0, -60),
            Err(PositionError::ShareBalanceBelowZero)
        );
    }

    #[test]
    fn test_check_protocol_collateral() {
        // Exactly covered: prospective + locked elsewhere == balance is allowed.
        assert_eq!(check_protocol_collateral(600, 1_000, 400), Ok(()));
        // Covered with headroom.
        assert_eq!(check_protocol_collateral(100, 1_000, 0), Ok(()));
        // Failure path: prospective + locked elsewhere > balance.
        assert_eq!(
            check_protocol_collateral(601, 1_000, 400),
            Err(PositionError::InsufficientProtocolCollateral)
        );
        assert_eq!(
            check_protocol_collateral(1_001, 1_000, 0),
            Err(PositionError::InsufficientProtocolCollateral)
        );
    }

    #[test]
    fn test_calculate_net_position() {
        assert_eq!(calculate_net_position(100, 30), 70);
        assert_eq!(calculate_net_position(30, 100), -70);
        assert_eq!(calculate_net_position(50, 50), 0);
    }

    #[test]
    fn test_can_settle_resolved_market() {
        let env = setup_env();
        let market = sample_market(&env);
        let position = Position {
            market_id: 1,
            user: sample_user(&env, 1),
            yes_shares: 0,
            no_shares: 0,
            locked_collateral: 0,
            total_deposited: 0,
            is_settled: false,
        };

        assert!(can_settle(&position, &market));
    }

    #[test]
    fn test_can_settle_already_settled() {
        let env = setup_env();
        let market = sample_market(&env);
        let position = Position {
            market_id: 1,
            user: sample_user(&env, 1),
            yes_shares: 0,
            no_shares: 0,
            locked_collateral: 0,
            total_deposited: 0,
            is_settled: true,
        };

        assert!(!can_settle(&position, &market));
    }

    #[test]
    fn test_update_position_limit_exceeded_emits_event() {
        use soroban_sdk::testutils::Events as _;
        use soroban_sdk::IntoVal;

        let env = setup_env();
        let contract_id = env.register(crate::MarketContract, ());
        let user = sample_user(&env, 3);
        let market_id = 3;

        let result = env.as_contract(&contract_id, || {
            crate::storage::set_version(&env);
            // Try to sell 50 YES shares the user doesn't have
            update_position(&env, market_id, &user, -50, 0, 5000)
        });

        assert_eq!(result.unwrap_err(), PositionError::ShareBalanceBelowZero);

        let events = env.events().all();
        assert_eq!(events.len(), 1);

        let topic0: soroban_sdk::Symbol = events.first().unwrap().1.get(0).unwrap().into_val(&env);
        assert_eq!(
            topic0,
            soroban_sdk::Symbol::new(&env, "position_limit_exceeded_event")
        );
    }

    #[test]
    fn test_update_position_emits_position_updated_event() {
        use soroban_sdk::testutils::Events as _;
        use soroban_sdk::IntoVal;

        let env = setup_env();
        let contract_id = env.register(crate::MarketContract, ());
        let user = sample_user(&env, 5);
        let market_id = 5;

        env.as_contract(&contract_id, || {
            crate::storage::set_version(&env);
            update_position(&env, market_id, &user, 100 * STROOPS_PER_USDC, 0, 6000)
                .expect("position update should succeed");
        });

        let events = env.events().all();
        // Now we emit both position_updated and trade_executed events
        assert_eq!(events.len(), 2);

        let topic0: soroban_sdk::Symbol = events.first().unwrap().1.get(0).unwrap().into_val(&env);
        assert_eq!(
            topic0,
            soroban_sdk::Symbol::new(&env, "position_updated")
        );

        let topic1: soroban_sdk::Symbol = events.get(1).unwrap().1.get(0).unwrap().into_val(&env);
        assert_eq!(
            topic1,
            soroban_sdk::Symbol::new(&env, "trade_executed")
        );
    }

    #[test]
    fn test_update_position_rejects_invalid_market_price() {
        let env = setup_env();
        let contract_id = env.register(crate::MarketContract, ());
        let user = sample_user(&env, 9);
        let market_id = 9;

        for bad_price in [-1i128, 10_001] {
            let result = env.as_contract(&contract_id, || {
                crate::storage::set_version(&env);
                update_position(&env, market_id, &user, 100, 0, bad_price)
            });
            assert_eq!(result, Err(PositionError::InvalidMarketPrice));
        }
    }

    #[test]
    fn test_update_position_new_user() {
        let env = setup_env();
        let contract_id = env.register(crate::MarketContract, ());
        let user = sample_user(&env, 1);
        let market_id = 1;

        let pos = env.as_contract(&contract_id, || {
            crate::storage::set_version(&env);
            update_position(&env, market_id, &user, 100 * STROOPS_PER_USDC, 0, 6000)
                .expect("should update position")
        });

        assert_eq!(pos.yes_shares, 100 * STROOPS_PER_USDC);
        assert_eq!(pos.no_shares, 0);
        assert_eq!(pos.locked_collateral, 60 * STROOPS_PER_USDC);
        assert!(!pos.is_settled);
    }

    #[test]
    fn test_update_position_existing_user() {
        let env = setup_env();
        let contract_id = env.register(crate::MarketContract, ());
        let user = sample_user(&env, 2);
        let market_id = 2;

        // First update - buy YES
        let _ = env.as_contract(&contract_id, || {
            crate::storage::set_version(&env);
            update_position(&env, market_id, &user, 100 * STROOPS_PER_USDC, 0, 6000).unwrap()
        });

        // Second update - buy some NO
        let pos = env.as_contract(&contract_id, || {
            update_position(&env, market_id, &user, 0, 30 * STROOPS_PER_USDC, 6000).unwrap()
        });

        assert_eq!(pos.yes_shares, 100 * STROOPS_PER_USDC);
        assert_eq!(pos.no_shares, 30 * STROOPS_PER_USDC);
        assert_eq!(pos.locked_collateral, 42 * STROOPS_PER_USDC);
    }

    #[test]
    fn test_update_position_conserves_share_total_when_switching_sides() {
        let env = setup_env();
        let contract_id = env.register(crate::MarketContract, ());
        let user = sample_user(&env, 12);
        let market_id = 12;

        let initial = env.as_contract(&contract_id, || {
            crate::storage::set_version(&env);
            update_position(&env, market_id, &user, 100 * STROOPS_PER_USDC, 0, 6000).unwrap()
        });

        let switched = env.as_contract(&contract_id, || {
            update_position(&env, market_id, &user, -100 * STROOPS_PER_USDC, 100 * STROOPS_PER_USDC, 6000).unwrap()
        });

        assert_eq!(initial.yes_shares + initial.no_shares, 100 * STROOPS_PER_USDC);
        assert_eq!(switched.yes_shares + switched.no_shares, 100 * STROOPS_PER_USDC);
        assert_eq!(switched.yes_shares, 0);
        assert_eq!(switched.no_shares, 100 * STROOPS_PER_USDC);
    }

    /// Build a position with explicit values for use in `merge_positions` tests.
    fn test_position(
        market_id: u32,
        user: Address,
        yes_shares: i128,
        no_shares: i128,
        locked_collateral: i128,
        total_deposited: i128,
        is_settled: bool,
    ) -> Position {
        Position {
            market_id,
            user,
            yes_shares,
            no_shares,
            locked_collateral,
            total_deposited,
            is_settled,
        }
    }

    #[test]
    fn test_merge_positions_combines_into_primary_and_zeroes_other() {
        let env = setup_env();
        let contract_id = env.register(crate::MarketContract, ());
        let owner = sample_user(&env, 1);
        let primary = sample_user(&env, 2);
        let other = sample_user(&env, 3);
        let market_id = 42;

        env.as_contract(&contract_id, || {
            crate::storage::set_version(&env);
            crate::storage::set_position(
                &env,
                market_id,
                &primary,
                &test_position(market_id, primary.clone(), 100, 30, 0, 200, false),
            )
            .unwrap();
            crate::storage::set_position(
                &env,
                market_id,
                &other,
                &test_position(market_id, other.clone(), 40, 20, 0, 60, false),
            )
            .unwrap();

            merge_positions(&env, market_id, &owner, &primary, &other, &owner, 5_000, 1)
                .expect("merge should succeed");

            let primary_after =
                crate::storage::get_position(&env, market_id, &primary).unwrap().unwrap();
            let other_after =
                crate::storage::get_position(&env, market_id, &other).unwrap().unwrap();

            // Netting: 100 YES + 40 YES, 30 NO + 20 NO.
            assert_eq!(primary_after.yes_shares, 140);
            assert_eq!(primary_after.no_shares, 50);
            // Summed deposits: 200 + 60.
            assert_eq!(primary_after.total_deposited, 260);
            // Net YES 90 at 50% price locks 45.
            assert_eq!(primary_after.locked_collateral, 45);
            assert!(!primary_after.is_settled);

            // The merged position is zeroed out.
            assert_eq!(other_after.yes_shares, 0);
            assert_eq!(other_after.no_shares, 0);
            assert_eq!(other_after.total_deposited, 0);
            assert_eq!(other_after.locked_collateral, 0);
            assert!(!other_after.is_settled);
        });
    }

    #[test]
    fn test_merge_positions_fails_closed_on_settled_position() {
        let env = setup_env();
        let contract_id = env.register(crate::MarketContract, ());
        let owner = sample_user(&env, 1);
        let primary = sample_user(&env, 2);
        let other = sample_user(&env, 3);
        let market_id = 42;

        env.as_contract(&contract_id, || {
            crate::storage::set_version(&env);
            crate::storage::set_position(
                &env,
                market_id,
                &primary,
                &test_position(market_id, primary.clone(), 100, 30, 35, 200, false),
            )
            .unwrap();
            crate::storage::set_position(
                &env,
                market_id,
                &other,
                &test_position(market_id, other.clone(), 40, 20, 20, 60, true),
            )
            .unwrap();

            let primary_before =
                crate::storage::get_position(&env, market_id, &primary).unwrap().unwrap();
            let other_before =
                crate::storage::get_position(&env, market_id, &other).unwrap().unwrap();

            let result =
                merge_positions(&env, market_id, &owner, &primary, &other, &owner, 5_000, 1);
            assert_eq!(result, Err(PositionError::InvalidPositionState));

            let primary_after =
                crate::storage::get_position(&env, market_id, &primary).unwrap().unwrap();
            let other_after =
                crate::storage::get_position(&env, market_id, &other).unwrap().unwrap();

            // Fail-closed: neither position is touched on a validation error.
            assert_eq!(primary_after, primary_before);
            assert_eq!(other_after, other_before);
        });
    }

    #[test]
    fn test_merge_positions_rejects_unauthorized_caller() {
        let env = setup_env();
        let contract_id = env.register(crate::MarketContract, ());
        let owner = sample_user(&env, 1);
        let primary = sample_user(&env, 2);
        let other = sample_user(&env, 3);
        let intruder = sample_user(&env, 4);
        let market_id = 42;

        env.as_contract(&contract_id, || {
            crate::storage::set_version(&env);
            crate::storage::set_position(
                &env,
                market_id,
                &primary,
                &test_position(market_id, primary.clone(), 100, 30, 35, 200, false),
            )
            .unwrap();
            crate::storage::set_position(
                &env,
                market_id,
                &other,
                &test_position(market_id, other.clone(), 40, 20, 20, 60, false),
            )
            .unwrap();

            let primary_before =
                crate::storage::get_position(&env, market_id, &primary).unwrap().unwrap();
            let other_before =
                crate::storage::get_position(&env, market_id, &other).unwrap().unwrap();

            let result =
                merge_positions(&env, market_id, &owner, &primary, &other, &intruder, 5_000, 1);
            assert_eq!(result, Err(PositionError::Unauthorized));

            let primary_after =
                crate::storage::get_position(&env, market_id, &primary).unwrap().unwrap();
            let other_after =
                crate::storage::get_position(&env, market_id, &other).unwrap().unwrap();

            // Fail-closed: neither position is touched on an auth failure.
            assert_eq!(primary_after, primary_before);
            assert_eq!(other_after, other_before);
        });
    }

    #[test]
    fn test_merge_positions_rejects_duplicate_request_id() {
        let env = setup_env();
        let contract_id = env.register(crate::MarketContract, ());
        let owner = sample_user(&env, 1);
        let primary = sample_user(&env, 2);
        let other = sample_user(&env, 3);
        let market_id = 42;

        env.as_contract(&contract_id, || {
            crate::storage::set_version(&env);
            crate::storage::set_position(
                &env,
                market_id,
                &primary,
                &test_position(market_id, primary.clone(), 100, 30, 0, 200, false),
            )
            .unwrap();
            crate::storage::set_position(
                &env,
                market_id,
                &other,
                &test_position(market_id, other.clone(), 40, 20, 0, 60, false),
            )
            .unwrap();

            merge_positions(&env, market_id, &owner, &primary, &other, &owner, 5_000, 1)
                .expect("first merge should succeed");

            let result =
                merge_positions(&env, market_id, &owner, &primary, &other, &owner, 5_000, 1);
            assert_eq!(result, Err(PositionError::DuplicateRequest));
        });
    }

    #[test]
    fn test_merge_positions_rejects_invalid_market_price() {
        let env = setup_env();
        let contract_id = env.register(crate::MarketContract, ());
        let owner = sample_user(&env, 1);
        let primary = sample_user(&env, 2);
        let other = sample_user(&env, 3);
        let market_id = 42;

        env.as_contract(&contract_id, || {
            crate::storage::set_version(&env);
            crate::storage::set_position(
                &env,
                market_id,
                &from,
                &test_position(market_id, from.clone(), 100, 0, 60, 100, false),
            )
            .unwrap();

            transfer_position(&env, market_id, &from, &to, &from, 40, 0, 6_000, 1)
                .expect("transfer should succeed");

            let source_after = crate::storage::get_position(&env, market_id, &from)
                .unwrap()
                .unwrap();
            let dest_after = crate::storage::get_position(&env, market_id, &to)
                .unwrap()
                .unwrap();

            // Shares move out of the source and into the destination.
            assert_eq!(source_after.yes_shares, 60);
            assert_eq!(source_after.no_shares, 0);
            assert_eq!(dest_after.yes_shares, 40);
            assert_eq!(dest_after.no_shares, 0);

            // Locked collateral is recomputed on both sides at 60% price.
            assert_eq!(source_after.locked_collateral, 36);
            assert_eq!(dest_after.locked_collateral, 24);
        });
    }

    #[test]
    fn test_transfer_position_rejects_unauthorized_caller() {
        let env = setup_env();
        let contract_id = env.register(crate::MarketContract, ());
        let from = sample_user(&env, 1);
        let to = sample_user(&env, 2);
        let stranger = sample_user(&env, 3);
        let market_id = 42;

        env.as_contract(&contract_id, || {
            crate::storage::set_version(&env);
            crate::storage::set_position(
                &env,
                market_id,
                &from,
                &test_position(market_id, from.clone(), 100, 0, 60, 100, false),
            )
            .unwrap();

            let result =
                transfer_position(&env, market_id, &from, &to, &stranger, 40, 0, 6_000, 1);
            assert_eq!(result, Err(PositionError::Unauthorized));
        });
    }

    #[test]
    fn test_transfer_position_rejects_duplicate_request_id() {
        let env = setup_env();
        let contract_id = env.register(crate::MarketContract, ());
        let from = sample_user(&env, 1);
        let to = sample_user(&env, 2);
        let market_id = 42;

        env.as_contract(&contract_id, || {
            crate::storage::set_version(&env);
            crate::storage::set_position(
                &env,
                market_id,
                &primary,
                &test_position(market_id, primary.clone(), 100, 30, 0, 200, false),
            )
            .unwrap();
            crate::storage::set_position(
                &env,
                market_id,
                &other,
                &test_position(market_id, other.clone(), 40, 20, 0, 60, false),
            )
            .unwrap();

            // Grant operator approval for `owner` -> `operator`.
            env.storage().persistent().set(
                &crate::storage::MoneyPathKey::Operator(owner.clone(), operator.clone()),
                &true,
            );

            merge_positions(&env, market_id, &owner, &primary, &other, &operator, 5_000, 1)
                .expect("approved operator should be allowed to merge");

            let primary_after =
                crate::storage::get_position(&env, market_id, &primary).unwrap().unwrap();
            let other_after =
                crate::storage::get_position(&env, market_id, &other).unwrap().unwrap();

            assert_eq!(primary_after.yes_shares, 140);
            assert_eq!(primary_after.no_shares, 50);
            assert_eq!(primary_after.total_deposited, 260);
            assert_eq!(primary_after.locked_collateral, 45);
            assert_eq!(other_after.yes_shares, 0);
            assert_eq!(other_after.no_shares, 0);
            assert_eq!(other_after.total_deposited, 0);
            assert_eq!(other_after.locked_collateral, 0);
        });
    }

    #[test]
    fn test_transfer_position_rejects_duplicate_request_id() {
        let env = setup_env();
        let contract_id = env.register(crate::MarketContract, ());
        let from = sample_user(&env, 1);
        let to = sample_user(&env, 2);
        let market_id = 42;

        env.as_contract(&contract_id, || {
            crate::storage::set_version(&env);
            crate::storage::set_position(
                &env,
                market_id,
                &from,
                &test_position(market_id, from.clone(), 100, 0, 60, 100, false),
            )
            .unwrap();

            transfer_position(&env, market_id, &from, &to, &from, 40, 0, 6_000, 1)
                .expect("first transfer should succeed");

            let result = transfer_position(&env, market_id, &from, &to, &from, 40, 0, 6_000, 1);
            assert_eq!(result, Err(PositionError::DuplicateRequest));
        });
    }

    #[test]
    fn test_transfer_position_fails_closed_on_settled_source() {
        let env = setup_env();
        let contract_id = env.register(crate::MarketContract, ());
        let from = sample_user(&env, 1);
        let to = sample_user(&env, 2);
        let market_id = 42;

        env.as_contract(&contract_id, || {
            crate::storage::set_version(&env);
            crate::storage::set_position(
                &env,
                market_id,
                &from,
                &test_position(market_id, from.clone(), 100, 0, 60, 100, true),
            )
            .unwrap();

            let result = transfer_position(&env, market_id, &from, &to, &from, 40, 0, 6_000, 1);
            assert_eq!(result, Err(PositionError::InvalidPositionState));

            // Fail-closed: neither position was written.
            let source_after = crate::storage::get_position(&env, market_id, &from)
                .unwrap()
                .unwrap();
            assert_eq!(source_after.yes_shares, 100);
            assert!(crate::storage::get_position(&env, market_id, &to)
                .unwrap()
                .is_none());
        });
    }
}

#[cfg(test)]
mod proptest_tests {
    use super::*;
    use crate::types::Position;
    use proptest::prelude::*;
    use soroban_sdk::{testutils::Address as TestAddress, Address, Env};

    // Upper bound chosen so that `net * 10_000` never overflows i128.
    // scale_by_bps does `amount.checked_mul(price_bps).unwrap()`, so any
    // `amount` up to this value is safe for all valid prices [0, 10_000].
    const MAX_SAFE_SHARES: i128 = i128::MAX / 10_001;

    fn make_position(env: &Env, yes_shares: i128, no_shares: i128) -> Position {
        Position {
            market_id: 0,
            user: <Address as TestAddress>::generate(env),
            yes_shares,
            no_shares,
            locked_collateral: 0,
            total_deposited: 0,
            is_settled: false,
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(1_000))]

        /// Locked collateral is always >= 0 for any valid inputs.
        #[test]
        fn prop_locked_collateral_never_negative(
            yes in 0i128..=MAX_SAFE_SHARES,
            no in 0i128..=MAX_SAFE_SHARES,
            price in 0i128..=10_000i128,
        ) {
            let locked = calculate_locked_collateral(yes, no, price);
            prop_assert!(
                locked >= 0,
                "locked={locked} yes={yes} no={no} price={price}"
            );
        }

        /// Adding shares to the dominant side cannot reduce the lock.
        /// Adding to the hedging side can reduce it, so monotonicity does
        /// not hold independently across both sides.
        #[test]
        fn prop_locked_collateral_monotonic_in_shares(
            yes in 0i128..=1_000_000i128,
            no in 0i128..=1_000_000i128,
            price in 0i128..=10_000i128,
            yes_delta in 0i128..=1_000_000i128,
            no_delta in 0i128..=1_000_000i128,
        ) {
            let base = calculate_locked_collateral(yes, no, price);

            let more_yes = calculate_locked_collateral(yes + yes_delta, no, price);
            prop_assert!(
                yes < no || more_yes >= base,
                "increasing yes_shares decreased locked collateral: base={base} more_yes={more_yes} yes={yes} no={no} price={price} yes_delta={yes_delta}"
            );

            let more_no = calculate_locked_collateral(yes, no + no_delta, price);
            prop_assert!(
                no < yes || more_no >= base,
                "increasing no_shares decreased locked collateral: base={base} more_no={more_no} yes={yes} no={no} price={price} no_delta={no_delta}"
            );
        }

        /// #1016: zero shares on both sides always locks zero collateral,
        /// regardless of market price (the lower bound of the monotonic range).
        #[test]
        fn prop_locked_collateral_zero_shares_is_zero(
            price in 0i128..=10_000i128,
        ) {
            prop_assert_eq!(calculate_locked_collateral(0, 0, price), 0);
        }

        /// Equal YES and NO shares always produce zero locked collateral,
        /// regardless of market price.
        #[test]
        fn prop_locked_collateral_hedged_is_zero(
            shares in 0i128..=MAX_SAFE_SHARES,
            price in 0i128..=10_000i128,
        ) {
            prop_assert_eq!(calculate_locked_collateral(shares, shares, price), 0);
        }

        /// Locked collateral never exceeds the absolute net position.
        /// Invariant: locked <= |yes - no|.
        #[test]
        fn prop_locked_lte_net_position(
            yes in 0i128..=MAX_SAFE_SHARES,
            no in 0i128..=MAX_SAFE_SHARES,
            price in 0i128..=10_000i128,
        ) {
            let locked = calculate_locked_collateral(yes, no, price);
            let net = (yes - no).abs();
            prop_assert!(
                locked <= net,
                "locked={locked} > net={net}  yes={yes} no={no} price={price}"
            );
        }

        /// At price = 5_000 (50 %), long-YES and long-NO of equal net magnitude
        /// lock the same amount of collateral (symmetry).
        #[test]
        fn prop_locked_symmetric_at_midpoint(
            net in 0i128..=MAX_SAFE_SHARES,
        ) {
            let yes_heavy = calculate_locked_collateral(net, 0, 5_000);
            let no_heavy  = calculate_locked_collateral(0, net, 5_000);
            prop_assert_eq!(yes_heavy, no_heavy);
        }

        /// At price = 0 a net-YES position locks nothing; a net-NO position
        /// locks its full magnitude (cost-to-close at 100 % price).
        #[test]
        fn prop_locked_at_zero_price(
            yes in 0i128..=MAX_SAFE_SHARES,
            no in 0i128..=MAX_SAFE_SHARES,
        ) {
            let locked = calculate_locked_collateral(yes, no, 0);
            if yes >= no {
                prop_assert_eq!(locked, 0, "net-YES at price=0 should lock 0");
            } else {
                prop_assert_eq!(
                    locked, no - yes,
                    "net-NO at price=0 should lock (no-yes)"
                );
            }
        }

        /// At price = 10_000 a net-NO position locks nothing; a net-YES
        /// position locks its full magnitude.
        #[test]
        fn prop_locked_at_full_price(
            yes in 0i128..=MAX_SAFE_SHARES,
            no in 0i128..=MAX_SAFE_SHARES,
        ) {
            let locked = calculate_locked_collateral(yes, no, 10_000);
            if no >= yes {
                prop_assert_eq!(locked, 0, "net-NO at price=10000 should lock 0");
            } else {
                prop_assert_eq!(
                    locked, yes - no,
                    "net-YES at price=10000 should lock (yes-no)"
                );
            }
        }

        /// validate_position_change returns Err iff the resulting share balance
        /// would drop below zero on either side.
        #[test]
        fn prop_validate_rejects_iff_shares_go_negative(
            yes_shares in 0i128..=1_000_000i128,
            no_shares in 0i128..=1_000_000i128,
            yes_delta in -1_000_000i128..=1_000_000i128,
            no_delta in -1_000_000i128..=1_000_000i128,
        ) {
            let env = Env::default();
            let pos = make_position(&env, yes_shares, no_shares);
            let result = validate_position_change(&pos, yes_delta, no_delta);
            let new_yes = yes_shares + yes_delta;
            let new_no  = no_shares  + no_delta;
            if new_yes < 0 || new_no < 0 {
                prop_assert_eq!(result, Err(PositionError::ShareBalanceBelowZero));
            } else {
                prop_assert!(result.is_ok());
            }
        }

        /// After a valid position change both share counts are non-negative.
        #[test]
        fn prop_valid_position_has_non_negative_shares(
            yes_shares in 0i128..=1_000_000i128,
            no_shares in 0i128..=1_000_000i128,
            yes_delta in -1_000_000i128..=1_000_000i128,
            no_delta in -1_000_000i128..=1_000_000i128,
        ) {
            let env = Env::default();
            let pos = make_position(&env, yes_shares, no_shares);
            if validate_position_change(&pos, yes_delta, no_delta).is_ok() {
                prop_assert!(yes_shares + yes_delta >= 0);
                prop_assert!(no_shares  + no_delta  >= 0);
            }
        }

        /// calculate_net_position is antisymmetric: swapping YES and NO negates it.
        #[test]
        fn prop_net_position_antisymmetric(
            yes in 0i128..=1_000_000_000i128,
            no in 0i128..=1_000_000_000i128,
        ) {
            let net         = calculate_net_position(yes, no);
            let net_swapped = calculate_net_position(no, yes);
            prop_assert_eq!(net, -net_swapped);
        }
    }
}
