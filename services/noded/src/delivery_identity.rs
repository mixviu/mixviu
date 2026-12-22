// SPDX-License-Identifier: MIT OR Apache-2.0
//! The origin account is a snapshot of the Unix peer at upgrade.

use std::collections::HashMap;
use std::ffi::CStr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bus::BusMessage;
use bus::native_session::{
    AssertedAccount, DELIVERY_IDENTITY_VERSION, INVALID_ACCOUNT, PRINCIPAL_VERSIONS_HEADER,
    valid_account_name,
};
use config::node::{AdmissionMode, NodedConfig};
use tokio::sync::{OnceCell, Semaphore};

pub(super) fn configured_mode(
    config: &NodedConfig,
    admission: AdmissionMode,
    frame_policy: AdmissionMode,
) -> anyhow::Result<AdmissionMode> {
    match config.extra.get("remote_policy") {
        None => Ok(AdmissionMode::Off),
        Some(value) => match value.as_str() {
            Some("off") => Ok(AdmissionMode::Off),
            Some("observe") => Ok(AdmissionMode::Observe),
            Some("enforce") => {
                anyhow::ensure!(
                    admission == AdmissionMode::Enforce && frame_policy == AdmissionMode::Enforce,
                    "noded.remote_policy enforce requires admission and frame_policy enforce"
                );
                Ok(AdmissionMode::Enforce)
            }
            _ => anyhow::bail!("noded.remote_policy must be off, observe or enforce"),
        },
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PrincipalVersions {
    pub v1: bool,
    pub v2: bool,
}

impl PrincipalVersions {
    pub fn negotiated(self) -> u8 {
        if self.v2 {
            DELIVERY_IDENTITY_VERSION
        } else {
            1
        }
    }
}

impl Default for PrincipalVersions {
    fn default() -> Self {
        Self {
            v1: true,
            v2: false,
        }
    }
}

/// An absent declaration preserves the existing registration default or the
/// version set already negotiated by a successful registration.
pub(super) fn declared_versions(
    message: &BusMessage,
) -> Result<Option<PrincipalVersions>, &'static str> {
    let mut fields = message
        .headers
        .iter()
        .filter(|(key, _)| key.eq_ignore_ascii_case(PRINCIPAL_VERSIONS_HEADER));
    let Some((key, value)) = fields.next() else {
        return Ok(None);
    };
    if key != PRINCIPAL_VERSIONS_HEADER || fields.next().is_some() || value.len() > 64 {
        return Err("invalid_principal_versions");
    }
    let versions: Vec<u8> =
        serde_json::from_str(value).map_err(|_| "invalid_principal_versions")?;
    if versions.is_empty() || versions.contains(&0) {
        return Err("invalid_principal_versions");
    }
    let supported = PrincipalVersions {
        v1: versions.contains(&1),
        v2: versions.contains(&DELIVERY_IDENTITY_VERSION),
    };
    if !supported.v1 && !supported.v2 {
        return Err("unsupported_principal_version");
    }
    Ok(Some(supported))
}

type CachedAccount = Arc<OnceCell<(Instant, AssertedAccount)>>;
const CACHE_LIMIT: usize = 256;
const CACHE_TTL: Duration = Duration::from_secs(60);

pub(super) struct AccountCache {
    entries: Mutex<HashMap<u32, CachedAccount>>,
    lookups: Arc<Semaphore>,
}

impl Default for AccountCache {
    fn default() -> Self {
        Self {
            entries: Mutex::default(),
            lookups: Arc::new(Semaphore::new(4)),
        }
    }
}

impl AccountCache {
    pub(super) async fn resolve(&self, uid: u32) -> AssertedAccount {
        self.resolve_with(uid, lookup_account).await
    }

    async fn resolve_with(
        &self,
        uid: u32,
        lookup: impl FnOnce(u32) -> Result<String, &'static str> + Send + 'static,
    ) -> AssertedAccount {
        let entry = {
            let mut entries = self.entries.lock().expect("account cache poisoned");
            entries.retain(|_, entry| {
                entry
                    .get()
                    .is_none_or(|(time, _)| time.elapsed() < CACHE_TTL)
            });
            if entries.len() < CACHE_LIMIT || entries.contains_key(&uid) {
                entries.entry(uid).or_default().clone()
            } else {
                Arc::default()
            }
        };
        let (_, account) = entry
            .get_or_init(|| async {
                let permit = self
                    .lookups
                    .clone()
                    .acquire_owned()
                    .await
                    .expect("lookup semaphore");
                let account = tokio::task::spawn_blocking(move || {
                    let _permit = permit;
                    match lookup(uid) {
                        Ok(name) => resolved_account(uid, &name),
                        Err(reason) => unresolved_account(uid, reason),
                    }
                })
                .await
                .unwrap_or_else(|_| unresolved_account(uid, "lookup task failed"));
                (Instant::now(), account)
            })
            .await;
        account.clone()
    }
}

fn resolved_account(uid: u32, name: &str) -> AssertedAccount {
    if !valid_account_name(name) {
        return unresolved_account(uid, "unsafe account name");
    }
    AssertedAccount {
        name: name.into(),
        uid,
        name_resolved: true,
    }
}

fn unresolved_account(uid: u32, reason: &'static str) -> AssertedAccount {
    tracing::warn!(uid, reason, "Using invalid-account for origin assertion");
    AssertedAccount {
        name: INVALID_ACCOUNT.into(),
        uid,
        name_resolved: false,
    }
}

fn lookup_account(uid: u32) -> Result<String, &'static str> {
    let mut size = 16 * 1024;
    loop {
        let mut buffer = vec![0u8; size];
        let mut record = std::mem::MaybeUninit::<libc::passwd>::uninit();
        let mut result = std::ptr::null_mut();
        // NSS writes the record and strings into storage owned by this call.
        let rc = unsafe {
            libc::getpwuid_r(
                uid,
                record.as_mut_ptr(),
                buffer.as_mut_ptr().cast(),
                size,
                &mut result,
            )
        };
        if rc == libc::ERANGE && size < 1024 * 1024 {
            size *= 2;
            continue;
        }
        if rc != 0 || result.is_null() {
            return Err("account lookup failed");
        }
        // A successful lookup with a non-null result initialises pw_name;
        // copy it before the backing buffer is dropped.
        return unsafe { CStr::from_ptr((*result).pw_name) }
            .to_str()
            .map(str::to_owned)
            .map_err(|_| "account name is not UTF-8");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_enforce_requires_both_enforced_prerequisites() {
        let mut config = NodedConfig::default();
        assert_eq!(
            configured_mode(&config, AdmissionMode::Off, AdmissionMode::Off).unwrap(),
            AdmissionMode::Off
        );
        config
            .extra
            .insert("remote_policy".into(), "enforce".into());
        for (admission, frame) in [
            (AdmissionMode::Observe, AdmissionMode::Enforce),
            (AdmissionMode::Enforce, AdmissionMode::Off),
        ] {
            assert!(configured_mode(&config, admission, frame).is_err());
        }
        assert_eq!(
            configured_mode(&config, AdmissionMode::Enforce, AdmissionMode::Enforce).unwrap(),
            AdmissionMode::Enforce
        );
    }

    #[test]
    fn unsafe_account_name_has_explicit_fallback() {
        for name in ["with.dot", "with space", "", "é", &"a".repeat(65)] {
            let account = resolved_account(42, name);
            assert_eq!(account.name, INVALID_ACCOUNT);
            assert_eq!(account.uid, 42);
            assert!(!account.name_resolved);
        }
        assert!(resolved_account(42, "test_user-1").name_resolved);
    }

    #[tokio::test]
    async fn stalled_nss_does_not_stall_runtime_or_other_cached_accounts() {
        let cache = AccountCache::default();
        assert_eq!(
            cache.resolve_with(42, |_| Ok("known".into())).await.name,
            "known"
        );
        let (entered, notice) = tokio::sync::oneshot::channel();
        let (release, unblock) = std::sync::mpsc::channel();
        let slow = cache.resolve_with(43, move |_| {
            entered.send(()).unwrap();
            unblock.recv_timeout(Duration::from_secs(2)).unwrap();
            Ok("slow".into())
        });
        let cached = async {
            notice.await.unwrap();
            let hit = cache
                .resolve_with(42, |_| panic!("cached UID looked up again"))
                .await;
            release.send(()).unwrap();
            assert_eq!(hit.name, "known");
        };
        let (resolved, ()) = tokio::join!(slow, cached);
        assert_eq!(resolved.name, "slow");
    }
}
