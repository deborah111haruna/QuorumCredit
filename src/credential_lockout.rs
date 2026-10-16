//! Credential holder key lockout protection
//! Issue #1798: Implement Credential Holder Key Lockout Protection
//!
//! Tracks failed credential verifications per holder. After `max_failed_attempts`
//! consecutive failures the holder is locked for `lockout_duration_secs`. A
//! successful verification resets the failure counter. Admins can unlock a
//! holder early via [`unlock_holder`].

use soroban_sdk::{contracttype, Address, Env};

use crate::errors::ContractError;
use crate::types::DataKey;

/// Default number of consecutive failures before a holder is locked.
pub const DEFAULT_MAX_FAILED_ATTEMPTS: u32 = 5;
/// Default lockout duration: 1 hour.
pub const DEFAULT_LOCKOUT_DURATION_SECS: u64 = 3600;

/// Global lockout policy.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LockoutConfig {
    /// Consecutive failed verifications that trigger a lockout.
    pub max_failed_attempts: u32,
    /// How long a lockout lasts, in seconds.
    pub lockout_duration_secs: u64,
}

/// Per-holder failed-verification state.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LockoutRecord {
    pub holder: Address,
    /// Consecutive failures since the last success or lockout.
    pub failed_attempts: u32,
    /// Failures recorded over the holder's lifetime.
    pub total_failures: u32,
    /// Number of times this holder has been locked out.
    pub lockout_count: u32,
    /// Ledger timestamp until which the holder is locked (0 = not locked).
    pub locked_until: u64,
    /// Timestamp of the most recent failed verification.
    pub last_failed_at: u64,
}

/// Returns the active lockout config, or the defaults if none was set.
pub fn get_lockout_config(env: &Env) -> LockoutConfig {
    env.storage()
        .instance()
        .get(&DataKey::CredentialLockoutConfig)
        .unwrap_or(LockoutConfig {
            max_failed_attempts: DEFAULT_MAX_FAILED_ATTEMPTS,
            lockout_duration_secs: DEFAULT_LOCKOUT_DURATION_SECS,
        })
}

/// Stores a new lockout config. Both values must be positive.
pub fn set_lockout_config(
    env: &Env,
    max_failed_attempts: u32,
    lockout_duration_secs: u64,
) -> Result<LockoutConfig, ContractError> {
    if max_failed_attempts == 0 || lockout_duration_secs == 0 {
        return Err(ContractError::InvalidLockoutConfig);
    }

    let config = LockoutConfig {
        max_failed_attempts,
        lockout_duration_secs,
    };
    env.storage()
        .instance()
        .set(&DataKey::CredentialLockoutConfig, &config);

    Ok(config)
}

/// Returns the lockout record for `holder`, if any failures were ever recorded.
pub fn get_lockout_record(env: &Env, holder: &Address) -> Option<LockoutRecord> {
    env.storage()
        .persistent()
        .get(&DataKey::CredentialLockout(holder.clone()))
}

/// Returns `true` while `holder` is inside an active lockout window.
pub fn is_locked(env: &Env, holder: &Address) -> bool {
    get_lockout_record(env, holder)
        .map(|record| env.ledger().timestamp() < record.locked_until)
        .unwrap_or(false)
}

/// Fails with [`ContractError::CredentialLocked`] if `holder` is locked out.
pub fn check_not_locked(env: &Env, holder: &Address) -> Result<(), ContractError> {
    if is_locked(env, holder) {
        return Err(ContractError::CredentialLocked);
    }
    Ok(())
}

/// Records the outcome of a credential verification for `holder`.
///
/// Rejects the attempt with [`ContractError::CredentialLocked`] while the holder
/// is locked, so a locked key cannot be probed further. A failure increments the
/// counter and locks the holder once the threshold is reached. A success resets
/// the consecutive-failure counter.
pub fn record_verification_result(
    env: &Env,
    holder: &Address,
    success: bool,
) -> Result<LockoutRecord, ContractError> {
    check_not_locked(env, holder)?;

    let now = env.ledger().timestamp();
    let mut record = get_lockout_record(env, holder).unwrap_or(LockoutRecord {
        holder: holder.clone(),
        failed_attempts: 0,
        total_failures: 0,
        lockout_count: 0,
        locked_until: 0,
        last_failed_at: 0,
    });

    if success {
        record.failed_attempts = 0;
    } else {
        let config = get_lockout_config(env);
        record.failed_attempts += 1;
        record.total_failures += 1;
        record.last_failed_at = now;

        if record.failed_attempts >= config.max_failed_attempts {
            record.locked_until = now.saturating_add(config.lockout_duration_secs);
            record.lockout_count += 1;
            record.failed_attempts = 0;

            env.events().publish(
                (soroban_sdk::symbol_short!("cred_lock"), holder.clone()),
                record.locked_until,
            );
        }
    }

    env.storage()
        .persistent()
        .set(&DataKey::CredentialLockout(holder.clone()), &record);

    Ok(record)
}

/// Clears an active lockout and the failure counter for `holder`.
///
/// The caller must have already verified admin approval.
pub fn unlock_holder(env: &Env, holder: &Address) {
    if let Some(mut record) = get_lockout_record(env, holder) {
        record.locked_until = 0;
        record.failed_attempts = 0;
        env.storage()
            .persistent()
            .set(&DataKey::CredentialLockout(holder.clone()), &record);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::QuorumCreditContract;
    use soroban_sdk::testutils::{Address as _, Ledger};

    fn setup() -> (Env, Address) {
        let env = Env::default();
        let id = env.register(QuorumCreditContract, ());
        env.ledger().with_mut(|li| li.timestamp = 1_000);
        (env, id)
    }

    #[test]
    fn default_config_when_unset() {
        let (env, id) = setup();
        env.as_contract(&id, || {
            let cfg = get_lockout_config(&env);
            assert_eq!(cfg.max_failed_attempts, DEFAULT_MAX_FAILED_ATTEMPTS);
            assert_eq!(cfg.lockout_duration_secs, DEFAULT_LOCKOUT_DURATION_SECS);
        });
    }

    #[test]
    fn rejects_zero_config() {
        let (env, id) = setup();
        env.as_contract(&id, || {
            assert_eq!(set_lockout_config(&env, 0, 60), Err(ContractError::InvalidLockoutConfig));
            assert_eq!(set_lockout_config(&env, 3, 0), Err(ContractError::InvalidLockoutConfig));
        });
    }

    #[test]
    fn locks_after_threshold_failures() {
        let (env, id) = setup();
        let holder = Address::generate(&env);
        env.as_contract(&id, || {
            set_lockout_config(&env, 3, 600).unwrap();
            record_verification_result(&env, &holder, false).unwrap();
            record_verification_result(&env, &holder, false).unwrap();
            assert!(!is_locked(&env, &holder));

            let record = record_verification_result(&env, &holder, false).unwrap();
            assert_eq!(record.lockout_count, 1);
            assert_eq!(record.locked_until, 1_600);
            assert!(is_locked(&env, &holder));

            // Locked holders cannot verify, even with a correct key.
            assert_eq!(
                record_verification_result(&env, &holder, true),
                Err(ContractError::CredentialLocked)
            );
        });
    }

    #[test]
    fn success_resets_consecutive_failures() {
        let (env, id) = setup();
        let holder = Address::generate(&env);
        env.as_contract(&id, || {
            set_lockout_config(&env, 3, 600).unwrap();
            record_verification_result(&env, &holder, false).unwrap();
            record_verification_result(&env, &holder, false).unwrap();
            record_verification_result(&env, &holder, true).unwrap();
            record_verification_result(&env, &holder, false).unwrap();
            record_verification_result(&env, &holder, false).unwrap();
            assert!(!is_locked(&env, &holder));
            let record = get_lockout_record(&env, &holder).unwrap();
            assert_eq!(record.failed_attempts, 2);
            assert_eq!(record.total_failures, 4);
        });
    }

    #[test]
    fn lockout_expires_after_duration() {
        let (env, id) = setup();
        let holder = Address::generate(&env);
        env.as_contract(&id, || {
            set_lockout_config(&env, 1, 100).unwrap();
            record_verification_result(&env, &holder, false).unwrap();
            assert!(is_locked(&env, &holder));
        });
        env.ledger().with_mut(|li| li.timestamp = 1_100);
        env.as_contract(&id, || {
            assert!(!is_locked(&env, &holder));
            record_verification_result(&env, &holder, true).unwrap();
        });
    }

    #[test]
    fn admin_unlock_clears_lockout() {
        let (env, id) = setup();
        let holder = Address::generate(&env);
        env.as_contract(&id, || {
            set_lockout_config(&env, 1, 10_000).unwrap();
            // The failure that trips the threshold is recorded; the lock applies after it.
            record_verification_result(&env, &holder, false).unwrap();
            assert!(is_locked(&env, &holder));

            unlock_holder(&env, &holder);
            assert!(!is_locked(&env, &holder));
            record_verification_result(&env, &holder, true).unwrap();
        });
    }
}
