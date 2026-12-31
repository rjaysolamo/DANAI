//! Shared host-side Git provider integration primitives.
//!
//! This crate owns OAuth transactions and credential custody. Provider tokens
//! are never part of the provider-neutral domain contracts or browser state.

#![forbid(unsafe_code)]

mod http;
pub mod credentials;
pub mod github;
pub mod gitlab;
pub mod oauth;

pub use github::GitHubProvider;
pub use gitlab::GitLabProvider;
pub use credentials::{
    CredentialError, CredentialKey, CredentialPurpose, CredentialStore,
    InMemoryCredentialStore, SecretString,
};
pub use oauth::{
    OAuthAuthorizationRequest, OAuthCodeGrant, OAuthError, OAuthErrorKind,
    OAuthProviderConfig, OAuthTokenBundle, OAuthTokenClient, OAuthTokenMetadata,
    OAuthTransactionStore, disconnect_account,
};
