// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

//! Inbound mail delivery — verify, classify, parse, store in JMAP.

use std::net::IpAddr;
use std::sync::Arc;

use anyhow::Result;
use mail_parser::{HeaderValue, MessageParser};
use maild_auth::{
    ArcChainValidation, ArcResult, AuthResultsHeader, DkimAggregate, DkimOutcome, DmarcDisposition,
    DmarcOutcome, DmarcPolicy, DmarcReportRecord, DmarcResult, IprevOutcome, IprevResult, SpfCheck,
    SpfResult, Verifier, VerifyResult,
};
use maild_bayesian::{classifier::Classifier, types::ClassifyContext};
use maild_rules::{
    AcceptReason, AccountId, AccountOverrides, JunkReason, RuleContext, RuleEngine, RuleId,
    RuleVerdict, VerdictShape,
};
use mds::{Mds, Tags};

use super::SmtpState;
use crate::bus::verdict::{self, VerdictEvent};
use crate::db;
use crate::mailstore::{MailStore, MailboxRole, VerificationMethod, VerifiedFrom};

/// How the SMTP session authenticated the message's sender.
///
/// Captured from the SMTP **session** (the authenticated submitter, the bind),
/// **never** from message headers (`Received` / `Authentication-Results` are
/// forgeable). Threaded into [`deliver`] so the vtoken sender-lock (a later
/// commit) can require `From == allowed_sender` at the correct strength:
/// `local-auth` proves the mailbox owner (the MSA authenticated them at login),
/// while an external message must fall back to DMARC alignment, which proves the
/// *domain*, not the mailbox.
#[derive(Debug, Clone)]
pub enum IngressAuth {
    /// A local SMTP-AUTH submission: the MSA authenticated this specific mailbox
    /// owner. The strongest sender signal, and for a same-host owner→token post
    /// the message never leaves the server.
    LocalAuth { account_id: i32, email: String },
    /// An unauthenticated message arriving via MX. Any sender identity must come
    /// from DMARC alignment on the `verify_result` (domain-level, not mailbox).
    ExternalUnverified,
}

impl IngressAuth {
    /// The authenticated account id, if this was a local SMTP-AUTH submission.
    /// The submission/queue path keys on this; the sender-lock keys on the email.
    /// Single source of the sender's account identity into [`deliver`].
    pub fn account_id(&self) -> Option<i32> {
        match self {
            IngressAuth::LocalAuth { account_id, .. } => Some(*account_id),
            IngressAuth::ExternalUnverified => None,
        }
    }

    /// True when the SMTP session authenticated the submitter.
    pub fn is_local_auth(&self) -> bool {
        match self {
            IngressAuth::LocalAuth { .. } => true,
            IngressAuth::ExternalUnverified => false,
        }
    }
}

/// Store only our session's authentication result under our authserv-id.
fn ingress_message(
    ingress: &IngressAuth,
    host: &str,
    data: &[u8],
    verify: &VerifyResult,
) -> Vec<u8> {
    let rendered = ingress_results(ingress, host, verify);
    let (clean, _) = crate::smtp::headers::strip_own_results(data, host);
    let mut out = rendered.into_bytes();
    if ingress.is_local_auth() {
        out.extend(clean);
    } else {
        out.extend(crate::sieve::delivery::strip_hop(&clean));
    }
    out
}

fn ingress_results(ingress: &IngressAuth, host: &str, verify: &VerifyResult) -> String {
    match ingress {
        IngressAuth::LocalAuth { email, .. } => format!(
            "Authentication-Results: {}; auth=pass smtp.auth={}\r\n",
            header_value_safe(host),
            auth_property(email)
        ),
        IngressAuth::ExternalUnverified => verify.authentication_results_header.rendered.clone(),
    }
}

/// RFC 8601 pvalue: only a plain RFC 5322 dot-atom addr-spec stays bare.
fn auth_property(email: &str) -> String {
    let value = header_value_safe(email);
    let atom = |s: &str| {
        s.split('.').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"!#$%&'*+-/=?^_`{|}~".contains(&c))
        })
    };
    if value
        .split_once('@')
        .is_some_and(|(local, domain)| atom(local) && atom(domain))
    {
        value
    } else {
        format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

/// Strip CR / LF / NUL from a value before it is interpolated into an
/// RFC 5322 header line, defeating header injection. The vacation
/// auto-reply embeds attacker-influenced values — the envelope sender
/// (`MAIL FROM`), the inbound `Message-ID` (echoed as `In-Reply-To`), and
/// the account owner's `vacation_subject` — into headers; a bare CR/LF in
/// any of them would otherwise inject extra headers (e.g. `Bcc:`) into the
/// reply, turning the auto-responder into a spoofed-mail / BCC-exfil
/// vector. Header values are single-line by RFC 5322, so dropping the
/// line breaks is the correct, lossless-for-legitimate-input fix.
///
/// Shared with `bounce::generate_ndr` (the NDR `To:` is built from the
/// same attacker-influenced envelope sender).
pub(crate) fn header_value_safe(s: &str) -> String {
    s.chars()
        .filter(|c| !matches!(c, '\r' | '\n' | '\0'))
        .collect()
}

/// Per-message wall-clock budget for the inbound Mix routing filter.
/// Bounds a loop-based runaway (the default recursion cap already
/// prevents stack-overflow); a routing decision is near-instant.
const INBOUND_FILTER_TIME_LIMIT_SECS: u64 = 5;
/// Cap on any single list/map the filter builds.
const INBOUND_FILTER_MAX_COLLECTION_LEN: usize = 100_000;
/// Cap on any single string the filter builds (the returned mailbox name
/// is short; this bounds a pathological allocation).
const INBOUND_FILTER_MAX_STRING_BYTES: usize = 1024 * 1024;

/// Side-information from `classify_inbound` — every field needed to
/// build a `VerdictEvent` once `MailStore::create_email` returns success.
/// Returned alongside the legacy `(verdict_str, score)` so the routing
/// logic in `deliver` is unchanged. Bayesian fields are `None` on
/// hard-accept / hard-junk paths because those short-circuit before
/// the classifier runs.
struct ClassifyDetails {
    rules_verdict: VerdictShape,
    rules_score: f32,
    matched_rules: Vec<RuleId>,
    bayes_score: Option<f32>,
    cold_start: Option<bool>,
    /// Which stage decided the verdict, for the delivery log line — see
    /// [`verdict_source`].
    source: String,
}

/// Name the stage that decided a verdict: `rules:<why>` when the rules
/// engine short-circuited, `bayes` when the message continued to the
/// classifier. A hard verdict with a single disqualifying signal names that
/// signal (`rules:mail_auth_hard_fail`, `rules:blocklist_sender`, …); a score
/// breach names the rules whose weights summed past the threshold
/// (`rules:a+b`), since no one of them decided it alone.
fn verdict_source(verdict: &RuleVerdict) -> String {
    match verdict {
        RuleVerdict::HardAccept { reason, .. } => match reason {
            AcceptReason::AllowlistSender => "rules:allowlist_sender".to_string(),
            AcceptReason::Future => "rules:hard_accept".to_string(),
        },
        RuleVerdict::HardJunk {
            reason,
            matched_rules,
            ..
        } => match reason {
            JunkReason::BlocklistSender => "rules:blocklist_sender".to_string(),
            JunkReason::MailAuthHardFail => "rules:mail_auth_hard_fail".to_string(),
            JunkReason::StructuralAnomaly => "rules:structural_anomaly".to_string(),
            JunkReason::ScoreBreach if matched_rules.is_empty() => "rules:score_breach".to_string(),
            JunkReason::ScoreBreach => format!("rules:{}", matched_rules.join("+")),
        },
        RuleVerdict::Continue { .. } => "bayes".to_string(),
    }
}

/// Whether `rcpt` may be a private token address, so that the token rate cap and
/// the silent drops apply to it. Ordinary names have the token shape too
/// (`agent1`, `andrew`), so a mailbox or an alias of that name wins, and at a domain
/// that never had a token the mail is ordinary: an unknown name there is refused.
/// That tells a stranger which domains have tokens, but not which names are tokens.
pub(super) async fn may_be_token(state: &SmtpState, rcpt: &str) -> Result<bool> {
    Ok(crate::vtoken::is_token_shaped(rcpt)
        && !crate::props::aliases::is_named(&state.aliases_runtime, &state.db.conn, rcpt).await?
        && state.vtoken_store.has_tokens_at(rcpt).await?)
}

/// Deliver a received message to the appropriate mailboxes.
///
/// Recipients fall into two classes:
///
/// * **Local** — `db::account::get_by_email` resolves to a row. Inbound
///   path: classify, route, store in MDS via `MailStore::create_email`.
/// * **Remote** — no account row. Only valid on an authenticated
///   submission session (port 465). The bytes land once in the shared
///   CAS and a single `smtp_queue` row covers every remote recipient,
///   matching what JMAP `EmailSubmission/set` does. On port 25 (no
///   auth), RCPT TO already rejects non-local addresses, so an
///   unauthenticated remote recipient at this layer is a defensive
///   no-op — we log and skip rather than open an open relay.
pub async fn deliver(
    state: &SmtpState,
    ingress: &IngressAuth,
    mail_from: &str,
    rcpt_to: &[String],
    data: &[u8],
    remote_ip: IpAddr,
    ehlo_host: &str,
) -> Result<()> {
    // Ingress classification captured from the SMTP session (commit 1 of the
    // sender-lock work); consumed by the vtoken sender-lock in a later commit.
    match ingress {
        IngressAuth::LocalAuth { account_id, email } => {
            tracing::debug!(account_id, email = %email, "smtp deliver: ingress = local-auth submission");
        }
        IngressAuth::ExternalUnverified => {
            tracing::debug!("smtp deliver: ingress = external-unverified (MX)");
        }
    }
    // The authenticated account id (submission/queue path) now derives from the
    // ingress classification — one source of sender identity.
    let sender_account_id = ingress.account_id();
    let hostname = &state.config.hostname;

    // --- Authentication: SPF / DKIM / DMARC / ARC / iprev via maild-auth ---
    // An error that prevents verification still uses the all-temperror fallback.
    let verify_result = match state
        .mail_auth
        .verify(remote_ip, mail_from, ehlo_host, data)
        .await
    {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(error = %e, "mail-auth verify failed; continuing with temperror");
            synthesize_temperror_verify(hostname, remote_ip, mail_from, ehlo_host)
        }
    };
    // Preserve the old policy inputs for deadlines that used to abort the
    // whole check. The stored results and verifiedFrom use the surviving checks.
    let policy_fallback = verify_result.first_non_spf_timeout.map(|check| {
        tracing::warn!(
            check,
            "mail-auth deadline exceeded; using existing delivery policy"
        );
        synthesize_temperror_verify(hostname, remote_ip, mail_from, ehlo_host)
    });
    let policy_verify = policy_fallback.as_ref().unwrap_or(&verify_result);

    // Prepend the rendered Authentication-Results header to stored message.
    // The verifier already emits the full header line including trailing CRLF.
    let augmented_data = ingress_message(ingress, hostname, data, &verify_result);

    // --- Parse the message ---
    let message = crate::attachments::parse_mime(&augmented_data)?;

    // Extract headers used by routing (subject feeds the Mix filter)
    // and the verdict event (message_id). The RFC 5322 origination
    // date, from/to/cc address lists, body preview, attachment flag,
    // and message size all flow through `MailStore::create_email` /
    // `mail_envelopes` and the CAS blob — no separate captures.
    let subject = message.subject().map(|s| s.to_string());
    let message_id = message.message_id().map(|s| s.to_string());
    // From: header (display-name + address for every From entry), rendered
    // once for the routing filter. Unlike the SMTP envelope sender, this
    // survives a null `MAIL FROM:<>` — the case for DSN/bounce mail, where
    // `MAILER-DAEMON@...` exists ONLY in the From: header. The filter sees
    // it as `$HEADER_FROM`; both name and address are included so a
    // "Mail Delivery System" display name and a "MAILER-DAEMON@" address
    // are each matchable.
    let header_from = render_header_from(&message);
    enforce_own_spf(
        &state.domains_runtime,
        ingress,
        mail_from,
        data,
        policy_verify,
    )
    .await?;
    enforce_own_dmarc(&state.domains_runtime, ingress, data, policy_verify).await?;
    let mx_verified_from = if ingress.is_local_auth() {
        None
    } else {
        mx_verified_from(
            &verify_result,
            mail_from,
            &augmented_data,
            data,
            datetime::Utc::now().timestamp(),
        )
    };

    // F3 caps inputs (the 20-attachment lesson, email-gateway-vtoken.md §10):
    // surface attachment count + message size to the inbound filter so the
    // vtoken email-to-post branch can refuse an over-large / over-attached
    // submission *above* the publish route. Computed once per message (not per
    // recipient). `$MESSAGE_SIZE` is the received DATA size in bytes (excludes
    // the prepended Authentication-Results header, which is ours, not the
    // sender's). `$ATTACHMENT_COUNT` is `mail_parser`'s attachment count — every
    // non-body MIME part (file attachments AND inline images / unselected
    // alternatives / nested message parts), NOT strictly `Content-Disposition:
    // attachment`. That is deliberately conservative for an anti-bomb cap (it
    // errs toward trashing a pathological multipart), at the cost that a
    // legitimately image-heavy post (>10 inline parts) is trashed — acceptable
    // for the F3 cap; raise the filter's cap if a real post ever trips it.
    let attachment_count = message.attachment_count() as i64;
    let message_size = data.len() as i64;

    // Partition recipients: local accounts deliver into MDS below;
    // remote recipients on an authenticated session get a single
    // shared CAS blob + one `smtp_queue` row *before* local delivery
    // begins. Doing the lookup once per recipient up front avoids
    // re-querying inside the delivery loop. The original envelope
    // address is preserved alongside the resolved account so log
    // lines and Mix filter `$TO` keep matching what the sender
    // wrote (case/normalization unchanged from the pre-fix path).
    let mut local_recipients: Vec<(
        String,
        db::account::Account,
        Option<crate::vtoken::VtokenContext>,
    )> = Vec::new();
    let mut remote_addrs: Vec<String> = Vec::new();
    // vtoken-shaped recipients we deliberately ACCEPT-AND-DISCARD (bad PIN /
    // unknown user / unknown service / registry error / missing content
    // account). Folded into `accepted` below so a message to ONLY such a
    // recipient gets 250 then silently vanishes — never 451, which would
    // invite retries and leak a "not delivered" signal (the no-oracle rule).
    let mut vtoken_silent_drops: usize = 0;
    // The sender-lock proof (the PRIMARY vtoken auth) is per-MESSAGE — about the
    // sender, not the recipient. Local-auth uses the session-authenticated
    // submitter (strong, mailbox-level); an external (MX) message uses its
    // canonical From under DMARC. An ambiguous/absent From → unverified (fails
    // closed). Built ONCE, reused for every recipient.
    let sender_proof = match ingress {
        IngressAuth::LocalAuth { email, .. } => crate::vtoken::SenderProof::local(email.clone()),
        IngressAuth::ExternalUnverified => match canonical_single_from(&message) {
            Some(from) => {
                crate::vtoken::SenderProof::external(from, dmarc_aligned_pass(policy_verify))
            }
            None => crate::vtoken::SenderProof::unverified(),
        },
    };
    for rcpt in rcpt_to {
        let token_shaped = may_be_token(state, rcpt).await?;
        // Validity-blind rate cap on the token namespace: shed (silent-drop)
        // BEFORE any resolve/HMAC work so a sender cannot force unbounded
        // per-message work, and WITHOUT leaking validity (the same per-source +
        // global limit applies to valid + invalid tokens identically).
        if token_shaped && !state.token_rate.allow(remote_ip) {
            tracing::warn!(
                rcpt = %crate::maillog::sanitize(rcpt),
                "token-shaped recipient over rate cap; accept-and-drop (silent)"
            );
            vtoken_silent_drops += 1;
            continue;
        }
        // A token OWNS its address: once `resolve` knows it, the outcome never
        // falls through to the alias path, where a catch-all could take it.
        // `Valid` → deliver into the content account + carry the service to the
        // filter; `Invalid` → silent accept-drop (no bounce oracle); `Err` (the
        // registry read failed) → fail CLOSED, accept-drop; `NotAVtoken` →
        // normal alias/account routing below.
        let outcome = if token_shaped {
            state.vtoken_store.resolve(rcpt, &sender_proof).await
        } else {
            Ok(crate::vtoken::VtokenOutcome::NotAVtoken)
        };
        match outcome {
            Ok(crate::vtoken::VtokenOutcome::Valid(ctx)) => {
                match db::account::get_by_email(&state.db.conn, &ctx.account).await? {
                    Some(account) => {
                        local_recipients.push((rcpt.clone(), account, Some(ctx)));
                    }
                    None => {
                        // A valid token whose content account doesn't exist is
                        // a server misconfiguration — fail closed (drop) + log
                        // loudly; do NOT alias-route or bounce.
                        tracing::error!(
                            account = %ctx.account,
                            "vtoken resolves to a non-existent content account; accept-and-drop"
                        );
                        vtoken_silent_drops += 1;
                    }
                }
                continue;
            }
            Ok(crate::vtoken::VtokenOutcome::Invalid) => {
                tracing::info!(
                    rcpt = %crate::maillog::sanitize(rcpt),
                    "vtoken auth failed; accept-and-drop (silent, no oracle)"
                );
                vtoken_silent_drops += 1;
                continue;
            }
            Ok(crate::vtoken::VtokenOutcome::NotAVtoken) => { /* normal routing below */ }
            Err(e) => {
                tracing::error!(
                    error = %e,
                    rcpt = %crate::maillog::sanitize(rcpt),
                    "vtoken registry error on a vtoken-shaped address; failing closed (accept-and-drop)"
                );
                vtoken_silent_drops += 1;
                continue;
            }
        }

        // Resolve mailbox first, then exact alias, then catch-all. Fan out
        // only to real local accounts. The ORIGINAL `rcpt` is preserved in the
        // `local_recipients` tuple (log / Mix-filter `$TO` keep matching
        // what the sender wrote — only the account follows the alias).
        // `?` propagates a transient alias-store error so delivery is
        // retried rather than silently treating the alias as non-local.
        let accounts =
            crate::props::aliases::recipient_accounts(&state.aliases_runtime, &state.db.conn, rcpt)
                .await?;
        if accounts.is_empty() {
            remote_addrs.push(rcpt.clone());
        } else {
            for account in accounts {
                if !local_recipients
                    .iter()
                    .any(|(_, existing, _)| existing.id == account.id)
                {
                    local_recipients.push((rcpt.clone(), account, None));
                }
            }
        }
    }

    // Envelope-sender authorization for *every* authenticated
    // submission, regardless of recipient locality. RFC 6409 §6.1
    // requires the submission server to verify the submitter is
    // authorized to use the supplied envelope address. Doing this
    // only on the outbound-relay path would let an authenticated
    // user spoof `MAIL FROM:<other-user@local>` for *internal*
    // delivery and land bytes in another local mailbox attributed
    // to a sender they don't own — an internal phishing vector.
    // ASCII-case-insensitive equality on the bare address (display
    // name already stripped by `parse_mail_from`), OR a Phase 1 alias
    // whose target is the authenticated account (`mc@ → admin@` lets
    // `admin@` submit `From: mc@`). This is the §6.1 defense-in-depth
    // layer behind the MAIL FROM check in `session.rs` and MUST get the
    // identical relaxation or it re-rejects an alias sender that already
    // passed there.
    if let Some(sender_id) = sender_account_id {
        let sender_account = db::account::get_by_id(&state.db.conn, sender_id).await?;
        let sender_email = sender_account.as_ref().map(|a| a.email.as_str());
        let authorized = match sender_email {
            Some(e) => {
                crate::props::aliases::sender_authorized(&state.aliases_runtime, mail_from, e).await
            }
            None => false,
        };
        if !authorized {
            tracing::warn!(
                authenticated_as = ?sender_email,
                mail_from = %mail_from,
                "Refusing submission: MAIL FROM does not match authenticated account"
            );
            return Err(anyhow::anyhow!(
                "envelope sender {mail_from:?} not authorized for authenticated account"
            ));
        }
    }

    // Counts a recipient as "accepted" when one of the following
    // durably commits: (a) the outbound queue row covering the
    // remote recipients, or (b) a local `create_email` call. If
    // every path skipped (all locals failed, no remote queue write,
    // unauthenticated session whose remote addresses were dropped),
    // we MUST NOT reply 250 — that would tell the client the
    // message was delivered when nothing was. The caller in
    // `session.rs` maps `Err(_)` to a 451, which is the correct
    // retryable response for "no recipient could be accepted right
    // now" (RFC 5321 §3.6.1).
    // Seed with the vtoken accept-and-discard count: those recipients were
    // intentionally handled (delivered to /dev/null by design), so they
    // count toward "something was accepted" and a sole-invalid-token message
    // returns 250, not a retry-inviting 451.
    let mut accepted: usize = vtoken_silent_drops;

    // --- Outbound: queue remote recipients on authenticated submission ---
    //
    // Envelope-sender authorization happened above (applies to both
    // local and remote paths). What's left here is the relay-policy
    // gate: unauthenticated sessions cannot reach remote recipients
    // (port 25 RCPT TO already rejects non-local), so the `None` arm
    // is a defensive log-and-drop.
    //
    // Bytes queued are the original `data` slice — `augmented_data`
    // carries our inbound `Authentication-Results:` header generated
    // by the *receiving* verifier, which is wrong to ship onward to
    // a downstream MTA (RFC 8601 §5: trace headers reflect the
    // receiving server). `jmap/submission.rs` queues the unmodified
    // submitted blob; we match that shape here.
    //
    // Ordering is load-bearing: this enqueue runs *before* the
    // local-recipient loop so a queue-write failure 451s before any
    // local commit, preventing retry-double-delivery to locals.
    if !remote_addrs.is_empty() {
        match sender_account_id {
            Some(_) => {
                let queue_ms = state.mailstore.clone();
                let queue_data = crate::smtp::headers::strip_own_results(data, hostname).0;
                let put_outcome =
                    tokio::task::spawn_blocking(move || queue_ms.mds().put_blob(&queue_data)).await;
                let blob_hash = match put_outcome {
                    Ok(Ok(h)) => h,
                    Ok(Err(e)) => {
                        tracing::error!(error = %e, "Outbound put_blob failed");
                        return Err(e.into());
                    }
                    Err(e) => {
                        tracing::error!(error = %e, "Outbound spawn_blocking failed");
                        return Err(anyhow::anyhow!("outbound spawn_blocking: {e}"));
                    }
                };
                let queue_id =
                    crate::smtp::queue::enqueue(&state.db, mail_from, &remote_addrs, blob_hash)
                        .await?;
                // Key values inline in the message: the journald sink
                // (`tracing_journald`) emits structured fields as journal
                // FIELDS, invisible in default `journalctl` output.
                tracing::info!(
                    queue_id,
                    from = %mail_from,
                    to = ?remote_addrs,
                    "Submission queued for remote delivery: queue_id={queue_id} from=<{}> nrcpt={}",
                    crate::maillog::sanitize(mail_from),
                    remote_addrs.len(),
                );
                accepted += remote_addrs.len();
            }
            None => {
                // Port 25 reached deliver() with non-local recipients —
                // RCPT TO should have rejected these. Log and drop;
                // local-only delivery still proceeds below.
                tracing::warn!(
                    from = %mail_from,
                    to = ?remote_addrs,
                    "Dropping {} remote recipient(s) on unauthenticated session (would be relay): from=<{}>",
                    remote_addrs.len(),
                    crate::maillog::sanitize(mail_from),
                );
            }
        }
    }

    // --- Deliver to each local recipient ---
    //
    // **Failure semantics: per-recipient best-effort.** A single local
    // recipient's target-resolution or create_email failure logs and
    // `continue`s; the loop tallies successes in `accepted` and only
    // 451s the whole DATA if *no* recipient (local or remote) was
    // accepted. The alternatives are worse:
    //
    //   - Fail-fast (return Err on first local failure) reopens the
    // round-2 double-delivery — the remote queue write at
    //     line ~225 has already committed, so a 451 would prompt the
    //     sender to retry and we'd re-enqueue the remote rows and
    //     re-commit already-landed peer locals.
    //   - Synthesising a DSN bounce on partial failure is a real
    //     feature (substantial work, new bounce-loop surface) and
    //     is out of scope for the Phase 7 silent-drop fix.
    //
    // Logging-and-continue matches the local-delivery branch in
    // `jmap/submission.rs` (Phase 4), which made the same
    // tradeoff for the same reason. Disposition recorded in the
    // Phase 7 commit and round-5 review.
    for (rcpt, account, vtoken_ctx) in &local_recipients {
        let rcpt = rcpt.as_str();

        // Spam classification: rules → bayesian.
        let (spam_verdict, spam_score, classify_details) = if account.spam_enabled {
            match classify_inbound(
                state,
                account,
                mail_from,
                rcpt_to,
                remote_ip,
                data,
                policy_verify,
                ingress.is_local_auth(),
            )
            .await
            {
                Ok((v, s, details)) => {
                    let source = details.source.as_str();
                    tracing::info!(
                        to = %rcpt,
                        verdict = %v,
                        score = s,
                        source = %source,
                        "Spam classification: {v} (score {s:.2}, source={source}) for <{rcpt}>"
                    );
                    (Some(v), Some(s), Some(details))
                }
                Err(e) => {
                    tracing::warn!(
                        error = %e,
                        to = %rcpt,
                        "Spam classification failed for <{rcpt}>: {e}"
                    );
                    (None, None, None)
                }
            }
        } else {
            (None, None, None)
        };

        // Route: try Mix filter script first, then fall back to spam
        // verdict. Resolution goes through the MailStore primitives
        // (`mailbox_by_name` for filter-named targets, `mailbox_by_role`
        // for Inbox/Junk). Per the substrate contract both return
        // `Ok(None)` for unprovisioned accounts and unknown roles —
        // every fallback path here ends at `MailboxRole::Inbox` so an
        // account with no Inbox cannot accept inbound mail (matches
        // legacy `db::mailbox::get_inbox` which errored on the same
        // condition).
        // vtoken context for the filter: a valid token surfaces
        // `$VTOKEN_VALID=true` + the resolved `$VTOKEN_USER`/`$VTOKEN_SERVICE`
        // so the Mix filter can branch (`service=="posts"` → `return "Posts"`).
        let (vt_valid, vt_user, vt_service) = match vtoken_ctx {
            Some(ctx) => (
                true,
                ctx.user_id.as_str(),
                ctx.service.as_deref().unwrap_or(""),
            ),
            None => (false, "", ""),
        };
        let filter_target = run_inbound_filter(
            state.config.inbound_filter.as_deref(),
            mail_from,
            rcpt,
            subject.as_deref().unwrap_or(""),
            &header_from,
            spam_verdict.as_deref().unwrap_or("HAM"),
            spam_score.unwrap_or(0.0),
            vt_valid,
            vt_user,
            vt_service,
            attachment_count,
            message_size,
            filter_auth(ingress, policy_verify, remote_ip),
        )
        .await;

        let inbound_ms = state.mailstore.clone();
        let inbound_account_id = account.id;
        let inbound_filter_target = filter_target.clone();
        let inbound_spam_is_spam = spam_verdict.as_deref() == Some("SPAM");
        // Returns `(mailbox_id, landed_in_named_target)` — the bool is true ONLY
        // when the message exactly the mailbox the filter named (not a
        // fallback). The content marker (below) requires it, so a filter that
        // named `Posts` but fell back to Inbox (Posts missing) never marks the
        // message — closing the "marked-but-misrouted, then moved into Posts"
        // edge.
        let target_outcome = tokio::task::spawn_blocking(move || {
            if let Some(name) = inbound_filter_target {
                let (name, closed) = filter_target_policy(&name);
                if let Some(id) = inbound_ms.mailbox_by_name(inbound_account_id, name)? {
                    return Ok::<_, anyhow::Error>((id, true));
                }
                if closed {
                    return inbound_ms
                        .mailbox_by_role(inbound_account_id, MailboxRole::Junk)?
                        .map(|id| (id, false))
                        .ok_or_else(|| anyhow::anyhow!("guard target and Junk missing"));
                }
                tracing::warn!(
                    mailbox = %name,
                    "Inbound filter returned unknown mailbox, falling back to Inbox"
                );
            } else if inbound_spam_is_spam
                && let Some(id) =
                    inbound_ms.mailbox_by_role(inbound_account_id, MailboxRole::Junk)?
            {
                return Ok::<_, anyhow::Error>((id, false));
            }
            inbound_ms
                .mailbox_by_role(inbound_account_id, MailboxRole::Inbox)?
                .map(|id| (id, false))
                .ok_or_else(|| anyhow::anyhow!("recipient {inbound_account_id} has no Inbox"))
        })
        .await;
        // Per-recipient best-effort: a target-resolution failure on
        // one local recipient must not 451 the whole DATA — that
        // would force the remote-queue write to be re-enqueued on
        // retry (and other local recipients that already committed
        // re-delivered). Matches the failure stance in
        // `jmap/submission.rs` local-delivery branch.
        let (target_mailbox, landed_in_named_target) = match target_outcome {
            Ok(Ok(pair)) => pair,
            Ok(Err(e)) => {
                tracing::warn!(error = %e, to = %rcpt, "Local target resolution failed; skipping recipient <{rcpt}>: {e}");
                continue;
            }
            Err(e) => {
                tracing::warn!(error = %e, to = %rcpt, "Local target resolution spawn_blocking failed; skipping recipient <{rcpt}>: {e}");
                continue;
            }
        };

        // SPAM verdict already routes to the Junk container above —
        // not also expressed as a `$junk` keyword in flags. Per RFC
        // 8621 §4.1.1, JMAP keywords are independent of the mailbox
        // membership; clients display "in Junk" via the role of the
        // containing mailbox, not via a per-message tag. Keeping
        // `initial_keywords` empty matches what `db::email::create`
        // wrote in the legacy path (no keyword column was set on
        // SPAM-routed inbound mail).
        // Content marker (§0.2 #5): stamped at ingest so the public renderer's
        // live predicate (`member of Posts AND has-marker AND NOT suppressed`)
        // gates on the daemon's own determination, not folder membership alone.
        // Gated on BOTH (a) the vtoken resolving to a content service AND (b) the
        // inbound filter actually routing this message into a content folder
        // (`Posts`/`Pages`). The destination gate is load-bearing: a valid
        // `posts` token whose message the filter sent to `Trash` (spam / null
        // sender / over the F3 attachment/size caps) must NOT be marked — else a
        // later move from Trash into Posts would publish a message the filter
        // explicitly rejected from the publish route. Normal mail and
        // action-service tokens get no tag. (Edge: if the filter names a content
        // folder that fails to resolve, `landed_in_named_target` is false, so the
        // tag is NOT stamped — the message sits in Inbox unmarked and a later
        // move into Posts cannot publish it.)
        let routed_to_content = landed_in_named_target
            && filter_target
                .as_deref()
                .is_some_and(crate::vtoken::is_content_folder_name);
        let initial_tags = match vtoken_ctx {
            Some(ctx)
                if routed_to_content
                    && ctx
                        .service
                        .as_deref()
                        .is_some_and(crate::vtoken::is_content_service) =>
            {
                Tags::from(vec![crate::vtoken::CONTENT_MARKER_TAG.to_string()])
            }
            _ => Tags::new(),
        };
        let sieve_data = crate::sieve::delivery::stamp_spam(
            &augmented_data,
            spam_verdict.as_deref().unwrap_or("UNKNOWN"),
            spam_score.unwrap_or(0.0),
        );
        let routing = crate::sieve::delivery::Routing {
            state,
            ingress,
            verify: policy_verify,
            use_policy_results: !ingress.is_local_auth() && policy_fallback.is_some(),
            mx_verified_from: mx_verified_from.as_ref(),
            raw_data: data,
            remote_ip,
        };
        let delivery_store =
            Arc::new(state.mailstore.for_verified_delivery(
                hostname,
                ingress_results(ingress, hostname, &verify_result),
            ));
        let create_outcome = crate::sieve::delivery::deliver(
            &state.db,
            &delivery_store,
            crate::sieve::delivery::Delivery {
                account,
                from: mail_from,
                to: rcpt,
                data: &sieve_data,
                default_mailbox: target_mailbox,
                default_tags: initial_tags,
                external_domains: &state.config.sieve_external_domains,
                sender_verified: ingress.is_local_auth()
                    || vacation_sender_verified(policy_verify, mail_from)
                    || reply_sender_verified(policy_verify, mail_from),
                spam: spam_verdict.as_deref() == Some("SPAM"),
                // One RCPT can expand to several alias targets. Once a peer
                // target has committed, reject only this target with a DSN.
                smtp_reject: rcpt_to.len() == 1
                    && local_recipients.len() == 1
                    && vtoken_ctx.is_none(),
                routing: Some(&routing),
            },
        )
        .await;
        let email_uuid = match create_outcome {
            Ok(Some(item)) => item.0,
            Ok(None) => {
                accepted += 1;
                continue;
            }
            Err(error)
                if error
                    .downcast_ref::<crate::sieve::delivery::Rejected>()
                    .is_some() =>
            {
                return Err(error);
            }
            Err(error) => {
                tracing::warn!(%error, to = %rcpt, "Local Sieve delivery failed");
                continue;
            }
        };
        accepted += 1;

        // Destination label for the log. A Mix-filter override names the
        // real destination and takes precedence; only when the filter
        // declined (`None`) does the spam verdict decide Junk vs Inbox.
        // (Previously this ignored `filter_target` and always reported the
        // spam-derived label, so a filtered-to-Trash message logged as
        // "(Junk)" — a genuinely misleading line. A filter naming a
        // mailbox that did NOT resolve falls back to Inbox and is warned
        // separately above, so this is accurate in the common case.)
        let target = match filter_target.as_deref() {
            Some(name) => name,
            None if spam_verdict.as_deref() == Some("SPAM") => "Junk",
            None => "Inbox",
        };
        // Subject is attacker-controlled wire bytes — sanitized before
        // it lands inline in the journal MESSAGE (the structured field
        // copy is journald-encoded and needs no escaping).
        tracing::info!(
            to = %rcpt,
            subject = subject.as_deref().unwrap_or("(none)"),
            target,
            "Delivered inbound message to <{rcpt}> ({target}): subject={}",
            crate::maillog::sanitize(subject.as_deref().unwrap_or("(none)")),
        );

        // Post-commit: publish the verdict event for every durably
        // delivered recipient. Lock-free fan-out; a slow subscriber
        // lags but never holds the DATA path.
        //
        // Unclassified deliveries (`spam_enabled = false`, or a
        // classification error that we logged and continued past)
        // still emit an event with `rules_verdict`/`rules_score`/
        // `bayes_score`/`cold_start` set to JSON null — the topic
        // contract is "one event per durably delivered recipient",
        // and dropping events for those rows would make the stream
        // diverge from what actually landed.
        let (
            rules_verdict_field,
            rules_score_field,
            matched_rules_field,
            bayes_score_field,
            cold_start_field,
        ) = match classify_details {
            Some(d) => (
                Some(d.rules_verdict),
                Some(d.rules_score),
                d.matched_rules,
                d.bayes_score,
                d.cold_start,
            ),
            None => (None, None, Vec::new(), None, None),
        };
        let event = VerdictEvent {
            ts: verdict::now_iso8601(),
            account_id: account.id,
            message_id: message_id.clone(),
            stamp_id: email_uuid.to_string(),
            envelope_from: mail_from.to_string(),
            envelope_to: rcpt_to.to_vec(),
            peer_ip: verdict::render_peer_ip(remote_ip),
            verdict: spam_verdict.clone().unwrap_or_else(|| "HAM".to_string()),
            score: spam_score.unwrap_or(0.0),
            rules_verdict: rules_verdict_field,
            rules_score: rules_score_field,
            matched_rules: matched_rules_field,
            bayes_score: bayes_score_field,
            cold_start: cold_start_field,
            auth_summary: verdict::auth_summary(if ingress.is_local_auth() {
                policy_verify
            } else {
                &verify_result
            }),
        };
        let _ = state.verdict_tx.send(event);

        // Vacation auto-reply (skip for spam, bounces, and Auto-Submitted
        // messages). Anti-backscatter (2026-07 audit): the envelope sender
        // must be SPF/DMARC-verified (`vacation_sender_verified`) — a forged
        // MAIL FROM gets no reply — and each (account, sender) pair is
        // rate-limited to one reply per RFC 3834 window via
        // `mark_reply_if_due` (stamped BEFORE queueing, so a failure path
        // under-sends rather than double-sends).
        if spam_verdict.as_deref() != Some("SPAM")
            && !mail_from.is_empty()
            && !is_auto_submitted(&message)
            && (ingress.is_local_auth()
                || vacation_sender_verified(policy_verify, mail_from)
                || reply_sender_verified(policy_verify, mail_from))
            && let Ok(Some(vr)) = legacy_vacation(&state.db, account.id).await
            && legacy_reply_due(&state.db, account.id, mail_from).await
        {
            // Decide proof, suppression and quota before generating or storing
            // reply bytes. Failures after reservation under-send, never refund.
            let reservation = crate::sieve::store::reserve_automatic_reply(
                &state.db,
                crate::sieve::store::AutomaticReply {
                    account: account.id,
                    sender: mail_from.into(),
                    handle: "guarded-legacy-vacation".into(),
                    days: 1,
                    verified_sender: ingress.is_local_auth()
                        || reply_sender_verified(policy_verify, mail_from),
                    guarded_only_suppression: true,
                },
            )
            .await;
            let reservation = match reservation {
                Ok(Some(reservation)) => reservation,
                Ok(None) => continue,
                Err(error) => {
                    tracing::warn!(account = account.id, %error, "Legacy vacation admission failed; suppressing reply");
                    continue;
                }
            };
            // Fixed fallback subject — the inbound Subject is attacker-
            // controlled and is NOT reflected (the pre-audit `Auto: {subject}`
            // made the responder a content-reflection vector). The account
            // owner's own `vacation_subject` (when set) is their content.
            let vacation_subject = vr
                .subject
                .unwrap_or_else(|| "Auto: Out of Office".to_string());
            let vacation_body = vr.text_body.unwrap_or_else(|| {
                "I am currently out of the office and will respond when I return.".to_string()
            });

            // Vacation reply is *from* the recipient (`rcpt`), so
            // the Message-ID host identifies the recipient's domain
            // as the sender sees us. Phase 3: look up the
            // recipient's `maild.domains` row.
            let recipient_domain =
                crate::smtp::delivery::sender_domain_of(rcpt, &state.config.hostname);
            let message_id_host = crate::smtp::delivery::sender_effective_host(
                &state.domains_runtime,
                &state.config.hostname,
                &recipient_domain,
                crate::smtp::delivery::HostKind::MessageId,
            )
            .await;

            // Sanitise every attacker-influenced value interpolated into a
            // header line (CR/LF stripped) — see `header_value_safe`. The
            // body (`vacation_body`) is legitimately multi-line and sits
            // after the header/body separator, so it is left intact.
            let rcpt_h = header_value_safe(rcpt);
            let mail_from_h = header_value_safe(mail_from);
            let vacation_subject_h = header_value_safe(&vacation_subject);
            let in_reply_to_h = header_value_safe(message_id.as_deref().unwrap_or(""));
            let reply_msg = format!(
                "From: <{rcpt_h}>\r\n\
                     To: <{mail_from_h}>\r\n\
                     Subject: {vacation_subject_h}\r\n\
                     Date: {}\r\n\
                     Message-ID: <vacation-{}@{}>\r\n\
                     In-Reply-To: {in_reply_to_h}\r\n\
                     Auto-Submitted: auto-replied\r\n\
                     MIME-Version: 1.0\r\n\
                     Content-Type: text/plain; charset=utf-8\r\n\
                     \r\n\
                     {vacation_body}",
                datetime::Utc::now().to_rfc2822(),
                uuid::Uuid::new_v4(),
                message_id_host,
            );

            // Queue the auto-reply for outbound delivery. :
            // bytes go straight into the shared CAS via
            // `mds.put_blob` (idempotent on hash); the legacy
            // `db::blob::store` write is replaced and the resulting
            // `BlobHash` is what the queue addresses by.
            let reply_data = reply_msg.into_bytes();
            let mds = state.mailstore.mds().clone();
            let put_outcome = tokio::task::spawn_blocking(move || mds.put_blob(&reply_data)).await;
            match put_outcome {
                Ok(Ok(blob_hash)) => {
                    let result = reservation.enqueue(&state.db, blob_hash).await;
                    if result.is_err() {
                        tracing::info!(
                            account = account.id,
                            ?result,
                            "Legacy vacation reply suppressed or failed"
                        );
                        continue;
                    }
                    tracing::info!(
                        to = %mail_from,
                        "Vacation auto-reply queued to <{}>",
                        crate::maillog::sanitize(mail_from),
                    );
                }
                Ok(Err(e)) => {
                    tracing::warn!(error = %e, "Vacation auto-reply put_blob failed");
                }
                Err(e) => {
                    tracing::warn!(error = %e, "Vacation auto-reply spawn_blocking failed");
                }
            }
        }
    }

    if accepted == 0 {
        // Every recipient path was skipped: unauthenticated remote
        // drops, all-local create_email failures, or a recipient
        // that vanished between RCPT and DATA. Surface this as 451
        // so the client retries, not 250 which would claim
        // durability we never achieved.
        return Err(anyhow::anyhow!(
            "no recipient accepted (from {mail_from:?}, to {rcpt_to:?})"
        ));
    }

    Ok(())
}

/// All From claims, including every member of every group and repeated field.
/// Empty groups and display names are not mailbox claims.
pub(crate) fn from_mailboxes<'a, 'x>(
    message: &'a mail_parser::Message<'x>,
) -> Vec<&'a mail_parser::Addr<'x>> {
    let mut mailboxes = Vec::new();
    for addresses in message.header_values("From").filter_map(|h| h.as_address()) {
        match addresses {
            mail_parser::Address::List(list) => mailboxes.extend(list.iter()),
            mail_parser::Address::Group(groups) => {
                for group in groups {
                    mailboxes.extend(group.addresses.iter());
                }
            }
        }
    }
    mailboxes
}

/// Run the inbound Mix filter script if configured.
/// Returns Some(mailbox_name) if the filter wants to override routing,
/// or None to use the default spam-based routing.
/// Render the From: header (display-name + address for each entry) into a
/// single space-joined string for the routing filter's `$HEADER_FROM`.
/// Returns an empty string when there is no parseable From header.
fn render_header_from(message: &mail_parser::Message<'_>) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut push_addr = |a: &mail_parser::Addr<'_>| {
        if let Some(n) = a.name.as_ref() {
            parts.push(n.to_string());
        }
        if let Some(s) = a.address.as_ref() {
            parts.push(s.to_string());
        }
    };
    for addr in from_mailboxes(message) {
        push_addr(addr);
    }
    parts.join(" ")
}

/// Reduce a parsed message's `From` to the single canonical mailbox the vtoken
/// sender-lock compares against, or `None` if the header carries zero or MORE
/// THAN ONE mailbox (ambiguous → the caller silent-drops, closing the
/// multi-`From` spoofing gap). Display names, comments, and groups are unwrapped
/// by the parser; case / IDN folding by [`crate::vtoken::canonical_addr`].
///
/// Used by the vtoken sender-lock to derive the external-path sender
/// identity (the local-auth path uses the session-authenticated submitter).
fn canonical_single_from(message: &mail_parser::Message<'_>) -> Option<String> {
    let mut addrs: Vec<String> = Vec::new();
    let mut push = |a: &mail_parser::Addr<'_>| {
        if let Some(s) = a.address.as_ref() {
            addrs.push(s.to_string());
        }
    };
    for addr in from_mailboxes(message) {
        push(addr);
    }
    // Exactly one mailbox, or it is ambiguous (zero / many).
    if addrs.len() != 1 {
        return None;
    }
    crate::vtoken::canonical_addr(&addrs[0])
}

/// Whether DMARC PASSED for this message — an SPF-or-DKIM pass that is also
/// ALIGNED with the RFC5322.From domain (mail-auth's `DmarcOutcome::Pass`). NOT a
/// bare SPF or DKIM pass: the vtoken sender-lock's external path requires the
/// `From` domain itself be authenticated, which only DMARC alignment provides.
fn dmarc_aligned_pass(verify_result: &VerifyResult) -> bool {
    matches!(verify_result.dmarc.outcome, DmarcOutcome::Pass)
}

/// Whether the ENVELOPE sender is authenticated enough to auto-reply to
/// (the vacation backscatter gate — 2026-07 audit). The reply is
/// addressed to MAIL FROM, so it is the ENVELOPE sender that must be
/// authenticated:
/// - SPF pass on the MAIL FROM identity — the reply target's own domain
///   authorized the sending host — is directly sufficient.
/// - A DMARC-aligned pass authenticates only the header-From org domain,
///   so it counts ONLY when the envelope sender's domain is itself
///   aligned (relaxed: equal to or a subdomain of that org domain).
///   Without that check an attacker could DMARC-pass their own From
///   domain while forging a victim MAIL FROM and still farm backscatter.
///
/// A forged MAIL FROM fails both arms. Senders with no SPF and no DMARC
/// get no auto-reply — the RFC 3834 trade: silence over backscatter.
fn vacation_sender_verified(verify_result: &VerifyResult, mail_from: &str) -> bool {
    if matches!(
        &verify_result.spf,
        SpfCheck::MailFrom {
            result: SpfResult::Pass,
            ..
        }
    ) {
        return true;
    }
    if dmarc_aligned_pass(verify_result) {
        let env_domain = mail_from
            .rsplit('@')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        let org = verify_result
            .dmarc
            .report_record
            .org_domain
            .to_ascii_lowercase();
        return !org.is_empty() && (env_domain == org || env_domain.ends_with(&format!(".{org}")));
    }
    false
}

/// Guarded replies authenticate the envelope target, never a bare aggregate
/// pass or sender-provided header. DKIM uses strict (exact-domain) alignment;
/// this avoids depending on the known DMARC/organisational-domain defects.
pub(crate) fn reply_sender_verified(verify: &VerifyResult, from: &str) -> bool {
    from.rsplit_once('@')
        .and_then(|(_, domain)| spf_domain(domain))
        .is_some_and(|domain| {
            exact_dkim_passes(verify, &domain).next().is_some()
                || mail_from_spf_pass(verify, &domain)
        })
}

fn exact_dkim_passes<'a>(
    verify: &'a VerifyResult,
    domain: &'a str,
) -> impl Iterator<Item = &'a maild_auth::DkimSignatureResult> {
    verify.dkim.signatures.iter().filter(move |signature| {
        verify.dkim.overall == DkimOutcome::Pass
            && signature.result == maild_auth::DkimSignatureOutcome::Pass
            && spf_domain(&signature.d).as_deref() == Some(domain)
    })
}

fn mail_from_spf_pass(verify: &VerifyResult, domain: &str) -> bool {
    matches!(
        &verify.spf,
        SpfCheck::MailFrom { result: SpfResult::Pass, domain: spf }
            if spf_domain(spf).as_deref() == Some(domain)
    )
}

#[derive(Clone, Copy)]
pub(crate) struct LocalSubmitter<'a> {
    pub email: &'a str,
    pub aliases: &'a Arc<::props::Runtime>,
}

/// Use the original MX proof or check the authenticated submitter's identity.
pub(crate) async fn verified_from(
    delivery: &crate::sieve::delivery::Delivery<'_>,
    submitter: Option<LocalSubmitter<'_>>,
) -> Option<VerifiedFrom> {
    let local = match delivery.routing {
        Some(route) => match route.ingress {
            IngressAuth::ExternalUnverified => return route.mx_verified_from.cloned(),
            IngressAuth::LocalAuth { email, .. } => LocalSubmitter {
                email,
                aliases: &route.state.aliases_runtime,
            },
        },
        None => submitter?,
    };
    if delivery.from.is_empty() {
        return None;
    }
    let message = MessageParser::default().parse_headers(delivery.data)?;
    let address = verified_address(&message)?;
    crate::props::aliases::sender_authorized(local.aliases, &address, local.email)
        .await
        .then_some(VerifiedFrom {
            address,
            how: VerificationMethod::Local,
        })
}

fn verified_address(message: &mail_parser::Message<'_>) -> Option<String> {
    let canonical = canonical_single_from(message)?;
    let (local_part, domain) = canonical.rsplit_once('@')?;
    Some(format!("{local_part}@{}", spf_domain(domain)?))
}

fn mx_verified_from(
    verify: &VerifyResult,
    mail_from: &str,
    data: &[u8],
    raw_data: &[u8],
    arrived: i64,
) -> Option<VerifiedFrom> {
    // A null reverse-path marks automatic mail, even with valid DKIM.
    if mail_from.is_empty() {
        return None;
    }
    let message = MessageParser::default().parse_headers(data)?;
    let Some(address) = verified_address(&message) else {
        let matching_domain = from_mailboxes(&message)
            .into_iter()
            .filter_map(|addr| spf_domain(addr.address()?.rsplit_once('@')?.1))
            .find(|domain| exact_dkim_passes(verify, domain).next().is_some());
        if let Some(domain) = matching_domain {
            warn_uncounted_dkim(&domain, DkimRejection::NoSingleFrom);
        }
        return None;
    };
    let how = external_method(verify, &address, raw_data, arrived)?;
    Some(VerifiedFrom { address, how })
}

/// A signature is believed for this long after the mail's Date.
const SIGNED_FOR: i64 = 7 * 86_400;
const CLOCKS_APART: i64 = 86_400;

#[derive(Clone, Copy)]
enum DkimRejection {
    HeaderInterpretation,
    UnreadableDate,
    DateRange,
    UnsignedHeader(&'static str),
    NoSingleFrom,
}

fn warn_uncounted_dkim(domain: &str, rejection: DkimRejection) {
    let reason = match rejection {
        DkimRejection::HeaderInterpretation => "header lines read in two ways".into(),
        DkimRejection::UnreadableDate => "no readable date".into(),
        DkimRejection::DateRange => "date out of range".into(),
        DkimRejection::UnsignedHeader(name) => format!("a shown line not signed ({name})"),
        DkimRejection::NoSingleFrom => "no single From address".into(),
    };
    const MESSAGE: &str = "passing DKIM signature did not establish verifiedFrom";
    // Many ordinary senders do not sign every shown line.
    if matches!(rejection, DkimRejection::UnsignedHeader(_)) {
        tracing::info!(domain, reason, "{MESSAGE}");
    } else {
        tracing::warn!(domain, reason, "{MESSAGE}");
    }
}

fn required_dkim_headers(
    raw_data: &[u8],
    arrived: i64,
) -> Result<Vec<(&'static str, usize)>, DkimRejection> {
    let raw = super::headers::unambiguous_dkim_headers(raw_data)
        .ok_or(DkimRejection::HeaderInterpretation)?;
    let message = MessageParser::default()
        .parse_headers(raw_data)
        .filter(|message| raw.matches_parser(message.headers()))
        .ok_or(DkimRejection::HeaderInterpretation)?;
    let date = message.date().ok_or(DkimRejection::UnreadableDate)?;
    let age = arrived.saturating_sub(date.to_timestamp());
    if !(-CLOCKS_APART..=SIGNED_FOR).contains(&age) {
        return Err(DkimRejection::DateRange);
    }
    // Require absent displayed fields too so they cannot be inserted later.
    // The other fields affect how the body or people are displayed when present.
    let shown = ["From", "To", "Cc", "Subject", "Date"].map(|name| (name, raw.count(name).max(1)));
    let read = [
        "Content-Type",
        "Content-Transfer-Encoding",
        "Content-Disposition",
        "Sender",
        "Bcc",
    ]
    .map(|name| (name, raw.count(name)));
    Ok(shown.into_iter().chain(read).collect())
}

fn external_method(
    verify: &VerifyResult,
    address: &str,
    raw_data: &[u8],
    arrived: i64,
) -> Option<VerificationMethod> {
    let domain = spf_domain(address.rsplit_once('@')?.1)?;
    let mut passes = exact_dkim_passes(verify, &domain).peekable();
    if passes.peek().is_some() {
        let rejection = match required_dkim_headers(raw_data, arrived) {
            Err(reason) => reason,
            Ok(fields) => {
                let mut first_missing = None;
                for signature in passes {
                    // Each h= occurrence signs one field, from the bottom up.
                    let missing = fields.iter().find(|&&(name, count)| {
                        signature
                            .signed_headers
                            .iter()
                            .filter(|h| h.eq_ignore_ascii_case(name))
                            .count()
                            < count
                    });
                    match missing {
                        None => return Some(VerificationMethod::Dkim),
                        Some(&(name, _)) => {
                            first_missing.get_or_insert(name);
                        }
                    }
                }
                DkimRejection::UnsignedHeader(
                    first_missing.expect("at least one passing signature"),
                )
            }
        };
        warn_uncounted_dkim(&domain, rejection);
    }
    mail_from_spf_pass(verify, &domain).then_some(VerificationMethod::Spf)
}

#[allow(clippy::too_many_arguments)]
/// Reapply the destination's native classifier and global routing for an SMTP
/// local redirect, using the original verified ingress rather than its headers.
pub(crate) async fn route_sieve_redirect(
    routing: &crate::sieve::delivery::Routing<'_>,
    account: &db::account::Account,
    from: &str,
    to: &str,
    data: &[u8],
) -> Result<(mds::ContainerId, Vec<u8>, bool)> {
    let state = routing.state;
    let (verdict, score) = if account.spam_enabled {
        match classify_inbound(
            state,
            account,
            from,
            &[to.to_string()],
            routing.remote_ip,
            routing.raw_data,
            routing.verify,
            routing.ingress.is_local_auth(),
        )
        .await
        {
            Ok((verdict, score, _)) => (Some(verdict), Some(score)),
            Err(error) => {
                tracing::warn!(%error,account=account.id,"redirect classification failed");
                (None, None)
            }
        }
    } else {
        (None, None)
    };
    let message = MessageParser::default()
        .parse(data)
        .ok_or_else(|| anyhow::anyhow!("redirect message parse error"))?;
    let filter = run_inbound_filter(
        state.config.inbound_filter.as_deref(),
        from,
        to,
        message.subject().unwrap_or(""),
        &render_header_from(&message),
        verdict.as_deref().unwrap_or("HAM"),
        score.unwrap_or(0.0),
        false,
        "",
        "",
        message.attachment_count() as i64,
        routing.raw_data.len() as i64,
        filter_auth(routing.ingress, routing.verify, routing.remote_ip),
    )
    .await;
    let spam = verdict.as_deref() == Some("SPAM");
    let ms = state.mailstore.clone();
    let id = account.id;
    let target = tokio::task::spawn_blocking(move || -> Result<_> {
        if let Some(name) = filter {
            let (name, closed) = filter_target_policy(&name);
            if let Some(target) = ms.mailbox_by_name(id, name)? {
                return Ok(target);
            }
            if closed {
                return ms
                    .mailbox_by_role(id, MailboxRole::Junk)?
                    .ok_or_else(|| anyhow::anyhow!("guard target and Junk missing"));
            }
        } else if spam && let Some(target) = ms.mailbox_by_role(id, MailboxRole::Junk)? {
            return Ok(target);
        }
        ms.mailbox_by_role(id, MailboxRole::Inbox)?
            .ok_or_else(|| anyhow::anyhow!("redirect recipient has no Inbox"))
    })
    .await??;
    Ok((
        target,
        crate::sieve::delivery::stamp_spam(
            data,
            verdict.as_deref().unwrap_or("UNKNOWN"),
            score.unwrap_or(0.0),
        ),
        spam,
    ))
}

async fn legacy_vacation(
    db: &crate::db::Db,
    account: i32,
) -> Result<Option<db::vacation::VacationResponse>> {
    if crate::sieve::store::active(db, account).await?.is_some() {
        return Ok(None);
    }
    db::vacation::is_active(&db.conn, account).await
}

// A failed guard read must suppress this attempt. Treating it as guarded skips
// the legacy stamp, so a later successful unguarded read could send a duplicate.
async fn legacy_reply_due(db: &crate::db::Db, account: i32, from: &str) -> bool {
    match crate::submission_guard::is_guarded(db, account).await {
        Ok(true) => true, // reserve_automatic_reply owns guarded suppression
        Ok(false) => matches!(
            db::vacation::mark_reply_if_due(&db.conn, account, from).await,
            Ok(true)
        ),
        Err(error) => {
            tracing::warn!(%error, account, "Legacy vacation guard lookup failed; reply suppressed");
            false
        }
    }
}

fn filter_target_policy(name: &str) -> (&str, bool) {
    name.strip_prefix("junk-if-missing:")
        .map_or((name, false), |n| (n, true))
}

/// Local queue entries retain the envelope, not the submitting login or socket.
/// Never infer AUTH_USER from FROM (which may be an authorised alias), or trust
/// authentication headers supplied in the blob. Unknown facts stay empty/none.
pub(crate) async fn local_filter_target(
    db: &crate::db::Db,
    store: &Arc<crate::mailstore::SqliteMailStore>,
    account: i32,
    from: &str,
    to: &str,
    data: &[u8],
) -> Result<mds::ContainerId> {
    let message = MessageParser::default()
        .parse(data)
        .ok_or_else(|| anyhow::anyhow!("local message parse error"))?;
    let target = run_inbound_filter(
        db.inbound_filter.as_deref(),
        from,
        to,
        message.subject().unwrap_or(""),
        &render_header_from(&message),
        "UNKNOWN",
        0.0,
        false,
        "",
        "",
        message.attachment_count() as i64,
        data.len() as i64,
        vec![
            ("AUTH", "local-auth".into()),
            ("AUTH_USER", "".into()),
            ("SPF", "none".into()),
            ("DKIM", "none".into()),
            ("DMARC", "none".into()),
            ("REMOTE_IP", "".into()),
        ],
    )
    .await;
    let store = store.clone();
    tokio::task::spawn_blocking(move || {
        if let Some(target) = target {
            let (name, closed) = filter_target_policy(&target);
            if let Some(id) = store.mailbox_by_name(account, name)? {
                return Ok(id);
            }
            if closed {
                return store
                    .mailbox_by_role(account, MailboxRole::Junk)?
                    .ok_or_else(|| anyhow::anyhow!("guard target and Junk missing"));
            }
        }
        store
            .mailbox_by_role(account, MailboxRole::Inbox)?
            .ok_or_else(|| anyhow::anyhow!("local recipient has no Inbox"))
    })
    .await?
}

#[cfg(test)]
#[path = "inbound/auth_timeout_tests.rs"]
mod auth_timeout_tests;

#[cfg(test)]
mod doorway_tests {
    use super::*;

    /// Fri, 1 Jan 2027 10:00:00 +0000
    const ARRIVED: i64 = 1_798_797_600;

    #[test]
    fn empty_envelope_sender_excludes_verified_from_even_with_passing_dkim() {
        let data = b"From: alice@example.com\r\nTo: bob@example.org\r\nDate: Fri, 1 Jan 2027 09:59:00 +0000\r\n\r\nBody";
        let mut verify = synthesize_temperror_verify(
            "mail.example.org",
            "192.0.2.1".parse().unwrap(),
            "",
            "example.com",
        );
        verify.dkim.overall = DkimOutcome::Pass;
        verify
            .dkim
            .signatures
            .push(maild_auth::DkimSignatureResult {
                d: "example.com".into(),
                s: "test".into(),
                result: maild_auth::DkimSignatureOutcome::Pass,
                signed_headers: ["From", "To", "Cc", "Subject", "Date"]
                    .map(String::from)
                    .to_vec(),
            });
        assert_eq!(
            mx_verified_from(&verify, "alice@example.com", data, data, ARRIVED),
            Some(VerifiedFrom {
                address: "alice@example.com".into(),
                how: VerificationMethod::Dkim,
            })
        );
        assert_eq!(mx_verified_from(&verify, "", data, data, ARRIVED), None);
    }

    #[test]
    fn verified_from_requires_exact_domain_and_one_covering_signature() {
        use VerificationMethod::{Dkim, Spf};
        let mut verify = synthesize_temperror_verify(
            "mail.example.com",
            "192.0.2.1".parse().unwrap(),
            "bounce@example.com",
            "example.com",
        );
        let data = b"From: Owner <User@News.Example.COM>\r\nTo: me@example.org\r\nDate: Fri, 1 Jan 2027 09:59:00 +0000\r\n\r\nBody";
        let message = MessageParser::default().parse_headers(data).unwrap();
        let from = canonical_single_from(&message).unwrap();
        assert_eq!(from, "user@news.example.com");
        let method = |result: &VerifyResult| external_method(result, &from, data, ARRIVED);
        verify.spf = SpfCheck::MailFrom {
            result: SpfResult::Pass,
            domain: "example.com".into(),
        };
        assert_eq!(method(&verify), None);
        verify.dkim.overall = DkimOutcome::Pass;
        let signature = |domain: &str, headers: &str| maild_auth::DkimSignatureResult {
            d: domain.into(),
            s: "test".into(),
            result: maild_auth::DkimSignatureOutcome::Pass,
            signed_headers: headers.split(':').map(String::from).collect(),
        };
        let domain = "news.example.com";
        verify.dkim.signatures = vec![
            signature("example.com", "from:to:cc:subject:date"),
            signature("sub.news.example.com", "from:to:cc:subject:date"),
            signature(domain, "from:cc:subject:date"),
            signature(domain, "from:to:subject:date"),
            signature(domain, "to:cc:subject:date"),
            signature(domain, "from:to:cc:date"),
            signature(domain, "from:to:cc:subject"),
        ];
        assert_eq!(method(&verify), None);
        verify.spf = SpfCheck::MailFrom {
            result: SpfResult::Pass,
            domain: domain.into(),
        };
        assert_eq!(method(&verify), Some(Spf));
        verify
            .dkim
            .signatures
            .push(signature(domain, "FROM:to:Cc:SUBJECT:Date"));
        assert_eq!(method(&verify), Some(Dkim));
        let extra = b"From: user@news.example.com\r\nTo: one@example.org\r\nTo: two@example.org\r\nDate: Fri, 1 Jan 2027 09:59:00 +0000\r\n\r\nBody";
        assert_eq!(external_method(&verify, &from, extra, ARRIVED), Some(Spf));

        // What decides how the body is read must be signed, each line of it.
        let mail = |lines: &str| {
            format!(
                "From: user@news.example.com\r\nTo: one@example.org\r\nDate: Fri, 1 Jan 2027 09:59:00 +0000\r\n{lines}\r\nBody"
            )
        };
        let read = |verify: &VerifyResult, lines: &str| {
            external_method(verify, &from, mail(lines).as_bytes(), ARRIVED)
        };
        assert_eq!(read(&verify, ""), Some(Dkim));
        for (line, name) in [
            ("Content-Type: text/html\r\n", "content-type"),
            (
                "Content-Transfer-Encoding: base64\r\n",
                "content-transfer-encoding",
            ),
            (
                "Content-Disposition: attachment; filename=\"note\"\r\n",
                "content-disposition",
            ),
            ("Sender: Boss <boss@example.org>\r\n", "sender"),
            ("Bcc: three@example.org\r\n", "bcc"),
        ] {
            assert_eq!(read(&verify, line), Some(Spf), "{name}");
            let covers = format!("from:to:cc:subject:date:{name}");
            let mut covered = verify.clone();
            covered.dkim.signatures = vec![signature(domain, &covers)];
            assert_eq!(read(&covered, line), Some(Dkim), "{name}");
            assert_eq!(read(&covered, &line.repeat(2)), Some(Spf), "{name}");
            // One signature alone covers all of it, not two together.
            covered.dkim.signatures = vec![
                signature(domain, "from:to:cc:subject:date"),
                signature(domain, &format!("from:date:{name}")),
            ];
            assert_eq!(read(&covered, line), Some(Spf), "{name}");
        }
        assert_eq!(read(&verify, "MIME-Version: 1.0\r\n"), Some(Dkim));

        // A signature is believed for a week.
        let sent = ARRIVED - 60;
        for (arrived, how) in [
            (sent + 7 * 86_400, Dkim),
            (sent + 7 * 86_400 + 1, Spf),
            (sent - 86_400, Dkim),
            (sent - 86_401, Spf),
        ] {
            assert_eq!(
                external_method(&verify, &from, data, arrived),
                Some(how),
                "{arrived}"
            );
        }
        for date in ["", "Date: soon\r\n"] {
            let undated =
                format!("From: user@news.example.com\r\nTo: one@example.org\r\n{date}\r\nBody");
            let how = external_method(&verify, &from, undated.as_bytes(), ARRIVED);
            assert_eq!(how, Some(Spf), "{date}");
        }
    }

    #[tokio::test]
    async fn real_dkim_requires_unambiguous_headers_and_signed_subject() {
        use maild_auth::{
            Canon, DkimAlgorithm, DkimSignerConfig, Domain, HeaderSpec, MailAuthSigner, Signer,
        };

        enum FixtureDkim {
            Pass,
            NoHeaders,
            Any,
        }
        use FixtureDkim::{Any, NoHeaders, Pass};

        let raw = b"From: Alice <alice@example.org>\r\nTo: bob@example.org\r\nDate: Fri, 1 Jan 2027 09:59:00 +0000\r\nSubject: Example\r\n\twith folding\r\n\r\nBody\r\n";
        let domain = Domain::new("example.org");
        for sign_subject in [false, true] {
            let mut headers = vec![
                HeaderSpec::Single("From".into()),
                HeaderSpec::Single("To".into()),
                HeaderSpec::Single("Cc".into()),
                HeaderSpec::Single("Date".into()),
            ];
            if sign_subject {
                headers.push(HeaderSpec::Single("Subject".into()));
            }
            let signer = MailAuthSigner::new(vec![DkimSignerConfig {
                domain: domain.clone(),
                selector: "2026a".into(),
                algorithm: DkimAlgorithm::RsaSha256,
                private_key_pem: zeroize::Zeroizing::new(
                    include_bytes!(
                        "../../crates/maild-auth/tests/fixtures/ring-rsa-test-pkcs8.pem.txt"
                    )
                    .to_vec(),
                ),
                canonicalization: (Canon::Relaxed, Canon::Relaxed),
                headers_to_sign: headers,
                active_for_signing: true,
                allow_body_length_tag: false,
            }]);
            let mut signed = raw.to_vec();
            signer.sign_dkim(&mut signed, &domain).await.unwrap();
            let end = signed.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 2;
            let insert_at =
                |offset: usize, line: &[u8]| [&signed[..offset], line, &signed[offset..]].concat();
            let variants = if sign_subject {
                let prepend = |line: &[u8]| insert_at(0, line);
                let append = |line: &[u8]| insert_at(end, line);
                let hidden_fields =
                    String::from_utf8(prepend(b"Subject: Other\r\nTo: other@example.org\r\n"))
                        .unwrap()
                        .replace("\r\nTo: bob@", "\r\nResent-Date: -Z\r\nTo: bob@")
                        .replace(
                            "\r\nSubject: Example",
                            "\r\nResent-Date: -Z\r\nSubject: Example",
                        )
                        .into_bytes();
                let trace = b"Received: from mail.example.org by mx.example.org; Fri, 1 Jan 2027 10:00:00 +0000\r\n"
                    .repeat(32);
                vec![
                    ("untouched", signed.clone(), Pass),
                    ("folded with trace fields", append(&trace), Pass),
                    (
                        "a second date",
                        append(b"Date: Fri, 1 Jan 2027 09:59:00 +0000\r\n"),
                        Any,
                    ),
                    (
                        "a file name from somebody else",
                        append(b"Content-Disposition: attachment; filename=\"note\"\r\n"),
                        Pass,
                    ),
                    (
                        "another reading of the body",
                        append(b"Content-Type: multipart/mixed; boundary=inner\r\n"),
                        Pass,
                    ),
                    (
                        "Cc before-colon space",
                        append(b"Cc : bob@example.org\r\n"),
                        Pass,
                    ),
                    (
                        "To before-colon tab",
                        append(b"To\t: bob@example.org\r\n"),
                        Pass,
                    ),
                    (
                        "Subject before-colon space",
                        append(b"Subject : Example\r\n"),
                        Pass,
                    ),
                    (
                        "other before-colon space",
                        append(b"X-Note : example\r\n"),
                        Any,
                    ),
                    ("folded first line", prepend(b"\tExample\r\n"), NoHeaders),
                    ("missing colon", append(b"Example\r\n"), Any),
                    ("bare CR", append(b"X-Note: one\rtwo\r\n"), Any),
                    ("bare LF", append(b"X-Note: one\n"), Any),
                    ("non-ASCII name", append(b"X-\xff: example\r\n"), Any),
                    ("non-ASCII value", append(b"X-Note: \xff\r\n"), Any),
                    ("empty name", append(b": Example\r\n"), Any),
                    (
                        "mbox separator",
                        prepend(b"From alice@example.org Thu Jan  1 00:00:00 2026\r\n"),
                        Any,
                    ),
                    ("CR before line end", append(b"X-Note: example\r\r\n"), Any),
                    (
                        "whitespace within name",
                        append(b"X-No te: example\r\n"),
                        Any,
                    ),
                    ("duplicate fields after obsolete zones", hidden_fields, Pass),
                ]
            } else {
                vec![("unsigned subject", signed, Pass)]
            };
            for (label, data, expected) in variants {
                let envelope = "alice@example.org";
                let mut verify = synthesize_temperror_verify(
                    "mail.example.org",
                    "192.0.2.1".parse().unwrap(),
                    envelope,
                    "example.org",
                );
                let dkim = maild_auth::verify_dkim_fixture(
                    &data,
                    "2026a._domainkey.example.org.",
                    include_bytes!("../../crates/maild-auth/tests/fixtures/ring-rsa-dkim.txt"),
                )
                .await;
                match expected {
                    NoHeaders => assert!(
                        matches!(dkim, Err(maild_auth::Error::Internal(ref error))
                            if error == "DKIM fixture has no headers"),
                        "{label}: {dkim:?}"
                    ),
                    Pass | Any => {
                        verify.dkim = dkim.unwrap_or_else(|error| panic!("{label}: {error}"));
                        if matches!(expected, Pass) {
                            assert_eq!(verify.dkim.overall, DkimOutcome::Pass, "{label}");
                        }
                    }
                }
                assert_eq!(
                    mx_verified_from(&verify, envelope, &data, &data, ARRIVED)
                        .map(|proof| proof.how),
                    matches!(label, "untouched" | "folded with trace fields")
                        .then_some(VerificationMethod::Dkim),
                    "{label}",
                );
            }
        }
    }

    #[test]
    fn verified_from_uses_an_a_label_for_an_idn_sender() {
        let envelope = "alice@xn--bcher-kva.example";
        let data = "From: ALICE@BÜCHER.example\r\nTo: bob@example.org\r\n\r\nBody".as_bytes();
        let mut verify = synthesize_temperror_verify(
            "mail.example.org",
            "192.0.2.1".parse().unwrap(),
            envelope,
            "example.org",
        );
        verify.spf = SpfCheck::MailFrom {
            result: SpfResult::Pass,
            domain: "xn--bcher-kva.example".into(),
        };
        assert_eq!(
            mx_verified_from(&verify, envelope, data, data, ARRIVED),
            Some(VerifiedFrom {
                address: envelope.into(),
                how: VerificationMethod::Spf,
            })
        );
    }

    #[test]
    fn guarded_reply_proof_binds_spf_and_dkim_to_envelope_domain() {
        let from = "mc@example.com";
        let mut verify = synthesize_temperror_verify(
            "mail.example.com",
            "192.0.2.1".parse().unwrap(),
            from,
            "other.example",
        );
        assert!(!reply_sender_verified(&verify, from));
        verify.spf = SpfCheck::MailFrom {
            result: SpfResult::Pass,
            domain: "attacker.example".into(),
        };
        assert!(!reply_sender_verified(&verify, from));
        verify.spf = SpfCheck::MailFrom {
            result: SpfResult::Pass,
            domain: "EXAMPLE.COM.".into(),
        };
        assert!(reply_sender_verified(&verify, from));
        verify.spf = SpfCheck::Helo {
            result: SpfResult::Pass,
            domain: "example.com".into(),
        };
        assert!(!reply_sender_verified(&verify, from));
        verify.dkim.overall = DkimOutcome::Pass;
        verify.dkim.signatures = vec![maild_auth::DkimSignatureResult {
            signed_headers: vec![],
            d: "attacker.example".into(),
            s: "test".into(),
            result: maild_auth::DkimSignatureOutcome::Pass,
        }];
        assert!(!reply_sender_verified(&verify, from));
        verify.dkim.signatures[0].d = "example.com".into();
        assert!(reply_sender_verified(&verify, from));
        verify.dkim.signatures[0].result = maild_auth::DkimSignatureOutcome::Fail;
        assert!(!reply_sender_verified(&verify, from));
    }

    #[tokio::test]
    async fn missing_domain_spf_policy_is_not_opted_in() -> Result<()> {
        let runtime = Arc::new(::props::Runtime::new(
            "maild",
            crate::props::domains::spec(::props::Hooks::noop()),
            Arc::new(::props::MemoryStore::new("maild")),
        ));
        let mut value = crate::props::domains::defaults_value("example.com");
        if let ::props::value::PropValue::Object(obj) = &mut value {
            obj.remove("spf_policy");
        }
        runtime
            .set(
                ::props::RecordKey::collection(
                    crate::props::domains::namespace_name(),
                    "example.com",
                ),
                value,
                ::props::SetOpts {
                    expected_version: Some(::props::Version::zero()),
                    merge: ::props::MergeMode::Replace,
                    actor: ::props::Actor::service("test")?,
                    cause: None,
                    ts_ms: 0,
                },
            )
            .await?;
        assert!(!strict_own_domain(&runtime, "example.com").await?);
        Ok(())
    }
    async fn strict_spf_runtime() -> Result<Arc<::props::Runtime>> {
        let runtime = Arc::new(::props::Runtime::new(
            "maild",
            crate::props::domains::spec(::props::Hooks::noop()),
            Arc::new(::props::MemoryStore::new("maild")),
        ));
        let mut value = crate::props::domains::defaults_value("example.com");
        if let ::props::value::PropValue::Object(obj) = &mut value {
            obj.insert(
                "spf_policy".into(),
                ::props::value::PropValue::String("strict".into()),
            );
        }
        runtime
            .set(
                ::props::RecordKey::collection(
                    crate::props::domains::namespace_name(),
                    "example.com",
                ),
                value,
                ::props::SetOpts {
                    expected_version: Some(::props::Version::zero()),
                    merge: ::props::MergeMode::Replace,
                    actor: ::props::Actor::service("guard-test")?,
                    cause: None,
                    ts_ms: 0,
                },
            )
            .await?;
        Ok(runtime)
    }

    #[tokio::test]
    async fn same_node_submission_records_session_auth_despite_spf_fail() -> Result<()> {
        let runtime = strict_spf_runtime().await?;
        let host = "mail.example.com";
        let from = "alice@example.com";
        let raw = b"From: alice@example.com\r\nTo: bob@example.com\r\n\r\nlocal mail";
        let mut verify = synthesize_temperror_verify(host, "127.0.0.1".parse()?, from, host);
        verify.spf = SpfCheck::MailFrom {
            result: SpfResult::Fail,
            domain: "example.com".into(),
        };
        verify.authentication_results_header.rendered =
            format!("Authentication-Results: {host}; spf=fail smtp.mailfrom={from}\r\n");

        // The same envelope and verifier facts still fail strict MX delivery.
        let mx = IngressAuth::ExternalUnverified;
        let err = enforce_own_spf(&runtime, &mx, from, raw, &verify)
            .await
            .unwrap_err();
        assert_eq!(
            super::super::session::auth_policy_reply(&err),
            "550 5.7.1 ownDomainSpfFail"
        );
        assert!(ingress_results(&mx, host, &verify).contains("spf=fail"));

        let session = IngressAuth::LocalAuth {
            account_id: 1,
            email: from.into(),
        };
        enforce_own_spf(&runtime, &session, from, raw, &verify).await?;
        let message = String::from_utf8(ingress_message(&session, host, raw, &verify))?;
        assert!(!message.contains("spf=fail"), "{message}");
        assert_eq!(
            message,
            format!(
                "Authentication-Results: {host}; auth=pass smtp.auth={from}\r\n{}",
                std::str::from_utf8(raw)?
            )
        );
        Ok(())
    }

    #[tokio::test]
    async fn strict_own_domain_spf_proof_five() -> Result<()> {
        let runtime = strict_spf_runtime().await?;
        let ip = "192.0.2.1".parse()?;
        let mut verify =
            synthesize_temperror_verify("mail.example.com", ip, "mc@example.com", "forged.example");
        verify.spf = SpfCheck::MailFrom {
            result: SpfResult::Fail,
            domain: "example.com".into(),
        };
        let external = IngressAuth::ExternalUnverified;
        let raw = b"From: mc@example.com\r\nTo: cast@example.com\r\n\r\nforged";
        assert!(
            enforce_own_spf(&runtime, &external, "mc@example.com", raw, &verify)
                .await
                .unwrap_err()
                .is::<crate::sieve::delivery::Rejected>()
        );
        // A verifier failure for a different identity cannot be borrowed.
        assert!(
            enforce_own_spf(&runtime, &external, "other@example.org", raw, &verify)
                .await
                .is_ok()
        );
        assert!(
            enforce_own_spf(
                &runtime,
                &external,
                "mc@example.com",
                b"From: other@example.org\r\n\r\nx",
                &verify
            )
            .await
            .is_err()
        );
        assert!(
            enforce_own_spf(
                &runtime,
                &external,
                "other@example.org",
                b"From: other@example.org\r\n\r\nx",
                &verify
            )
            .await
            .is_ok()
        );
        let local = IngressAuth::LocalAuth {
            account_id: 1,
            email: "mc@example.com".into(),
        };
        enforce_own_spf(&runtime, &local, "mc@example.com", raw, &verify).await?;
        verify.spf = SpfCheck::Helo {
            result: SpfResult::Fail,
            domain: "example.com".into(),
        };
        assert!(
            enforce_own_spf(&runtime, &external, "", raw, &verify)
                .await
                .is_err()
        );
        assert!(
            enforce_own_spf(&runtime, &external, "other@example.org", raw, &verify)
                .await
                .is_err()
        );
        verify.spf = SpfCheck::MailFrom {
            result: SpfResult::Fail,
            domain: "example.org".into(),
        };
        for raw in [
            b"From: mc@example.com\r\n\r\nx".as_slice(),
            b"From: mc@example.com, other@example.org\r\n\r\nx".as_slice(),
            b"From: Team: mc@example.com, other@example.org;\r\n\r\nx".as_slice(),
            b"From: mc@example.com\r\nFrom: other@example.org\r\n\r\nx".as_slice(),
        ] {
            enforce_own_spf(&runtime, &external, "other@example.org", raw, &verify).await?;
            let message = MessageParser::default().parse(raw).unwrap();
            let rendered = render_header_from(&message);
            assert!(rendered.contains("mc@example.com"), "{rendered}");
            if raw.windows(17).any(|w| w == b"other@example.org") {
                assert!(rendered.contains("other@example.org"), "{rendered}");
            }
        }
        verify.spf = SpfCheck::MailFrom {
            result: SpfResult::Pass,
            domain: "example.com".into(),
        };
        enforce_own_spf(&runtime, &external, "mc@example.com", raw, &verify).await?;
        let calls = std::sync::atomic::AtomicUsize::new(0);
        for (from, ehlo) in [
            ("other@example.org", "example.com"),
            ("", "other.example"),
            ("mc@sub.example.com", "example.com"),
        ] {
            token_spf_preflight(&runtime, &external, from, ehlo, raw, || async {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(verify.clone())
            })
            .await?;
        }
        // The actual pre-250 verifier seam is observed, without a timing assertion.
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        token_spf_preflight(
            &runtime,
            &external,
            "mc@example.com",
            "other.example",
            raw,
            || async {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(verify.clone())
            },
        )
        .await?;
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        verify.spf = SpfCheck::MailFrom {
            result: SpfResult::Fail,
            domain: "EXAMPLE.COM.".into(),
        };
        assert!(
            enforce_own_spf(&runtime, &external, "mc@example.com.", raw, &verify)
                .await
                .is_err()
        );
        assert!(
            enforce_own_spf(&runtime, &external, "", raw, &verify)
                .await
                .is_err(),
            "inconsistent verifier identity must fail closed"
        );
        verify.spf = SpfCheck::Helo {
            result: SpfResult::Fail,
            domain: "EXAMPLE.COM.".into(),
        };
        assert!(
            enforce_own_spf(&runtime, &external, "", raw, &verify)
                .await
                .is_err()
        );
        Ok(())
    }
}

#[cfg(test)]
mod lane_a_tests {
    use super::*;

    #[tokio::test]
    async fn group_from_claims_on_both_paths() -> Result<()> {
        let runtime = own_runtime("example.org", "enforce", false).await?;
        let external = IngressAuth::ExternalUnverified;
        for raw in [
            "From: list: a@example.org;\r\n\r\nx",
            "From: list: a@example.org, b@passing.example.com;\r\n\r\nx",
        ] {
            let v = pass_for("passing.example.com");
            assert!(
                enforce_own_dmarc(&runtime, &external, raw.as_bytes(), &v)
                    .await
                    .is_err(),
                "group own claim escaped delivery"
            );
            assert!(
                token_spf_preflight(
                    &runtime,
                    &external,
                    "b@passing.example.com",
                    "passing.example.com",
                    raw.as_bytes(),
                    || async { Ok(v.clone()) }
                )
                .await
                .is_err(),
                "group own claim escaped preflight"
            );
        }
        let empty = b"From: undisclosed:;\r\n\r\nx";
        enforce_own_dmarc(&runtime, &external, empty, &verify()).await?;
        token_spf_preflight(
            &runtime,
            &external,
            "b@passing.example.com",
            "passing.example.com",
            empty,
            || async { anyhow::bail!("empty group made a claim") },
        )
        .await?;
        Ok(())
    }

    #[tokio::test]
    async fn enforce_requires_published_dmarc_even_with_spf_pass() -> Result<()> {
        let runtime = own_runtime("example.org", "enforce", false).await?;
        let raw = b"From: a@example.org\r\n\r\nx";
        let external = IngressAuth::ExternalUnverified;
        let mut v = pass_for("example.org");
        // The mapping regression independently proves no-record + SPF Pass
        // yields None; that mapped outcome cannot bypass this gate.
        v.dmarc.outcome = DmarcOutcome::None;
        v.authentication_results_header
            .dmarc
            .as_mut()
            .unwrap()
            .result = DmarcOutcome::None;
        v.spf = SpfCheck::MailFrom {
            result: SpfResult::Pass,
            domain: "example.org".into(),
        };
        let err = enforce_own_dmarc(&runtime, &external, raw, &v)
            .await
            .unwrap_err();
        assert!(super::super::session::auth_policy_reply(&err).starts_with("550"));
        let err = token_spf_preflight(
            &runtime,
            &external,
            "a@example.org",
            "example.org",
            raw,
            || async { Ok(v.clone()) },
        )
        .await
        .unwrap_err();
        assert!(super::super::session::auth_policy_reply(&err).starts_with("550"));
        Ok(())
    }

    #[tokio::test]
    async fn token_preflight_defers_on_a_previously_aborting_deadline() -> Result<()> {
        let runtime = own_runtime("example.org", "enforce", false).await?;
        let raw = b"From: a@example.org\r\n\r\nx";
        let external = IngressAuth::ExternalUnverified;
        let mut result = pass_for("example.org");
        enforce_own_dmarc(&runtime, &external, raw, &result).await?;
        result.first_non_spf_timeout = Some("arc");
        let error = token_spf_preflight(
            &runtime,
            &external,
            "a@example.org",
            "example.org",
            raw,
            || async { Ok(result) },
        )
        .await
        .unwrap_err();
        assert_eq!(
            super::super::session::auth_policy_reply(&error),
            "451 4.3.0 Authentication policy unavailable"
        );
        Ok(())
    }

    async fn own_runtime(
        domain: &str,
        mode: &str,
        subdomains: bool,
    ) -> Result<Arc<::props::Runtime>> {
        let runtime = Arc::new(::props::Runtime::new(
            "maild",
            crate::props::domains::spec(::props::Hooks::noop()),
            Arc::new(::props::MemoryStore::new("maild")),
        ));
        let mut value = crate::props::domains::defaults_value(domain);
        if let ::props::value::PropValue::Object(obj) = &mut value {
            obj.insert(
                "dmarc_policy".into(),
                ::props::value::PropValue::String(mode.into()),
            );
            obj.insert(
                "policy_subdomains".into(),
                ::props::value::PropValue::Bool(subdomains),
            );
        }
        runtime
            .set(
                ::props::RecordKey::collection(crate::props::domains::namespace_name(), domain),
                value,
                ::props::SetOpts {
                    expected_version: Some(::props::Version::zero()),
                    merge: ::props::MergeMode::Replace,
                    actor: ::props::Actor::service("test")?,
                    cause: None,
                    ts_ms: 0,
                },
            )
            .await?;
        Ok(runtime)
    }

    fn pass_for(domain: &str) -> VerifyResult {
        let mut v = verify();
        v.dmarc.outcome = DmarcOutcome::Pass;
        v.authentication_results_header.dmarc = Some(maild_auth::DmarcFields {
            result: DmarcOutcome::Pass,
            header_from: domain.into(),
        });
        v
    }

    #[test]
    fn smtp_auth_property_cannot_inject_results() {
        for (input, expected) in [
            ("a.b+tag@example.org", "a.b+tag@example.org"),
            ("x;y@example.org", "\"x;y@example.org\""),
            ("x y@example.org", "\"x y@example.org\""),
            ("x\"y@example.org", "\"x\\\"y@example.org\""),
            ("x\\y@example.org", "\"x\\\\y@example.org\""),
            (
                "\"quoted local\"@example.org",
                "\"\\\"quoted local\\\"@example.org\"",
            ),
        ] {
            let out = ingress_results(&local(input), "mail.example.org", &verify());
            assert_eq!(
                out,
                format!(
                    "Authentication-Results: mail.example.org; auth=pass smtp.auth={expected}\r\n"
                )
            );
        }
    }

    #[tokio::test]
    async fn multi_from_pass_is_scoped_to_claimed_domain() -> Result<()> {
        let runtime = own_runtime("example.org", "enforce", true).await?;
        let external = IngressAuth::ExternalUnverified;
        let mixed = b"From: a@passing.example.com, b@example.org\r\n\r\nx";
        let v = pass_for("passing.example.com");
        assert!(
            enforce_own_dmarc(&runtime, &external, mixed, &v)
                .await
                .is_err()
        );
        assert!(
            token_spf_preflight(
                &runtime,
                &external,
                "a@passing.example.com",
                "passing.example.com",
                mixed,
                || async { Ok(v.clone()) }
            )
            .await
            .is_err()
        );
        let same = b"From: a@example.org, b@example.org\r\n\r\nx";
        let v = pass_for("EXAMPLE.ORG.");
        enforce_own_dmarc(&runtime, &external, same, &v).await?;
        token_spf_preflight(
            &runtime,
            &external,
            "a@example.com",
            "example.com",
            same,
            || async { Ok(v.clone()) },
        )
        .await?;
        let display = b"From: \"user@example.org\" <x@evil.example>\r\n\r\nx";
        enforce_own_dmarc(&runtime, &external, display, &verify()).await?;
        token_spf_preflight(
            &runtime,
            &external,
            "x@evil.example",
            "evil.example",
            display,
            || async { anyhow::bail!("display name triggered verification") },
        )
        .await?;
        Ok(())
    }

    #[tokio::test]
    async fn own_claim_normalisation_on_both_paths() -> Result<()> {
        async fn check(
            runtime: &Arc<::props::Runtime>,
            domain: &str,
            canonical: &str,
        ) -> Result<()> {
            let raw = format!("From: a@{domain}\r\n\r\nx");
            let message = MessageParser::default()
                .parse_headers(raw.as_bytes())
                .unwrap();
            let claims = from_mailboxes(&message);
            let claimed = claims
                .first()
                .unwrap()
                .address()
                .unwrap()
                .rsplit_once('@')
                .unwrap()
                .1;
            assert_eq!(spf_domain(claimed).as_deref(), Some(canonical));
            assert!(
                own_policy(runtime, claimed, "dmarc_policy", "enforce").await?,
                "canonical policy record not found"
            );
            let mut v = verify();
            v.dmarc.outcome = DmarcOutcome::None;
            let external = IngressAuth::ExternalUnverified;
            let error = enforce_own_dmarc(runtime, &external, raw.as_bytes(), &v)
                .await
                .unwrap_err();
            assert_eq!(
                super::super::session::auth_policy_reply(&error),
                "550 5.7.1 ownDomainDmarcFail"
            );
            let calls = std::sync::atomic::AtomicUsize::new(0);
            let error = token_spf_preflight(
                runtime,
                &external,
                "x@example.com",
                "example.com",
                raw.as_bytes(),
                || async {
                    calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Ok(v.clone())
                },
            )
            .await
            .unwrap_err();
            assert_eq!(
                calls.load(std::sync::atomic::Ordering::SeqCst),
                1,
                "policy did not opt in"
            );
            assert_eq!(
                super::super::session::auth_policy_reply(&error),
                "550 5.7.1 ownDomainDmarcFail"
            );
            Ok(())
        }
        let runtime = own_runtime("example.org", "enforce", true).await?;
        for (domain, canonical) in [
            ("EXAMPLE.ORG", "example.org"),
            ("Sub.Example.Org", "sub.example.org"),
            ("EXAMPLE.ORG.", "example.org"),
            ("Sub.Example.Org.", "sub.example.org"),
        ] {
            check(&runtime, domain, canonical).await?;
        }
        let idn = own_runtime("xn--bcher-kva.example.org", "enforce", false).await?;
        check(&idn, "bücher.example.org", "xn--bcher-kva.example.org").await?;
        let mixed = own_runtime("xn--bcher-kva.example", "enforce", false).await?;
        check(&mixed, "Bücher.Example", "xn--bcher-kva.example").await?;
        Ok(())
    }

    #[tokio::test]
    async fn encoded_word_domain_is_literal_on_both_paths() -> Result<()> {
        let runtime = own_runtime("example.org", "enforce", false).await?;
        let raw = b"From: a@=?UTF-8?B?ZXhhbXBsZS5vcmc=?=\r\n\r\nx";
        let message = MessageParser::default().parse_headers(raw).unwrap();
        let claims = from_mailboxes(&message);
        assert_eq!(
            claims.first().unwrap().address(),
            Some("a@=?UTF-8?B?ZXhhbXBsZS5vcmc=?=")
        );
        assert_eq!(spf_domain("=?UTF-8?B?ZXhhbXBsZS5vcmc=?="), None);
        let external = IngressAuth::ExternalUnverified;
        enforce_own_dmarc(&runtime, &external, raw, &verify()).await?;
        token_spf_preflight(
            &runtime,
            &external,
            "x@example.com",
            "example.com",
            raw,
            || async { anyhow::bail!("encoded domain made a claim") },
        )
        .await?;
        Ok(())
    }

    #[test]
    fn synthetic_temperror_agrees_on_wire() {
        let v = verify();
        assert!(matches!(v.dmarc.outcome, DmarcOutcome::TempError));
        assert!(
            v.authentication_results_header
                .rendered
                .contains("\tdmarc=temperror ")
        );
        assert!(
            !v.authentication_results_header
                .rendered
                .contains("\tdmarc=none ")
        );
    }

    #[tokio::test]
    async fn own_dmarc_errors_defer_or_refuse() -> Result<()> {
        let runtime = own_runtime("example.org", "enforce", false).await?;
        let external = IngressAuth::ExternalUnverified;
        let raw = b"From: a@example.org\r\n\r\nx";
        for (outcome, code) in [
            (DmarcOutcome::TempError, "451"),
            (DmarcOutcome::PermError, "550"),
        ] {
            let mut v = verify();
            v.dmarc.outcome = outcome;
            let error = enforce_own_dmarc(&runtime, &external, raw, &v)
                .await
                .unwrap_err();
            assert!(super::super::session::auth_policy_reply(&error).starts_with(code));
            let error = token_spf_preflight(
                &runtime,
                &external,
                "a@example.com",
                "example.com",
                raw,
                || async { Ok(v.clone()) },
            )
            .await
            .unwrap_err();
            assert!(super::super::session::auth_policy_reply(&error).starts_with(code));
        }
        assert!(
            enforce_own_dmarc(&runtime, &external, &[], &verify())
                .await
                .is_err()
        );
        Ok(())
    }

    fn verify() -> VerifyResult {
        synthesize_temperror_verify(
            "mail.example.org",
            "192.0.2.1".parse().unwrap(),
            "a@example.org",
            "peer.example.org",
        )
    }
    fn local(email: &str) -> IngressAuth {
        IngressAuth::LocalAuth {
            account_id: 1,
            email: email.into(),
        }
    }
    #[test]
    fn local_auth_records_session_not_mx() {
        let result = verify();
        let out = ingress_message(
            &local("a@example.org"),
            "mail.example.org",
            b"From: a@example.org\r\n\r\nbody",
            &result,
        );
        let out = String::from_utf8(out).unwrap();
        assert!(out.starts_with(
            "Authentication-Results: mail.example.org; auth=pass smtp.auth=a@example.org\r\n"
        ));
        assert!(!out.contains("spf="));
    }
    #[test]
    fn forged_results_removed_on_both_ingresses() {
        let raw = b"Authentication-Results: MAIL.EXAMPLE.ORG; auth=pass\r\n\tsmtp.auth=other@example.org\r\nAuthentication-Results: peer.example.org; spf=pass\r\nFrom: a@example.org\r\n\r\nbody";
        for ingress in [local("a@example.org"), IngressAuth::ExternalUnverified] {
            let out = String::from_utf8(ingress_message(
                &ingress,
                "mail.example.org",
                raw,
                &verify(),
            ))
            .unwrap();
            assert!(
                !out.contains("other@example.org"),
                "forged account retained"
            );
            assert_eq!(
                out.to_ascii_lowercase()
                    .matches("authentication-results: mail.example.org;")
                    .count(),
                1
            );
            assert!(out.contains("Authentication-Results: peer.example.org; spf=pass\r\n"));
        }
    }
    #[test]
    fn local_account_header_sanitised_and_mx_fixture_unchanged() {
        let raw = b"X-Mix-Sieve-Hop: 9\r\nFrom: a@example.org\r\n\r\nbody\r\n";
        let verify = verify();
        let out = ingress_message(
            &local("a\r\n\0@example.org"),
            "mail.example.org",
            raw,
            &verify,
        );
        assert!(out.starts_with(
            b"Authentication-Results: mail.example.org; auth=pass smtp.auth=a@example.org\r\n"
        ));
        let mut old = verify
            .authentication_results_header
            .rendered
            .as_bytes()
            .to_vec();
        old.extend(crate::sieve::delivery::strip_hop(raw));
        assert_eq!(
            ingress_message(
                &IngressAuth::ExternalUnverified,
                "mail.example.org",
                raw,
                &verify
            ),
            old
        );
    }
    #[tokio::test]
    async fn own_dmarc_modes_alignment_and_wildcard() -> Result<()> {
        let external = IngressAuth::ExternalUnverified;
        let raw = b"From: a@sub.example.org\r\n\r\nx";
        for mode in ["enforce", "monitor", "off"] {
            for subdomains in [false, true] {
                let runtime = own_runtime("example.org", mode, subdomains).await?;
                let mut v = verify();
                assert_eq!(
                    enforce_own_dmarc(&runtime, &external, raw, &v)
                        .await
                        .is_err(),
                    mode == "enforce" && subdomains
                );
                let calls = std::sync::atomic::AtomicUsize::new(0);
                let preflight = token_spf_preflight(
                    &runtime,
                    &external,
                    "other@example.com",
                    "peer.example.com",
                    raw,
                    || async {
                        calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        Ok(v.clone())
                    },
                )
                .await;
                let enforced = mode == "enforce" && subdomains;
                assert_eq!(preflight.is_err(), enforced);
                assert_eq!(
                    calls.load(std::sync::atomic::Ordering::SeqCst),
                    usize::from(enforced)
                );
                assert_eq!(
                    enforce_own_dmarc(&runtime, &external, b"From: a@example.org\r\n\r\nx", &v)
                        .await
                        .is_err(),
                    mode == "enforce"
                );
                enforce_own_dmarc(&runtime, &local("a@example.org"), raw, &v).await?;
                v = pass_for("sub.example.org");
                enforce_own_dmarc(&runtime, &external, raw, &v).await?;
            }
        }
        Ok(())
    }
}

fn filter_auth(
    ingress: &IngressAuth,
    verify: &VerifyResult,
    ip: IpAddr,
) -> Vec<(&'static str, String)> {
    use maild_auth::types::SpfCheck;
    let (auth, user) = match ingress {
        IngressAuth::LocalAuth { email, .. } => ("local-auth", email.as_str()),
        IngressAuth::ExternalUnverified => ("external", ""),
    };
    let spf = match &verify.spf {
        SpfCheck::MailFrom { result, .. } | SpfCheck::Helo { result, .. } => result,
    };
    let spf = match spf {
        SpfResult::Pass => "pass",
        SpfResult::Fail => "fail",
        SpfResult::SoftFail => "softfail",
        SpfResult::Neutral => "neutral",
        SpfResult::None => "none",
        SpfResult::TempError => "temperror",
        SpfResult::PermError => "permerror",
    };
    let dkim = match verify.dkim.overall {
        DkimOutcome::Pass => "pass",
        DkimOutcome::Fail => "fail",
        DkimOutcome::None => "none",
        DkimOutcome::TempError => "temperror",
        DkimOutcome::PermError => "permerror",
    };
    vec![
        ("AUTH", auth.into()),
        ("AUTH_USER", user.into()),
        ("SPF", spf.into()),
        ("DKIM", dkim.into()),
        ("DMARC", verify.dmarc.outcome.result_word().into()),
        ("REMOTE_IP", ip.to_string()),
    ]
}

/// Configured domains and explicitly opted-in subdomains. No DNS here.
pub(crate) fn spf_domain(domain: &str) -> Option<String> {
    // A single trailing root dot spells the same DNS identity. Do not relax
    // SMTP address syntax or accept multiple trailing dots.
    super::envelope::dns_domain(domain.strip_suffix('.').unwrap_or(domain))
}

pub(crate) async fn strict_own_domain(
    domains: &Arc<::props::Runtime>,
    domain: &str,
) -> Result<bool> {
    own_policy(domains, domain, "spf_policy", "strict").await
}

async fn own_policy(
    domains: &Arc<::props::Runtime>,
    domain: &str,
    field: &str,
    enforce: &str,
) -> Result<bool> {
    let Some(domain) = spf_domain(domain) else {
        return Ok(false);
    };
    let mut candidate = domain.as_str();
    loop {
        let key = ::props::record::RecordKey::collection(
            crate::props::domains::namespace_name(),
            candidate,
        );
        let record = match domains.store().get(&key).await {
            Ok(record) => record,
            Err(::props::store::StoreError::NotFound) => {
                let Some((_, parent)) = candidate.split_once('.') else {
                    return Ok(false);
                };
                candidate = parent;
                continue;
            }
            Err(error) => return Err(error.into()),
        };
        let view = crate::props::domains::view(&record.value)?;
        if !view.enabled || view.role != "authoritative" {
            return Ok(false);
        }
        let obj = record
            .value
            .value
            .as_object()
            .ok_or_else(|| anyhow::anyhow!("invalid domain policy"))?;
        if candidate != domain
            && obj.get("policy_subdomains") != Some(&::props::value::PropValue::Bool(true))
        {
            return Ok(false);
        }
        return match obj.get(field) {
            None => Ok(false),
            Some(::props::value::PropValue::String(s))
                if s == enforce
                    || s == "off"
                    || (field == "spf_policy" && s == "lenient")
                    || (field == "dmarc_policy" && s == "monitor") =>
            {
                Ok(s == enforce)
            }
            _ => anyhow::bail!("invalid domain authentication policy"),
        };
    }
}

/// Only session authentication bypasses this check; header claims never do.
async fn enforce_own_dmarc(
    domains: &Arc<::props::Runtime>,
    ingress: &IngressAuth,
    data: &[u8],
    verify: &VerifyResult,
) -> Result<()> {
    if ingress.is_local_auth() {
        return Ok(());
    }
    let Some(message) = MessageParser::default().parse_headers(data) else {
        return Err(crate::sieve::delivery::Rejected("invalidFromHeaders".into()).into());
    };
    // Inspect every From mailbox: duplicate/multi-address From cannot hide an
    // authoritative claim behind an unrelated first address.
    for address in from_mailboxes(&message)
        .into_iter()
        .filter_map(|a| a.address())
    {
        if let Some((_, domain)) = address.rsplit_once('@')
            && own_policy(domains, domain, "dmarc_policy", "enforce").await?
        {
            // RFC 7489 §6.6.1 permits conservative handling of multi-From.
            // Require the evaluated From domain itself, not a pass borrowed
            // from another mailbox (or a naive public-suffix approximation).
            let evaluated = verify
                .authentication_results_header
                .dmarc
                .as_ref()
                .and_then(|d| spf_domain(&d.header_from));
            if dmarc_aligned_pass(verify) && evaluated == spf_domain(domain) {
                continue;
            }
            if matches!(verify.dmarc.outcome, DmarcOutcome::TempError) {
                anyhow::bail!("ownDomainDmarcTempError");
            }
            // Permerror is no aligned pass and is permanently refused.
            return Err(crate::sieve::delivery::Rejected("ownDomainDmarcFail".into()).into());
        }
    }
    Ok(())
}

/// Header From alignment belongs to DMARC, not this SPF identity check.
pub(crate) async fn enforce_own_spf(
    domains: &Arc<::props::Runtime>,
    ingress: &IngressAuth,
    from: &str,
    _data: &[u8],
    verify: &VerifyResult,
) -> Result<()> {
    if ingress.is_local_auth() {
        return Ok(());
    }
    let domain = match &verify.spf {
        SpfCheck::MailFrom {
            result: SpfResult::Fail,
            ..
        } if from.is_empty() => {
            anyhow::bail!(
                "SPF verifier returned a failed MAIL FROM identity for an empty reverse path"
            );
        }
        SpfCheck::MailFrom {
            result: SpfResult::Fail,
            domain,
        } if !from.is_empty() => {
            let claimed = from.rsplit_once('@').and_then(|(_, d)| spf_domain(d));
            if claimed != spf_domain(domain) {
                return Ok(());
            }
            domain
        }
        SpfCheck::Helo {
            result: SpfResult::Fail,
            ..
        } if !from.is_empty() => anyhow::bail!(
            "SPF verifier returned a failed HELO identity for a non-empty reverse path"
        ),
        SpfCheck::Helo {
            result: SpfResult::Fail,
            domain,
        } if from.is_empty() => domain,
        _ => return Ok(()),
    };
    if strict_own_domain(domains, domain).await? {
        return Err(crate::sieve::delivery::Rejected("ownDomainSpfFail".into()).into());
    }
    Ok(())
}

/// The verifier closure is never called for non-opted-in senders. In particular,
/// token validity cannot influence this decision or trigger pre-250 DNS work.
/// Header-From DMARC enforcement opts in independently of envelope SPF.
/// Own strict domains opted in: their pre-250 verification reveals only that
/// the sender claimed our strict domain, never whether the recipient token exists.
pub(crate) async fn token_spf_preflight<F, Fut>(
    domains: &Arc<::props::Runtime>,
    ingress: &IngressAuth,
    from: &str,
    ehlo: &str,
    data: &[u8],
    verify: F,
) -> Result<()>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<VerifyResult>>,
{
    if ingress.is_local_auth() {
        return Ok(());
    }
    let domain = if from.is_empty() {
        Some(ehlo)
    } else {
        from.rsplit_once('@').map(|(_, d)| d)
    };
    let Some(domain) = domain else {
        return Ok(());
    };
    let mut opted_in = strict_own_domain(domains, domain).await?;
    if let Some(message) = MessageParser::default().parse_headers(data) {
        for address in from_mailboxes(&message)
            .into_iter()
            .filter_map(|a| a.address())
        {
            if let Some((_, d)) = address.rsplit_once('@') {
                opted_in |= own_policy(domains, d, "dmarc_policy", "enforce").await?;
            }
        }
    }
    if !opted_in {
        return Ok(());
    }
    let started = std::time::Instant::now();
    let result = verify().await;
    tracing::info!(
        metric = "maild.token_pre250_auth",
        elapsed_us = started.elapsed().as_micros() as u64,
        message_bytes = data.len(),
        verifier_call_succeeded = result.is_ok(),
        "token pre-250 DNS and signature/hash work"
    );
    let result = result?;
    if let Some(check) = result.first_non_spf_timeout {
        return Err(maild_auth::Error::DnsTimeout(check.into()).into());
    }
    enforce_own_spf(domains, ingress, from, data, &result).await?;
    enforce_own_dmarc(domains, ingress, data, &result).await
}

async fn run_inbound_filter(
    filter_path: Option<&str>,
    from: &str,
    to: &str,
    subject: &str,
    header_from: &str,
    spam_verdict: &str,
    spam_score: f64,
    vtoken_valid: bool,
    vtoken_user: &str,
    vtoken_service: &str,
    attachment_count: i64,
    message_size: i64,
    auth_facts: Vec<(&'static str, String)>,
) -> Option<String> {
    let filter_path = filter_path?;

    let source = match std::fs::read_to_string(filter_path) {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!(path = %filter_path, error = %e, "Failed to read inbound filter script");
            return None;
        }
    };

    // Parse + execute on blocking thread (Mix evaluator is !Send)
    let from = from.to_string();
    let to = to.to_string();
    let subject = subject.to_string();
    let header_from = header_from.to_string();
    let spam_verdict = spam_verdict.to_string();
    let vtoken_user = vtoken_user.to_string();
    let vtoken_service = vtoken_service.to_string();

    match tokio::task::spawn_blocking(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            let mut lexer = mix::lexer::Lexer::new(&source);
            let tokens = lexer.tokenize().map_err(|e| format!("{e}"))?;
            let mut parser = mix::parser::Parser::new(tokens, &source);
            let stmts = parser.parse_program().map_err(|e| format!("{e}"))?;

            let stdout = mix::evaluator::SharedBuf::new();
            let stderr = mix::evaluator::SharedBuf::new();
            let mut eval = mix::evaluator::Evaluator::with_output(
                Box::new(stdout.clone()),
                Box::new(stderr.clone()),
            );

            // Self-protection knobs (mirrors the webd embed in
            // webd/src/mix_handler.rs). The filter is operator-
            // authored/trusted, but it runs on the mail-delivery hot path
            // with attacker-influenced inputs (FROM/SUBJECT), so a buggy
            // or pathological filter must not be able to wedge a blocking
            // thread, balloon memory, or (without the gate) shell out.
            // The default recursion cap (16) already prevents a native-
            // stack-overflow SIGSEGV; add a wall-clock deadline +
            // collection caps to bound loops/allocations.
            eval.set_limits(mix::EvalLimits {
                recursion_limit: mix::DEFAULT_RECURSION_LIMIT,
                time_limit: Some(std::time::Duration::from_secs(
                    INBOUND_FILTER_TIME_LIMIT_SECS,
                )),
                max_list_len: Some(INBOUND_FILTER_MAX_COLLECTION_LEN),
                max_map_len: Some(INBOUND_FILTER_MAX_COLLECTION_LEN),
                max_string_len: Some(INBOUND_FILTER_MAX_STRING_BYTES),
            });
            // A routing filter inspects metadata and returns a mailbox
            // name; it legitimately may read a file (e.g. a denylist), so
            // allow Pure + FsRead and deny FsWrite/Network/Process/Env
            // (and the shell syntax they gate). Bus is not in the allowlist
            // and no Bus handler is installed, so send/emit are denied by
            // class (mix ≥ 0.89.0) — a catchable
            // CAPABILITY_DENIED, not the pre-0.89 silent no-op.
            eval.set_capability_policy(std::rc::Rc::new(mix::CategoryAllowList::new(&[
                mix::CapabilityClass::FsRead,
            ])));

            for (key, value) in auth_facts {
                eval.set_global(key, mix::value::Value::String(value));
            }
            // Inject email metadata as Mix globals
            eval.set_global("FROM", mix::value::Value::String(from));
            eval.set_global("TO", mix::value::Value::String(to));
            eval.set_global("SUBJECT", mix::value::Value::String(subject));
            eval.set_global("HEADER_FROM", mix::value::Value::String(header_from));
            eval.set_global("SPAM_VERDICT", mix::value::Value::String(spam_verdict));
            eval.set_global("SPAM_SCORE", mix::value::Value::Number(spam_score));

            // vtoken context (Rust did the parse/lookup/PIN-validation; the
            // filter only reads the verdict — it never touches the registry).
            eval.set_global("VTOKEN_VALID", mix::value::Value::Bool(vtoken_valid));
            eval.set_global("VTOKEN_USER", mix::value::Value::String(vtoken_user));
            eval.set_global("VTOKEN_SERVICE", mix::value::Value::String(vtoken_service));

            // F3 caps inputs: attachment count + received message size (bytes).
            // Whole-number i64 → an exact JSON-integer-clean Mix Number.
            eval.set_global(
                "ATTACHMENT_COUNT",
                mix::value::Value::Number(attachment_count as f64),
            );
            eval.set_global(
                "MESSAGE_SIZE",
                mix::value::Value::Number(message_size as f64),
            );

            match eval.execute(&stmts).await {
                Ok(mut val) => {
                    // Check return value first, then stdout. `Value`
                    // implements `Drop` (mix ≥ 0.16.3, stack-safe nested
                    // drop), so the inner String can't be moved out by
                    // value — take it from a `&mut` binding instead.
                    match &mut val {
                        mix::value::Value::String(s) if !s.is_empty() => {
                            Ok(Some(std::mem::take(s)))
                        }
                        _ => {
                            let out = stdout.to_string_lossy().trim().to_string();
                            if out.is_empty() {
                                Ok(None)
                            } else {
                                Ok(Some(out))
                            }
                        }
                    }
                }
                Err(e) => Err(format!("{e}")),
            }
        })
    })
    .await
    {
        Ok(Ok(result)) => result,
        Ok(Err(e)) => {
            tracing::warn!(path = %filter_path, error = %e, "Inbound filter script failed");
            None
        }
        Err(e) => {
            tracing::warn!(error = %e, "Inbound filter task panicked");
            None
        }
    }
}

/// Run rules → bayesian against one recipient. Returns
/// `(verdict_str, score)` where `verdict_str` is `"SPAM"` or `"HAM"` —
/// the values the existing JMAP schema and Mix filter pipeline expect.
#[allow(clippy::too_many_arguments)]
async fn classify_inbound(
    state: &SmtpState,
    account: &db::account::Account,
    mail_from: &str,
    rcpt_to: &[String],
    peer_ip: IpAddr,
    data: &[u8],
    verify_result: &maild_auth::VerifyResult,
    sender_authenticated: bool,
) -> anyhow::Result<(String, f64, ClassifyDetails)> {
    if sender_authenticated {
        tracing::debug!(
            "authenticated submission: mail-auth hard-fail rules disabled for this message (other rules and bayes still run)"
        );
    }

    // Stringify the existing i32 account id to match the bayesian
    // backend's per-account on-disk layout (`<base>/<id>/...`).
    let account_id = AccountId::new(account.id.to_string());
    // the props contract Phase 2 — resolve per-account overrides from the
    // property substrate. Absence / tombstone returns
    // `AccountOverrides::default()` inside the helper (preserves the
    // pre- behaviour); any other storage error is logged and the
    // delivery path falls back to defaults so a substrate hiccup
    // never blocks inbound mail.
    let overrides = crate::props::account_overrides::read_account_overrides_by_email(
        &state.overrides_runtime,
        &account.email,
    )
    .await
    .unwrap_or_else(|e| {
        tracing::warn!(
            target: "maild::smtp::inbound",
            error = %e, email = %account.email,
            "account_overrides read failed; defaulting to empty"
        );
        AccountOverrides::default()
    });
    let rule_ctx = RuleContext {
        peer_ip,
        envelope_from: mail_from,
        envelope_to: rcpt_to,
        message: data,
        mail_auth: verify_result,
        sender_authenticated,
        account: &account_id,
        overrides: &overrides,
    };

    let rule_verdict = state
        .rule_engine
        .classify(&rule_ctx)
        .await
        .map_err(|e| anyhow::anyhow!("rules classify: {e}"))?;
    state.rule_stats.record(&rule_verdict);
    let source = verdict_source(&rule_verdict);

    let (rules_score, matched_rules) = match &rule_verdict {
        RuleVerdict::HardAccept { matched_rules, .. } => {
            let details = ClassifyDetails {
                rules_verdict: VerdictShape::HardAccept,
                rules_score: 0.0,
                matched_rules: matched_rules.clone(),
                bayes_score: None,
                cold_start: None,
                source,
            };
            return Ok(("HAM".to_string(), 0.0, details));
        }
        RuleVerdict::HardJunk {
            score,
            matched_rules,
            ..
        } => {
            let details = ClassifyDetails {
                rules_verdict: VerdictShape::HardJunk,
                rules_score: *score,
                matched_rules: matched_rules.clone(),
                bayes_score: None,
                cold_start: None,
                source,
            };
            return Ok(("SPAM".to_string(), *score as f64, details));
        }
        RuleVerdict::Continue {
            score,
            matched_rules,
            ..
        } => (*score, matched_rules.clone()),
    };

    let classify_ctx = ClassifyContext {
        message: data,
        account: &account_id,
        rules_score,
        matched_rules: &matched_rules,
        trusted: false,
    };
    let bayes_verdict = state
        .classifier
        .classify(&classify_ctx)
        .await
        .map_err(|e| anyhow::anyhow!("bayes classify: {e}"))?;

    // The per-account threshold is the authority for Bayesian-path labels —
    // EXCEPT while the account is still cold. The classifier's own label is
    // otherwise ignored: its threshold is the engine default (0.95) and would
    // override a stricter per-account setting.
    //
    // Cold-start is the exception, and it is not cosmetic. An untrained corpus
    // returns the UNINFORMATIVE score 0.5 — "I have no evidence". The default
    // account threshold is also 0.5, and the test is `>=`, so 0.5 >= 0.5 labels
    // it SPAM: a brand-new account junks 100% of its mail, including the very
    // messages it needs in order to train out of cold-start. Found by inter-node
    // smoke testing on the WG mesh (2026-07-14): three of four cold nodes junked
    // every message at exactly score 0.50, while gamma — the one node with a
    // corpus — scored a real 0.38 and delivered to Inbox.
    //
    // The classifier already computes the guard for this (`cold_start` plus a
    // lenient threshold, 0.85); this path simply discarded it. Honour it: while
    // cold, take the MORE LENIENT of the two thresholds, so no-evidence lands in
    // the Inbox. Once trained, the per-account threshold resumes sole authority,
    // so a user who deliberately sets an aggressive threshold still gets it.
    let score_f64 = bayes_verdict.score as f64;
    let effective_threshold = if bayes_verdict.cold_start {
        account.spam_threshold.max(bayes_verdict.threshold as f64)
    } else {
        account.spam_threshold
    };
    let label = if score_f64 >= effective_threshold {
        "SPAM"
    } else {
        "HAM"
    };
    let details = ClassifyDetails {
        rules_verdict: VerdictShape::Continue,
        rules_score,
        matched_rules,
        bayes_score: Some(bayes_verdict.score),
        cold_start: Some(bayes_verdict.cold_start),
        source,
    };
    Ok((label.to_string(), score_f64, details))
}

/// Build the all-temperror fallback for a verifier error and for delivery
/// policies that previously received it on an aborted check.
///
/// Also used by the Bus `maild.rules.explain` action to synthesize the
/// `mail_auth: null` case — the spec says no DNS lookup is performed
/// for explain, so the synthesized all-temperror result stands in for
/// the normal verifier output.
pub(crate) fn synthesize_temperror_verify(
    host_identity: &str,
    peer_ip: IpAddr,
    mail_from: &str,
    helo: &str,
) -> VerifyResult {
    let identity_kind = if mail_from.is_empty() {
        ("smtp.helo", helo.to_string())
    } else {
        ("smtp.mailfrom", mail_from.to_string())
    };
    let from_domain = mail_from
        .rsplit_once('@')
        .map(|(_, d)| d)
        .unwrap_or(helo)
        .to_string();
    // `identity_kind.1` (helo / mail_from) and `from_domain` are
    // attacker-influenced; strip CR/LF before they land in this
    // multi-line header or they inject extra Authentication-Results
    // fields a downstream consumer would trust. (Source values feeding
    // the VerifyResult below are left intact — only the rendered header
    // is sanitised.)
    let rendered = format!(
        "Authentication-Results: {host_identity};\r\n\
         \tiprev=temperror policy.iprev={peer_ip};\r\n\
         \tspf=temperror {}={};\r\n\
         \tdkim=temperror;\r\n\
         \tdmarc=temperror (dns error) header.from={} policy.dmarc=none;\r\n\
         \tarc=temperror smtp.remote-ip={peer_ip}\r\n",
        identity_kind.0,
        header_value_safe(&identity_kind.1),
        header_value_safe(&from_domain),
    );
    VerifyResult {
        first_non_spf_timeout: None,
        spf: if mail_from.is_empty() {
            SpfCheck::Helo {
                result: SpfResult::TempError,
                domain: helo.to_string(),
            }
        } else {
            SpfCheck::MailFrom {
                result: SpfResult::TempError,
                domain: from_domain.clone(),
            }
        },
        iprev: IprevResult {
            result: IprevOutcome::TempError,
            ptr: None,
            matched_forward: None,
        },
        dkim: DkimAggregate {
            signatures: Vec::new(),
            overall: DkimOutcome::TempError,
            capped: false,
        },
        dmarc: DmarcResult {
            outcome: DmarcOutcome::TempError,
            report_record: DmarcReportRecord {
                org_domain: from_domain,
                source_ip: peer_ip,
                policy_published: DmarcPolicy::None,
                policy_evaluated: DmarcPolicy::None,
                spf_aligned: false,
                dkim_aligned: false,
                disposition: DmarcDisposition::None,
                count: 1,
            },
        },
        arc: ArcResult {
            chain_validation: ArcChainValidation::None,
            instance_count: 0,
            oldest_pass_chain: false,
        },
        authentication_results_header: AuthResultsHeader {
            host_identity: host_identity.to_string(),
            rendered,
            spf: None,
            iprev: None,
            dkim: Vec::new(),
            dmarc: None,
            arc: None,
        },
    }
}

/// Check if a message has Auto-Submitted header (prevents vacation reply loops).
fn is_auto_submitted(message: &mail_parser::Message<'_>) -> bool {
    // Check for Auto-Submitted header (RFC 3834)
    for header in message.headers() {
        if header.name() == "Auto-Submitted"
            && let HeaderValue::Text(val) = header.value()
            && val.as_ref() != "no"
        {
            return true;
        }
        // Also check Precedence: bulk/list/junk
        if header.name() == "Precedence"
            && let HeaderValue::Text(val) = header.value()
        {
            let v = val.to_lowercase();
            if v == "bulk" || v == "list" || v == "junk" {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::{canonical_single_from, header_value_safe, verdict_source};
    use maild_rules::{AcceptReason, JunkReason, RuleVerdict};

    #[test]
    fn verdict_source_names_the_deciding_stage() {
        let continued = RuleVerdict::Continue {
            score: 3.0,
            matched_rules: vec!["missing_date".into()],
            would_junk: false,
        };
        assert_eq!(verdict_source(&continued), "bayes");

        // A single disqualifying signal is named by its reason, not by the
        // soft rules that happened to match alongside it.
        let auth_fail = RuleVerdict::HardJunk {
            reason: JunkReason::MailAuthHardFail,
            matched_rules: vec!["spf_fail_soft".into()],
            score: 4.0,
        };
        assert_eq!(verdict_source(&auth_fail), "rules:mail_auth_hard_fail");

        let breach = RuleVerdict::HardJunk {
            reason: JunkReason::ScoreBreach,
            matched_rules: vec!["url_count_extreme".into(), "spf_fail_soft".into()],
            score: 15.0,
        };
        assert_eq!(
            verdict_source(&breach),
            "rules:url_count_extreme+spf_fail_soft"
        );

        let allow = RuleVerdict::HardAccept {
            reason: AcceptReason::AllowlistSender,
            matched_rules: Vec::new(),
        };
        assert_eq!(verdict_source(&allow), "rules:allowlist_sender");
    }

    fn from_header(raw: &str) -> Option<String> {
        let msg = format!("From: {raw}\r\nTo: x@y.com\r\nSubject: t\r\n\r\nbody\r\n");
        let parsed = mail_parser::MessageParser::default()
            .parse(msg.as_bytes())
            .expect("parse");
        canonical_single_from(&parsed)
    }

    #[test]
    fn canonical_single_from_extracts_one_mailbox() {
        assert_eq!(from_header("alice@d.com").as_deref(), Some("alice@d.com"));
        // Display name + angle brackets + mixed case → stripped + folded.
        assert_eq!(
            from_header("\"Alice Example\" <Alice@D.COM>").as_deref(),
            Some("alice@d.com")
        );
        // RFC 5322 comment unwrapped by the parser.
        assert_eq!(from_header("bob@d.com (Bob)").as_deref(), Some("bob@d.com"));
        // A single-member group resolves to its one mailbox.
        assert_eq!(
            from_header("Team: solo@d.com;").as_deref(),
            Some("solo@d.com")
        );
    }

    #[test]
    fn canonical_single_from_rejects_ambiguous() {
        // More than one mailbox → ambiguous → None (sender-lock fails closed).
        assert_eq!(from_header("a@d.com, b@d.com"), None);
        assert_eq!(from_header("Team: a@d.com, b@d.com;"), None);
        // Display-name-only / empty angle / garbage → None.
        assert_eq!(from_header("\"No Address\" <>"), None);
        assert_eq!(from_header("not-an-email"), None);
    }

    #[test]
    fn header_value_safe_strips_crlf_injection() {
        // A CRLF-injection payload in MAIL FROM must not be able to add a
        // header line to the vacation auto-reply.
        let evil = "attacker@evil.test>\r\nBcc: victim-list@evil.test";
        let safe = header_value_safe(evil);
        assert!(!safe.contains('\r') && !safe.contains('\n'));
        assert!(!safe.contains("Bcc:") || !safe.contains('\n'));
        // Folding/control chars gone; the visible text is preserved on one line.
        assert_eq!(safe, "attacker@evil.test>Bcc: victim-list@evil.test");
        // NUL is also dropped.
        assert_eq!(header_value_safe("a\0b"), "ab");
        // Legitimate single-line values pass through unchanged.
        assert_eq!(header_value_safe("Out of office"), "Out of office");
    }
}

#[cfg(test)]
mod sieve_vacation_tests {
    #[tokio::test]
    async fn local_filter_missing_target_never_falls_through_when_closed() -> anyhow::Result<()> {
        use crate::mailstore::{MailStore, MailboxRole, SqliteMailStore};
        let tmp = tempfile::tempdir()?;
        let mut db = crate::db::Db::connect(
            tmp.path().join("mail.db").to_str().unwrap(),
            tmp.path().join("blobs").to_str().unwrap(),
        )
        .await?;
        let store = std::sync::Arc::new(SqliteMailStore::new(
            std::sync::Arc::new(mds::SqliteCasMds::open(tmp.path().join("mds"))?),
            "mail.example.org",
        ));
        let inbox = store.create_mailbox(
            1,
            "Inbox",
            None,
            mds::ContainerAttrs {
                special_use: Some("\\Inbox".into()),
                subscribed: true,
                extra: serde_json::json!({}),
            },
        )?;
        let path = tmp.path().join("filter.mix");
        db.inbound_filter = Some(path.to_str().unwrap().into());
        let data = b"From: sender@example.org\r\nSubject: test\r\n\r\nBody";
        std::fs::write(&path, "return \"junk-if-missing:Absent\"")?;
        assert!(
            super::local_filter_target(
                &db,
                &store,
                1,
                "sender@example.org",
                "bob@example.com",
                data
            )
            .await
            .is_err(),
            "missing guard target and Junk must refuse delivery"
        );
        let junk = store.create_mailbox(
            1,
            "Junk",
            None,
            mds::ContainerAttrs {
                special_use: Some("\\Junk".into()),
                subscribed: true,
                extra: serde_json::json!({}),
            },
        )?;
        assert_eq!(store.mailbox_by_role(1, MailboxRole::Junk)?, Some(junk));
        assert_eq!(
            super::local_filter_target(
                &db,
                &store,
                1,
                "sender@example.org",
                "bob@example.com",
                data
            )
            .await?,
            junk
        );
        std::fs::write(&path, "return \"Absent\"")?;
        assert_eq!(
            super::local_filter_target(
                &db,
                &store,
                1,
                "sender@example.org",
                "bob@example.com",
                data
            )
            .await?,
            inbox
        );
        Ok(())
    }

    #[tokio::test]
    async fn legacy_guard_read_error_does_not_skip_the_legacy_stamp() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let db = crate::db::Db::connect(
            tmp.path().join("mail.db").to_str().unwrap(),
            tmp.path().join("blobs").to_str().unwrap(),
        )
        .await?;
        db.migrate().await?;
        db.conn.lock().unwrap().execute(
            "INSERT INTO accounts(email,password) VALUES('bob@example.com','test')",
            [],
        )?;
        // Simulate a transient schema/read failure, then recover the same row.
        db.conn
            .lock()
            .unwrap()
            .execute_batch("ALTER TABLE accounts RENAME TO temporarily_unavailable")?;
        assert!(
            !super::legacy_reply_due(&db, 1, "sender@example.org").await,
            "guard read errors must suppress legacy replies"
        );
        db.conn
            .lock()
            .unwrap()
            .execute_batch("ALTER TABLE temporarily_unavailable RENAME TO accounts")?;
        assert!(super::legacy_reply_due(&db, 1, "sender@example.org").await);
        assert!(!super::legacy_reply_due(&db, 1, "sender@example.org").await);
        Ok(())
    }

    #[tokio::test]
    async fn filter_receives_all_six_computed_auth_facts() -> anyhow::Result<()> {
        use super::*;
        let tmp = tempfile::NamedTempFile::new()?;
        std::fs::write(
            tmp.path(),
            r#"if $AUTH == "local-auth" and $AUTH_USER == "bob@example.com" and $SPF == "temperror" and $DKIM == "temperror" and $DMARC == "temperror" and $REMOTE_IP == "192.0.2.1" then return "Matched" end
return "Wrong""#,
        )?;
        let ip = "192.0.2.1".parse()?;
        let verify =
            synthesize_temperror_verify("mail.example.com", ip, "a@example.org", "example.org");
        let ingress = IngressAuth::LocalAuth {
            account_id: 1,
            email: "bob@example.com".into(),
        };
        let result = run_inbound_filter(
            tmp.path().to_str(),
            "a@example.org",
            "bob@example.com",
            "",
            "",
            "HAM",
            0.0,
            false,
            "",
            "",
            0,
            1,
            filter_auth(&ingress, &verify, ip),
        )
        .await;
        assert_eq!(result.as_deref(), Some("Matched"));
        Ok(())
    }

    #[tokio::test]
    async fn dmarc_header_bus_and_filter_expose_errors_while_rules_keep_three_verdicts()
    -> anyhow::Result<()> {
        use super::*;
        use mail_auth::{
            AuthenticatedMessage, AuthenticationResults, DnsError, MessageAuthenticator,
            Parameters, SpfOutput, TxtRecord, dmarc::DmarcRecord, dmarc::verify::DmarcParameters,
            dns::TxtRecordParser,
        };
        use maild_auth::auth_results::with_dmarc_result;
        use maild_rules::{
            AccountId, AccountOverrides, DefaultRuleEngine, EngineConfig, RuleContext, RuleEngine,
        };

        let (engine, _) = DefaultRuleEngine::with_pack_str(
            EngineConfig::default(),
            r#"
pack_version: "dmarc-verdict"
rule: [
  { id: "pass", description: "DMARC pass", weight: 1, match: { kind: "mail_auth", dmarc: "pass" } },
  { id: "fail", description: "DMARC fail", weight: 1, match: { kind: "mail_auth", dmarc: "fail" } },
  { id: "none", description: "DMARC none", weight: 1, match: { kind: "mail_auth", dmarc: "none" } }
]
"#,
        )?;
        let raw = b"From: sender@example.org\r\n\r\nhello\r\n";
        let message = AuthenticatedMessage::parse(raw).unwrap();
        let auth = MessageAuthenticator::new_cloudflare().unwrap();
        let ip = "192.0.2.1".parse()?;
        let reject = TxtRecord::from(DmarcRecord::parse_records(
            &[b"v=DMARC1; p=reject".to_vec()],
        ));
        let invalid = DmarcRecord::parse_records(&[b"v=DMARC1; p=invalid".to_vec()]);
        assert!(matches!(invalid, Err(mail_auth::Error::Parse)));
        let dns_error =
            TxtRecord::Error(mail_auth::Error::Dns(DnsError::Resolver("offline".into())));
        for (record, spf, verdict, header_word, policy, disposition) in [
            (
                reject.clone(),
                mail_auth::SpfResult::Fail,
                "fail",
                "fail",
                DmarcPolicy::Reject,
                DmarcDisposition::Reject,
            ),
            (
                reject,
                mail_auth::SpfResult::Pass,
                "pass",
                "pass",
                DmarcPolicy::Reject,
                DmarcDisposition::None,
            ),
            (
                invalid.into(),
                mail_auth::SpfResult::Fail,
                "none",
                "permerror",
                DmarcPolicy::None,
                DmarcDisposition::None,
            ),
            (
                dns_error,
                mail_auth::SpfResult::Fail,
                "none",
                "temperror",
                DmarcPolicy::None,
                DmarcDisposition::None,
            ),
        ] {
            let cache = crate::smtp::delivery::test_dns::OfflineDns {
                records: [("_dmarc.example.org.".into(), record)].into(),
                fallback: Some(TxtRecord::Error(mail_auth::Error::Dns(
                    DnsError::InvalidRecordType,
                ))),
            };
            let spf = SpfOutput::new("example.org".into()).with_result(spf);
            let params = DmarcParameters::new(&message, &[], "example.org", &spf);
            let output = auth
                .verify_dmarc(Parameters::new(params).with_cache(&cache))
                .await;
            let host = "mail.example.org";
            let (dmarc, rendered) =
                with_dmarc_result(AuthenticationResults::new(host), &output, ip);
            assert!(
                rendered.contains(&format!("\r\n\tdmarc={header_word} ")),
                "{rendered}"
            );
            let policy_word = if policy == DmarcPolicy::Reject {
                "reject"
            } else {
                "none"
            };
            assert!(
                rendered.ends_with(&format!(" policy.dmarc={policy_word}\r\n")),
                "{rendered}"
            );
            assert_eq!(dmarc.report_record.policy_published, policy);
            assert_eq!(dmarc.report_record.policy_evaluated, policy);
            assert_eq!(dmarc.report_record.disposition, disposition);

            let mut verify =
                synthesize_temperror_verify(host, ip, "sender@example.org", "example.org");
            if header_word == "temperror" {
                let upstream = AuthenticationResults::new(host)
                    .with_dmarc_result(&output)
                    .to_string();
                let (_, upstream_dmarc) = upstream.split_once(";\r\n\tdmarc=").unwrap();
                let (_, synthesized) = verify
                    .authentication_results_header
                    .rendered
                    .split_once(";\r\n\tdmarc=")
                    .unwrap();
                let (synthesized_dmarc, _) = synthesized.split_once(";\r\n\tarc=").unwrap();
                assert!(rendered.contains("temperror (dns error)"));
                assert_eq!(synthesized_dmarc, upstream_dmarc);
            }
            verify.dmarc = dmarc;
            verify.authentication_results_header.rendered = rendered;
            assert!(
                crate::bus::verdict::auth_summary(&verify)
                    .ends_with(&format!(" dmarc={header_word}"))
            );
            let facts = filter_auth(&IngressAuth::ExternalUnverified, &verify, ip);
            assert!(facts.contains(&("DMARC", header_word.into())));
            let script = tempfile::NamedTempFile::new()?;
            std::fs::write(script.path(), "return $DMARC")?;
            let selected = run_inbound_filter(
                script.path().to_str(),
                "sender@example.org",
                "bob@example.com",
                "",
                "",
                "HAM",
                0.0,
                false,
                "",
                "",
                0,
                1,
                facts,
            )
            .await;
            assert_eq!(selected.as_deref(), Some(header_word));

            let explanation = engine
                .explain(&RuleContext {
                    peer_ip: ip,
                    envelope_from: "sender@example.org",
                    envelope_to: &["bob@example.com".into()],
                    message: raw,
                    mail_auth: &verify,
                    sender_authenticated: false,
                    account: &AccountId::new("bob@example.com"),
                    overrides: &AccountOverrides::default(),
                })
                .await?;
            let matched: Vec<_> = explanation
                .rules
                .iter()
                .filter(|rule| rule.matched)
                .map(|rule| rule.id.as_str())
                .collect();
            assert_eq!(matched, [verdict]);
        }
        Ok(())
    }

    #[tokio::test]
    async fn dmarc_evaluates_the_first_parsable_record() {
        use super::*;
        use mail_auth::{
            AuthenticatedMessage, AuthenticationResults, DnsError, MessageAuthenticator,
            Parameters, SpfOutput, TxtRecord, dmarc::DmarcRecord, dmarc::verify::DmarcParameters,
            dns::TxtRecordParser,
        };

        let message =
            AuthenticatedMessage::parse(b"From: sender@example.org\r\n\r\nhello\r\n").unwrap();
        let auth = MessageAuthenticator::new_cloudflare().unwrap();
        let spf = SpfOutput::new("example.org".into()).with_result(mail_auth::SpfResult::Fail);
        let record = DmarcRecord::parse_records(&[
            b"v=DMARC1; p=invalid".to_vec(),
            b"v=DMARC1; p=reject".to_vec(),
            b"v=DMARC1; p=none".to_vec(),
        ])
        .unwrap();
        let cache = crate::smtp::delivery::test_dns::OfflineDns {
            records: [("_dmarc.example.org.".into(), TxtRecord::from(Ok(record)))].into(),
            fallback: Some(TxtRecord::Error(mail_auth::Error::Dns(
                DnsError::InvalidRecordType,
            ))),
        };
        let params = DmarcParameters::new(&message, &[], "example.org", &spf);
        let output = auth
            .verify_dmarc(Parameters::new(params).with_cache(&cache))
            .await;
        let (dmarc, rendered) = maild_auth::auth_results::with_dmarc_result(
            AuthenticationResults::new("mail.example.org"),
            &output,
            "192.0.2.1".parse().unwrap(),
        );
        assert_eq!(dmarc.outcome.verdict(), "fail");
        assert_eq!(dmarc.report_record.policy_published, DmarcPolicy::Reject);
        assert_eq!(dmarc.report_record.policy_evaluated, DmarcPolicy::Reject);
        assert_eq!(dmarc.report_record.disposition, DmarcDisposition::Reject);
        assert!(rendered.contains("\r\n\tdmarc=fail "));
        assert!(rendered.ends_with(" policy.dmarc=reject\r\n"));
    }

    #[tokio::test]
    async fn active_sieve_suppresses_legacy_vacation_until_disabled() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let db = crate::db::Db::connect(
            tmp.path().join("mail.db").to_str().unwrap(),
            tmp.path().join("blobs").to_str().unwrap(),
        )
        .await?;
        db.migrate().await?;
        db.conn.lock().unwrap().execute(
            "INSERT INTO accounts(email,password) VALUES('bob@example.com','test')",
            [],
        )?;
        crate::db::vacation::upsert(
            &db.conn,
            1,
            &crate::db::vacation::VacationResponse {
                is_enabled: true,
                ..Default::default()
            },
        )
        .await?;
        assert!(super::legacy_vacation(&db, 1).await?.is_some());
        crate::sieve::store::put(&db, 1, "main", "keep;", None).await?;
        crate::sieve::store::activate(&db, 1, "main").await?;
        assert!(super::legacy_vacation(&db, 1).await?.is_none());
        crate::sieve::store::activate(&db, 1, "").await?;
        assert!(super::legacy_vacation(&db, 1).await?.is_some());
        Ok(())
    }
}
