// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
use smithay::reexports::wayland_server::backend::ClientId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::Serial;
use smithay::wayland::compositor::with_states;
use smithay::wayland::xdg_activation::{XdgActivationToken, XdgActivationTokenData};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

/// Creation-time authority and one-shot consumption shared by token clones.
pub struct ActivationGrant {
    pub refusal: Option<&'static str>,
    pub launch: Option<LaunchGrant>,
    spent: AtomicBool,
    presented: AtomicBool,
}

pub struct LaunchGrant {
    pub serial: Serial,
    pub owner: ClientId,
    pub lock_generation: u64,
}

impl ActivationGrant {
    pub fn new(refusal: Option<&'static str>) -> Self {
        Self {
            refusal,
            launch: None,
            spent: AtomicBool::new(false),
            presented: AtomicBool::new(false),
        }
    }

    pub fn launch(launch: LaunchGrant) -> Self {
        Self {
            launch: Some(launch),
            ..Self::new(None)
        }
    }

    pub fn note_presented(&self) {
        self.presented.store(true, Ordering::Relaxed);
    }

    pub fn presented(&self) -> bool {
        self.presented.load(Ordering::Relaxed)
    }

    pub fn spent(&self) -> bool {
        self.spent.load(Ordering::Relaxed)
    }

    /// Consume the first presentation without untracking the correlation token.
    pub fn spend(&self) -> bool {
        self.spent.swap(true, Ordering::Relaxed)
    }
}

/// One diagnostic for a known request that the host cannot honour. Never log token strings.
pub fn refused(reason: &str) {
    logging::debug!("xdg.activation refused: {reason}");
}

/// One activation token a surface has been named by.
#[derive(Clone)]
pub struct ActivationDetails {
    pub token: XdgActivationToken,
    pub token_data: XdgActivationTokenData,
}

/// EVERY token a surface has been named by, oldest first.
///
/// A list, not a slot, because the slot had to be two contradictory things. The
/// placeholder matcher wants the LAUNCH token, which for a launched window is the first
/// one it presents; the destroy path retires what it finds, so it must see the same
/// value or it evicts one token while leaving another. A first-wins slot kept the two
/// agreeing at the cost of dropping every later token in silence — and a last-wins slot
/// would lose the launch correlation instead. Keeping all of them satisfies both:
/// `token_matches` tries each, and teardown retires each.
///
/// Deduplicated: a client may re-activate with a token it already used.
#[derive(Default)]
pub struct ActivationLog(Mutex<ActivationEntries>);

#[derive(Default)]
struct ActivationEntries {
    entries: Vec<ActivationDetails>,
    first_map_len: Option<usize>,
}

impl ActivationLog {
    pub fn entries(&self) -> Vec<ActivationDetails> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entries
            .clone()
    }
}

/// Freeze the first-map prefix at the first buffered toplevel commit, before
/// later requests in the same protocol batch can append tokens.
pub fn seal_first_map(surface: &WlSurface) {
    with_states(surface, |states| {
        states
            .data_map
            .insert_if_missing_threadsafe(ActivationLog::default);
        let mut log = states
            .data_map
            .get::<ActivationLog>()
            .unwrap()
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if log.first_map_len.is_none() {
            log.first_map_len = Some(log.entries.len());
        }
    });
}

pub fn first_map_activations(surface: &WlSurface) -> Vec<ActivationDetails> {
    with_states(surface, |states| {
        let Some(log) = states.data_map.get::<ActivationLog>() else {
            return Vec::new();
        };
        let log = log.0.lock().unwrap_or_else(|e| e.into_inner());
        log.entries[..log.first_map_len.unwrap_or(0)].to_vec()
    })
}

/// A client asked for `surface` to be activated with `token`
/// (`xdg_activation_v1.activate`).
///
/// Record every known token before the dispatcher queues the host's focus policy.
/// Refused, expired and spent tokens remain available for launch correlation.
/// Smithay drops unknown strings before this handler; they cannot correlate a launch.
pub fn request_activation(
    surface: WlSurface,
    token: XdgActivationToken,
    token_data: XdgActivationTokenData,
) {
    record(&surface, token, token_data);
}

// Pure surface-data write — does not touch `Dispatch` (so this crate stays a
// leaf, letting state.base host `impl XdgActivationHandler for Dispatch`
// without a dependency cycle).
fn record(surface: &WlSurface, token: XdgActivationToken, token_data: XdgActivationTokenData) {
    with_states(surface, |states| {
        states
            .data_map
            .insert_if_missing_threadsafe(ActivationLog::default);
        let Some(log) = states.data_map.get::<ActivationLog>() else {
            return;
        };
        let mut entries = log.0.lock().unwrap_or_else(|e| e.into_inner());
        let entries = &mut entries.entries;
        if entries.iter().any(|e| e.token == token) {
            return;
        }
        entries.push(ActivationDetails { token, token_data });
    });
}

/// Every token `surface` has been named by, oldest first. Empty when it has spoken no
/// activation protocol at all.
pub fn activations(surface: &WlSurface) -> Vec<ActivationDetails> {
    with_states(surface, |states| {
        states
            .data_map
            .get::<ActivationLog>()
            .map(ActivationLog::entries)
            .unwrap_or_default()
    })
}
