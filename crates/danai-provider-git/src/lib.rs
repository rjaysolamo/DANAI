//! Shared host-side Git provider integration primitives.
//!
//! This crate owns OAuth transactions and credential custody. Provider tokens
//! are never part of the provider-neutral domain contracts or browser state.

#![forbid(unsafe_code)]

pub mod credentials;
pub mod oauth;

pub use credentials::{
    CredentialError, CredentialKey, CredentialPurpose, CredentialStore,
    InMemoryCredentialStore, SecretString,
};
pub use oauth::{
    OAuthAuthorizationRequest, OAuthCodeGrant, OAuthError, OAuthErrorKind,
    OAuthProviderConfig, OAuthTokenBundle, OAuthTokenClient, OAuthTokenMetadata,
    OAuthTransactionStore, disconnect_account,
};
