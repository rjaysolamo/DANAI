//! Host-owned credential storage interfaces.
//!
//! The browser and domain layer never receive token values. Production hosts
//! should inject an operating-system credential-store implementation. The
//! in-memory implementation is intentionally volatile and useful for tests or
//! ephemeral local sessions only.

#![forbid(unsafe_code)]

use danai_core::git::{ProviderId, RemoteId};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::error::Error;
use std::fmt::{Debug, Display, Formatter};
use std::sync::Mutex;
use zeroize::Zeroizing;

/// Credential purposes are separate so revoking one token does not overwrite
/// another token belonging to the same provider account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CredentialPurpose {
    AccessToken,
    RefreshToken,
}

/// Non-secret reference to a credential owned by the native host.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CredentialKey {
    provider: ProviderId,
    account: RemoteId,
    purpose: CredentialPurpose,
}

impl CredentialKey {
    #[must_use]
    pub fn new(provider: ProviderId, account: RemoteId, purpose: CredentialPurpose) -> Self {
        Self {
            provider,
            account,
            purpose,
        }
    }

    #[must_use]
    pub fn provider(&self) -> &ProviderId {
        &self.provider
    }

    #[must_use]
    pub fn account(&self) -> &RemoteId {
        &self.account
    }

    #[must_use]
    pub const fn purpose(&self) -> CredentialPurpose {
        self.purpose
    }
}

/// A secret string that is zeroized when dropped and redacted from Debug output.
pub struct SecretString(Zeroizing<String>);

impl SecretString {
    pub const MAX_BYTES: usize = 8 * 1024;

    pub fn new(value: impl Into<String>) -> Result<Self, CredentialError> {
        let value = value.into();
        if value.is_empty() || value.len() > Self::MAX_BYTES || value.chars().any(char::is_control)
        {
            return Err(CredentialError::InvalidSecret);
        }
        Ok(Self(Zeroizing::new(value)))
    }

    #[must_use]
    pub fn expose_secret(&self) -> &str {
        self.0.as_str()
    }
}

impl Debug for SecretString {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("SecretString([REDACTED])")
    }
}

/// Errors returned by a host credential store. Messages never contain values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialError {
    InvalidSecret,
    StoreUnavailable,
    CredentialMissing,
}

impl Display for CredentialError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::InvalidSecret => "credential is empty, oversized, or contains control characters",
            Self::StoreUnavailable => "host credential store is unavailable",
            Self::CredentialMissing => "credential is not available",
        })
    }
}

impl Error for CredentialError {}

/// Host-side credential custody. Implementations must never log secret values.
pub trait CredentialStore: Send + Sync {
    fn store(&self, key: CredentialKey, value: SecretString) -> Result<(), CredentialError>;

    fn load(&self, key: &CredentialKey) -> Result<Option<SecretString>, CredentialError>;

    fn remove(&self, key: &CredentialKey) -> Result<bool, CredentialError>;

    /// Atomically replaces both token purposes for one account. A missing
    /// refresh token preserves an existing refresh credential.
    fn rotate(
        &self,
        access_key: CredentialKey,
        access_token: SecretString,
        refresh_key: CredentialKey,
        refresh_token: Option<SecretString>,
    ) -> Result<(), CredentialError> {
        self.store(access_key, access_token)?;
        if let Some(refresh_token) = refresh_token {
            self.store(refresh_key, refresh_token)?;
        }
        Ok(())
    }
}

/// Volatile credential store. No token is written to disk or serialized.
/// Use an OS keychain/secret-service adapter for credentials that must survive
/// a host restart.
#[derive(Default)]
pub struct InMemoryCredentialStore {
    values: Mutex<HashMap<CredentialKey, SecretString>>,
}

impl InMemoryCredentialStore {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Removes access and refresh token references for one account.
    pub fn disconnect(
        &self,
        provider: &ProviderId,
        account: &RemoteId,
    ) -> Result<(), CredentialError> {
        let mut values = self
            .values
            .lock()
            .map_err(|_| CredentialError::StoreUnavailable)?;
        values.retain(|key, _| key.provider() != provider || key.account() != account);
        Ok(())
    }

    #[must_use]
    pub fn account_count(&self) -> Result<usize, CredentialError> {
        let values = self
            .values
            .lock()
            .map_err(|_| CredentialError::StoreUnavailable)?;
        Ok(values
            .keys()
            .map(|key| (key.provider().clone(), key.account().clone()))
            .collect::<std::collections::HashSet<_>>()
            .len())
    }
}

impl CredentialStore for InMemoryCredentialStore {
    fn rotate(
        &self,
        access_key: CredentialKey,
        access_token: SecretString,
        refresh_key: CredentialKey,
        refresh_token: Option<SecretString>,
    ) -> Result<(), CredentialError> {
        if access_key.provider() != refresh_key.provider()
            || access_key.account() != refresh_key.account()
            || access_key.purpose() != CredentialPurpose::AccessToken
            || refresh_key.purpose() != CredentialPurpose::RefreshToken
        {
            return Err(CredentialError::CredentialMissing);
        }
        let mut values = self
            .values
            .lock()
            .map_err(|_| CredentialError::StoreUnavailable)?;
        values.insert(access_key, access_token);
        if let Some(refresh_token) = refresh_token {
            values.insert(refresh_key, refresh_token);
        }
        Ok(())
    }

    fn store(&self, key: CredentialKey, value: SecretString) -> Result<(), CredentialError> {
        let mut values = self
            .values
            .lock()
            .map_err(|_| CredentialError::StoreUnavailable)?;
        values.insert(key, value);
        Ok(())
    }

    fn load(&self, key: &CredentialKey) -> Result<Option<SecretString>, CredentialError> {
        let values = self
            .values
            .lock()
            .map_err(|_| CredentialError::StoreUnavailable)?;
        values
            .get(key)
            .map(|value| SecretString::new(value.expose_secret().to_owned()))
            .transpose()
    }

    fn remove(&self, key: &CredentialKey) -> Result<bool, CredentialError> {
        let mut values = self
            .values
            .lock()
            .map_err(|_| CredentialError::StoreUnavailable)?;
        Ok(values.remove(key).is_some())
    }
}

/// Persistent credential store backed by the operating system's secure vault.
///
/// Uses macOS Keychain, Windows Credential Manager, and the freedesktop.org
/// Secret Service (Linux). Both OAuth token purposes for an account are stored
/// as one vault item so refresh rotation replaces the bundle in one operation.
pub struct OsCredentialStore {
    operation_lock: Mutex<()>,
}

impl Default for OsCredentialStore {
    fn default() -> Self {
        Self {
            operation_lock: Mutex::new(()),
        }
    }
}

impl OsCredentialStore {
    const SERVICE: &'static str = "danai.git.oauth.v1";

    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn entry(key: &CredentialKey) -> Result<keyring_core::Entry, CredentialError> {
        Self::ensure_default_store()?;
        let username = format!("{}:{}", key.provider().as_str(), key.account().as_str());
        keyring_core::Entry::new(Self::SERVICE, &username)
            .map_err(|_| CredentialError::StoreUnavailable)
    }

    fn ensure_default_store() -> Result<(), CredentialError> {
        static INITIALIZED: Mutex<bool> = Mutex::new(false);
        let mut initialized = INITIALIZED
            .lock()
            .map_err(|_| CredentialError::StoreUnavailable)?;
        if *initialized {
            return Ok(());
        }

        #[cfg(target_os = "macos")]
        let store = apple_native_keyring_store::keychain::Store::new()
            .map_err(|_| CredentialError::StoreUnavailable)?;
        #[cfg(target_os = "windows")]
        let store = windows_native_keyring_store::Store::new()
            .map_err(|_| CredentialError::StoreUnavailable)?;
        #[cfg(target_os = "linux")]
        let store = zbus_secret_service_keyring_store::Store::new()
            .map_err(|_| CredentialError::StoreUnavailable)?;

        #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
        keyring_core::set_default_store(store);

        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        return Err(CredentialError::StoreUnavailable);

        *initialized = true;
        Ok(())
    }

    fn read_bundle(entry: &keyring_core::Entry) -> Result<StoredTokenBundle, CredentialError> {
        match entry.get_password() {
            Ok(serialized) => {
                let serialized = Zeroizing::new(serialized);
                serde_json::from_str(serialized.as_str())
                    .map_err(|_| CredentialError::StoreUnavailable)
            }
            Err(keyring_core::Error::NoEntry) => Ok(StoredTokenBundle::default()),
            Err(_) => Err(CredentialError::StoreUnavailable),
        }
    }

    fn write_bundle(
        entry: &keyring_core::Entry,
        bundle: &StoredTokenBundle,
    ) -> Result<(), CredentialError> {
        let serialized = Zeroizing::new(
            serde_json::to_string(bundle).map_err(|_| CredentialError::StoreUnavailable)?,
        );
        entry
            .set_password(serialized.as_str())
            .map_err(|_| CredentialError::StoreUnavailable)
    }

    fn validate_pair(
        access_key: &CredentialKey,
        refresh_key: &CredentialKey,
    ) -> Result<(), CredentialError> {
        if access_key.provider() != refresh_key.provider()
            || access_key.account() != refresh_key.account()
            || access_key.purpose() != CredentialPurpose::AccessToken
            || refresh_key.purpose() != CredentialPurpose::RefreshToken
        {
            return Err(CredentialError::CredentialMissing);
        }
        Ok(())
    }
}

#[derive(Default, Serialize, Deserialize)]
struct StoredTokenBundle {
    access_token: Option<Zeroizing<String>>,
    refresh_token: Option<Zeroizing<String>>,
}

impl CredentialStore for OsCredentialStore {
    fn store(&self, key: CredentialKey, value: SecretString) -> Result<(), CredentialError> {
        let _guard = self
            .operation_lock
            .lock()
            .map_err(|_| CredentialError::StoreUnavailable)?;
        let entry = Self::entry(&key)?;
        let mut bundle = Self::read_bundle(&entry)?;
        match key.purpose() {
            CredentialPurpose::AccessToken => bundle.access_token = Some(value.0),
            CredentialPurpose::RefreshToken => bundle.refresh_token = Some(value.0),
        }
        Self::write_bundle(&entry, &bundle)
    }

    fn load(&self, key: &CredentialKey) -> Result<Option<SecretString>, CredentialError> {
        let _guard = self
            .operation_lock
            .lock()
            .map_err(|_| CredentialError::StoreUnavailable)?;
        let entry = Self::entry(key)?;
        let bundle = Self::read_bundle(&entry)?;
        let value = match key.purpose() {
            CredentialPurpose::AccessToken => bundle.access_token.as_ref(),
            CredentialPurpose::RefreshToken => bundle.refresh_token.as_ref(),
        };
        value
            .map(|secret| SecretString::new(secret.as_str().to_owned()))
            .transpose()
    }

    fn remove(&self, key: &CredentialKey) -> Result<bool, CredentialError> {
        let _guard = self
            .operation_lock
            .lock()
            .map_err(|_| CredentialError::StoreUnavailable)?;
        let entry = Self::entry(key)?;
        let mut bundle = Self::read_bundle(&entry)?;
        let removed = match key.purpose() {
            CredentialPurpose::AccessToken => bundle.access_token.take().is_some(),
            CredentialPurpose::RefreshToken => bundle.refresh_token.take().is_some(),
        };
        if !removed {
            return Ok(false);
        }
        if bundle.access_token.is_none() && bundle.refresh_token.is_none() {
            match entry.delete_credential() {
                Ok(()) | Err(keyring_core::Error::NoEntry) => Ok(true),
                Err(_) => Err(CredentialError::StoreUnavailable),
            }
        } else {
            Self::write_bundle(&entry, &bundle)?;
            Ok(true)
        }
    }

    fn rotate(
        &self,
        access_key: CredentialKey,
        access_token: SecretString,
        refresh_key: CredentialKey,
        refresh_token: Option<SecretString>,
    ) -> Result<(), CredentialError> {
        Self::validate_pair(&access_key, &refresh_key)?;
        let _guard = self
            .operation_lock
            .lock()
            .map_err(|_| CredentialError::StoreUnavailable)?;
        let entry = Self::entry(&access_key)?;
        let mut bundle = Self::read_bundle(&entry)?;
        bundle.access_token = Some(access_token.0);
        if let Some(refresh_token) = refresh_token {
            bundle.refresh_token = Some(refresh_token.0);
        }
        Self::write_bundle(&entry, &bundle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys() -> (ProviderId, RemoteId, CredentialKey, CredentialKey) {
        let provider = ProviderId::new("github").expect("provider");
        let account = RemoteId::new("12345").expect("account");
        let access = CredentialKey::new(
            provider.clone(),
            account.clone(),
            CredentialPurpose::AccessToken,
        );
        let refresh = CredentialKey::new(
            provider.clone(),
            account.clone(),
            CredentialPurpose::RefreshToken,
        );
        (provider, account, access, refresh)
    }

    #[test]
    fn secrets_are_redacted_and_round_trip_only_through_store() {
        let store = InMemoryCredentialStore::new();
        let (_, _, access, _) = keys();
        let secret = SecretString::new("synthetic-access-token").expect("valid token");

        assert!(!format!("{secret:?}").contains("synthetic-access-token"));
        store.store(access.clone(), secret).expect("store");
        let loaded = store.load(&access).expect("load").expect("present");
        assert_eq!(loaded.expose_secret(), "synthetic-access-token");
        assert!(!format!("{loaded:?}").contains("synthetic-access-token"));
    }

    #[test]
    fn disconnect_removes_all_token_purposes_for_one_account() {
        let store = InMemoryCredentialStore::new();
        let (provider, account, access, refresh) = keys();
        store
            .store(
                access.clone(),
                SecretString::new("access-token").expect("valid secret"),
            )
            .expect("store access");
        store
            .store(
                refresh.clone(),
                SecretString::new("refresh-token").expect("valid secret"),
            )
            .expect("store refresh");

        store.disconnect(&provider, &account).expect("disconnect");

        assert!(store.load(&access).expect("load").is_none());
        assert!(store.load(&refresh).expect("load").is_none());
        assert_eq!(store.account_count().expect("count"), 0);
    }

    #[test]
    fn rotation_preserves_omitted_refresh_token_and_replaces_supplied_refresh_token() {
        let store = InMemoryCredentialStore::new();
        let (_, _, access, refresh) = keys();
        store
            .store(
                refresh.clone(),
                SecretString::new("old-refresh-token").expect("old refresh token"),
            )
            .expect("store old refresh token");

        store
            .rotate(
                access.clone(),
                SecretString::new("first-access-token").expect("first access token"),
                refresh.clone(),
                None,
            )
            .expect("rotate access only");
        assert_eq!(
            store
                .load(&refresh)
                .expect("load refresh")
                .expect("refresh retained")
                .expose_secret(),
            "old-refresh-token"
        );

        store
            .rotate(
                access.clone(),
                SecretString::new("second-access-token").expect("second access token"),
                refresh.clone(),
                Some(SecretString::new("new-refresh-token").expect("new refresh token")),
            )
            .expect("rotate both tokens");
        assert_eq!(
            store
                .load(&access)
                .expect("load access")
                .expect("access present")
                .expose_secret(),
            "second-access-token"
        );
        assert_eq!(
            store
                .load(&refresh)
                .expect("load refresh")
                .expect("refresh present")
                .expose_secret(),
            "new-refresh-token"
        );
    }

    #[test]
    fn os_token_bundle_round_trips_both_purposes_together() {
        let bundle = StoredTokenBundle {
            access_token: Some(Zeroizing::new("access-secret".to_owned())),
            refresh_token: Some(Zeroizing::new("refresh-secret".to_owned())),
        };
        let serialized = Zeroizing::new(serde_json::to_string(&bundle).expect("serialize bundle"));
        let restored: StoredTokenBundle =
            serde_json::from_str(serialized.as_str()).expect("deserialize bundle");

        assert_eq!(
            restored.access_token.as_deref().map(String::as_str),
            Some("access-secret")
        );
        assert_eq!(
            restored.refresh_token.as_deref().map(String::as_str),
            Some("refresh-secret")
        );
    }

    #[test]
    fn os_rotation_rejects_credentials_from_different_accounts() {
        let (provider, account, access, _) = keys();
        let other_account = RemoteId::new("67890").expect("other account");
        let other_refresh =
            CredentialKey::new(provider, other_account, CredentialPurpose::RefreshToken);

        assert_eq!(
            OsCredentialStore::validate_pair(&access, &other_refresh),
            Err(CredentialError::CredentialMissing)
        );
        assert_eq!(account.as_str(), "12345");
    }

    #[test]
    fn invalid_secrets_are_rejected_before_storage() {
        assert!(SecretString::new("").is_err());
        assert!(SecretString::new("bad\ntoken").is_err());
        assert!(SecretString::new("x".repeat(SecretString::MAX_BYTES + 1)).is_err());
    }
}
