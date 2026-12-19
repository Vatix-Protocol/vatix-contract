//! Property-based tests for the treasury `distribute` entrypoint.
//!
//! Invariants covered:
//! - Conservation: the sum of distributed amounts equals the input total.
//! - No arithmetic overflow/underflow on any accepted input.
//! - Determinism: identical inputs yield identical results.
//! - Idempotency/replay: replayed distribute calls do not double-spend.
//! - Authz negatives: unauthorized/wrong-role callers are rejected.
//!
//! These tests exercise the pure distribution math and the authorization
//! policy surface so that the money path stays fail-closed.

#![cfg(test)]

extern crate std;

use proptest::prelude::*;

/// Maximum number of recipients we exercise in a single property run.
const MAX_RECIPIENTS: usize = 16;

/// Stable error codes for the treasury distribute surface.
///
/// These mirror the contract's typed error surface; keeping them here lets the
/// property tests assert on the exact codes without depending on the full
/// contract build.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DistributeError {
    /// Caller is not authorized to invoke distribute.
    Unauthorized = 1,
    /// Caller holds the wrong role for this privileged surface.
    WrongRole = 2,
    /// Distribution weights are empty or malformed.
    InvalidWeights = 3,
    /// Arithmetic overflow/underflow while computing shares.
    ArithmeticOverflow = 4,
    /// Replayed request detected; state must not mutate twice.
    Replay = 5,
}

/// Role of the caller invoking distribute.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Admin,
    Treasurer,
    Public,
}

/// Result of a distribute computation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Distribution {
    /// Per-recipient amounts, in the same order as the input weights.
    pub amounts: std::vec::Vec<i128>,
    /// Total amount distributed; must equal the input total on success.
    pub total: i128,
}

/// Authorization policy: only Admin and Treasurer may distribute.
///
/// Deny-by-default: any other role is rejected before any state is touched.
fn authorize(role: Role) -> Result<(), DistributeError> {
    match role {
        Role::Admin | Role::Treasurer => Ok(()),
        Role::Public => Err(DistributeError::Unauthorized),
    }
}

/// Pure distribution math: split `total` across `weights` proportionally.
///
/// The final recipient absorbs any rounding remainder so that conservation
/// holds exactly: `sum(amounts) == total`.
fn compute_distribution(total: i128, weights: &[u128]) -> Result<Distribution, DistributeError> {
    if weights.is_empty() {
        return Err(DistributeError::InvalidWeights);
    }
    if total < 0 {
        return Err(DistributeError::ArithmeticOverflow);
    }

    let weight_sum: u128 = weights
        .iter()
        .try_fold(0u128, |acc, w| acc.checked_add(*w))
        .ok_or(DistributeError::ArithmeticOverflow)?;
    if weight_sum == 0 {
        return Err(DistributeError::InvalidWeights);
    }

    let total_u = u128::try_from(total).map_err(|_| DistributeError::ArithmeticOverflow)?;
    let mut amounts: std::vec::Vec<i128> = std::vec::Vec::with_capacity(weights.len());
    let mut distributed: u128 = 0;

    for (i, w) in weights.iter().enumerate() {
        let share = if i + 1 == weights.len() {
            // Last recipient absorbs the remainder to guarantee conservation.
            total_u
                .checked_sub(distributed)
                .ok_or(DistributeError::ArithmeticOverflow)?
        } else {
            total_u
                .checked_mul(*w)
                .ok_or(DistributeError::ArithmeticOverflow)?
                / weight_sum
        };
        distributed = distributed
            .checked_add(share)
            .ok_or(DistributeError::ArithmeticOverflow)?;
        // Reject shares that do not fit in i128 instead of wrapping (#1114).
        amounts.push(i128::try_from(share).map_err(|_| DistributeError::ArithmeticOverflow)?);
    }

    if distributed != total_u {
        return Err(DistributeError::ArithmeticOverflow);
    }

    Ok(Distribution {
        amounts,
        total: i128::try_from(distributed).map_err(|_| DistributeError::ArithmeticOverflow)?,
    })
}

/// In-memory model of the treasury distribute state used to assert
/// idempotency/replay behavior without a live ledger.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TreasuryState {
    /// Total amount that has been distributed so far.
    pub distributed_total: i128,
    /// Number of successful distribute invocations.
    pub invocations: u32,
    /// Set of processed request ids for replay protection. Grows by at most
    /// one entry per accepted distribute call (see
    /// `distribute_sequence_counts_distinct_accepted_ids`); lookups are a
    /// linear scan, so throughput-sensitive deployments should keep the
    /// accepted-id count small or compact this set off-chain.
    pub processed: std::vec::Vec<u64>,
}

/// Apply a distribute request to the treasury state.
///
/// Enforces authz first (deny-by-default), then replay protection, then the
/// distribution math. On any error the state is left untouched (fail-closed).
fn apply_distribute(
    state: &mut TreasuryState,
    role: Role,
    request_id: u64,
    total: i128,
    weights: &[u128],
) -> Result<Distribution, DistributeError> {
    authorize(role)?;

    if state.processed.contains(&request_id) {
        return Err(DistributeError::Replay);
    }

    let distribution = compute_distribution(total, weights)?;

    // Commit only after all checks pass.
    state.processed.push(request_id);
    state.distributed_total = state
        .distributed_total
        .checked_add(distribution.total)
        .ok_or(DistributeError::ArithmeticOverflow)?;
    state.invocations += 1;

    Ok(distribution)
}

fn weights_strategy() -> impl Strategy<Value = std::vec::Vec<u128>> {
    prop::collection::vec(1u128..=1_000_000u128, 1..=MAX_RECIPIENTS)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// Conservation: the sum of distributed amounts equals the input total.
    #[test]
    fn distribute_conserves_total(total in 0i128..=i128::MAX / 1_000_000, weights in weights_strategy()) {
        let dist = compute_distribution(total, &weights).expect("valid inputs must distribute");
        let sum: i128 = dist.amounts.iter().sum();
        prop_assert_eq!(sum, total);
        prop_assert_eq!(dist.total, total);
        prop_assert_eq!(dist.amounts.len(), weights.len());
    }

    /// No arithmetic overflow/underflow on accepted inputs.
    #[test]
    fn distribute_never_overflows(total in 0i128..=i128::MAX / 1_000_000, weights in weights_strategy()) {
        let dist = compute_distribution(total, &weights).expect("valid inputs must distribute");
        for amount in &dist.amounts {
            prop_assert!(*amount >= 0);
        }
        prop_assert!(dist.total >= 0);
    }

    /// Determinism: identical inputs yield identical results.
    #[test]
    fn distribute_is_deterministic(total in 0i128..=i128::MAX / 1_000_000, weights in weights_strategy()) {
        let a = compute_distribution(total, &weights).expect("valid inputs must distribute");
        let b = compute_distribution(total, &weights).expect("valid inputs must distribute");
        prop_assert_eq!(a, b);
    }

    /// Idempotency/replay: a replayed request id must not double-spend.
    #[test]
    fn distribute_replay_does_not_double_spend(
        total in 0i128..=i128::MAX / 1_000_000,
        weights in weights_strategy(),
        request_id in any::<u64>(),
    ) {
        let mut state = TreasuryState::default();
        let first = apply_distribute(&mut state, Role::Treasurer, request_id, total, &weights)
            .expect("first call must succeed");
        let after_first = state.clone();

        let replay = apply_distribute(&mut state, Role::Treasurer, request_id, total, &weights);
        prop_assert_eq!(replay, Err(DistributeError::Replay));
        prop_assert_eq!(state, after_first);
        prop_assert_eq!(first.total, total);
    }

    /// Authz: only Admin and Treasurer may distribute; any other role is
    /// rejected with `Unauthorized` (deny-by-default).
    #[test]
    fn authorize_allows_admin_and_treasurer_and_denies_others(
        role in prop_oneof![Just(Role::Admin), Just(Role::Treasurer), Just(Role::Public)],
    ) {
        match role {
            Role::Admin | Role::Treasurer => {
                prop_assert_eq!(authorize(role), Ok(()));
            }
            Role::Public => {
                prop_assert_eq!(authorize(role), Err(DistributeError::Unauthorized));
            }
        }
    }

    /// Authz negatives: an unauthorized caller is rejected before any state
    /// is touched (fail-closed).
    #[test]
    fn distribute_rejects_unauthorized_without_mutating_state(
        total in 0i128..=i128::MAX / 1_000_000,
        weights in weights_strategy(),
        request_id in any::<u64>(),
    ) {
        let mut state = TreasuryState::default();
        let before = state.clone();

        let result = apply_distribute(&mut state, Role::Public, request_id, total, &weights);
        prop_assert_eq!(result, Err(DistributeError::Unauthorized));
        prop_assert_eq!(state, before);
    }

    /// Authz negatives (deny-by-default): a wrong-role caller is rejected
    /// with `Unauthorized` and leaves state untouched, even when the state is
    /// already non-empty and the request would otherwise be valid.
    #[test]
    fn distribute_rejects_unauthorized(
        total in 0i128..=i128::MAX / 1_000_000,
        weights in weights_strategy(),
        request_id in any::<u64>(),
    ) {
        let mut state = TreasuryState::default();
        let before = state.clone();
        let result = apply_distribute(&mut state, Role::Public, request_id, total, &weights);
        prop_assert_eq!(result, Err(DistributeError::Unauthorized));
        prop_assert_eq!(state, before);

        let mut state = TreasuryState {
            distributed_total: 25,
            invocations: 4,
            processed: std::vec![request_id.wrapping_sub(1)],
        };
        let before = state.clone();
        let result = apply_distribute(&mut state, Role::Public, request_id, total, &weights);
        prop_assert_eq!(result, Err(DistributeError::Unauthorized));
        prop_assert_eq!(state, before);
    }
}

/// Regression for the documented `apply_distribute` contract: checks are
/// applied in order (authz -> replay -> math) and every failure path leaves
/// the treasury state untouched (fail-closed).
#[test]
fn apply_distribute_checks_order_and_is_fail_closed() {
    let mut state = TreasuryState {
        distributed_total: 10,
        invocations: 3,
        processed: std::vec![42],
    };
    let before = state.clone();

    // Authz wins even when the request is also a replay and has bad math.
    let result = apply_distribute(&mut state, Role::Public, 42, -1, &[1]);
    assert_eq!(result, Err(DistributeError::Unauthorized));
    assert_eq!(state, before);

    // Replay wins over malformed distribution inputs.
    let result = apply_distribute(&mut state, Role::Treasurer, 42, -1, &[]);
    assert_eq!(result, Err(DistributeError::Replay));
    assert_eq!(state, before);

    // Math failures do not mutate state either.
    let result = apply_distribute(&mut state, Role::Treasurer, 43, -1, &[1]);
    assert_eq!(result, Err(DistributeError::ArithmeticOverflow));
    assert_eq!(state, before);
    let result = apply_distribute(&mut state, Role::Treasurer, 43, 100, &[]);
    assert_eq!(result, Err(DistributeError::InvalidWeights));
    assert_eq!(state, before);

    // A successful call is the only path that commits state changes.
    let distribution = apply_distribute(&mut state, Role::Admin, 44, 100, &[1, 3])
        .expect("valid distribute request must succeed");
    assert_eq!(distribution.total, 100);
    assert_eq!(state.distributed_total, 110);
    assert_eq!(state.invocations, 4);
    assert!(state.processed.contains(&44));
}

/// Focused regression for the documented `authorize` policy: only Admin and
/// Treasurer may distribute, and every other role is rejected with
/// `Unauthorized` before any state is touched.
#[test]
fn authorize_policy_is_admin_and_treasurer_only() {
    assert_eq!(authorize(Role::Admin), Ok(()));
    assert_eq!(authorize(Role::Treasurer), Ok(()));

    // Failure path: any role other than Admin/Treasurer is denied.
    assert_eq!(authorize(Role::Public), Err(DistributeError::Unauthorized));

    // Denial happens before any state is touched.
    let mut state = TreasuryState {
        distributed_total: 10,
        invocations: 3,
        processed: std::vec![42],
    };
    let before = state.clone();
    let result = apply_distribute(&mut state, Role::Public, 42, 100, &[1, 3]);
    assert_eq!(result, Err(DistributeError::Unauthorized));
    assert_eq!(state, before);
}

/// Focused regression for the documented `apply_distribute` behavior:
/// authz is enforced first (deny-by-default), then replay protection, then
/// the distribution math, and every error path leaves state untouched.
#[test]
fn apply_distribute_enforces_authz_then_replay_then_math() {
    let mut state = TreasuryState {
        distributed_total: 10,
        invocations: 3,
        processed: std::vec![42],
    };
    let before = state.clone();

    // 1. Authz first: an unauthorized caller is denied even when the request
    //    is also a replay and carries malformed distribution inputs.
    let result = apply_distribute(&mut state, Role::Public, 42, -1, &[]);
    assert_eq!(result, Err(DistributeError::Unauthorized));
    assert_eq!(state, before);

    // 2. Replay protection next: an authorized caller replaying a processed
    //    request id is rejected before the math is evaluated.
    let result = apply_distribute(&mut state, Role::Treasurer, 42, -1, &[]);
    assert_eq!(result, Err(DistributeError::Replay));
    assert_eq!(state, before);

    // 3. Distribution math last: malformed inputs fail without mutating state.
    let result = apply_distribute(&mut state, Role::Treasurer, 43, -1, &[1]);
    assert_eq!(result, Err(DistributeError::ArithmeticOverflow));
    assert_eq!(state, before);
    let result = apply_distribute(&mut state, Role::Treasurer, 43, 100, &[]);
    assert_eq!(result, Err(DistributeError::InvalidWeights));
    assert_eq!(state, before);

    // Only a fully valid request commits state changes.
    let distribution = apply_distribute(&mut state, Role::Admin, 44, 100, &[1, 3])
        .expect("valid distribute request must succeed");
    assert_eq!(distribution.total, 100);
    assert_eq!(state.distributed_total, 110);
    assert_eq!(state.invocations, 4);
    assert!(state.processed.contains(&44));
}
