use crate::groups::{
    Group, ADDRESSABLE_EVENT_KINDS, KIND_GROUP_ADD_USER_9000, KIND_GROUP_CREATE_9007,
    KIND_GROUP_CREATE_INVITE_9009, KIND_GROUP_DELETE_9008, KIND_GROUP_DELETE_EVENT_9005,
    KIND_GROUP_EDIT_METADATA_9002, KIND_GROUP_REMOVE_USER_9001, KIND_GROUP_SET_ROLES_9006,
    KIND_GROUP_USER_JOIN_REQUEST_9021, KIND_GROUP_USER_LEAVE_REQUEST_9022, NON_GROUP_ALLOWED_KINDS,
};
use crate::obelisk_index::ObeliskIndex;
use crate::relay_invites::{
    RedeemOutcome, RelayInviteStore, CLAIM_FRESHNESS_SECS, KIND_RELAY_CLAIM,
};
use crate::whitelist::{AccessTier, Whitelist};
use crate::Groups;
use governor::{DefaultKeyedRateLimiter, Quota, RateLimiter};
use nostr_lmdb::Scope;
use nostr_sdk::prelude::*;
use relay_builder::{EventContext, EventProcessor, Result, StoreCommand};
use std::collections::HashMap;
use std::num::NonZeroU32;
use std::sync::Arc;
use tokio::sync::RwLock;
use tracing::{debug, warn};

/// NIP-46 remote-signing coordination (nostr-connect).
///
/// Exempt from the whitelist, deliberately. The admin console's login uses this
/// relay as its first NIP-46 rendezvous, so a bunker's ephemeral client key has
/// to be able to publish and subscribe here *before* anyone is authenticated.
/// Without the exemption, turning on any access restriction locks the operator
/// out of the console that would let them turn it off again — which is exactly
/// what happened when Web-of-Trust admission was first enabled.
///
/// Safe to exempt: kind 24133 is ephemeral, so it is never stored, and its
/// payloads are NIP-44 encrypted between two keys that already know each other.
const KIND_NIP46_SIGNER: u16 = 24133;

/// Obelisk mesh-voice WebRTC signalling (offer / answer / ICE candidates).
///
/// Delivered only to the pubkeys it is `p`-tagged for, and to its author. The
/// payload is plaintext SDP, and SDP carries ICE candidates -- i.e. the
/// sender's public and LAN IP addresses. Kind 25050 is ephemeral, so this is
/// purely a live-delivery rule; left to the default, any admitted subscriber to
/// `{kinds:[25050]}` could harvest the addresses of everyone in a voice call.
const KIND_VOICE_SIGNAL_25050: u16 = 25050;

/// Per-pubkey token-bucket rate limiter. Keyed by pubkey hex; spammers reconnecting
/// or rotating connections still hit the same bucket as long as they sign with the same key.
pub type PubkeyLimiter = DefaultKeyedRateLimiter<PublicKey>;

/// Groups event processor implementing NIP-29 (Relay-based Groups) functionality.
///
/// This implementation provides all the business logic for managing groups, including:
/// - Group creation and management
/// - Member access control and permissions
/// - Group content validation and storage
/// - Deletion and moderation events
/// - Unmanaged group support
///
/// The processor is extracted from the original Nip29Middleware to enable reusability
/// and better testability while maintaining identical functionality.
/// Sustained report budget per pubkey. Genuine reporting is occasional; this is
/// generous for a person and useless for a flood.
const REPORTS_PER_HOUR: NonZeroU32 = NonZeroU32::new(20).unwrap();

/// Allowance for someone working through a spam wave in one sitting.
const REPORTS_BURST: NonZeroU32 = NonZeroU32::new(40).unwrap();

#[derive(Clone)]
pub struct GroupsRelayProcessor {
    groups: Arc<Groups>,
    relay_pubkey: PublicKey,
    admin_pubkeys: Vec<PublicKey>,
    pub(crate) moderator_pubkeys: Vec<PublicKey>,
    pub(crate) layout_address: String,
    whitelist: Whitelist,
    /// Optional per-pubkey rate limiter. None disables per-pubkey rate limiting.
    /// Kept as the fallback bucket for tiers with no entry of their own.
    pubkey_limiter: Option<Arc<PubkeyLimiter>>,
    /// One bucket per access tier, so publishing budget falls off with distance.
    tier_limiters: Option<Arc<HashMap<&'static str, Arc<PubkeyLimiter>>>>,
    /// Separate, far tighter budget for kind 1984. Protects the moderation queue
    /// rather than the database; see `with_pubkey_rate_limit`.
    report_limiter: Option<Arc<PubkeyLimiter>>,
    /// Snapshots of reported content, captured as reports arrive so the evidence
    /// survives the message being deleted or pruned.
    report_evidence: Option<Arc<crate::reports::EvidenceStore>>,
    /// Where to persist those snapshots.
    config_dir: Option<Arc<std::path::PathBuf>>,
    /// Optional optimized Obelisk read index. Normal relay behavior does not
    /// depend on this; it is updated only after events pass relay validation.
    obelisk_index: Option<Arc<ObeliskIndex>>,
    /// Relay invitation codes, redeemed with NIP-43 kind 28934. None leaves
    /// 28934 with no meaning, as before.
    relay_invites: Option<(RelayInviteStore, Arc<std::path::PathBuf>)>,
}

impl std::fmt::Debug for GroupsRelayProcessor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GroupsRelayProcessor")
            .field("relay_pubkey", &self.relay_pubkey)
            .field("admin_pubkey_count", &self.admin_pubkeys.len())
            .field("whitelist_empty", &self.whitelist.is_empty())
            .field("pubkey_limiter", &self.pubkey_limiter.is_some())
            .field("obelisk_index", &self.obelisk_index.is_some())
            .finish()
    }
}

impl GroupsRelayProcessor {
    /// Create a new groups event processor instance.
    pub fn new(groups: Arc<Groups>, relay_pubkey: PublicKey, whitelist: Whitelist) -> Self {
        Self::with_admin_pubkeys(groups, relay_pubkey, Vec::new(), whitelist)
    }

    pub fn with_admin_pubkeys(
        groups: Arc<Groups>,
        relay_pubkey: PublicKey,
        admin_pubkeys: Vec<PublicKey>,
        whitelist: Whitelist,
    ) -> Self {
        Self {
            groups,
            relay_pubkey,
            admin_pubkeys,
            moderator_pubkeys: Vec::new(),
            layout_address: String::new(),
            whitelist,
            pubkey_limiter: None,
            tier_limiters: None,
            report_limiter: None,
            report_evidence: None,
            config_dir: None,
            obelisk_index: None,
            relay_invites: None,
        }
    }

    /// Attach per-pubkey rate limiters, one bucket per access tier.
    ///
    /// `events_per_minute` is the budget for a fully trusted key; every other
    /// tier gets a share of it via [`AccessTier::budget_percent`]. One limiter
    /// for everyone would mean an account admitted on a three-hop follow chain
    /// publishing as freely as the operator, which is the whole point of
    /// measuring distance. `0` disables rate limiting entirely.
    pub fn with_pubkey_rate_limit(mut self, events_per_minute: u32) -> Self {
        if events_per_minute == 0 {
            return self;
        }

        let mut tiers = HashMap::new();
        for tier in [
            AccessTier::Manual,
            AccessTier::FollowSync,
            AccessTier::WebOfTrust(2),
            AccessTier::WebOfTrust(3),
            AccessTier::Open,
        ] {
            // At least one event a minute: a tier throttled to zero would be
            // admitted and then unable to say anything, which is a confusing
            // way to express "denied".
            let budget = (events_per_minute * tier.budget_percent() / 100).max(1);
            if let Some(n) = NonZeroU32::new(budget) {
                tiers.insert(
                    tier.as_budget_key(),
                    Arc::new(RateLimiter::keyed(Quota::per_minute(n))),
                );
            }
        }

        self.tier_limiters = Some(Arc::new(tiers));
        if let Some(n) = NonZeroU32::new(events_per_minute) {
            self.pubkey_limiter = Some(Arc::new(RateLimiter::keyed(Quota::per_minute(n))));
        }

        // Reports get their own, much smaller budget, independent of the general
        // one. The thing being protected is not the database -- a 1984 is a tiny
        // event and the general limit already bounds write volume -- it is the
        // moderation queue. Reports group by target, so flooding it means
        // reporting many *different* things, which no honest user does: genuine
        // reporting is occasional and considered. Left on the general budget, one
        // account could file thousands of reports against legitimate messages and
        // bury the real ones, which is a denial of service against moderation
        // rather than against the relay.
        self.report_limiter = Some(Arc::new(RateLimiter::keyed(
            Quota::per_hour(REPORTS_PER_HOUR).allow_burst(REPORTS_BURST),
        )));
        self
    }

    /// Every keyed limiter this processor checks. A keyed limiter keeps one
    /// entry per pubkey it has ever seen until told to forget the idle ones,
    /// so the server sweeps these periodically (see `server.rs`).
    pub fn rate_limiters(&self) -> Vec<Arc<PubkeyLimiter>> {
        let mut limiters: Vec<_> = self
            .tier_limiters
            .iter()
            .flat_map(|tiers| tiers.values().cloned())
            .collect();
        limiters.extend(self.pubkey_limiter.iter().cloned());
        limiters.extend(self.report_limiter.iter().cloned());
        limiters
    }

    /// The bucket for whichever tier admitted this pubkey.
    fn limiter_for(&self, pubkey: &PublicKey) -> Option<&Arc<PubkeyLimiter>> {
        let tiers = self.tier_limiters.as_ref()?;
        let tier = self.whitelist.tier_of(pubkey);
        tiers
            .get(&tier.as_budget_key())
            .or(self.pubkey_limiter.as_ref())
    }

    /// Capture what a report points at, as it arrives.
    pub fn with_report_evidence(
        mut self,
        evidence: Arc<crate::reports::EvidenceStore>,
        config_dir: std::path::PathBuf,
    ) -> Self {
        self.report_evidence = Some(evidence);
        self.config_dir = Some(Arc::new(config_dir));
        self
    }

    /// Snapshot every event a report names, before anything can remove it.
    ///
    /// Runs on the way in rather than when the queue is read, because by read
    /// time the message may be gone -- which is the whole problem. Failures are
    /// logged and swallowed: a report must still be accepted even if the relay
    /// cannot find what it refers to, since the reported event may live on
    /// another relay entirely.
    async fn capture_report_evidence(&self, report: &Event, scope: &Scope) {
        let (Some(store), Some(config_dir)) = (&self.report_evidence, &self.config_dir) else {
            return;
        };

        let targets: Vec<EventId> = report
            .tags
            .iter()
            .filter_map(|t| {
                let v = t.as_slice();
                (v.first().map(String::as_str) == Some("e") && v.len() >= 2)
                    .then(|| EventId::from_hex(&v[1]).ok())
                    .flatten()
            })
            .collect();

        let mut captured_any = false;
        for target in targets {
            let hex = target.to_hex();
            if store.get(&hex).is_some() {
                continue;
            }

            let found = match self
                .groups
                .database()
                .query(vec![Filter::new().id(target).limit(1)], scope)
                .await
            {
                Ok(events) => events.into_iter().next(),
                Err(e) => {
                    debug!("Could not look up reported event {hex}: {e}");
                    continue;
                }
            };

            let Some(event) = found else { continue };

            let captured = store.capture(
                hex.clone(),
                crate::reports::Evidence {
                    author: event.pubkey.to_hex(),
                    // Bounded: this is retained indefinitely, and a moderator
                    // needs enough to judge rather than the whole payload.
                    content: event.content.chars().take(2000).collect(),
                    group_id: event
                        .tags
                        .find(TagKind::h())
                        .and_then(|t| t.content())
                        .map(str::to_string),
                    kind: event.kind.as_u16(),
                    created_at: event.created_at.as_secs(),
                    captured_at: Timestamp::now().as_secs(),
                },
            );
            captured_any |= captured;
        }

        if captured_any {
            if let Err(e) = store.persist(config_dir.as_path()) {
                warn!("Failed to persist report evidence: {e}");
            }
        }
    }

    pub fn with_obelisk_index(mut self, obelisk_index: Arc<ObeliskIndex>) -> Self {
        self.obelisk_index = Some(obelisk_index);
        self
    }

    /// Give kind 28934 its meaning: redeem a relay invitation code.
    pub fn with_relay_invites(
        mut self,
        store: RelayInviteStore,
        config_dir: std::path::PathBuf,
    ) -> Self {
        self.relay_invites = Some((store, Arc::new(config_dir)));
        self
    }

    /// Redeem a NIP-43 claim: `["claim", <code>]`, signed by the key to admit.
    ///
    /// Runs *before* admission, because the whole point is that the author is
    /// not admitted yet. That makes it the third exemption after NIP-46 signer
    /// traffic, so it is kept narrow: nothing is stored or broadcast (28934 is
    /// ephemeral), the event must be fresh, and the only effect is on the
    /// invite store and the invite tier. The blacklist has already been checked
    /// by the caller -- a banned key cannot launder itself through a code.
    ///
    /// The signature is the proof of key ownership; NIP-42 is not required.
    /// A client that adds NIP-70's `-` tag, as NIP-43 suggests, is asked to
    /// AUTH first by `Nip70Middleware`, and that works too.
    /// relay_builder only answers `OK` for a `SaveSignedEvent`: returning no
    /// commands leaves the client waiting forever. Kind 28934 is ephemeral, so
    /// the storage layer does not persist it, and `can_see_event` refuses it to
    /// every subscriber so the code is never broadcast.
    fn acknowledge_claim(event: &Event) -> Vec<StoreCommand> {
        vec![StoreCommand::SaveSignedEvent(
            Box::new(event.clone()),
            Scope::Default,
            None,
        )]
    }

    async fn handle_relay_claim(
        &self,
        event: &Event,
        store: &RelayInviteStore,
        config_dir: &Arc<std::path::PathBuf>,
    ) -> Result<Vec<StoreCommand>> {
        let now = Timestamp::now().as_secs();
        if now.abs_diff(event.created_at.as_secs()) > CLAIM_FRESHNESS_SECS {
            return Err(relay_builder::Error::restricted(
                "invite stale: the claim's created_at is too far from now".to_string(),
            ));
        }
        let Some(code) = event
            .tags
            .iter()
            .find(|t| t.as_slice().first().map(String::as_str) == Some("claim"))
            .and_then(|t| t.as_slice().get(1))
        else {
            return Err(relay_builder::Error::restricted(
                "invite missing: a kind 28934 claim needs a [\"claim\", <code>] tag".to_string(),
            ));
        };

        match store.redeem(code, event.pubkey, now) {
            Ok(RedeemOutcome::Admitted { invited_by }) => {
                self.whitelist.add_invited(event.pubkey);
                let store = store.clone();
                let dir = Arc::clone(config_dir);
                match tokio::task::spawn_blocking(move || store.persist(&dir)).await {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => warn!("Failed to persist relay invites: {}", e),
                    Err(e) => warn!("Relay invite persist task failed: {}", e),
                }
                tracing::info!(
                    "Relay invite redeemed: {} admitted, invited by {}",
                    event.pubkey,
                    invited_by
                );
                Ok(Self::acknowledge_claim(event))
            }
            Ok(RedeemOutcome::AlreadyAdmitted) => {
                // Repair the hot-path copy if it ever drifted from the store.
                self.whitelist.add_invited(event.pubkey);
                Ok(Self::acknowledge_claim(event))
            }
            Err(e) => {
                debug!("Relay invite refused for {}: {}", event.pubkey, e.as_str());
                Err(relay_builder::Error::restricted(e.message()))
            }
        }
    }

    /// Check if a pubkey is allowed to use this relay.
    ///
    /// The blacklist is consulted *before* the open-relay short-circuit. It used
    /// to come after, which meant that on a relay with no whitelist and no
    /// Web-of-Trust tier -- i.e. an open one -- `is_empty()` returned true and
    /// admission returned early, so blacklisting somebody silently did nothing.
    /// The entry appeared in the console and in blacklist.json, and the account
    /// carried on publishing. `Whitelist::contains` already honours the
    /// blacklist; the bug was that it never got asked.
    ///
    /// A ban has to mean the same thing in every configuration, and "blocked"
    /// is the one answer that must never depend on how permissive the relay is.
    fn is_allowed(&self, pubkey: &Option<PublicKey>) -> bool {
        self.whitelist
            .admits(pubkey.as_ref(), |pk| self.is_relay_admin(pk))
    }

    fn is_relay_admin(&self, pubkey: &PublicKey) -> bool {
        *pubkey == self.relay_pubkey || crate::admin::is_admin_pubkey(&self.admin_pubkeys, pubkey)
    }

    /// Get a reference to the groups state manager
    pub fn groups(&self) -> &Arc<Groups> {
        &self.groups
    }

    /// Get the relay public key
    pub fn relay_pubkey(&self) -> &PublicKey {
        &self.relay_pubkey
    }

    /// Checks if a filter is querying group-related data
    fn is_group_query(&self, filter: &Filter) -> bool {
        filter
            .generic_tags
            .contains_key(&SingleLetterTag::lowercase(Alphabet::H))
            || filter
                .generic_tags
                .contains_key(&SingleLetterTag::lowercase(Alphabet::D))
    }

    /// Checks if a filter is querying addressable event kinds
    fn is_addressable_query(&self, filter: &Filter) -> bool {
        filter
            .kinds
            .as_ref()
            .is_some_and(|kinds| kinds.iter().any(|k| ADDRESSABLE_EVENT_KINDS.contains(k)))
    }

    /// Gets all group tags from a filter
    fn get_group_tags<'a>(&self, filter: &'a Filter) -> impl Iterator<Item = String> + 'a {
        filter
            .generic_tags
            .iter()
            .filter(|(k, _)| k == &&SingleLetterTag::lowercase(Alphabet::H))
            .flat_map(|(_, tag_set)| tag_set.iter())
            .cloned()
    }
}

impl EventProcessor for GroupsRelayProcessor {
    fn verify_filters(
        &self,
        filters: &[Filter],
        _custom_state: Arc<RwLock<()>>,
        context: &EventContext,
    ) -> Result<()> {
        // A NIP-46 signer subscribes for its replies before anyone has
        // authenticated, so a filter that asks only for signer traffic is
        // exempt. Anything broader still needs admission.
        let signer_handshake = !filters.is_empty()
            && filters.iter().all(|f| {
                f.kinds
                    .as_ref()
                    .is_some_and(|kinds| kinds.iter().all(|k| k.as_u16() == KIND_NIP46_SIGNER))
            });

        // Enforce pubkey whitelist. Same split as the write path in
        // `handle_event`: a socket that has not finished NIP-42 is told to
        // authenticate (clients only AUTH-and-retry on `auth-required:`), but
        // an authenticated key that is not admitted gets `restricted:` -- AUTH
        // will not help it, and answering `auth-required:` again left clients
        // unable to tell "not signed in yet" from "not whitelisted", so the
        // rejection surfaced late or as an authentication problem.
        if !signer_handshake && !self.is_allowed(&context.authed_pubkey) {
            if context.authed_pubkey.is_none() {
                return Err(relay_builder::Error::auth_required(
                    "Authentication required: this relay only accepts whitelisted pubkeys"
                        .to_string(),
                ));
            }
            return Err(relay_builder::Error::restricted(
                "Access denied: your pubkey is not whitelisted on this relay".to_string(),
            ));
        }

        // For groups relay, we need to verify access to group queries
        for filter in filters {
            // Moderation reports are readable only by relay admins.
            //
            // Kind 1984 has to be *accepted* without an `h` tag for reports to be
            // filable at all, but accepting it must not make the queue public.
            // NIP-56 treats reports as public by convention; on a relay where
            // admission is a social graph, that convention means the reported
            // person can look up who reported them. That is a retaliation
            // channel, so this relay diverges deliberately.
            //
            // Refused rather than silently emptied: a client asking for reports
            // should learn it may not have them, not conclude there are none.
            if filter
                .kinds
                .as_ref()
                .is_some_and(|kinds| kinds.contains(&crate::reports::KIND_REPORT_1984))
            {
                let is_admin = context
                    .authed_pubkey
                    .as_ref()
                    .is_some_and(|pk| self.is_relay_admin(pk));
                if !is_admin {
                    return Err(relay_builder::Error::restricted(
                        "Moderation reports are only readable by relay admins".to_string(),
                    ));
                }
            }

            // Check if this filter queries group-related data
            if self.is_group_query(filter) {
                // Get all group tags from the filter
                let group_tags: Vec<String> = self.get_group_tags(filter).collect();

                // Verify access to each group mentioned in the filter
                for group_tag in group_tags {
                    if let Some(group_ref) = self.groups.get_group(&context.subdomain, &group_tag) {
                        // Managed group - check if the user can read from this group
                        let group = group_ref.value();
                        if group.metadata.private {
                            // Private group - user must be a member or relay admin
                            if let Some(pubkey) = &context.authed_pubkey {
                                // Relay admin has access to all groups
                                if !self.is_relay_admin(pubkey) && !group.is_member(pubkey) {
                                    return Err(relay_builder::Error::restricted(
                                        "Access denied to private group".to_string(),
                                    ));
                                }
                            } else {
                                return Err(relay_builder::Error::auth_required(
                                    "Authentication required to access private groups".to_string(),
                                ));
                            }
                        }
                        // Public groups allow everyone to read
                    }
                    // Unmanaged groups are allowed (everyone can read from them)
                }
            }

            // For addressable events, verify the user can access the groups they reference
            if self.is_addressable_query(filter) {
                // Addressable events might reference groups in their identifiers
                // For now, we'll allow these queries and rely on visibility filtering
                // during event delivery to handle access control
            }
        }

        Ok(())
    }

    fn can_see_event(
        &self,
        event: &Event,
        _custom_state: Arc<RwLock<()>>,
        context: &EventContext,
    ) -> Result<bool> {
        // A relay invite claim carries the code in clear. Never deliver it.
        if event.kind.as_u16() == KIND_RELAY_CLAIM {
            return Ok(false);
        }
        if event.kind.as_u16() == KIND_VOICE_SIGNAL_25050 {
            let mut recipients = event.tags.public_keys().peekable();
            // Untargeted signalling keeps the default behaviour; only an
            // addressed message has someone whose privacy it can violate.
            if recipients.peek().is_some() {
                let Some(viewer) = context.authed_pubkey.as_ref() else {
                    return Ok(false);
                };
                return Ok(*viewer == event.pubkey
                    || self.is_relay_admin(viewer)
                    || recipients.any(|pk| pk == viewer));
            }
        }

        // Check if this is a group event
        let group = self.groups.find_group_from_event(event, &context.subdomain);
        // The reviewed record remains discoverable under normal group access
        // rules only until its first current-key replacement. No legacy writes.
        if ADDRESSABLE_EVENT_KINDS.contains(&event.kind)
            && event.pubkey != self.relay_pubkey
            && !group
                .as_ref()
                .is_some_and(|g| g.is_current_legacy_snapshot(event))
        {
            return Ok(false);
        }
        if let Some(group_ref) = group {
            // Relay admins read every group: `verify_filters` already lets their
            // REQ for a private group through, and without this the REQ was
            // accepted and then delivered nothing, so a private group looked
            // empty to the people who moderate it.
            if context
                .authed_pubkey
                .as_ref()
                .is_some_and(|pk| self.is_relay_admin(pk))
            {
                return Ok(true);
            }
            // Group event - check access control using the group's can_see_event method
            group_ref
                .value()
                .can_see_event(&context.authed_pubkey, &context.relay_pubkey, event)
        } else {
            // Not a group event or unmanaged group - allow it through
            Ok(true)
        }
    }

    async fn handle_event(
        &self,
        event: Event,
        _custom_state: Arc<RwLock<()>>,
        context: &EventContext,
    ) -> Result<Vec<StoreCommand>> {
        // Signer coordination is exempt: it is how an operator authenticates in
        // the first place. See KIND_NIP46_SIGNER.
        let is_signer_traffic = event.kind.as_u16() == KIND_NIP46_SIGNER;

        // Enforce pubkey whitelist
        // Check the *event's* author against the blacklist, not just the
        // authenticated identity.
        //
        // `is_allowed` below keys on `context.authed_pubkey`, which is None
        // whenever the client has not completed NIP-42 -- and on an open relay
        // it never has to, because nothing forces an AUTH. So a banned key could
        // simply not authenticate and publish freely: the ban applied to a
        // session identity the spammer had no reason to establish.
        //
        // The signature is the identity here. Knowing who signed an event does
        // not require them to have announced themselves first.
        if !is_signer_traffic && self.whitelist.blacklist().contains(&event.pubkey) {
            return Err(relay_builder::Error::restricted(
                "This pubkey is blocked from this relay".to_string(),
            ));
        }

        // Relay invite redemption is exempt from admission: see
        // `handle_relay_claim`. Checked after the blacklist on purpose.
        if event.kind.as_u16() == KIND_RELAY_CLAIM {
            if let Some((store, dir)) = &self.relay_invites {
                return self.handle_relay_claim(&event, store, dir).await;
            }
        }

        if !is_signer_traffic && !self.is_allowed(&context.authed_pubkey) {
            // Not having authenticated yet is not the same as being refused.
            // nostr-tools (and most clients) only AUTH-and-retry on an
            // `auth-required:` prefix; answering `restricted:` to a socket that
            // simply has not finished NIP-42 made every write on a fresh or
            // reconnected socket fail for good -- voice beacons and SDP were
            // lost this way, and the SFU restarted every ten minutes over it.
            if context.authed_pubkey.is_none() {
                return Err(relay_builder::Error::auth_required(
                    "Authentication required: this relay only accepts whitelisted pubkeys"
                        .to_string(),
                ));
            }
            return Err(relay_builder::Error::restricted(
                "Access denied: your pubkey is not whitelisted on this relay".to_string(),
            ));
        }

        // Per-pubkey rate limit: spammers signing with the same key share one bucket.
        // Relay's own pubkey is exempt (used for replaceable group state events).
        if let Some(limiter) = self.limiter_for(&event.pubkey) {
            if !is_signer_traffic
                && event.pubkey != self.relay_pubkey
                && limiter.check_key(&event.pubkey).is_err()
            {
                return Err(relay_builder::Error::restricted(
                    "rate limit exceeded for this pubkey".to_string(),
                ));
            }
        }

        // Reports carry a second, much tighter budget on top of the general one.
        // See `with_pubkey_rate_limit`: the resource being protected is the
        // admin's attention, not the database. Relay admins are exempt so a
        // moderator sweeping a spam wave is never throttled out of their own
        // tooling.
        if event.kind == crate::reports::KIND_REPORT_1984 {
            if let Some(limiter) = &self.report_limiter {
                if !self.is_relay_admin(&event.pubkey) && limiter.check_key(&event.pubkey).is_err()
                {
                    return Err(relay_builder::Error::restricted(
                        "report rate limit exceeded; reports are limited per account".to_string(),
                    ));
                }
            }
        }

        let subdomain = context.subdomain.clone();
        let event_id = event.id;
        let group_write = event.tags.find(TagKind::h()).is_some();
        if event.kind == Kind::from(30078u16)
            && event.tags.iter().any(|t| {
                let v = t.as_slice();
                v[0] == "d" && v.get(1).is_some_and(|s| s.starts_with("obelisk:layout:"))
            })
        {
            let denied = || {
                relay_builder::Error::event_error(
                    "layout-denied: invalid authority or layout",
                    event_id,
                )
            };
            if context.authed_pubkey != Some(event.pubkey)
                || !(self.is_relay_admin(&event.pubkey)
                    || self.moderator_pubkeys.contains(&event.pubkey))
                || !event.content.is_empty()
                || event.tags.len() > 2048
                || Timestamp::now()
                    .as_secs()
                    .abs_diff(event.created_at.as_secs())
                    > 120
                || event.verify().is_err()
            {
                return Err(denied());
            }
            let mut address = false;
            let mut seen = std::collections::HashSet::new();
            for tag in event.tags.iter() {
                match tag.as_slice() {
                    [k, d] if k == "d" && !address && d == &self.layout_address => address = true,
                    [k, id, value, pos]
                        if (k == "category" || k == "channel")
                            && !id.is_empty()
                            && id.len() <= 256
                            && value.len() <= 512
                            && pos.parse::<u32>().is_ok()
                            && seen.insert((k, id)) =>
                    {
                        ()
                    }
                    _ => return Err(denied()),
                }
            }
            if !address {
                return Err(denied());
            }
            let scope = (*subdomain).clone();
            if event.pubkey == self.relay_pubkey {
                return Ok(vec![StoreCommand::SaveSignedEvent(
                    Box::new(event),
                    scope,
                    None,
                )]);
            }
            // Preserve the editor's signed request for its ACK. Only the service
            // snapshot is authoritative for delegated edits after revocation.
            let keys = self.groups.state_signer.get().ok_or_else(denied)?;
            let snapshot = UnsignedEvent::new(
                self.relay_pubkey,
                Timestamp::now(),
                event.kind,
                event.tags.iter().cloned().collect::<Vec<_>>(),
                "",
            )
            .sign_with_keys(keys)
            .map_err(|e| relay_builder::Error::internal(e.to_string()))?;
            return Ok(vec![
                StoreCommand::SaveSignedEvent(Box::new(event), scope.clone(), None),
                StoreCommand::SaveSignedEvent(Box::new(snapshot), scope, None),
            ]);
        }
        if ADDRESSABLE_EVENT_KINDS.contains(&event.kind) && event.pubkey != self.relay_pubkey {
            return Err(relay_builder::Error::event_error(
                "channel-denied: relay state is read only",
                event.id,
            ));
        }
        if group_write && event.tags.filter(TagKind::h()).count() != 1 {
            return Err(relay_builder::Error::event_error(
                "channel-action: ambiguous channel",
                event.id,
            ));
        }

        // Snapshot what this report points at, now, while it still exists.
        if event.kind == crate::reports::KIND_REPORT_1984 {
            self.capture_report_evidence(&event, &subdomain).await;
        }

        // Allow events through for unmanaged groups (groups not in relay state)
        // Per NIP-29: In unmanaged groups, everyone is considered a member
        // These groups can later be converted to managed groups by the relay admin
        if event.tags.find(TagKind::h()).is_some()
            && !Group::is_group_management_kind(event.kind)
            && self
                .groups
                .find_group_from_event(&event, &subdomain)
                .is_none()
        {
            debug!(target: "groups_relay_logic", "Processing unmanaged group event: kind={}, id={}", event.kind, event.id);
            return Ok(vec![StoreCommand::SaveSignedEvent(
                Box::new(event),
                (*subdomain).clone(),
                None,
            )]);
        }

        if event.kind == KIND_GROUP_SET_ROLES_9006
            && event.tags.find(TagKind::custom("channel-action")).is_some()
        {
            if context.authed_pubkey != Some(event.pubkey) {
                return Err(relay_builder::Error::event_error(
                    "channel-denied: authenticate as signer",
                    event.id,
                ));
            }
            // Reject re-submission before touching the live group. A duplicate
            // refused only at storage could undo a later revoke or unban.
            let seen = self
                .groups
                .database()
                .query(vec![Filter::new().id(event.id).limit(1)], &subdomain)
                .await
                .map_err(|e| relay_builder::Error::internal(e.to_string()))?;
            if !seen.is_empty() {
                return Err(relay_builder::Error::event_error(
                    "channel-action: already applied",
                    event.id,
                ));
            }
        }
        let events_to_save = self
            .dispatch(event, subdomain)
            .await
            .map_err(|err| match err {
                relay_builder::Error::Notice { message, .. }
                | relay_builder::Error::Restricted { message, .. }
                    if group_write =>
                {
                    let code = if message.contains("last admin")
                        || message.contains("at least one admin")
                    {
                        "channel-last-admin"
                    } else if message == "channel-banned" {
                        "channel-banned"
                    } else {
                        "channel-denied"
                    };
                    relay_builder::Error::event_error(format!("{code}: {message}"), event_id)
                }
                other => other,
            })?;
        // Upstream buffers unsigned replaceables by (author, kind, scope),
        // dropping other channels' d-tags. Sign only our generated snapshots
        // here so they take the ordered save-and-broadcast path. Keep the
        // original client command first: it owns the event-specific ACK.
        let mut events_to_save = events_to_save;
        if let Some(keys) = self.groups.state_signer.get() {
            for command in &mut events_to_save {
                if let StoreCommand::SaveUnsignedEvent(event, scope, None) = command {
                    if event.pubkey == self.relay_pubkey
                        && ADDRESSABLE_EVENT_KINDS.contains(&event.kind)
                    {
                        let signed = event
                            .clone()
                            .sign_with_keys(keys)
                            .map_err(|e| relay_builder::Error::internal(e.to_string()))?;
                        *command =
                            StoreCommand::SaveSignedEvent(Box::new(signed), scope.clone(), None);
                    }
                }
            }
        }
        if let Some(obelisk_index) = &self.obelisk_index {
            obelisk_index.apply_store_commands(&events_to_save);
        }
        Ok(events_to_save)
    }
}

impl GroupsRelayProcessor {
    async fn dispatch(&self, event: Event, subdomain: Arc<Scope>) -> Result<Vec<StoreCommand>> {
        let events_to_save = match event.kind {
            k if k == KIND_GROUP_CREATE_9007 => {
                debug!(target: "groups_relay_logic", "Processing group create event: id={}", event.id);
                let commands = self
                    .groups
                    .handle_group_create(Box::new(event), &subdomain)
                    .await?;
                debug!(target: "groups_relay_logic", "Group create generated {} commands", commands.len());
                for cmd in &commands {
                    match cmd {
                        StoreCommand::SaveSignedEvent(_, _, _) => {
                            debug!(target: "groups_relay_logic", "  - SaveSignedEvent");
                        }
                        StoreCommand::SaveUnsignedEvent(evt, _, _) => {
                            debug!(target: "groups_relay_logic", "  - SaveUnsignedEvent: kind={}", evt.kind);
                        }
                        StoreCommand::DeleteEvents(_, _, _) => {
                            debug!(target: "groups_relay_logic", "  - DeleteEvents");
                        }
                    }
                }
                commands
            }

            k if k == KIND_GROUP_EDIT_METADATA_9002 => {
                debug!(target: "groups_relay_logic", "Processing group edit metadata event: id={}", event.id);
                let public_editor = self.moderator_pubkeys.contains(&event.pubkey)
                    || self.is_relay_admin(&event.pubkey);
                self.groups
                    .edit_metadata_as(Box::new(event), &subdomain, public_editor)?
            }

            k if k == KIND_GROUP_USER_JOIN_REQUEST_9021 => {
                debug!(target: "groups_relay_logic", "Processing group join request: id={}", event.id);
                self.groups
                    .handle_join_request(Box::new(event), &subdomain)?
            }

            k if k == KIND_GROUP_USER_LEAVE_REQUEST_9022 => {
                debug!(target: "groups_relay_logic", "Processing group leave request: id={}", event.id);
                self.groups
                    .handle_leave_request(Box::new(event), &subdomain)?
            }

            k if k == KIND_GROUP_SET_ROLES_9006 => {
                debug!(target: "groups_relay_logic", "Processing group set roles event: id={}", event.id);
                self.groups.handle_set_roles(Box::new(event), &subdomain)?
            }

            k if k == KIND_GROUP_ADD_USER_9000 => {
                debug!(target: "groups_relay_logic", "Processing group add user event: id={}", event.id);
                self.groups.handle_put_user(Box::new(event), &subdomain)?
            }

            k if k == KIND_GROUP_REMOVE_USER_9001 => {
                debug!(target: "groups_relay_logic", "Processing group remove user event: id={}", event.id);
                self.groups
                    .handle_remove_user(Box::new(event), &subdomain)?
            }

            k if k == KIND_GROUP_DELETE_9008 => {
                debug!(target: "groups_relay_logic", "Processing group deletion event: id={}", event.id);
                self.groups
                    .handle_delete_group(Box::new(event), &subdomain)?
            }

            k if k == KIND_GROUP_DELETE_EVENT_9005 => {
                debug!(target: "groups_relay_logic", "Processing group content event deletion: id={}", event.id);
                self.groups
                    .handle_delete_event(Box::new(event), &subdomain)?
            }

            k if k == KIND_GROUP_CREATE_INVITE_9009 => {
                debug!(target: "groups_relay_logic", "Processing group create invite event: id={}", event.id);
                self.groups
                    .handle_create_invite(Box::new(event), &subdomain)?
            }

            k if !NON_GROUP_ALLOWED_KINDS.contains(&k)
                && event.tags.find(TagKind::h()).is_some() =>
            {
                debug!(target: "groups_relay_logic", "Processing group content event: kind={}, id={}", event.kind, event.id);
                self.groups
                    .handle_group_content(Box::new(event), &subdomain)?
            }

            _ => {
                debug!(target: "groups_relay_logic", "Processing non-group event: kind={}, id={}", event.kind, event.id);
                vec![StoreCommand::SaveSignedEvent(
                    Box::new(event),
                    (*subdomain).clone(),
                    None,
                )]
            }
        };

        debug!(target: "groups_relay_logic", "Returning {} store commands from handle_event", events_to_save.len());
        Ok(events_to_save)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::{create_test_event, create_test_keys, setup_test};
    use crate::whitelist::{AccessTier, Whitelist};
    use nostr_lmdb::Scope;

    fn empty_state() -> Arc<RwLock<()>> {
        Arc::new(RwLock::new(()))
    }

    #[tokio::test]
    async fn discovery_checks_the_active_pin_and_applies_channel_visibility() {
        let (_tmp, db, relay) = setup_test().await;
        let (old, other, viewer) = create_test_keys().await;
        let open = create_test_event(
            &old,
            39000,
            vec![
                Tag::identifier("open"),
                Tag::custom(TagKind::custom("public"), Vec::<String>::new()),
            ],
        )
        .await;
        let hidden = create_test_event(
            &old,
            39000,
            vec![
                Tag::identifier("secret"),
                Tag::custom(TagKind::custom("private"), Vec::<String>::new()),
            ],
        )
        .await;
        let untrusted = create_test_event(&other, 39000, open.tags.iter().cloned().collect()).await;
        for record in [&open, &hidden, &untrusted] {
            db.save_event(record, &Scope::Default).await.unwrap();
        }
        let key = relay.public_key();
        let pins = crate::groups::LegacyGroupState {
            relay: "wss://test.relay.com".into(),
            pubkey: key,
            events: [open.id, hidden.id].into_iter().collect(),
        };
        let groups = Arc::new(
            Groups::load_groups_with_pins(db.clone(), key, pins.relay.clone(), false, Some(pins))
                .await
                .unwrap(),
        );
        let processor = GroupsRelayProcessor::new(
            groups.clone(),
            key,
            Whitelist::new(vec![], None, crate::blacklist::Blacklist::new(None)),
        );
        let context = EventContext {
            authed_pubkey: Some(viewer.public_key()),
            subdomain: Arc::new(Scope::Default),
            relay_pubkey: key,
        };
        let visible = |ev: &Event| {
            processor
                .can_see_event(ev, empty_state(), &context)
                .unwrap()
        };
        assert!(visible(&open));
        assert!(!visible(&hidden));
        assert!(!visible(&untrusted));
        let index = ObeliskIndex::new(db, groups.clone(), Default::default(), relay)
            .await
            .unwrap();
        let viewer = crate::obelisk_index::ObeliskReadContext {
            pubkey: viewer.public_key(),
            relay_pubkey: key,
            admin_pubkeys: vec![],
        };
        let bootstrap = || index.bootstrap("wss://test.relay.com", &viewer, None);
        index.apply_saved_event(&Scope::Default, &untrusted);
        let initial = bootstrap();
        assert_eq!(initial.scopes[0].groups.len(), 1);
        assert_eq!(initial.scopes[0].groups[0].events, vec![open.clone()]);
        let _ = groups
            .get_group(&Scope::Default, "open")
            .unwrap()
            .generate_metadata_event(&key, "wss://test.relay.com");
        assert!(!visible(&open));
        assert!(bootstrap().scopes.is_empty());
    }

    #[tokio::test]
    async fn test_groups_relay_logic_creation() {
        let (_tmp_dir, database, admin_keys) = setup_test().await;
        let groups = Arc::new(
            Groups::load_groups(
                database.clone(),
                admin_keys.public_key(),
                "wss://test.relay.com".to_string(),
                false,
            )
            .await
            .unwrap(),
        );

        let processor = GroupsRelayProcessor::new(
            groups.clone(),
            admin_keys.public_key(),
            Whitelist::new(vec![], None, crate::blacklist::Blacklist::new(None)),
        );

        // Verify the logic was created correctly
        assert_eq!(processor.relay_pubkey(), &admin_keys.public_key());
        assert!(Arc::ptr_eq(processor.groups(), &groups));
    }

    /// Reports have to be accepted without an `h` tag for anyone to file one,
    /// which makes it easy to accidentally publish the moderation queue: the
    /// reported party subscribes to kind 1984 and reads who reported them.
    #[tokio::test]
    async fn the_report_queue_is_not_readable_by_the_people_in_it() {
        let (_tmp_dir, database, admin_keys) = setup_test().await;
        let groups = Arc::new(
            Groups::load_groups(
                database.clone(),
                admin_keys.public_key(),
                "wss://test.relay.com".to_string(),
                false,
            )
            .await
            .unwrap(),
        );

        // Open relay: admission is not what is being tested here.
        let member = Keys::generate();
        let processor = GroupsRelayProcessor::new(
            groups,
            admin_keys.public_key(),
            Whitelist::new(vec![], None, crate::blacklist::Blacklist::new(None)),
        );

        let reports = vec![Filter::new().kind(crate::reports::KIND_REPORT_1984)];

        let as_member = EventContext {
            authed_pubkey: Some(member.public_key()),
            subdomain: Arc::new(Scope::Default),
            relay_pubkey: admin_keys.public_key(),
        };
        assert!(
            processor
                .verify_filters(&reports, empty_state(), &as_member)
                .is_err(),
            "an ordinary admitted user must not be able to read reports"
        );

        let anonymous = EventContext {
            authed_pubkey: None,
            subdomain: Arc::new(Scope::Default),
            relay_pubkey: admin_keys.public_key(),
        };
        assert!(
            processor
                .verify_filters(&reports, empty_state(), &anonymous)
                .is_err(),
            "nor an unauthenticated one"
        );

        let as_admin = EventContext {
            authed_pubkey: Some(admin_keys.public_key()),
            subdomain: Arc::new(Scope::Default),
            relay_pubkey: admin_keys.public_key(),
        };
        assert!(
            processor
                .verify_filters(&reports, empty_state(), &as_admin)
                .is_ok(),
            "the relay admin is the one who has to read them"
        );

        // Mixing 1984 into a wider filter must not launder it past the check.
        let smuggled = vec![Filter::new()
            .kind(Kind::Custom(9))
            .kind(crate::reports::KIND_REPORT_1984)];
        assert!(
            processor
                .verify_filters(&smuggled, empty_state(), &as_member)
                .is_err(),
            "asking for reports alongside chat must not slip through"
        );
    }

    /// Found by exercising the moderation queue end to end: blacklisting from a
    /// report said "done", wrote the entry to disk, and the account kept
    /// publishing. `is_allowed` short-circuited on `whitelist.is_empty()` before
    /// the blacklist was ever consulted, so a ban was inert on exactly the
    /// configuration where it is the *only* control available -- an open relay.
    #[tokio::test]
    async fn a_blacklisted_key_is_refused_even_on_an_open_relay() {
        let (_tmp_dir, database, admin_keys) = setup_test().await;
        let groups = Arc::new(
            Groups::load_groups(
                database.clone(),
                admin_keys.public_key(),
                "wss://test.relay.com".to_string(),
                false,
            )
            .await
            .unwrap(),
        );

        let blacklist = crate::blacklist::Blacklist::new(None);
        let whitelist = Whitelist::new(vec![], None, blacklist.clone());
        assert!(
            whitelist.is_empty(),
            "this test is only meaningful on an open relay"
        );

        let processor = GroupsRelayProcessor::new(groups, admin_keys.public_key(), whitelist);

        let spammer = Keys::generate();
        // Unauthenticated, which is how clients actually connect to an open
        // relay: nothing forces a NIP-42 exchange, so `authed_pubkey` is None
        // and the ban has only the event signature to go on.
        let context = EventContext {
            authed_pubkey: None,
            subdomain: Arc::new(Scope::Default),
            relay_pubkey: admin_keys.public_key(),
        };

        let before = create_test_event(&spammer, 9, vec![Tag::custom(TagKind::h(), ["g"])]).await;
        assert!(
            processor
                .handle_event(before, empty_state(), &context)
                .await
                .is_ok(),
            "an open relay admits anyone to begin with"
        );

        blacklist.add(spammer.public_key());

        let after = create_test_event(&spammer, 9, vec![Tag::custom(TagKind::h(), ["g"])]).await;
        assert!(
            processor
                .handle_event(after, empty_state(), &context)
                .await
                .is_err(),
            "a blacklisted key must be refused however permissive the relay is"
        );

        // And when the client *has* authenticated, the ban must hold there too.
        let authed = EventContext {
            authed_pubkey: Some(spammer.public_key()),
            subdomain: Arc::new(Scope::Default),
            relay_pubkey: admin_keys.public_key(),
        };
        assert!(
            processor
                .verify_filters(
                    &[Filter::new().kind(Kind::Custom(9))],
                    empty_state(),
                    &authed
                )
                .is_err(),
            "a blacklisted key must not be able to read either"
        );
    }

    /// The queue is the scarce resource. Reports group by target, so flooding it
    /// means reporting many *different* things -- which is why this budget is
    /// separate from, and far tighter than, the general publishing one.
    #[tokio::test]
    async fn report_flooding_is_throttled_separately_from_publishing() {
        let (_tmp_dir, database, admin_keys) = setup_test().await;
        let groups = Arc::new(
            Groups::load_groups(
                database.clone(),
                admin_keys.public_key(),
                "wss://test.relay.com".to_string(),
                false,
            )
            .await
            .unwrap(),
        );

        // A generous general budget: this must not be what stops the flood.
        let processor = GroupsRelayProcessor::new(
            groups,
            admin_keys.public_key(),
            Whitelist::new(vec![], None, crate::blacklist::Blacklist::new(None)),
        )
        .with_pubkey_rate_limit(100_000);

        let flooder = Keys::generate();
        let context = EventContext {
            authed_pubkey: Some(flooder.public_key()),
            subdomain: Arc::new(Scope::Default),
            relay_pubkey: admin_keys.public_key(),
        };

        let mut accepted = 0;
        let mut refused = 0;
        // Each report names a distinct target, so grouping does not absorb them.
        for _ in 0..80 {
            let report = create_test_event(
                &flooder,
                1984,
                vec![Tag::parse(["p", &Keys::generate().public_key().to_hex(), "spam"]).unwrap()],
            )
            .await;
            match processor
                .handle_event(report, empty_state(), &context)
                .await
            {
                Ok(_) => accepted += 1,
                Err(_) => refused += 1,
            }
        }

        assert!(
            refused > 0,
            "a report flood must be throttled even when the general budget is huge"
        );
        assert!(
            accepted > 0,
            "and honest reporting must still get through: {accepted} accepted"
        );
    }

    /// Filing one, on the other hand, has to work for anybody admitted --
    /// otherwise the queue is empty by construction.
    #[tokio::test]
    async fn anyone_admitted_can_file_a_report() {
        let (_tmp_dir, database, admin_keys) = setup_test().await;
        let groups = Arc::new(
            Groups::load_groups(
                database.clone(),
                admin_keys.public_key(),
                "wss://test.relay.com".to_string(),
                false,
            )
            .await
            .unwrap(),
        );
        let processor = GroupsRelayProcessor::new(
            groups,
            admin_keys.public_key(),
            Whitelist::new(vec![], None, crate::blacklist::Blacklist::new(None)),
        );

        let reporter = Keys::generate();
        let context = EventContext {
            authed_pubkey: Some(reporter.public_key()),
            subdomain: Arc::new(Scope::Default),
            relay_pubkey: admin_keys.public_key(),
        };

        // No `h` tag: a report is about a person or an event, not a group.
        let report = create_test_event(
            &reporter,
            1984,
            vec![Tag::parse(["p", &Keys::generate().public_key().to_hex(), "spam"]).unwrap()],
        )
        .await;

        assert!(
            processor
                .handle_event(report, empty_state(), &context)
                .await
                .is_ok(),
            "a report without an h tag must be storable"
        );
    }

    /// The console logs in over NIP-46 using this relay as its rendezvous, so
    /// signer traffic has to pass before anyone is authenticated. Without this,
    /// enabling any access restriction locks the operator out of the console
    /// that would let them lift it -- which is precisely what happened when
    /// Web-of-Trust admission was first switched on in production.
    #[tokio::test]
    async fn nip46_signer_traffic_bypasses_a_closed_whitelist() {
        let (_tmp_dir, database, admin_keys) = setup_test().await;
        let groups = Arc::new(
            Groups::load_groups(
                database.clone(),
                admin_keys.public_key(),
                "wss://test.relay.com".to_string(),
                false,
            )
            .await
            .unwrap(),
        );

        // A whitelist with someone on it: closed to everyone else.
        let stranger = Keys::generate();
        let whitelist = Whitelist::new(
            vec![Keys::generate().public_key()],
            None,
            crate::blacklist::Blacklist::new(None),
        );
        assert!(!whitelist.is_empty());
        let processor = GroupsRelayProcessor::new(groups, admin_keys.public_key(), whitelist);

        let context = EventContext {
            authed_pubkey: None,
            subdomain: Arc::new(Scope::Default),
            relay_pubkey: admin_keys.public_key(),
        };

        // Subscribing for signer replies must be allowed unauthenticated.
        let signer_filter = vec![Filter::new().kind(Kind::from(24133u16))];
        assert!(
            processor
                .verify_filters(&signer_filter, empty_state(), &context)
                .is_ok(),
            "a NIP-46 handshake subscription must not require admission"
        );

        // Publishing a signer message likewise.
        let signer_event = create_test_event(&stranger, 24133, vec![]).await;
        assert!(
            processor
                .handle_event(signer_event, empty_state(), &context)
                .await
                .is_ok(),
            "a NIP-46 signer message must not require admission"
        );

        // Everything else stays closed.
        let ordinary = vec![Filter::new().kind(Kind::from(1u16))];
        assert!(
            processor
                .verify_filters(&ordinary, empty_state(), &context)
                .is_err(),
            "the exemption must not open the relay to ordinary traffic"
        );

        let note = create_test_event(&stranger, 1, vec![]).await;
        assert!(
            processor
                .handle_event(note, empty_state(), &context)
                .await
                .is_err(),
            "a non-whitelisted pubkey must still be refused for ordinary events"
        );

        // A filter that merely includes 24133 alongside other kinds is not a
        // handshake and must not inherit the exemption.
        let mixed = vec![Filter::new().kinds(vec![Kind::from(24133u16), Kind::from(1u16)])];
        assert!(
            processor
                .verify_filters(&mixed, empty_state(), &context)
                .is_err(),
            "mixing 24133 with other kinds must not smuggle access"
        );
    }

    #[tokio::test]
    async fn test_groups_relay_logic_non_group_event_visibility() {
        let (_tmp_dir, database, admin_keys) = setup_test().await;
        let groups = Arc::new(
            Groups::load_groups(
                database.clone(),
                admin_keys.public_key(),
                "wss://test.relay.com".to_string(),
                false,
            )
            .await
            .unwrap(),
        );

        let processor = GroupsRelayProcessor::new(
            groups,
            admin_keys.public_key(),
            Whitelist::new(vec![], None, crate::blacklist::Blacklist::new(None)),
        );
        let (_admin_keys, member_keys, _non_member_keys) = create_test_keys().await;

        // Create a non-group event (no 'h' tag)
        let event = create_test_event(&member_keys, 1, vec![]).await;

        let member_pubkey = member_keys.public_key();
        let context = EventContext {
            authed_pubkey: Some(member_pubkey),
            subdomain: Arc::new(Scope::Default),
            relay_pubkey: admin_keys.public_key(),
        };

        // Non-group events should be visible to everyone
        assert!(processor
            .can_see_event(&event, empty_state(), &context)
            .unwrap());
    }

    #[tokio::test]
    async fn test_groups_relay_logic_unmanaged_group_event() {
        let (_tmp_dir, database, admin_keys) = setup_test().await;
        let groups = Arc::new(
            Groups::load_groups(
                database.clone(),
                admin_keys.public_key(),
                "wss://test.relay.com".to_string(),
                false,
            )
            .await
            .unwrap(),
        );

        let processor = GroupsRelayProcessor::new(
            groups,
            admin_keys.public_key(),
            Whitelist::new(vec![], None, crate::blacklist::Blacklist::new(None)),
        );
        let (_admin_keys, member_keys, _non_member_keys) = create_test_keys().await;

        // Create an unmanaged group event (has 'h' tag but group doesn't exist)
        let event = create_test_event(
            &member_keys,
            11, // Group content event
            vec![Tag::custom(TagKind::h(), ["unmanaged_group"])],
        )
        .await;

        let member_pubkey = member_keys.public_key();
        let context = EventContext {
            authed_pubkey: Some(member_pubkey),
            subdomain: Arc::new(Scope::Default),
            relay_pubkey: admin_keys.public_key(),
        };

        // Unmanaged group events should be visible (everyone is considered a member)
        assert!(processor
            .can_see_event(&event, empty_state(), &context)
            .unwrap());

        // Test handle_event for unmanaged group
        let commands = processor
            .handle_event(event.clone(), empty_state(), &context)
            .await
            .unwrap();
        assert_eq!(commands.len(), 1);
        match &commands[0] {
            StoreCommand::SaveSignedEvent(saved_event, scope, _) => {
                assert_eq!(saved_event.id, event.id);
                assert_eq!(*scope, Scope::Default);
            }
            _ => panic!("Expected SaveSignedEvent command"),
        }
    }

    async fn closed_relay_processor() -> (tempfile::TempDir, GroupsRelayProcessor, Keys, Keys) {
        let (tmp_dir, database, admin_keys) = setup_test().await;
        let groups = Arc::new(
            Groups::load_groups(
                database.clone(),
                admin_keys.public_key(),
                "wss://test.relay.com".to_string(),
                false,
            )
            .await
            .unwrap(),
        );
        let member = Keys::generate();
        let whitelist = Whitelist::new(
            vec![member.public_key()],
            None,
            crate::blacklist::Blacklist::new(None),
        );
        let processor = GroupsRelayProcessor::new(groups, admin_keys.public_key(), whitelist);
        (tmp_dir, processor, admin_keys, member)
    }

    /// Reads follow the same split as writes: anonymous sockets are told to
    /// authenticate, authenticated-but-unadmitted keys are refused outright so
    /// the client can say "not whitelisted" instead of retrying AUTH.
    #[tokio::test]
    async fn an_authenticated_unadmitted_read_is_restricted() {
        let (_tmp_dir, processor, admin_keys, member) = closed_relay_processor().await;
        let filters = vec![Filter::new().kind(Kind::Metadata).limit(1)];

        let anonymous = EventContext {
            authed_pubkey: None,
            subdomain: Arc::new(Scope::Default),
            relay_pubkey: admin_keys.public_key(),
        };
        let err = processor
            .verify_filters(&filters, empty_state(), &anonymous)
            .unwrap_err();
        assert!(
            matches!(err, relay_builder::Error::AuthRequired { .. }),
            "an unauthenticated read must read as auth-required, got {err:?}"
        );

        let stranger = EventContext {
            authed_pubkey: Some(Keys::generate().public_key()),
            subdomain: Arc::new(Scope::Default),
            relay_pubkey: admin_keys.public_key(),
        };
        let err = processor
            .verify_filters(&filters, empty_state(), &stranger)
            .unwrap_err();
        assert!(
            matches!(err, relay_builder::Error::Restricted { .. }),
            "an authenticated, unadmitted read must be restricted, got {err:?}"
        );

        let as_member = EventContext {
            authed_pubkey: Some(member.public_key()),
            subdomain: Arc::new(Scope::Default),
            relay_pubkey: admin_keys.public_key(),
        };
        assert!(processor
            .verify_filters(&filters, empty_state(), &as_member)
            .is_ok());
    }

    /// Clients only AUTH-and-retry on `auth-required:`. Answering `restricted:`
    /// to a socket that had not finished NIP-42 yet lost every write sent on a
    /// fresh or reconnected socket -- mesh-voice beacons and SDP among them.
    #[tokio::test]
    async fn an_unauthenticated_write_is_told_to_authenticate() {
        let (_tmp_dir, processor, admin_keys, member) = closed_relay_processor().await;
        let note = create_test_event(&member, 20078, vec![]).await;

        let anonymous = EventContext {
            authed_pubkey: None,
            subdomain: Arc::new(Scope::Default),
            relay_pubkey: admin_keys.public_key(),
        };
        let err = processor
            .handle_event(note.clone(), empty_state(), &anonymous)
            .await
            .unwrap_err();
        assert!(
            matches!(err, relay_builder::Error::AuthRequired { .. }),
            "not having authenticated yet must read as auth-required, got {err:?}"
        );

        // Authenticated as someone who is not admitted: AUTH will not help,
        // so this one stays restricted.
        let stranger = EventContext {
            authed_pubkey: Some(Keys::generate().public_key()),
            subdomain: Arc::new(Scope::Default),
            relay_pubkey: admin_keys.public_key(),
        };
        let err = processor
            .handle_event(note.clone(), empty_state(), &stranger)
            .await
            .unwrap_err();
        assert!(
            matches!(err, relay_builder::Error::Restricted { .. }),
            "an authenticated, unadmitted key must be restricted, got {err:?}"
        );

        let as_member = EventContext {
            authed_pubkey: Some(member.public_key()),
            subdomain: Arc::new(Scope::Default),
            relay_pubkey: admin_keys.public_key(),
        };
        assert!(processor
            .handle_event(note, empty_state(), &as_member)
            .await
            .is_ok());
    }

    /// Voice signalling is plaintext SDP, which carries IP addresses. Only the
    /// addressed peer (and the sender) may receive it.
    #[tokio::test]
    async fn addressed_voice_signalling_reaches_only_its_recipient() {
        let (_tmp_dir, processor, admin_keys, sender) = closed_relay_processor().await;
        let recipient = Keys::generate();
        let bystander = Keys::generate();

        let signal = create_test_event(
            &sender,
            KIND_VOICE_SIGNAL_25050,
            vec![Tag::public_key(recipient.public_key())],
        )
        .await;

        let viewing_as = |pk: Option<PublicKey>| EventContext {
            authed_pubkey: pk,
            subdomain: Arc::new(Scope::Default),
            relay_pubkey: admin_keys.public_key(),
        };
        let sees = |pk: Option<PublicKey>| {
            processor
                .can_see_event(&signal, empty_state(), &viewing_as(pk))
                .unwrap()
        };

        assert!(sees(Some(recipient.public_key())), "the recipient");
        assert!(sees(Some(sender.public_key())), "the sender");
        assert!(sees(Some(admin_keys.public_key())), "the relay itself");
        assert!(!sees(Some(bystander.public_key())), "not a bystander");
        assert!(!sees(None), "not an unauthenticated subscriber");

        // Unaddressed signalling has no recipient to protect and keeps the
        // default behaviour.
        let broadcast = create_test_event(&sender, KIND_VOICE_SIGNAL_25050, vec![]).await;
        assert!(processor
            .can_see_event(
                &broadcast,
                empty_state(),
                &viewing_as(Some(bystander.public_key()))
            )
            .unwrap());
    }

    /// A relay admin's REQ for a private group passes `verify_filters`; its
    /// events must then reach them too, not be filtered out on delivery.
    #[tokio::test]
    async fn relay_admins_read_private_groups_they_are_not_in() {
        let (_tmp_dir, database, admin_keys) = setup_test().await;
        let groups = Arc::new(
            Groups::load_groups(
                database.clone(),
                admin_keys.public_key(),
                "wss://test.relay.com".to_string(),
                false,
            )
            .await
            .unwrap(),
        );
        let owner = Keys::generate();
        let operator = Keys::generate();
        let stranger = Keys::generate();
        let group_id = "private_group";
        let create =
            create_test_event(&owner, 9007, vec![Tag::custom(TagKind::h(), [group_id])]).await;
        groups
            .handle_group_create(Box::new(create), &Scope::Default)
            .await
            .unwrap();
        let private = crate::test_utils::create_test_metadata_event(
            &owner,
            group_id,
            crate::test_utils::TestGroupMetadata {
                name: Some("p"),
                about: None,
                picture: None,
                is_private: true,
                is_closed: true,
                is_broadcast: false,
            },
        )
        .await;
        groups
            .handle_edit_metadata(Box::new(private), &Scope::Default)
            .unwrap();
        let processor = GroupsRelayProcessor::with_admin_pubkeys(
            groups,
            admin_keys.public_key(),
            vec![operator.public_key()],
            Whitelist::new(vec![], None, crate::blacklist::Blacklist::new(None)),
        );
        let message =
            create_test_event(&owner, 9, vec![Tag::custom(TagKind::h(), [group_id])]).await;
        let sees = |pk: PublicKey| {
            processor
                .can_see_event(
                    &message,
                    empty_state(),
                    &EventContext {
                        authed_pubkey: Some(pk),
                        subdomain: Arc::new(Scope::Default),
                        relay_pubkey: admin_keys.public_key(),
                    },
                )
                .unwrap()
        };

        assert!(
            sees(operator.public_key()),
            "a relay admin outside the group"
        );
        assert!(!sees(stranger.public_key()), "not a stranger");
    }

    async fn closed_processor_with_invites() -> (
        tempfile::TempDir,
        GroupsRelayProcessor,
        RelayInviteStore,
        Whitelist,
        Keys,
    ) {
        let (tmp_dir, database, admin_keys) = setup_test().await;
        let groups = Arc::new(
            Groups::load_groups(
                database.clone(),
                admin_keys.public_key(),
                "wss://test.relay.com".to_string(),
                false,
            )
            .await
            .unwrap(),
        );
        let whitelist = Whitelist::new(
            vec![Keys::generate().public_key()],
            None,
            crate::blacklist::Blacklist::new(None),
        );
        let store = RelayInviteStore::new(Some(tmp_dir.path()));
        let processor =
            GroupsRelayProcessor::new(groups, admin_keys.public_key(), whitelist.clone())
                .with_relay_invites(store.clone(), tmp_dir.path().to_path_buf());
        (tmp_dir, processor, store, whitelist, admin_keys)
    }

    fn claim_tags(code: &str) -> Vec<Tag> {
        vec![Tag::custom(TagKind::custom("claim"), [code])]
    }

    #[tokio::test]
    async fn a_relay_invite_claim_admits_a_stranger_on_a_closed_relay() {
        let (tmp_dir, processor, store, whitelist, admin_keys) =
            closed_processor_with_invites().await;
        let code = store
            .mint(
                admin_keys.public_key(),
                true,
                crate::relay_invites::MintOptions {
                    max_uses: Some(2),
                    ..Default::default()
                },
                Timestamp::now().as_secs(),
            )
            .unwrap()
            .code;

        let stranger = Keys::generate();
        let context = EventContext {
            authed_pubkey: Some(stranger.public_key()),
            subdomain: Arc::new(Scope::Default),
            relay_pubkey: admin_keys.public_key(),
        };

        let note = create_test_event(&stranger, 1, vec![]).await;
        assert!(processor
            .handle_event(note, empty_state(), &context)
            .await
            .is_err());
        let reads = vec![Filter::new().kind(Kind::from(1u16))];
        assert!(processor
            .verify_filters(&reads, empty_state(), &context)
            .is_err());

        let claim = create_test_event(&stranger, KIND_RELAY_CLAIM, claim_tags(&code)).await;
        let stored = processor
            .handle_event(claim, empty_state(), &context)
            .await
            .expect("a valid claim from a non-admitted key must be accepted");
        // Handed back only so relay_builder answers OK; 28934 is ephemeral, so
        // it is not persisted, and can_see_event withholds it from everyone.
        assert_eq!(stored.len(), 1);
        let claim_again = create_test_event(&stranger, KIND_RELAY_CLAIM, claim_tags(&code)).await;
        assert!(
            !processor
                .can_see_event(&claim_again, empty_state(), &context)
                .unwrap(),
            "a claim carries the code in clear and must never be delivered"
        );

        assert_eq!(
            whitelist.tier_of(&stranger.public_key()),
            AccessTier::Invite
        );
        assert!(processor
            .verify_filters(&reads, empty_state(), &context)
            .is_ok());
        assert!(
            tmp_dir
                .path()
                .join(crate::relay_invites::RELAY_INVITES_FILE)
                .exists(),
            "the redemption must be persisted before the claim is acknowledged"
        );

        // Replaying the same claim for the same key consumes nothing.
        let again = create_test_event(&stranger, KIND_RELAY_CLAIM, claim_tags(&code)).await;
        assert!(processor
            .handle_event(again, empty_state(), &context)
            .await
            .is_ok());
        assert_eq!(store.get(&code).unwrap().uses(), 1);
    }

    #[tokio::test]
    async fn a_relay_invite_claim_is_refused_with_a_reason() {
        let (_tmp_dir, processor, store, whitelist, admin_keys) =
            closed_processor_with_invites().await;
        let now = Timestamp::now().as_secs();
        let code = store
            .mint(
                admin_keys.public_key(),
                true,
                crate::relay_invites::MintOptions {
                    max_uses: Some(1),
                    ..Default::default()
                },
                now,
            )
            .unwrap()
            .code;
        let context = EventContext {
            authed_pubkey: None,
            subdomain: Arc::new(Scope::Default),
            relay_pubkey: admin_keys.public_key(),
        };

        // Use it up with a first key.
        let first = Keys::generate();
        let claim = create_test_event(&first, KIND_RELAY_CLAIM, claim_tags(&code)).await;
        processor
            .handle_event(claim, empty_state(), &context)
            .await
            .unwrap();

        let second = Keys::generate();
        let refusal = |e: relay_builder::Error| e.to_string();
        let claim = create_test_event(&second, KIND_RELAY_CLAIM, claim_tags(&code)).await;
        let err = refusal(
            processor
                .handle_event(claim, empty_state(), &context)
                .await
                .unwrap_err(),
        );
        assert!(err.contains("invite exhausted"), "got: {err}");
        assert!(!whitelist.contains(&second.public_key()));

        let claim =
            create_test_event(&second, KIND_RELAY_CLAIM, claim_tags("not-a-real-code")).await;
        let err = refusal(
            processor
                .handle_event(claim, empty_state(), &context)
                .await
                .unwrap_err(),
        );
        assert!(err.contains("invite unknown"), "got: {err}");

        let claim = create_test_event(&second, KIND_RELAY_CLAIM, vec![]).await;
        assert!(processor
            .handle_event(claim, empty_state(), &context)
            .await
            .is_err());

        // A stale claim is refused even with a good code.
        let stale = UnsignedEvent::new(
            second.public_key(),
            Timestamp::from(now - CLAIM_FRESHNESS_SECS - 60),
            Kind::Custom(KIND_RELAY_CLAIM),
            claim_tags(&code),
            "",
        )
        .sign_with_keys(&second)
        .unwrap();
        assert!(processor
            .handle_event(stale, empty_state(), &context)
            .await
            .is_err());
    }

    #[tokio::test]
    async fn a_blacklisted_key_cannot_redeem_a_relay_invite() {
        let (_tmp_dir, processor, store, whitelist, admin_keys) =
            closed_processor_with_invites().await;
        let code = store
            .mint(
                admin_keys.public_key(),
                true,
                Default::default(),
                Timestamp::now().as_secs(),
            )
            .unwrap()
            .code;
        let banned = Keys::generate();
        whitelist.blacklist().add(banned.public_key());
        let context = EventContext {
            authed_pubkey: Some(banned.public_key()),
            subdomain: Arc::new(Scope::Default),
            relay_pubkey: admin_keys.public_key(),
        };
        let claim = create_test_event(&banned, KIND_RELAY_CLAIM, claim_tags(&code)).await;
        assert!(processor
            .handle_event(claim, empty_state(), &context)
            .await
            .is_err());
        assert_eq!(
            store.get(&code).unwrap().uses(),
            0,
            "no use may be spent on a ban"
        );
    }
}
