/// Credential metadata tamper detection module
/// Issue #1605: Add Credential Metadata Tamper Detection

use soroban_sdk::{contracttype, Address, BytesN, Env, String, Vec};
use crate::errors::ContractError;
use crate::types::DataKey;

/// Represents versioned metadata with hash history
#[contracttype]
pub struct VersionedMetadata {
    pub credential_id: BytesN<32>,
    pub current_version: u32,
    pub metadata: String,
    pub hash: BytesN<32>,
    pub version_history: Vec<MetadataVersion>,
    pub last_modified_at: u64,
    pub last_modified_by: Address,
}

/// Represents a single metadata version in the history
#[contracttype]
pub struct MetadataVersion {
    pub version: u32,
    pub metadata: String,
    pub hash: BytesN<32>,
    pub timestamp: u64,
    pub modified_by: Address,
}

/// Represents a tamper alert event
#[contracttype]
pub struct TamperAlert {
    pub credential_id: BytesN<32>,
    pub detected_at: u64,
    pub expected_hash: BytesN<32>,
    pub actual_hash: BytesN<32>,
    pub detector: Address,
}

/// Represents forensic metadata history
#[contracttype]
pub struct ForensicHistory {
    pub credential_id: BytesN<32>,
    pub versions: Vec<MetadataVersion>,
    pub tampering_events: Vec<TamperAlert>,
    pub created_at: u64,
    pub last_checked_at: u64,
}

/// Create versioned metadata for a credential
pub fn create_versioned_metadata(
    env: &Env,
    credential_id: BytesN<32>,
    metadata: String,
    issuer: Address,
) -> Result<VersionedMetadata, ContractError> {
    let now = env.ledger().timestamp();
    let hash = compute_metadata_hash(env, &metadata);

    let initial_version = MetadataVersion {
        version: 1,
        metadata: metadata.clone(),
        hash: hash.clone(),
        timestamp: now,
        modified_by: issuer.clone(),
    };

    let mut history = Vec::new(env);
    history.push_back(initial_version);

    let versioned = VersionedMetadata {
        credential_id,
        current_version: 1,
        metadata,
        hash,
        version_history: history,
        last_modified_at: now,
        last_modified_by: issuer,
    };

    Ok(versioned)
}

/// Detect metadata tampering by comparing hash
pub fn detect_metadata_tampering(
    env: &Env,
    versioned: &VersionedMetadata,
) -> Result<bool, ContractError> {
    let current_hash = compute_metadata_hash(env, &versioned.metadata);

    if current_hash != versioned.hash {
        return Ok(true);  // Tampering detected
    }

    Ok(false)  // No tampering
}

/// Update metadata and track version
pub fn update_metadata(
    env: &Env,
    versioned: &mut VersionedMetadata,
    new_metadata: String,
    modifier: Address,
) -> Result<(), ContractError> {
    let now = env.ledger().timestamp();
    let new_hash = compute_metadata_hash(env, &new_metadata);

    // Create new version entry
    let new_version = MetadataVersion {
        version: versioned.current_version + 1,
        metadata: new_metadata.clone(),
        hash: new_hash.clone(),
        timestamp: now,
        modified_by: modifier.clone(),
    };

    versioned.version_history.push_back(new_version);
    versioned.current_version += 1;
    versioned.metadata = new_metadata;
    versioned.hash = new_hash;
    versioned.last_modified_at = now;
    versioned.last_modified_by = modifier;

    Ok(())
}

/// Record a tamper alert event
pub fn record_tamper_alert(
    env: &Env,
    credential_id: BytesN<32>,
    expected_hash: BytesN<32>,
    actual_hash: BytesN<32>,
    detector: Address,
) -> TamperAlert {
    let now = env.ledger().timestamp();

    TamperAlert {
        credential_id,
        detected_at: now,
        expected_hash,
        actual_hash,
        detector,
    }
}

/// Get forensic metadata history
pub fn get_forensic_history(
    env: &Env,
    versioned: &VersionedMetadata,
    tampering_events: Vec<TamperAlert>,
) -> ForensicHistory {
    let now = env.ledger().timestamp();

    ForensicHistory {
        credential_id: versioned.credential_id.clone(),
        versions: versioned.version_history.clone(),
        tampering_events,
        created_at: versioned.last_modified_at,
        last_checked_at: now,
    }
}

/// Verify metadata hash integrity
pub fn verify_metadata_integrity(
    env: &Env,
    versioned: &VersionedMetadata,
) -> Result<bool, ContractError> {
    let current_hash = compute_metadata_hash(env, &versioned.metadata);

    if current_hash == versioned.hash {
        Ok(true)
    } else {
        Err(ContractError::MetadataHashMismatch)
    }
}

/// Compute metadata hash for integrity checking
fn compute_metadata_hash(env: &Env, metadata: &String) -> BytesN<32> {
    env.crypto().sha256(&metadata.to_bytes()).to_bytes()
}

/// Get metadata version history page
pub fn get_version_history_page(
    env: &Env,
    versioned: &VersionedMetadata,
    start_version: u32,
    limit: u32,
) -> Result<Vec<MetadataVersion>, ContractError> {
    let mut result = Vec::new(env);

    for i in 0..versioned.version_history.len() {
        let version = versioned.version_history.get(i)
            .ok_or(ContractError::NotFound)?;

        if version.version >= start_version && version.version < start_version + limit {
            result.push_back(version);
        }
    }

    Ok(result)
}

// ── Issue #1799: Storage-backed tamper detection ─────────────────────────────

/// Loads the stored versioned metadata for `credential_id`.
pub fn load_versioned_metadata(
    env: &Env,
    credential_id: &BytesN<32>,
) -> Result<VersionedMetadata, ContractError> {
    env.storage()
        .persistent()
        .get(&DataKey::CredentialMetadata(credential_id.clone()))
        .ok_or(ContractError::CredentialNotFound)
}

fn save_versioned_metadata(env: &Env, versioned: &VersionedMetadata) {
    env.storage().persistent().set(
        &DataKey::CredentialMetadata(versioned.credential_id.clone()),
        versioned,
    );
}

/// Registers initial metadata for a credential. Fails if it already exists.
pub fn register_credential_metadata(
    env: &Env,
    credential_id: BytesN<32>,
    metadata: String,
    issuer: Address,
) -> Result<VersionedMetadata, ContractError> {
    let key = DataKey::CredentialMetadata(credential_id.clone());
    if env.storage().persistent().has(&key) {
        return Err(ContractError::CredentialAlreadyExists);
    }

    let versioned = create_versioned_metadata(env, credential_id, metadata, issuer)?;
    save_versioned_metadata(env, &versioned);
    Ok(versioned)
}

/// Replaces credential metadata and appends a new version.
///
/// Only the original issuer (the author of version 1) may update. If the stored
/// record has been tampered with, the update is refused so the mismatch is not
/// silently overwritten. Alerts are logged by [`detect_stored_tampering`], since
/// an error return would roll back any alert written here.
pub fn update_credential_metadata(
    env: &Env,
    credential_id: &BytesN<32>,
    new_metadata: String,
    modifier: Address,
) -> Result<VersionedMetadata, ContractError> {
    let mut versioned = load_versioned_metadata(env, credential_id)?;

    let original_issuer = versioned
        .version_history
        .get(0)
        .ok_or(ContractError::NotFound)?
        .modified_by;
    if original_issuer != modifier {
        return Err(ContractError::UnauthorizedSigner);
    }

    if detect_metadata_tampering(env, &versioned)? {
        return Err(ContractError::MetadataTamperDetected);
    }

    update_metadata(env, &mut versioned, new_metadata, modifier)?;
    save_versioned_metadata(env, &versioned);
    Ok(versioned)
}

/// Checks a stored credential's metadata for tampering.
///
/// Returns `true` if the stored metadata no longer matches its recorded hash.
/// Each detection is appended to the credential's alert log and an event is
/// published. `detector` is the address that triggered the check.
pub fn detect_stored_tampering(
    env: &Env,
    credential_id: &BytesN<32>,
    detector: Address,
) -> Result<bool, ContractError> {
    let versioned = load_versioned_metadata(env, credential_id)?;

    if detect_metadata_tampering(env, &versioned)? {
        record_alert(env, &versioned, detector)?;
        return Ok(true);
    }

    Ok(false)
}

fn record_alert(
    env: &Env,
    versioned: &VersionedMetadata,
    detector: Address,
) -> Result<(), ContractError> {
    let actual_hash = compute_metadata_hash(env, &versioned.metadata);
    let alert = record_tamper_alert(
        env,
        versioned.credential_id.clone(),
        versioned.hash.clone(),
        actual_hash,
        detector,
    );

    let key = DataKey::CredentialTamperAlerts(versioned.credential_id.clone());
    let mut alerts: Vec<TamperAlert> = env
        .storage()
        .persistent()
        .get(&key)
        .unwrap_or_else(|| Vec::new(env));
    let detected_at = alert.detected_at;
    alerts.push_back(alert);
    env.storage().persistent().set(&key, &alerts);

    env.events().publish(
        (soroban_sdk::symbol_short!("tamper"), versioned.credential_id.clone()),
        detected_at,
    );

    Ok(())
}

/// Returns the full forensic record for a credential: version history and alerts.
pub fn get_credential_forensic_history(
    env: &Env,
    credential_id: &BytesN<32>,
) -> Result<ForensicHistory, ContractError> {
    let versioned = load_versioned_metadata(env, credential_id)?;
    let alerts: Vec<TamperAlert> = env
        .storage()
        .persistent()
        .get(&DataKey::CredentialTamperAlerts(credential_id.clone()))
        .unwrap_or_else(|| Vec::new(env));

    Ok(get_forensic_history(env, &versioned, alerts))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::QuorumCreditContract;
    use soroban_sdk::testutils::{Address as _, Ledger};
    use soroban_sdk::Bytes;

    fn setup() -> (Env, Address) {
        let env = Env::default();
        let id = env.register(QuorumCreditContract, ());
        env.ledger().with_mut(|li| li.timestamp = 1_000);
        (env, id)
    }

    fn cred_id(env: &Env, n: u8) -> BytesN<32> {
        let mut raw = [0u8; 32];
        raw[0] = n;
        BytesN::from_array(env, &raw)
    }

    #[test]
    fn register_then_no_tampering() {
        let (env, id) = setup();
        let issuer = Address::generate(&env);
        let cid = cred_id(&env, 1);
        env.as_contract(&id, || {
            register_credential_metadata(&env, cid.clone(), String::from_str(&env, "v1"), issuer.clone())
                .unwrap();
            assert_eq!(detect_stored_tampering(&env, &cid, issuer).unwrap(), false);
            assert_eq!(get_credential_forensic_history(&env, &cid).unwrap().tampering_events.len(), 0);
        });
    }

    #[test]
    fn duplicate_registration_is_rejected() {
        let (env, id) = setup();
        let issuer = Address::generate(&env);
        let cid = cred_id(&env, 2);
        env.as_contract(&id, || {
            register_credential_metadata(&env, cid.clone(), String::from_str(&env, "a"), issuer.clone())
                .unwrap();
            assert_eq!(
                register_credential_metadata(&env, cid, String::from_str(&env, "b"), issuer)
                    .err().unwrap(),
                ContractError::CredentialAlreadyExists
            );
        });
    }

    #[test]
    fn only_original_issuer_can_update_and_versions_grow() {
        let (env, id) = setup();
        let issuer = Address::generate(&env);
        let other = Address::generate(&env);
        let cid = cred_id(&env, 3);
        env.as_contract(&id, || {
            register_credential_metadata(&env, cid.clone(), String::from_str(&env, "v1"), issuer.clone())
                .unwrap();
            assert_eq!(
                update_credential_metadata(&env, &cid, String::from_str(&env, "x"), other).err().unwrap(),
                ContractError::UnauthorizedSigner
            );
            let updated =
                update_credential_metadata(&env, &cid, String::from_str(&env, "v2"), issuer).unwrap();
            assert_eq!(updated.current_version, 2);
            assert_eq!(updated.version_history.len(), 2);
        });
    }

    #[test]
    fn out_of_band_edit_is_detected_and_logged() {
        let (env, id) = setup();
        let issuer = Address::generate(&env);
        let detector = Address::generate(&env);
        let cid = cred_id(&env, 4);
        env.as_contract(&id, || {
            register_credential_metadata(&env, cid.clone(), String::from_str(&env, "original"), issuer)
                .unwrap();

            // Simulate a write that bypasses update_credential_metadata: the
            // stored metadata changes but its recorded hash does not.
            let mut stored = load_versioned_metadata(&env, &cid).unwrap();
            stored.metadata = String::from_str(&env, "forged");
            save_versioned_metadata(&env, &stored);

            assert_eq!(detect_stored_tampering(&env, &cid, detector.clone()).unwrap(), true);

            let history = get_credential_forensic_history(&env, &cid).unwrap();
            assert_eq!(history.tampering_events.len(), 1);
            assert_eq!(history.tampering_events.get(0).unwrap().detector, detector);
        });
    }

    #[test]
    fn update_refused_when_record_is_tampered() {
        let (env, id) = setup();
        let issuer = Address::generate(&env);
        let cid = cred_id(&env, 5);
        env.as_contract(&id, || {
            register_credential_metadata(&env, cid.clone(), String::from_str(&env, "original"), issuer.clone())
                .unwrap();
            let mut stored = load_versioned_metadata(&env, &cid).unwrap();
            stored.metadata = String::from_str(&env, "forged");
            save_versioned_metadata(&env, &stored);

            assert_eq!(
                update_credential_metadata(&env, &cid, String::from_str(&env, "v2"), issuer).err().unwrap(),
                ContractError::MetadataTamperDetected
            );
        });
    }

    #[test]
    fn unknown_credential_is_not_found() {
        let (env, id) = setup();
        let cid = cred_id(&env, 9);
        env.as_contract(&id, || {
            assert_eq!(
                detect_stored_tampering(&env, &cid, Address::generate(&env)).err().unwrap(),
                ContractError::CredentialNotFound
            );
        });
    }

    #[test]
    fn hash_is_sha256_of_metadata() {
        let (env, id) = setup();
        env.as_contract(&id, || {
            let m = String::from_str(&env, "abc");
            let expected = env.crypto().sha256(&Bytes::from_slice(&env, b"abc")).to_bytes();
            assert_eq!(compute_metadata_hash(&env, &m), expected);
        });
    }
}
