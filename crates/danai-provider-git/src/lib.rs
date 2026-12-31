//! Shared host-side Git provider integration primitives.
//!
//! This crate owns OAuth transactions and credential custody. Provider tokens
//! are never part of the provider-neutral domain contracts or browser state.

#![forbid(unsafe_code)]

pub mod credentials;
pub mod github;
pub mod gitlab;
mod http;
pub mod oauth;
pub mod write;

pub use credentials::{
    CredentialError, CredentialKey, CredentialPurpose, CredentialStore, InMemoryCredentialStore,
    OsCredentialStore, SecretString,
};
pub use github::GitHubProvider;
pub use gitlab::GitLabProvider;
pub use oauth::{
    OAuthAuthorizationRequest, OAuthCodeGrant, OAuthError, OAuthErrorKind, OAuthProviderConfig,
    OAuthTokenBundle, OAuthTokenClient, OAuthTokenMetadata, OAuthTransactionStore,
    disconnect_account,
};

pub use write::{
    GitRemoteWriter, branch_write_scope, change_request_write_scope, commit_write_scope,
};
