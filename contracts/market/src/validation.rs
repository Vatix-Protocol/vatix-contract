use crate::error::ContractError;
use crate::types::{EmergencyMode, MarketStatus};
use soroban_sdk::{Address, Env, String};

/// Minimum collateral deposit in stroops (1 USDC = 10_000_000 stroops).
pub const MIN_DEPOSIT_AMOUNT: i128 = 10_000_000;

/// Maximum allowed length (in bytes) for a market's title/question string
/// (Issue #498). Sanitizes market titles against unbounded input: an
/// unbounded title would let a creator inflate storage cost and event
/// payload size for every subsequent read of this market.
pub const MAX_MARKET_TITLE_LENGTH: u32 = 500;

/// Maximum allowed length (in bytes) for a market's `metadata_uri` (#914).
///
/// Metadata griefing mitigation: the URI is stored in persistent market
/// storage and re-emitted in `MarketCreated`, so every byte is paid for by
/// every subsequent reader/indexer. 512 bytes comfortably fits an `ipfs://`
/// CIDv1, an `ar://` tx id, or an https URL; anything longer is rejected.
pub const MAX_METADATA_URI_LENGTH: u32 = 512;

/// Validates that end_time is in the future and within reasonable bounds
fn validate_end_time(end_time: u64, current_time: u64) -> Result<(), ContractError> {
    if end_time <= current_time {
        return Err(ContractError::InvalidTimestamp);
    }

    const ONE_YEAR_SECONDS: u64 = 31_536_000;
    // Saturate instead of panicking on overflow near u64::MAX (#906).
    if end_time > current_time.saturating_add(ONE_YEAR_SECONDS) {
        return Err(ContractError::InvalidTimestamp);
    }

    Ok(())
}

/// Validates that the market question is non-empty and within the 499-character limit.
fn validate_question_format(question: &String) -> Result<(), ContractError> {
    if question.is_empty() {
        return Err(ContractError::InvalidQuestion);
    }
    if question.len() >= 500 {
        return Err(ContractError::InvalidQuestion);
    }
    Ok(())
}

/// Validates that `collateral_token` is a plausible Stellar Asset Contract
/// (SAC) address rather than a user account (#1099).
///
/// Soroban addresses come in two flavors: user accounts (Ed25519 keys,
/// "G…") and deployed contracts ("C…"), distinguished by
/// `Address::executable()` (mirrors [`validate_admin_address`] /
/// [`validate_fee_waiver_account`] above). A SAC is always a deployed
/// contract, so a user account can never be a legitimate collateral token;
/// rejecting it here closes the gap where `validate_market_creation` never
/// checked the collateral token at all, letting a non-SAC address (e.g. a
/// plain user account) be accepted at market creation.
///
/// # Errors
/// - [`ContractError::InvalidToken`] – `collateral_token` is a user account,
///   not a contract address.
pub fn validate_collateral_token(collateral_token: &Address) -> Result<(), ContractError> {
    if collateral_token.executable().is_none() {
        return Err(ContractError::InvalidToken);
    }
    Ok(())
}

/// Validates market creation parameters
pub fn validate_market_creation(
    question: &String,
    end_time: u64,
    current_time: u64,
    collateral_token: &Address,
) -> Result<(), ContractError> {
    validate_question_format(question)?;
    validate_end_time(end_time, current_time)?;
    validate_collateral_token(collateral_token)?;
    Ok(())
}

/// Validates metadata URI format if provided (metadata griefing guard, #914).
///
/// If metadata_uri is Some, it must:
/// - Be non-empty
/// - Be at most [`MAX_METADATA_URI_LENGTH`] bytes
/// - Contain only printable, non-whitespace ASCII (0x21..=0x7E), rejecting
///   control characters, whitespace and non-ASCII bytes that could be used
///   to spoof or corrupt the URI shown by frontends and indexers
///
/// If metadata_uri is None, validation passes (optional field).
///
/// # Arguments
/// * `metadata_uri` - The metadata URI to validate
///
/// # Returns
/// `Ok(())` if valid, `Err(ContractError::InvalidMetadataUri)` if invalid
///
/// # Example
/// ```ignore
/// let uri = Some(String::from_str(&env, "ipfs://QmXxx..."));
/// validation::validate_metadata_uri(&uri)?;
/// ```
pub fn validate_metadata_uri(metadata_uri: &Option<String>) -> Result<(), ContractError> {
    // Fixed-size scratch buffer used to stream the URI out of the host in
    // chunks. This is intentionally *not* sized from `MAX_METADATA_URI_LENGTH`:
    // that constant is a tunable application-level cap, while this buffer's
    // size is a stack budget. Decoupling them means raising the cap can
    // never silently grow the stack allocation here.
    const SCRATCH_LEN: usize = 64;

    if let Some(uri) = metadata_uri {
        let len = uri.len();
        if len == 0 || len > MAX_METADATA_URI_LENGTH {
            return Err(ContractError::InvalidMetadataUri);
        }
        let mut buf = [0u8; SCRATCH_LEN];
        let mut offset = 0usize;
        let len = len as usize;
        while offset < len {
            let chunk_len = core::cmp::min(SCRATCH_LEN, len - offset);
            let chunk = &mut buf[..chunk_len];
            uri.to_bytes().slice(offset as u32..(offset + chunk_len) as u32)
                .copy_into_slice(chunk);
            if !chunk.iter().all(u8::is_ascii_graphic) {
                return Err(ContractError::InvalidMetadataUri);
            }
            offset += chunk_len;
        }
    }
    Ok(())
}

/// Validates that amount is positive
fn validate_amount_positive(amount: i128) -> Result<(), ContractError> {
    if amount <= 0 {
        return Err(ContractError::InvalidQuantity);
    }
    Ok(())
}

/// Upper bound for any single amount (collateral or shares). Keeping amounts at
/// or below `i128::MAX / 2` guarantees that adding two validated amounts can
/// never overflow (#906).
pub const MAX_REASONABLE_AMOUNT: i128 = i128::MAX / 2;

/// Validates that amount does not exceed reasonable limits
fn validate_amount_reasonable(amount: i128) -> Result<(), ContractError> {
    if amount > MAX_REASONABLE_AMOUNT {
        return Err(ContractError::InvalidQuantity);
    }
    Ok(())
}

/// Validates collateral amount (used for withdrawals — no minimum enforced).
pub fn validate_collateral_amount(amount: i128) -> Result<(), ContractError> {
    validate_amount_positive(amount)?;
    validate_amount_reasonable(amount)?;
    Ok(())
}

/// Validates a deposit amount, enforcing the protocol minimum of MIN_DEPOSIT_AMOUNT.
pub fn validate_deposit_amount(amount: i128) -> Result<(), ContractError> {
    validate_collateral_amount(amount)?;
    if amount < MIN_DEPOSIT_AMOUNT {
        return Err(ContractError::BelowMinDeposit);
    }
    Ok(())
}

/// Validates that shares are non-negative
fn validate_shares_non_negative(yes_shares: i128, no_shares: i128) -> Result<(), ContractError> {
    if yes_shares < 0 || no_shares < 0 {
        return Err(ContractError::InvalidShareAmount);
    }
    Ok(())
}

/// Validates that at least one share amount is positive
fn validate_shares_not_empty(yes_shares: i128, no_shares: i128) -> Result<(), ContractError> {
    if yes_shares == 0 && no_shares == 0 {
        return Err(ContractError::InvalidShareAmount);
    }
    Ok(())
}

/// Validates that neither share amount exceeds `MAX_REASONABLE_AMOUNT`, so
/// downstream `yes + no` arithmetic cannot overflow (#906).
fn validate_shares_bounded(yes_shares: i128, no_shares: i128) -> Result<(), ContractError> {
    if yes_shares > MAX_REASONABLE_AMOUNT || no_shares > MAX_REASONABLE_AMOUNT {
        return Err(ContractError::InvalidShareAmount);
    }
    Ok(())
}

/// Validates share amounts: non-negative, not both zero, and bounded.
pub fn validate_shares(yes_shares: i128, no_shares: i128) -> Result<(), ContractError> {
    validate_shares_non_negative(yes_shares, no_shares)?;
    validate_shares_not_empty(yes_shares, no_shares)?;
    validate_shares_bounded(yes_shares, no_shares)?;
    Ok(())
}

/// Validates market price is within valid basis-point range (0–10_000)
pub fn validate_market_price(price: i128) -> Result<(), ContractError> {
    if !(0..=10_000).contains(&price) {
        return Err(ContractError::InvalidPrice);
    }
    Ok(())
}

/// Validates outcome value
pub fn validate_outcome(outcome: bool) -> Result<(), ContractError> {
    // Simple bool check (for consistency)
    // In Rust, bool is always valid, but we keep this for API consistency
    // and potential future validation logic
    let _ = outcome; // Acknowledge the parameter
    Ok(())
}

/// Validates that a market may be administratively canceled.
///
/// Cancellation is only permitted while a market is still open, i.e. before it
/// has been resolved by the oracle. This encodes the cancel policy in one place
/// so the contract entry point stays declarative.
///
/// # Arguments
/// * `status` - Current [`MarketStatus`] of the market being canceled
///
/// # Returns
/// `Ok(())` when the market is [`MarketStatus::Active`] and can be canceled.
///
/// # Errors
/// - [`ContractError::MarketAlreadyResolved`] – the market is already resolved
///   and its outcome is final, so it can no longer be canceled.
/// - [`ContractError::MarketNotActive`] – the market is already canceled; the
///   operation is a no-op and is rejected to surface the redundant call.
pub fn validate_cancelable(status: &MarketStatus) -> Result<(), ContractError> {
    match status {
        MarketStatus::Active => Ok(()),
        MarketStatus::Resolved => Err(ContractError::MarketAlreadyResolved),
        MarketStatus::Canceled => Err(ContractError::MarketNotActive),
    }
}

/// Validates that a market may be explicitly reopened by the admin.
///
/// Only a [`MarketStatus::Canceled`] market may be reopened. A resolved market
/// has a final outcome and can never go back to Active. Calling this on an
/// already-Active market is rejected as a redundant no-op to surface caller bugs.
///
/// This guard is the single enforcement point for the `Canceled → Active`
/// transition so that no other code path can accidentally reopen a market.
///
/// # Arguments
/// * `status` - Current [`MarketStatus`] of the market being reopened
///
/// # Returns
/// `Ok(())` when the market is [`MarketStatus::Canceled`] and can be reopened.
///
/// # Errors
/// - [`ContractError::MarketAlreadyResolved`] – a resolved market is terminal;
///   it can never return to Active status.
/// - [`ContractError::MarketNotActive`] – the market is already Active, so
///   the reopen is a no-op and is rejected to surface the redundant call
///   (reuses `MarketNotActive` meaning "wrong status for this operation").
pub fn validate_reopenable(status: &MarketStatus) -> Result<(), ContractError> {
    match status {
        MarketStatus::Canceled => Ok(()),
        MarketStatus::Resolved => Err(ContractError::MarketAlreadyResolved),
        MarketStatus::Active => Err(ContractError::MarketNotActive),
    }
}

/// Parse a decimal market_id string to u32 (e.g. "1", "42").
/// Returns InvalidQuantity if empty, non-digit, or overflow.
pub fn parse_market_id(market_id: &String) -> Result<u32, ContractError> {
    let len = market_id.len();
    if len == 0 || len > 10 {
        return Err(ContractError::InvalidQuantity);
    }
    let mut buf = [0u8; 10];
    let slice = &mut buf[..len as usize];
    market_id.copy_into_slice(slice);
    let mut n: u32 = 0;
    for b in slice.iter() {
        if *b < b'0' || *b > b'9' {
            return Err(ContractError::InvalidQuantity);
        }
        n = n
            .checked_mul(10)
            .and_then(|n| n.checked_add((*b - b'0') as u32))
            .ok_or(ContractError::InvalidQuantity)?;
    }
    Ok(n)
}

/// Validates that a configured withdrawal fee rate (in basis points).
///
/// The fee rate must lie within the inclusive 0–10_000 bps range (0%–100%).
///
/// # Errors
/// - `InvalidPrice`: `fee_rate_bps` is outside the 0–10_000 range.
pub fn validate_fee_rate_bps(fee_rate_bps: i128) -> Result<(), ContractError> {
    validate_market_price(fee_rate_bps)
}

/// Validates that outcome_count is exactly 2 (binary YES/NO market).
///
/// All Vatix markets are binary. This is enforced at creation and re-checked
/// on every write so the field cannot be silently mutated by callers.
///
/// # Errors
/// - [`ContractError::InvalidOutcomeCount`] – `outcome_count` is not 2.
pub fn validate_outcome_count(outcome_count: u32) -> Result<(), ContractError> {
    if outcome_count != 2 {
        return Err(ContractError::InvalidOutcomeCount);
    }
    Ok(())
}

/// Calculate fee with validation guard
///
/// # Arguments
/// * `amount` - Base amount to calculate fee on
/// * `fee_rate_bps` - Fee rate in basis points (0-10000)
///
/// # Returns
/// Fee amount in same units as input amount
///
/// # Errors
/// - `InvalidQuantity`: amount <= 0
/// - `InvalidPrice`: fee_rate_bps outside 0-10000 range
/// - `ArithmeticOverflow`: calculation would overflow
pub fn calculate_fee(amount: i128, fee_rate_bps: i128) -> Result<i128, ContractError> {
    validate_amount_positive(amount)?;
    validate_market_price(fee_rate_bps)?;

    amount
        .checked_mul(fee_rate_bps)
        .and_then(|result| result.checked_div(10_000))
        .ok_or(ContractError::ArithmeticOverflow)
}

/// Guard: reject operations when the contract has not been initialized.
///
/// # Errors
/// - [`ContractError::Unauthorized`] – the contract has no admin set.
pub fn require_initialized(env: &Env) -> Result<(), ContractError> {
    if !crate::storage::has_admin(env) {
        return Err(ContractError::Unauthorized);
    }
    Ok(())
}

/// Guard: reject state-mutating operations when the contract is paused.
///
/// # Errors
/// - [`ContractError::ContractPaused`] – the contract is in emergency halt.
pub fn require_not_paused(env: &Env) -> Result<(), ContractError> {
    if crate::storage::is_paused(env) {
        return Err(ContractError::ContractPaused);
    }
    Ok(())
}

/// Guard: reject operations that are not permitted under the current emergency
/// mode (Issue #662).
///
/// `allowed_modes` specifies the set of modes under which the guarded operation
/// is permitted. If the current mode is not in this set, the call is rejected
/// with [`ContractError::EmergencyModeActive`].
///
/// # Example
/// ```ignore
/// // Allow only in Normal or TradingHalted (e.g. settle/withdraw)
/// require_emergency_mode_allows(env, &[EmergencyMode::Normal, EmergencyMode::TradingHalted])?;
/// ```
pub fn require_emergency_mode_allows(
    env: &Env,
    allowed_modes: &[EmergencyMode],
) -> Result<(), ContractError> {
    let current = crate::storage::get_emergency_mode(env);
    if !allowed_modes.contains(&current) {
        return Err(ContractError::EmergencyModeActive);
    }
    Ok(())
}

/// Validate that an admin address is a user account (not a contract address).
///
/// Soroban contracts can hold an `Address` that is either a user account
/// (Ed25519 key, "G…") or a deployed contract ("C…"). Allowing a contract
/// address as admin would allow privilege escalation and is therefore rejected.
///
/// # Errors
/// - [`ContractError::InvalidAdmin`] – the address is a contract address.
pub fn validate_admin_address(admin: &Address) -> Result<(), ContractError> {
    // `Address::executable()` returns `Some(_)` for contract addresses and
    // `None` for regular user accounts. We reject contract addresses as admin.
    if admin.executable().is_some() {
        return Err(ContractError::InvalidAdmin);
    }
    Ok(())
}

/// Validate that `account` is eligible for the admin-managed fee waiver list (#584).
///
/// Two misuse cases are rejected:
/// - `account` is a contract address (mirrors [`validate_admin_address`]) —
///   the waiver list is meant for real depositors, not contracts.
/// - `account` is the current `admin` — the admin already controls the fee
///   rate via [`crate::MarketContract::set_fee_rate`], so allowing self-waiver
///   would let it silently exempt itself from the fees it sets for everyone
///   else.
///
/// # Errors
/// - [`ContractError::InvalidFeeWaiverAccount`] – `account` is a contract
///   address or equals `admin`.
pub fn validate_fee_waiver_account(
    account: &Address,
    admin: &Address,
) -> Result<(), ContractError> {
    if account.executable().is_some() || account == admin {
        return Err(ContractError::InvalidFeeWaiverAccount);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use soroban_sdk::{testutils::Address as _, Address};

    #[test]
    fn test_valid_market_creation() {
        let env = soroban_sdk::Env::default();
        let question = String::from_str(&env, "Will it rain tomorrow?");
        let current_time = 1000;
        let end_time = current_time + 86400; // 1 day later
        let collateral_token = env.register(crate::MarketContract, ());

        assert!(
            validate_market_creation(&question, end_time, current_time, &collateral_token)
                .is_ok()
        );
    }

    #[test]
    fn test_empty_question_fails() {
        let env = soroban_sdk::Env::default();
        let question = String::from_str(&env, "");
        let current_time = 1000;
        let end_time = current_time + 86400;
        let collateral_token = env.register(crate::MarketContract, ());

        assert_eq!(
            validate_market_creation(&question, end_time, current_time, &collateral_token),
            Err(ContractError::InvalidQuestion)
        );
    }

    #[test]
    fn test_long_question_fails() {
        let env = soroban_sdk::Env::default();
        let long_str = "a".repeat(500);
        let question = String::from_str(&env, &long_str);
        let current_time = 1000;
        let end_time = current_time + 86400;
        let collateral_token = env.register(crate::MarketContract, ());

        assert_eq!(
            validate_market_creation(&question, end_time, current_time, &collateral_token),
            Err(ContractError::InvalidQuestion)
        );
    }

    #[test]
    fn test_past_end_time_fails() {
        let env = soroban_sdk::Env::default();
        let question = String::from_str(&env, "Valid question?");
        let current_time = 1000;
        let end_time = current_time - 1; // In the past
        let collateral_token = env.register(crate::MarketContract, ());

        assert_eq!(
            validate_market_creation(&question, end_time, current_time, &collateral_token),
            Err(ContractError::InvalidTimestamp)
        );
    }

    #[test]
    fn test_far_future_end_time_fails() {
        let env = soroban_sdk::Env::default();
        let question = String::from_str(&env, "Valid question?");
        let current_time = 1000;
        let end_time = current_time + 31_536_001; // More than 1 year
        let collateral_token = env.register(crate::MarketContract, ());

        assert_eq!(
            validate_market_creation(&question, end_time, current_time, &collateral_token),
            Err(ContractError::InvalidTimestamp)
        );
    }

    #[test]
    fn test_validate_collateral_token_contract_ok() {
        let env = soroban_sdk::Env::default();
        let collateral_token = env.register(crate::MarketContract, ());
        assert!(validate_collateral_token(&collateral_token).is_ok());
    }

    #[test]
    fn test_validate_collateral_token_user_account_fails() {
        let env = soroban_sdk::Env::default();
        let collateral_token = Address::generate(&env);
        assert_eq!(
            validate_collateral_token(&collateral_token),
            Err(ContractError::InvalidToken)
        );
    }

    #[test]
    fn test_validate_collateral_token_rejects_user_account() {
        let env = soroban_sdk::Env::default();
        let user_account = Address::generate(&env);
        assert!(user_account.executable().is_none());
        assert_eq!(
            validate_collateral_token(&user_account),
            Err(ContractError::InvalidToken)
        );
    }

    #[test]
    fn test_market_creation_rejects_non_sac_collateral_token() {
        let env = soroban_sdk::Env::default();
        let question = String::from_str(&env, "Valid question?");
        let current_time = 1000;
        let end_time = current_time + 86400;
        // A plain user account is not a valid SAC collateral token (#1099).
        let collateral_token = Address::generate(&env);

        assert_eq!(
            validate_market_creation(&question, end_time, current_time, &collateral_token),
            Err(ContractError::InvalidToken)
        );
    }

    #[test]
    fn test_valid_collateral_amount() {
        assert!(validate_collateral_amount(100).is_ok());
        assert!(validate_collateral_amount(1).is_ok());
    }

    #[test]
    fn test_zero_collateral_fails() {
        assert_eq!(
            validate_collateral_amount(0),
            Err(ContractError::InvalidQuantity)
        );
    }

    #[test]
    fn test_negative_collateral_fails() {
        assert_eq!(
            validate_collateral_amount(-1),
            Err(ContractError::InvalidQuantity)
        );
    }

    #[test]
    fn test_excessive_collateral_fails() {
        let excessive_amount = i128::MAX;
        assert_eq!(
            validate_collateral_amount(excessive_amount),
            Err(ContractError::InvalidQuantity)
        );
    }

    #[test]
    fn test_valid_shares() {
        assert!(validate_shares(100, 0).is_ok());
        assert!(validate_shares(0, 100).is_ok());
        assert!(validate_shares(50, 50).is_ok());
    }

    #[test]
    fn test_both_zero_shares_fails() {
        assert_eq!(
            validate_shares(0, 0),
            Err(ContractError::InvalidShareAmount)
        );
    }

    #[test]
    fn test_negative_shares_fail() {
        assert_eq!(
            validate_shares(-1, 100),
            Err(ContractError::InvalidShareAmount)
        );
        assert_eq!(
            validate_shares(100, -1),
            Err(ContractError::InvalidShareAmount)
        );
    }

    #[test]
    fn test_valid_outcome() {
        assert!(validate_outcome(true).is_ok());
        assert!(validate_outcome(false).is_ok());
    }

    #[test]
    fn test_parse_market_id_valid() {
        let env = soroban_sdk::Env::default();
        assert_eq!(parse_market_id(&String::from_str(&env, "1")).unwrap(), 1);
        assert_eq!(parse_market_id(&String::from_str(&env, "42")).unwrap(), 42);
        assert_eq!(
            parse_market_id(&String::from_str(&env, "999")).unwrap(),
            999
        );
    }

    #[test]
    fn test_parse_market_id_invalid() {
        let env = soroban_sdk::Env::default();
        assert_eq!(
            parse_market_id(&String::from_str(&env, "")),
            Err(ContractError::InvalidQuantity)
        );
        assert_eq!(
            parse_market_id(&String::from_str(&env, "abc")),
            Err(ContractError::InvalidQuantity)
        );
        assert_eq!(
            parse_market_id(&String::from_str(&env, "12a")),
            Err(ContractError::InvalidQuantity)
        );
    }

    #[test]
    fn test_validate_market_price_valid() {
        assert!(validate_market_price(0).is_ok());
        assert!(validate_market_price(5_000).is_ok());
        assert!(validate_market_price(10_000).is_ok());
    }

    #[test]
    fn test_validate_market_price_invalid() {
        assert_eq!(validate_market_price(-1), Err(ContractError::InvalidPrice));
        assert_eq!(
            validate_market_price(10_001),
            Err(ContractError::InvalidPrice)
        );
    }

    #[test]
    fn test_validate_market_price_range_boundaries() {
        assert_eq!(validate_market_price(-1), Err(ContractError::InvalidPrice));
        assert!(validate_market_price(0).is_ok());
        assert!(validate_market_price(10_000).is_ok());
        assert_eq!(
            validate_market_price(10_001),
            Err(ContractError::InvalidPrice)
        );
    }

    #[test]
    fn test_calculate_fee_valid() {
        assert_eq!(calculate_fee(1000, 100).unwrap(), 10); // 1% of 1000
        assert_eq!(calculate_fee(10000, 500).unwrap(), 500); // 5% of 10000
        assert_eq!(calculate_fee(100, 0).unwrap(), 0); // 0% fee
    }

    #[test]
    fn test_calculate_fee_invalid_amount() {
        assert_eq!(calculate_fee(0, 100), Err(ContractError::InvalidQuantity));
        assert_eq!(
            calculate_fee(-100, 100),
            Err(ContractError::InvalidQuantity)
        );
    }

    #[test]
    fn test_calculate_fee_invalid_rate() {
        assert_eq!(calculate_fee(1000, -1), Err(ContractError::InvalidPrice));
        assert_eq!(calculate_fee(1000, 10001), Err(ContractError::InvalidPrice));
    }

    #[test]
    fn test_calculate_fee_overflow() {
        assert_eq!(
            calculate_fee(i128::MAX, 10000),
            Err(ContractError::ArithmeticOverflow)
        );
    }

    #[test]
    fn test_shares_overflow_bound_rejected() {
        assert!(validate_shares(MAX_REASONABLE_AMOUNT, MAX_REASONABLE_AMOUNT).is_ok());
        assert_eq!(
            validate_shares(i128::MAX, 0),
            Err(ContractError::InvalidShareAmount)
        );
        assert_eq!(
            validate_shares(0, MAX_REASONABLE_AMOUNT + 1),
            Err(ContractError::InvalidShareAmount)
        );
    }

    #[test]
    fn test_collateral_amount_boundaries() {
        assert!(validate_collateral_amount(MAX_REASONABLE_AMOUNT).is_ok());
        assert_eq!(
            validate_collateral_amount(MAX_REASONABLE_AMOUNT + 1),
            Err(ContractError::InvalidQuantity)
        );
        assert_eq!(
            validate_deposit_amount(0),
            Err(ContractError::InvalidQuantity)
        );
    }

    #[test]
    fn test_end_time_exactly_at_one_year_boundary_passes() {
        let current_time = 1000;
        // end_time == current_time + ONE_YEAR_SECONDS exactly: the check is
        // `end_time > current_time + ONE_YEAR_SECONDS`, so the boundary value
        // itself is still accepted (inclusive upper bound).
        let end_time = current_time + 31_536_000;

        let env = Env::default();
        let token = env.register_stellar_asset_contract_v2(Address::generate(&env)).address();
        let question = String::from_str(&env, "Valid question?");
        assert!(validate_market_creation(&question, end_time, current_time, &token).is_ok());
    }

    #[test]
    fn test_end_time_one_second_past_one_year_boundary_fails() {
        let current_time = 1000;
        let end_time = current_time + 31_536_000 + 1;

        let env = Env::default();
        let token = env.register_stellar_asset_contract_v2(Address::generate(&env)).address();
        let question = String::from_str(&env, "Valid question?");
        assert_eq!(
            validate_market_creation(&question, end_time, current_time, &token),
            Err(ContractError::InvalidTimestamp)
        );
    }

    #[test]
    fn test_end_time_no_overflow_near_u64_max() {
        assert!(validate_end_time(u64::MAX, u64::MAX - 1).is_ok());
    }

    #[test]
    fn test_validate_cancelable_active_ok() {
        assert!(validate_cancelable(&MarketStatus::Active).is_ok());
    }

    #[test]
    fn test_validate_cancelable_resolved_fails() {
        assert_eq!(
            validate_cancelable(&MarketStatus::Resolved),
            Err(ContractError::MarketAlreadyResolved)
        );
    }

    #[test]
    fn test_validate_cancelable_already_canceled_fails() {
        assert_eq!(
            validate_cancelable(&MarketStatus::Canceled),
            Err(ContractError::MarketNotActive)
        );
    }

    #[test]
    fn test_validate_admin_address_account_ok() {
        let env = soroban_sdk::Env::default();
        // Generate a user account address (starts with 'G')
        let admin = Address::generate(&env);
        assert!(validate_admin_address(&admin).is_ok());
    }

    #[test]
    fn test_validate_admin_address_contract_fails() {
        let env = soroban_sdk::Env::default();
        // Register a contract to get a contract address (starts with 'C')
        let contract_id = env.register(crate::MarketContract, ());
        assert_eq!(
            validate_admin_address(&contract_id),
            Err(ContractError::InvalidAdmin)
        );
    }

    #[test]
    fn test_validate_fee_waiver_account_user_ok() {
        let env = soroban_sdk::Env::default();
        let admin = Address::generate(&env);
        let account = Address::generate(&env);
        assert!(validate_fee_waiver_account(&account, &admin).is_ok());
    }

    #[test]
    fn test_validate_fee_waiver_account_contract_fails() {
        let env = soroban_sdk::Env::default();
        let admin = Address::generate(&env);
        let contract_id = env.register(crate::MarketContract, ());
        assert_eq!(
            validate_fee_waiver_account(&contract_id, &admin),
            Err(ContractError::InvalidFeeWaiverAccount)
        );
    }

    #[test]
    fn test_validate_fee_waiver_account_self_waiver_fails() {
        let env = soroban_sdk::Env::default();
        let admin = Address::generate(&env);
        assert_eq!(
            validate_fee_waiver_account(&admin, &admin),
            Err(ContractError::InvalidFeeWaiverAccount)
        );
    }

    /// #1382: `validate_fee_waiver_account` must reject contract addresses and
    /// the current admin, and accept an ordinary user account.
    #[test]
    fn test_validate_fee_waiver_account_documented_behavior() {
        let env = soroban_sdk::Env::default();
        let admin = Address::generate(&env);
        let user = Address::generate(&env);
        let contract_id = env.register(crate::MarketContract, ());

        // Contract address is rejected.
        assert_eq!(
            validate_fee_waiver_account(&contract_id, &admin),
            Err(ContractError::InvalidFeeWaiverAccount)
        );
        // Current admin is rejected (self-waiver).
        assert_eq!(
            validate_fee_waiver_account(&admin, &admin),
            Err(ContractError::InvalidFeeWaiverAccount)
        );
        // A regular user account distinct from the admin is accepted.
        assert!(validate_fee_waiver_account(&user, &admin).is_ok());
    }

    #[test]
    fn test_require_initialized_when_has_admin() {
        let env = soroban_sdk::Env::default();
        let contract_id = env.register(crate::MarketContract, ());
        let admin = soroban_sdk::Address::generate(&env);
        env.as_contract(&contract_id, || {
            crate::storage::set_admin(&env, &admin);
            assert!(require_initialized(&env).is_ok());
        });
    }

    #[test]
    fn test_require_initialized_returns_not_initialized() {
        let env = soroban_sdk::Env::default();
        let contract_id = env.register(crate::MarketContract, ());
        env.as_contract(&contract_id, || {
            assert_eq!(
                require_initialized(&env),
                Err(ContractError::Unauthorized)
            );
        });
    }

    #[test]
    fn test_require_not_paused_returns_ok_when_not_paused() {
        let env = soroban_sdk::Env::default();
        let contract_id = env.register(crate::MarketContract, ());
        env.as_contract(&contract_id, || {
            assert!(require_not_paused(&env).is_ok());
        });
    }

    #[test]
    fn test_require_not_paused_returns_contract_paused_when_paused() {
        let env = soroban_sdk::Env::default();
        let contract_id = env.register(crate::MarketContract, ());
        env.as_contract(&contract_id, || {
            crate::storage::set_paused(&env, true);
            assert_eq!(require_not_paused(&env), Err(ContractError::ContractPaused));
        });
    }

    /// #1455: `require_emergency_mode_allows` permits the call only when the
    /// current emergency mode is in `allowed_modes`, and otherwise rejects it
    /// with `ContractError::EmergencyModeActive`.
    #[test]
    fn test_require_emergency_mode_allows_documented_behavior() {
        let env = soroban_sdk::Env::default();
        let contract_id = env.register(crate::MarketContract, ());
        // The documented example: allow only in Normal or TradingHalted.
        let settle_allowed = [EmergencyMode::Normal, EmergencyMode::TradingHalted];
        let all_modes = [
            EmergencyMode::Normal,
            EmergencyMode::TradingHalted,
            EmergencyMode::SettleOnly,
            EmergencyMode::GlobalFreeze,
        ];

        env.as_contract(&contract_id, || {
            // An unset mode is Normal, which the example allows.
            assert!(require_emergency_mode_allows(&env, &settle_allowed).is_ok());

            for mode in all_modes.iter() {
                crate::storage::set_emergency_mode(&env, mode);

                let expected = if settle_allowed.contains(mode) {
                    Ok(())
                } else {
                    Err(ContractError::EmergencyModeActive)
                };
                assert_eq!(
                    require_emergency_mode_allows(&env, &settle_allowed),
                    expected,
                    "mode {:?} with the Normal/TradingHalted allow-list",
                    mode
                );

                // A set holding only the current mode allows the call.
                assert!(
                    require_emergency_mode_allows(&env, core::slice::from_ref(mode)).is_ok(),
                    "mode {:?} must be allowed when it is the only allowed mode",
                    mode
                );

                // An empty set rejects the call in every mode.
                assert_eq!(
                    require_emergency_mode_allows(&env, &[]),
                    Err(ContractError::EmergencyModeActive),
                    "mode {:?} with an empty allow-list",
                    mode
                );
            }
        });
    }

    #[test]
    fn test_validate_metadata_uri_none_passes() {
        let uri: Option<String> = None;
        assert!(validate_metadata_uri(&uri).is_ok());
    }

    #[test]
    fn test_validate_metadata_uri_valid_passes() {
        let env = soroban_sdk::Env::default();
        let uri = Some(String::from_str(&env, "ipfs://QmXxx"));
        assert!(validate_metadata_uri(&uri).is_ok());
    }

    #[test]
    fn test_validate_metadata_uri_empty_fails() {
        let env = soroban_sdk::Env::default();
        let uri = Some(String::from_str(&env, ""));
        assert_eq!(
            validate_metadata_uri(&uri),
            Err(ContractError::InvalidMetadataUri)
        );
    }

    #[test]
    fn test_validate_metadata_uri_overlong_fails() {
        let env = soroban_sdk::Env::default();
        let long_str = "a".repeat(MAX_METADATA_URI_LENGTH as usize + 1);
        let uri = Some(String::from_str(&env, &long_str));
        assert_eq!(
            validate_metadata_uri(&uri),
            Err(ContractError::InvalidMetadataUri)
        );
    }

    #[test]
    fn test_validate_metadata_uri_exactly_max_length_passes() {
        let env = soroban_sdk::Env::default();
        let max_str = "a".repeat(MAX_METADATA_URI_LENGTH as usize);
        let uri = Some(String::from_str(&env, &max_str));
        assert!(validate_metadata_uri(&uri).is_ok());
    }

    #[test]
    fn test_validate_metadata_uri_rejects_whitespace_control_and_non_ascii() {
        let env = soroban_sdk::Env::default();
        for bad in [
            "ipfs://Qm Xxx",
            "ipfs://Qm\nXxx",
            "ipfs://Qm\u{0}Xxx",
            "ipfs://Qm\u{202E}Xxx",
        ] {
            let uri = Some(String::from_str(&env, bad));
            assert_eq!(
                validate_metadata_uri(&uri),
                Err(ContractError::InvalidMetadataUri)
            );
        }
    }

    /// #1451: `validate_collateral_amount` is the withdrawal check and enforces
    /// no minimum: any positive amount within `MAX_REASONABLE_AMOUNT` passes,
    /// even below `MIN_DEPOSIT_AMOUNT` (which only deposits enforce).
    /// Non-positive and oversized amounts fail with `InvalidQuantity`.
    #[test]
    fn test_validate_collateral_amount_documented_behavior() {
        // No minimum: tiny and sub-deposit-minimum amounts are accepted.
        assert!(validate_collateral_amount(1).is_ok());
        assert!(validate_collateral_amount(MIN_DEPOSIT_AMOUNT - 1).is_ok());
        // The same sub-minimum amount is rejected by the deposit check,
        // proving the minimum lives there and not in the collateral check.
        assert_eq!(
            validate_deposit_amount(MIN_DEPOSIT_AMOUNT - 1),
            Err(ContractError::BelowMinDeposit)
        );
        assert!(validate_collateral_amount(MAX_REASONABLE_AMOUNT).is_ok());

        // Failure paths.
        assert_eq!(
            validate_collateral_amount(0),
            Err(ContractError::InvalidQuantity)
        );
        assert_eq!(
            validate_collateral_amount(-1),
            Err(ContractError::InvalidQuantity)
        );
        assert_eq!(
            validate_collateral_amount(MAX_REASONABLE_AMOUNT + 1),
            Err(ContractError::InvalidQuantity)
        );
    }

    /// #1452: `validate_cancelable` permits cancellation only while the market
    /// is `Active`; a resolved market fails with `MarketAlreadyResolved` and an
    /// already-canceled market fails with `MarketNotActive`.
    #[test]
    fn test_validate_cancelable_documented_behavior() {
        assert_eq!(validate_cancelable(&MarketStatus::Active), Ok(()));
        assert_eq!(
            validate_cancelable(&MarketStatus::Resolved),
            Err(ContractError::MarketAlreadyResolved)
        );
        assert_eq!(
            validate_cancelable(&MarketStatus::Canceled),
            Err(ContractError::MarketNotActive)
        );
    }

    /// #1453: `validate_fee_rate_bps` accepts the inclusive 0–10_000 bps range
    /// (0%–100%) and rejects anything outside it with `InvalidPrice`.
    #[test]
    fn test_validate_fee_rate_bps_documented_behavior() {
        // Inclusive bounds and an interior value are accepted.
        assert_eq!(validate_fee_rate_bps(0), Ok(()));
        assert_eq!(validate_fee_rate_bps(5_000), Ok(()));
        assert_eq!(validate_fee_rate_bps(10_000), Ok(()));

        // Just outside either bound, and the extremes, are rejected.
        for bad in [-1, 10_001, i128::MIN, i128::MAX] {
            assert_eq!(validate_fee_rate_bps(bad), Err(ContractError::InvalidPrice));
        }
    }

    /// #1454: `require_initialized` rejects calls with `Unauthorized` while the
    /// contract has no admin set, and passes once an admin is stored.
    #[test]
    fn test_require_initialized_documented_behavior() {
        let env = soroban_sdk::Env::default();
        let contract_id = env.register(crate::MarketContract, ());
        let admin = Address::generate(&env);
        env.as_contract(&contract_id, || {
            // Failure path: no admin set yet.
            assert_eq!(require_initialized(&env), Err(ContractError::Unauthorized));

            // Once an admin is stored the guard passes.
            crate::storage::set_admin(&env, &admin);
            assert_eq!(require_initialized(&env), Ok(()));
        });
    }
}
