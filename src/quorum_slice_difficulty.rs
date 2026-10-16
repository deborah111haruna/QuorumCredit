//! Quorum slice difficulty scoring
//! Issue #1801: Implement Quorum Slice Difficulty Scoring
//!
//! A slice's difficulty is a 0–100 score where higher means harder to keep
//! reliable. It combines three signals:
//! - failure rate from recorded performance (up to 50 points),
//! - average consensus time, saturating at 60 seconds (up to 30 points),
//! - slice size: very small slices leave little room for failover (up to 20 points).
//!
//! Each score change is appended to a bounded history so difficulty trends can
//! be inspected. Slices can be ranked by difficulty for recommendations.

use soroban_sdk::{contracttype, Address, Env, Vec};

use crate::attestor_analytics::SlicePerformanceRecord;
use crate::errors::ContractError;
use crate::types::DataKey;

/// Highest possible difficulty score.
pub const MAX_DIFFICULTY: u32 = 100;
/// Consensus time at or above which the latency component is maxed out.
const LATENCY_CEILING_SECS: u32 = 60;
/// Maximum number of difficulty snapshots kept per slice.
const HISTORY_LIMIT: u32 = 50;

/// One recorded difficulty score for a slice.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DifficultySnapshot {
    pub slice_id: u64,
    pub score: u32,
    pub calculated_at: u64,
}

/// A slice that passed a difficulty filter, ranked easiest first.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SliceRecommendation {
    pub slice_id: u64,
    pub difficulty: u32,
}

/// Computes a difficulty score from already-summarised slice metrics.
///
/// * `failure_rate_bps` — failed consensus rounds in basis points (0–10000).
/// * `avg_consensus_secs` — mean consensus time in seconds.
/// * `member_count` — number of attestors in the slice.
pub fn compute_difficulty_score(
    failure_rate_bps: u32,
    avg_consensus_secs: u32,
    member_count: u32,
) -> u32 {
    let failure = failure_rate_bps.min(10_000) * 50 / 10_000;
    let latency = avg_consensus_secs.min(LATENCY_CEILING_SECS) * 30 / LATENCY_CEILING_SECS;
    let size = match member_count {
        0..=2 => 20,
        3..=4 => 10,
        _ => 0,
    };

    (failure + latency + size).min(MAX_DIFFICULTY)
}

/// Summarises performance history into `(failure_rate_bps, avg_consensus_secs)`.
/// An empty history contributes no penalty.
fn summarize(history: &Vec<SlicePerformanceRecord>) -> (u32, u32) {
    let count = history.len();
    if count == 0 {
        return (0, 0);
    }

    let mut failures: u64 = 0;
    let mut total_secs: u64 = 0;
    for record in history.iter() {
        if !record.consensus_success {
            failures += 1;
        }
        total_secs += record.consensus_time_secs as u64;
    }

    let count = count as u64;
    let failure_rate_bps = (failures * 10_000 / count) as u32;
    let avg_secs = (total_secs / count) as u32;
    (failure_rate_bps, avg_secs)
}

/// Computes the current difficulty of a slice without recording it.
///
/// Returns [`ContractError::QuorumSliceNotFound`] if the slice has no members.
pub fn compute_slice_difficulty(env: &Env, slice_id: u64) -> Result<u32, ContractError> {
    let members: Vec<Address> = env
        .storage()
        .persistent()
        .get(&DataKey::AttestorSliceMembers(slice_id))
        .ok_or(ContractError::QuorumSliceNotFound)?;
    if members.is_empty() {
        return Err(ContractError::QuorumSliceNotFound);
    }

    let history: Vec<SlicePerformanceRecord> = env
        .storage()
        .persistent()
        .get(&DataKey::SlicePerformanceHistory(slice_id))
        .unwrap_or_else(|| Vec::new(env));
    let (failure_rate_bps, avg_secs) = summarize(&history);

    Ok(compute_difficulty_score(failure_rate_bps, avg_secs, members.len()))
}

/// Computes a slice's difficulty and records it in the history if it changed.
pub fn calculate_slice_difficulty(env: &Env, slice_id: u64) -> Result<u32, ContractError> {
    let score = compute_slice_difficulty(env, slice_id)?;

    let key = DataKey::SliceDifficultyHistory(slice_id);
    let mut history: Vec<DifficultySnapshot> = env
        .storage()
        .persistent()
        .get(&key)
        .unwrap_or_else(|| Vec::new(env));

    let changed = match history.last() {
        Some(last) => last.score != score,
        None => true,
    };

    if changed {
        history.push_back(DifficultySnapshot {
            slice_id,
            score,
            calculated_at: env.ledger().timestamp(),
        });
        if history.len() > HISTORY_LIMIT {
            let start = history.len() - HISTORY_LIMIT;
            history = Vec::from_iter(env, history.iter().skip(start as usize));
        }
        env.storage().persistent().set(&key, &history);
    }

    Ok(score)
}

/// Returns the recorded difficulty history for a slice, oldest first.
pub fn get_difficulty_history(env: &Env, slice_id: u64) -> Vec<DifficultySnapshot> {
    env.storage()
        .persistent()
        .get(&DataKey::SliceDifficultyHistory(slice_id))
        .unwrap_or_else(|| Vec::new(env))
}

/// Ranks candidate slices by difficulty (easiest first), keeping only those
/// at or below `max_difficulty`. Slices with no members are skipped.
pub fn recommend_slices(
    env: &Env,
    candidate_slice_ids: &Vec<u64>,
    max_difficulty: u32,
) -> Vec<SliceRecommendation> {
    let mut ranked: Vec<SliceRecommendation> = Vec::new(env);

    for slice_id in candidate_slice_ids.iter() {
        let Ok(difficulty) = compute_slice_difficulty(env, slice_id) else {
            continue;
        };
        if difficulty > max_difficulty {
            continue;
        }

        let recommendation = SliceRecommendation { slice_id, difficulty };
        let mut position = ranked.len();
        for i in 0..ranked.len() {
            if ranked.get(i).map(|r| r.difficulty > difficulty).unwrap_or(false) {
                position = i;
                break;
            }
        }
        ranked.insert(position, recommendation);
    }

    ranked
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::QuorumCreditContract;
    use soroban_sdk::testutils::{Address as _, Ledger};
    use soroban_sdk::Env;

    fn setup() -> (Env, soroban_sdk::Address) {
        let env = Env::default();
        let id = env.register(QuorumCreditContract, ());
        env.ledger().with_mut(|li| li.timestamp = 500);
        (env, id)
    }

    fn set_members(env: &Env, slice_id: u64, n: u32) {
        let mut members: Vec<Address> = Vec::new(env);
        for _ in 0..n {
            members.push_back(Address::generate(env));
        }
        env.storage()
            .persistent()
            .set(&DataKey::AttestorSliceMembers(slice_id), &members);
    }

    fn push_perf(env: &Env, slice_id: u64, secs: u32, success: bool) {
        let key = DataKey::SlicePerformanceHistory(slice_id);
        let mut history: Vec<SlicePerformanceRecord> = env
            .storage()
            .persistent()
            .get(&key)
            .unwrap_or_else(|| Vec::new(env));
        history.push_back(SlicePerformanceRecord {
            slice_id,
            consensus_time_secs: secs,
            consensus_success: success,
            timestamp: 0,
        });
        env.storage().persistent().set(&key, &history);
    }

    #[test]
    fn score_components() {
        // Healthy, large slice scores zero.
        assert_eq!(compute_difficulty_score(0, 0, 7), 0);
        // Size penalties.
        assert_eq!(compute_difficulty_score(0, 0, 1), 20);
        assert_eq!(compute_difficulty_score(0, 0, 4), 10);
        // Failure rate: 100% failure contributes 50, half contributes 25.
        assert_eq!(compute_difficulty_score(10_000, 0, 7), 50);
        assert_eq!(compute_difficulty_score(5_000, 0, 7), 25);
        // Latency saturates at 60s for 30 points.
        assert_eq!(compute_difficulty_score(0, 60, 7), 30);
        assert_eq!(compute_difficulty_score(0, 600, 7), 30);
        // Worst case is capped at MAX_DIFFICULTY.
        assert_eq!(compute_difficulty_score(20_000, 999, 1), MAX_DIFFICULTY);
    }

    #[test]
    fn slice_without_members_is_not_found() {
        let (env, id) = setup();
        env.as_contract(&id, || {
            assert_eq!(
                calculate_slice_difficulty(&env, 42),
                Err(ContractError::QuorumSliceNotFound)
            );
        });
    }

    #[test]
    fn score_reflects_performance_history() {
        let (env, id) = setup();
        env.as_contract(&id, || {
            set_members(&env, 1, 7);
            // No history: only the size component (7 members -> 0).
            assert_eq!(compute_slice_difficulty(&env, 1).unwrap(), 0);

            push_perf(&env, 1, 30, true);
            push_perf(&env, 1, 30, false);
            // 50% failure -> 25, avg 30s -> 15.
            assert_eq!(compute_slice_difficulty(&env, 1).unwrap(), 40);
        });
    }

    #[test]
    fn calculate_records_only_changes() {
        let (env, id) = setup();
        env.as_contract(&id, || {
            set_members(&env, 2, 5);
            assert_eq!(calculate_slice_difficulty(&env, 2).unwrap(), 0);
            assert_eq!(calculate_slice_difficulty(&env, 2).unwrap(), 0);
            assert_eq!(get_difficulty_history(&env, 2).len(), 1);

            // One failed round: 100% failure rate -> 50 points.
            push_perf(&env, 2, 0, false);
            assert_eq!(calculate_slice_difficulty(&env, 2).unwrap(), 50);
            let history = get_difficulty_history(&env, 2);
            assert_eq!(history.len(), 2);
            assert_eq!(history.get(0).unwrap().score, 0);
            assert_eq!(history.get(1).unwrap().score, 50);
        });
    }

    #[test]
    fn recommendations_are_sorted_and_filtered() {
        let (env, id) = setup();
        env.as_contract(&id, || {
            set_members(&env, 10, 7); // score 0
            set_members(&env, 11, 2); // score 20
            set_members(&env, 12, 4); // score 10
            // slice 13 has no members and must be skipped.
            let mut candidates: Vec<u64> = Vec::new(&env);
            for s in [11u64, 13, 10, 12] {
                candidates.push_back(s);
            }

            let ranked = recommend_slices(&env, &candidates, 15);
            assert_eq!(ranked.len(), 2);
            assert_eq!(ranked.get(0).unwrap(), SliceRecommendation { slice_id: 10, difficulty: 0 });
            assert_eq!(ranked.get(1).unwrap(), SliceRecommendation { slice_id: 12, difficulty: 10 });
        });
    }
}
