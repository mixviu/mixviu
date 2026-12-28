// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

/// The native result excludes service-only codes.
///
/// ```compile_fail
/// use remote::{ProviderError, RenameOutcome, Result};
/// fn rename() -> Result<RenameOutcome> { Err(ProviderError::PublicationUncertain) }
/// ```
pub type Result<T> = std::result::Result<T, ProviderError>;

/// Native failures. Providers keep their diagnostics on the native side.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ProviderError {
    Argument,
    UnknownScheme,
    PathUnrepresentable,
    Unsupported,
    EdgeMissing,
    Conflict,
    NotFound,
    Exists,
    NotEmpty,
    Permission,
    AuthFailed,
    RemoteRefused,
    SecretUnavailable,
    SecretLocked,
    SecretMissing,
    TrustChanged,
    TrustRevoked,
    TrustInvalid,
    Unavailable,
    Timeout,
    Disconnected,
    Protocol,
    ProtectionRequired,
    Io,
    NoSpace,
    Integrity,
    SourceChanged,
    Cancelled,
}

impl ProviderError {
    /// Only this code proves that the exact name is absent.
    pub fn proves_absence(self) -> bool {
        self == Self::NotFound
    }
}

/// Fixed service codes. Provider failures retain their wire spelling.
/// All other variants are assigned by the service, which maps unknown
/// mutation outcomes according to whether a pane or queue sent the request.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    UnknownAction,
    UrlCredentials,
    Forbidden,
    Stale,
    CursorExpired,
    Busy,
    TrustRequired,
    TrustRefused,
    ChallengeExpired,
    OverwriteRequired,
    OverwriteRefused,
    WorkerDied,
    /// A pane rename, delete or mkdir may have happened. Refresh the folder
    /// and leave the next action to the caller.
    OutcomeUnknown,
    /// Wire code for publication that needs reconciliation.
    PublicationUncertain,
    /// Wire code for source deletion that needs reconciliation.
    SourceDeleteUncertain,
    RestartUnclean,
    NoResult,
    HistoryDegraded,
    #[serde(untagged)]
    Provider(ProviderError),
}

impl From<ProviderError> for ErrorCode {
    fn from(error: ProviderError) -> Self {
        Self::Provider(error)
    }
}
