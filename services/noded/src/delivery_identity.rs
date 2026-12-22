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
            Some("observe") => {
                anyhow::ensure!(
                    admission == AdmissionMode::Enforce,
                    "noded.remote_policy observe requires admission enforce"
                );
                Ok(AdmissionMode::Observe)
            }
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

/// Off mode ignores the header. In active modes an absent declaration
/// preserves the registration default or the versions already negotiated.
pub(super) fn declared_versions(
    mode: AdmissionMode,
    message: &BusMessage,
) -> Result<Option<PrincipalVersions>, &'static str> {
    if mode == AdmissionMode::Off {
        return Ok(None);
    }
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

const CACHE_LIMIT: usize = 256;
const CACHE_TTL: Duration = Duration::from_secs(60);
const EMPTY_CACHE_TTL: Duration = Duration::from_secs(5);
const LOOKUP_LIMIT: usize = 4;
// Allow time for network-backed NSS while bounding the Unix upgrade wait.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(3);

struct CachedAccount {
    created: Instant,
    value: OnceCell<(Instant, AssertedAccount)>,
}

impl Default for CachedAccount {
    fn default() -> Self {
        Self {
            created: Instant::now(),
            value: OnceCell::new(),
        }
    }
}

pub(super) struct AccountCache {
    entries: Mutex<HashMap<u32, Arc<CachedAccount>>>,
    lookups: Semaphore,
    blocking_jobs: Arc<Semaphore>,
}

impl Default for AccountCache {
    fn default() -> Self {
        Self {
            entries: Mutex::default(),
            lookups: Semaphore::new(LOOKUP_LIMIT),
            blocking_jobs: Arc::new(Semaphore::new(LOOKUP_LIMIT)),
        }
    }
}

impl AccountCache {
    pub(super) async fn resolve(&self, uid: u32) -> AssertedAccount {
        self.resolve_with(uid, LOOKUP_TIMEOUT, lookup_account).await
    }

    async fn resolve_with(
        &self,
        uid: u32,
        timeout: Duration,
        resolver: impl FnOnce(u32) -> Result<String, &'static str> + Send + 'static,
    ) -> AssertedAccount {
        let entry = {
            let mut entries = self
                .entries
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            entries.retain(|_, entry| {
                entry.value.get().map_or_else(
                    || Arc::strong_count(entry) > 1 || entry.created.elapsed() < EMPTY_CACHE_TTL,
                    |(time, account)| {
                        time.elapsed()
                            < if account.name_resolved {
                                CACHE_TTL
                            } else {
                                EMPTY_CACHE_TTL
                            }
                    },
                )
            });
            if entries.len() < CACHE_LIMIT || entries.contains_key(&uid) {
                entries.entry(uid).or_default().clone()
            } else {
                Arc::default()
            }
        };
        let lookup = entry.value.get_or_try_init(|| async {
            let _permit = self.lookups.acquire().await.expect("lookup semaphore");
            // A running NSS call cannot be cancelled. Keep a separate cap
            // on blocking jobs after the async lookup releases its slot.
            let job = self
                .blocking_jobs
                .clone()
                .try_acquire_owned()
                .map_err(|_| "account lookup workers busy")?;
            let account = tokio::task::spawn_blocking(move || {
                let _job = job;
                match resolver(uid) {
                    Ok(name) => resolved_account(uid, &name),
                    Err(reason) => unresolved_account(uid, reason),
                }
            })
            .await
            .map_err(|_| "lookup task failed")?;
            Ok((Instant::now(), account))
        });
        match tokio::time::timeout(timeout, lookup).await {
            Ok(Ok((_, account))) => account.clone(),
            Ok(Err(reason)) => unresolved_account(uid, reason),
            Err(_) => unresolved_account(uid, "account lookup timed out"),
        }
    }
}

fn resolved_account(uid: u32, name: &str) -> AssertedAccount {
    if name == INVALID_ACCOUNT || !valid_account_name(name) {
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

    #[tokio::test]
    async fn slow_account_lookup_times_out_and_releases_lookup_slot() {
        let cache = AccountCache {
            lookups: Semaphore::new(1),
            blocking_jobs: Arc::new(Semaphore::new(1)),
            ..AccountCache::default()
        };
        let (started, running) = tokio::sync::oneshot::channel();
        let (finish, blocked) = std::sync::mpsc::channel();
        let lookup = cache.resolve_with(42, Duration::from_millis(100), move |_| {
            let _ = started.send(());
            let _ = blocked.recv();
            Ok("test_user".into())
        });
        let (account, started) = tokio::join!(lookup, running);
        started.unwrap();
        assert_eq!(account.name, INVALID_ACCOUNT);
        assert_eq!(account.uid, 42);
        assert!(!account.name_resolved);
        assert_eq!(cache.lookups.available_permits(), 1);
        assert_eq!(cache.blocking_jobs.available_permits(), 0);
        let busy = cache
            .resolve_with(43, LOOKUP_TIMEOUT, |_| panic!("worker cap bypassed"))
            .await;
        assert!(!busy.name_resolved);

        finish.send(()).unwrap();
        let job = cache.blocking_jobs.acquire().await.unwrap();
        drop(job);
        let recovered = cache
            .resolve_with(42, LOOKUP_TIMEOUT, |_| Ok("test_user".into()))
            .await;
        assert!(recovered.name_resolved);
    }

    #[tokio::test]
    async fn stale_empty_account_cache_cell_is_pruned() {
        let cache = AccountCache::default();
        cache.entries.lock().unwrap().insert(
            42,
            Arc::new(CachedAccount {
                created: Instant::now() - EMPTY_CACHE_TTL,
                value: OnceCell::new(),
            }),
        );
        cache
            .resolve_with(43, LOOKUP_TIMEOUT, |_| Ok("test_user".into()))
            .await;
        assert!(!cache.entries.lock().unwrap().contains_key(&42));
    }

    #[tokio::test]
    async fn unresolved_uid_uses_invalid_account() {
        let account = AccountCache::default().resolve(4_294_967_294).await;
        assert_eq!(account.name, INVALID_ACCOUNT);
        assert_eq!(account.uid, 4_294_967_294);
        assert!(!account.name_resolved);
    }

    #[tokio::test]
    async fn failed_account_lookup_expires_after_five_seconds() {
        let cache = AccountCache::default();
        let failed = cache
            .resolve_with(42, LOOKUP_TIMEOUT, |_| Err("account lookup failed"))
            .await;
        assert!(!failed.name_resolved);
        let cached = cache
            .resolve_with(42, LOOKUP_TIMEOUT, |_| panic!("failure should be cached"))
            .await;
        assert_eq!(cached, failed);

        let expired = CachedAccount {
            created: Instant::now(),
            value: OnceCell::new_with(Some((Instant::now() - Duration::from_secs(5), failed))),
        };
        cache.entries.lock().unwrap().insert(42, Arc::new(expired));
        let recovered = cache
            .resolve_with(42, LOOKUP_TIMEOUT, |_| Ok("test_user".into()))
            .await;
        assert!(recovered.name_resolved);
    }

    #[test]
    fn configured_mode_requires_both_enforcement_interlocks() {
        use AdmissionMode::{Enforce, Observe, Off};
        for admission in [Off, Observe, Enforce] {
            for frame in [Off, Observe, Enforce] {
                let source = serde_json::json!({"node":"alpha","wg_ip":"192.0.2.1","noded":{
                    "admission": admission, "frame_policy": frame, "remote_policy": "enforce"
                }});
                let config: config::node::NodeConfig =
                    config::from_conf_mix_str(&source.to_string()).unwrap();
                let frame = super::super::frame_policy_config(&config.noded, None).unwrap();
                let mode = configured_mode(&config.noded, config.noded.admission, frame);
                if admission == Enforce && frame == Enforce {
                    assert_eq!(mode.unwrap(), Enforce);
                } else {
                    assert_eq!(
                        mode.unwrap_err().to_string(),
                        "noded.remote_policy enforce requires admission and frame_policy enforce"
                    );
                }
            }
        }
    }

    #[test]
    fn unsafe_account_name_has_explicit_fallback() {
        for name in [
            INVALID_ACCOUNT,
            "with.dot",
            "with space",
            "",
            "é",
            &"a".repeat(65),
        ] {
            let account = resolved_account(42, name);
            assert_eq!(account.name, INVALID_ACCOUNT);
            assert_eq!(account.uid, 42);
            assert!(!account.name_resolved);
        }
        assert!(resolved_account(42, "test_user-1").name_resolved);
    }
}
