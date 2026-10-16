//! Credential expiration grace period
//! Issue #1800: Implement Credential Expiration Grace Period
//!
//! A credential moves through three states:
//! - `Valid`   — before `expires_at`: full verification.
//! - `Grace`   — after `expires_at` but within the grace period for its type:
//!               partial verification only (`full_access = false`).
//! - `Expired` — past the grace period: verification fails.
//!
//! Grace periods are configured per credential type. Holders are notified via
//! events the first time they enter grace and once when the grace period is
//! about to end. Usage statistics are kept per credential.

use soroban_sdk::{contracttype, symbol_short, BytesN, Env, Symbol};

use crate::errors::ContractError;
use crate::types::DataKey;

/// Longest allowed grace period: 90 days.
pub const MAX_GRACE_PERIOD_SECS: u64 = 90 * 24 * 3600;
/// Send the "expiring" notice this long before grace ends: 1 day.
pub const EXPIRY_NOTICE_WINDOW_SECS: u64 = 24 * 3600;

/// Expiry data registered for a credential.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CredentialExpiry {
    pub credential_id: BytesN<32>,
    pub credential_type: Symbol,
    pub expires_at: u64,
}

/// Where a credential sits relative to its expiry and grace period.
#[contracttype]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CredentialStatus {
    Valid,
    Grace,
    Expired,
}

/// Result of verifying a credential that may be in its grace period.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PartialVerification {
    pub credential_id: BytesN<32>,
    pub status: CredentialStatus,
    /// `true` only when the credential is fully valid.
    pub full_access: bool,
    /// Timestamp at which the grace period ends (0 if the credential is not in grace).
    pub grace_ends_at: u64,
    /// `true` when the grace period is within the expiry notice window.
    pub expiring_soon: bool,
}

/// Per-credential grace period usage and notification state.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq, Default)]
pub struct GraceStats {
    /// Verifications performed while the credential was in grace.
    pub verifications_in_grace: u32,
    /// Timestamp of the most recent verification in grace (0 = never).
    pub last_grace_verification_at: u64,
    /// Whether the "grace started" notification has been emitted.
    pub start_notified: bool,
    /// Whether the "grace expiring" notification has been emitted.
    pub expiry_notified: bool,
}

/// Sets the grace period for a credential type. `0` disables grace for the type.
pub fn set_grace_period(
    env: &Env,
    credential_type: Symbol,
    grace_period_secs: u64,
) -> Result<(), ContractError> {
    if grace_period_secs > MAX_GRACE_PERIOD_SECS {
        return Err(ContractError::InvalidGracePeriod);
    }

    env.storage()
        .persistent()
        .set(&DataKey::CredentialGracePeriod(credential_type), &grace_period_secs);

    Ok(())
}

/// Returns the grace period for a credential type, defaulting to `0`.
pub fn get_grace_period(env: &Env, credential_type: &Symbol) -> u64 {
    env.storage()
        .persistent()
        .get(&DataKey::CredentialGracePeriod(credential_type.clone()))
        .unwrap_or(0)
}

/// Registers the expiry for a credential. Each credential can be registered once.
pub fn register_expiry(
    env: &Env,
    credential_id: BytesN<32>,
    credential_type: Symbol,
    expires_at: u64,
) -> Result<CredentialExpiry, ContractError> {
    let key = DataKey::CredentialExpiry(credential_id.clone());
    if env.storage().persistent().has(&key) {
        return Err(ContractError::CredentialAlreadyExists);
    }

    let expiry = CredentialExpiry {
        credential_id,
        credential_type,
        expires_at,
    };
    env.storage().persistent().set(&key, &expiry);

    Ok(expiry)
}

fn load_expiry(env: &Env, credential_id: &BytesN<32>) -> Result<CredentialExpiry, ContractError> {
    env.storage()
        .persistent()
        .get(&DataKey::CredentialExpiry(credential_id.clone()))
        .ok_or(ContractError::CredentialNotFound)
}

/// Returns the grace end timestamp for a credential.
fn grace_end(env: &Env, expiry: &CredentialExpiry) -> u64 {
    expiry
        .expires_at
        .saturating_add(get_grace_period(env, &expiry.credential_type))
}

/// Computes the current status of a credential.
pub fn get_status(env: &Env, credential_id: &BytesN<32>) -> Result<CredentialStatus, ContractError> {
    let expiry = load_expiry(env, credential_id)?;
    Ok(status_at(env, &expiry, env.ledger().timestamp()))
}

fn status_at(env: &Env, expiry: &CredentialExpiry, now: u64) -> CredentialStatus {
    if now < expiry.expires_at {
        CredentialStatus::Valid
    } else if now < grace_end(env, expiry) {
        CredentialStatus::Grace
    } else {
        CredentialStatus::Expired
    }
}

/// Verifies a credential, allowing partial access during the grace period.
///
/// Fails with [`ContractError::CredentialExpired`] once the grace period has ended.
/// Each verification made during grace updates the usage statistics and may emit
/// a notification.
pub fn verify_with_grace(
    env: &Env,
    credential_id: &BytesN<32>,
) -> Result<PartialVerification, ContractError> {
    let expiry = load_expiry(env, credential_id)?;
    let now = env.ledger().timestamp();

    match status_at(env, &expiry, now) {
        CredentialStatus::Valid => Ok(PartialVerification {
            credential_id: credential_id.clone(),
            status: CredentialStatus::Valid,
            full_access: true,
            grace_ends_at: 0,
            expiring_soon: false,
        }),
        CredentialStatus::Expired => Err(ContractError::CredentialExpired),
        CredentialStatus::Grace => {
            let ends_at = grace_end(env, &expiry);
            let expiring_soon = now.saturating_add(EXPIRY_NOTICE_WINDOW_SECS) >= ends_at;

            let key = DataKey::CredentialGraceStats(credential_id.clone());
            let mut stats: GraceStats = env.storage().persistent().get(&key).unwrap_or_default();
            stats.verifications_in_grace += 1;
            stats.last_grace_verification_at = now;

            if !stats.start_notified {
                stats.start_notified = true;
                env.events().publish(
                    (symbol_short!("grc_start"), credential_id.clone()),
                    ends_at,
                );
            }
            if expiring_soon && !stats.expiry_notified {
                stats.expiry_notified = true;
                env.events().publish(
                    (symbol_short!("grc_warn"), credential_id.clone()),
                    ends_at,
                );
            }

            env.storage().persistent().set(&key, &stats);

            Ok(PartialVerification {
                credential_id: credential_id.clone(),
                status: CredentialStatus::Grace,
                full_access: false,
                grace_ends_at: ends_at,
                expiring_soon,
            })
        }
    }
}

/// Returns grace period usage statistics for a credential (zeroed if none).
pub fn get_stats(env: &Env, credential_id: &BytesN<32>) -> GraceStats {
    env.storage()
        .persistent()
        .get(&DataKey::CredentialGraceStats(credential_id.clone()))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::QuorumCreditContract;
    use soroban_sdk::testutils::{Address as _, Ledger};
    use soroban_sdk::Env;

    const DAY: u64 = 24 * 3600;

    fn setup() -> (Env, soroban_sdk::Address) {
        let env = Env::default();
        let id = env.register(QuorumCreditContract, ());
        env.ledger().with_mut(|li| li.timestamp = 10_000);
        (env, id)
    }

    fn cred_id(env: &Env, n: u8) -> BytesN<32> {
        let mut raw = [0u8; 32];
        raw[0] = n;
        BytesN::from_array(env, &raw)
    }

    fn set_time(env: &Env, t: u64) {
        env.ledger().with_mut(|li| li.timestamp = t);
    }

    #[test]
    fn rejects_grace_period_over_maximum() {
        let (env, id) = setup();
        env.as_contract(&id, || {
            let ty = Symbol::new(&env, "kyc");
            assert_eq!(
                set_grace_period(&env, ty.clone(), MAX_GRACE_PERIOD_SECS + 1),
                Err(ContractError::InvalidGracePeriod)
            );
            set_grace_period(&env, ty.clone(), 5 * DAY).unwrap();
            assert_eq!(get_grace_period(&env, &ty), 5 * DAY);
        });
    }

    #[test]
    fn status_moves_valid_grace_expired() {
        let (env, id) = setup();
        let cid = cred_id(&env, 1);
        env.as_contract(&id, || {
            let ty = Symbol::new(&env, "kyc");
            set_grace_period(&env, ty.clone(), 5 * DAY).unwrap();
            register_expiry(&env, cid.clone(), ty, 10_000 + 10 * DAY).unwrap();
        });

        set_time(&env, 10_000 + 9 * DAY);
        env.as_contract(&id, || assert_eq!(get_status(&env, &cid), Ok(CredentialStatus::Valid)));

        set_time(&env, 10_000 + 12 * DAY);
        env.as_contract(&id, || assert_eq!(get_status(&env, &cid), Ok(CredentialStatus::Grace)));

        set_time(&env, 10_000 + 15 * DAY);
        env.as_contract(&id, || assert_eq!(get_status(&env, &cid), Ok(CredentialStatus::Expired)));
    }

    #[test]
    fn grace_gives_partial_verification_and_tracks_usage() {
        let (env, id) = setup();
        let cid = cred_id(&env, 2);
        env.as_contract(&id, || {
            let ty = Symbol::new(&env, "kyc");
            set_grace_period(&env, ty.clone(), 5 * DAY).unwrap();
            register_expiry(&env, cid.clone(), ty, 10_000 + 10 * DAY).unwrap();
        });

        set_time(&env, 10_000 + 11 * DAY);
        env.as_contract(&id, || {
            let v = verify_with_grace(&env, &cid).unwrap();
            assert_eq!(v.status, CredentialStatus::Grace);
            assert!(!v.full_access);
            assert_eq!(v.grace_ends_at, 10_000 + 15 * DAY);
            assert!(!v.expiring_soon);

            verify_with_grace(&env, &cid).unwrap();
            let stats = get_stats(&env, &cid);
            assert_eq!(stats.verifications_in_grace, 2);
            assert!(stats.start_notified);
            assert!(!stats.expiry_notified);
        });
    }

    #[test]
    fn expiring_soon_flag_and_one_time_notice() {
        let (env, id) = setup();
        let cid = cred_id(&env, 3);
        env.as_contract(&id, || {
            let ty = Symbol::new(&env, "kyc");
            set_grace_period(&env, ty.clone(), 5 * DAY).unwrap();
            register_expiry(&env, cid.clone(), ty, 10_000 + 10 * DAY).unwrap();
        });

        // 1 day before grace ends.
        set_time(&env, 10_000 + 14 * DAY + 1);
        env.as_contract(&id, || {
            let v = verify_with_grace(&env, &cid).unwrap();
            assert!(v.expiring_soon);
            assert!(get_stats(&env, &cid).expiry_notified);
            verify_with_grace(&env, &cid).unwrap();
            assert_eq!(get_stats(&env, &cid).verifications_in_grace, 2);
        });
    }

    #[test]
    fn valid_credential_is_full_access_and_untracked() {
        let (env, id) = setup();
        let cid = cred_id(&env, 4);
        env.as_contract(&id, || {
            let ty = Symbol::new(&env, "kyc");
            register_expiry(&env, cid.clone(), ty, 10_000 + 10 * DAY).unwrap();
            let v = verify_with_grace(&env, &cid).unwrap();
            assert!(v.full_access);
            assert_eq!(v.status, CredentialStatus::Valid);
            assert_eq!(get_stats(&env, &cid).verifications_in_grace, 0);
        });
    }

    #[test]
    fn expired_credential_fails_verification() {
        let (env, id) = setup();
        let cid = cred_id(&env, 5);
        env.as_contract(&id, || {
            let ty = Symbol::new(&env, "kyc");
            register_expiry(&env, cid.clone(), ty, 10_000 + DAY).unwrap();
        });
        set_time(&env, 10_000 + 2 * DAY);
        env.as_contract(&id, || {
            assert_eq!(
                verify_with_grace(&env, &cid).err().unwrap(),
                ContractError::CredentialExpired
            );
        });
    }

    #[test]
    fn duplicate_expiry_and_unknown_credential() {
        let (env, id) = setup();
        let cid = cred_id(&env, 6);
        env.as_contract(&id, || {
            let ty = Symbol::new(&env, "kyc");
            register_expiry(&env, cid.clone(), ty.clone(), 20_000).unwrap();
            assert_eq!(
                register_expiry(&env, cid.clone(), ty, 30_000).err().unwrap(),
                ContractError::CredentialAlreadyExists
            );
            assert_eq!(
                get_status(&env, &cred_id(&env, 99)),
                Err(ContractError::CredentialNotFound)
            );
        });
    }
}
