// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

pub type Result<T> = std::result::Result<T, ErrorCode>;

/// Fixed failure codes. Providers keep their diagnostics on the native side.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    UnknownAction,
    Argument,
    UnknownScheme,
    UrlCredentials,
    PathUnrepresentable,
    Forbidden,
    Unsupported,
    EdgeMissing,
    Stale,
    CursorExpired,
    Busy,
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
    TrustRequired,
    TrustChanged,
    TrustRevoked,
    TrustRefused,
    TrustInvalid,
    ChallengeExpired,
    OverwriteRequired,
    OverwriteRefused,
    Unavailable,
    Timeout,
    Disconnected,
    Protocol,
    ProtectionRequired,
    WorkerDied,
    Io,
    NoSpace,
    Integrity,
    SourceChanged,
    PublicationUncertain,
    SourceDeleteUncertain,
    RestartUnclean,
    Cancelled,
    NoResult,
    HistoryDegraded,
}

impl ErrorCode {
    /// Only this code proves that the exact name is absent.
    pub fn proves_absence(self) -> bool {
        self == Self::NotFound
    }
}
