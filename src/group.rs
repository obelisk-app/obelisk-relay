use crate::StoreCommand;
use nostr_lmdb::Scope;
use nostr_sdk::prelude::*;
use relay_builder::Error;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::str::FromStr;
use strum::{Display, EnumIter, IntoEnumIterator};
use tracing::{debug, error, info, warn};

#[derive(Debug, thiserror::Error)]
pub enum GroupError {
    #[error("Group not found: {0}")]
    NotFound(String),
    #[error("Permission denied: {0}")]
    PermissionDenied(String),
    #[error("Validation failed: {0}")]
    ValidationFailed(String),
    #[error("Invalid state: {0}")]
    InvalidState(String),
    #[error("Internal error: {0}")]
    Internal(#[from] anyhow::Error),
}

impl From<GroupError> for Error {
    fn from(err: GroupError) -> Self {
        match err {
            GroupError::NotFound(msg) => Error::notice(msg),
            GroupError::PermissionDenied(msg) => Error::restricted(msg),
            GroupError::ValidationFailed(msg) => Error::notice(msg),
            GroupError::InvalidState(msg) => Error::notice(msg),
            GroupError::Internal(err) => Error::notice(err.to_string()),
        }
    }
}

// NIP-60 Cashu Wallet kinds
pub const KIND_WALLET_17375: Kind = Kind::Custom(17375);
pub const KIND_WALLET_BACKUP_375: Kind = Kind::Custom(375);
pub const KIND_TOKEN_7375: Kind = Kind::Custom(7375);
pub const KIND_SPENDING_HISTORY_7376: Kind = Kind::Custom(7376);
pub const KIND_QUOTE_7374: Kind = Kind::Custom(7374);

// NIP-61 Nutzap kinds
pub const KIND_NUTZAP_INFO_10019: Kind = Kind::Custom(10019);
pub const KIND_NUTZAP_9321: Kind = Kind::Custom(9321);

pub const KIND_SIMPLE_LIST_10009: Kind = Kind::Custom(10009);
/// NIP-56 moderation report. Re-exported from `crate::reports`, which owns the
/// parsing; named here so the allow-list below reads uniformly.
pub const KIND_REPORT_1984: Kind = Kind::Custom(1984);
pub const KIND_CLAIM_28934: Kind = Kind::Custom(28934);

// MLS Related
pub const KIND_GIFT_WRAP: Kind = Kind::GiftWrap;
pub const KIND_MLS_KEY_PACKAGE: Kind = Kind::MlsKeyPackage;

pub const KIND_PUSH_REGISTRATION_3079: Kind = Kind::Custom(3079);
pub const KIND_PUSH_DEREGISTRATION_3080: Kind = Kind::Custom(3080);

pub const KIND_GENERAL_EVENT_DELETION: Kind = Kind::EventDeletion;

// Obelisk Apps manifest (addressable): an app or game published as an event,
// its code on Blossom. It describes an app, not a group, so it carries no `h`
// tag -- and whoever can write to this relay can publish one, which makes the
// relay's own admission rules the app catalog's curation. Being addressable,
// the pruner never deletes it. Spec: obelisk-app/obelisk-apps docs/app-format.md.
pub const KIND_APP_MANIFEST_32390: Kind = Kind::Custom(32390);

// Custom event kinds for groups
pub const KIND_GROUP_CREATE_9007: Kind = Kind::Custom(9007); // Admin/Relay -> Relay: Create a new group
pub const KIND_GROUP_DELETE_9008: Kind = Kind::Custom(9008); // Admin/Relay -> Relay: Delete an existing group
pub const KIND_GROUP_ADD_USER_9000: Kind = Kind::Custom(9000); // Admin/Relay -> Relay: Add user to group
pub const KIND_GROUP_REMOVE_USER_9001: Kind = Kind::Custom(9001); // Admin/Relay -> Relay: Remove user from group
pub const KIND_GROUP_EDIT_METADATA_9002: Kind = Kind::Custom(9002); // Admin/Relay -> Relay: Edit group metadata
pub const KIND_GROUP_DELETE_EVENT_9005: Kind = Kind::Custom(9005); // Admin/Relay -> Relay: Delete specific event
pub const KIND_GROUP_SET_ROLES_9006: Kind = Kind::Custom(9006); // Admin/Relay -> Relay: Set roles for group. This was removed but at least 0xchat uses it
pub const KIND_GROUP_CREATE_INVITE_9009: Kind = Kind::Custom(9009); // Admin/Relay -> Relay: Create invite for closed group

pub const KIND_GROUP_USER_JOIN_REQUEST_9021: Kind = Kind::Custom(9021); // User -> Relay: Request to join group
pub const KIND_GROUP_USER_LEAVE_REQUEST_9022: Kind = Kind::Custom(9022); // User -> Relay: Request to leave group

pub const KIND_GROUP_METADATA_39000: Kind = Kind::Custom(39000); // Relay -> All: Group metadata
pub const KIND_GROUP_ADMINS_39001: Kind = Kind::Custom(39001); // Relay -> All: List of group admins
pub const KIND_GROUP_MEMBERS_39002: Kind = Kind::Custom(39002); // Relay -> All: List of group members
pub const KIND_GROUP_ROLES_39003: Kind = Kind::Custom(39003); // Relay -> All: Supported roles in group

pub const ADDRESSABLE_EVENT_KINDS: [Kind; 4] = [
    KIND_GROUP_METADATA_39000,
    KIND_GROUP_ADMINS_39001,
    KIND_GROUP_MEMBERS_39002,
    KIND_GROUP_ROLES_39003,
];

pub const NON_GROUP_ALLOWED_KINDS: [Kind; 16] = [
    KIND_SIMPLE_LIST_10009,
    // A report is about a person or an event, not about a group, so it carries
    // no `h` tag and was previously refused outright by ValidationMiddleware.
    // Reads are restricted separately -- see `verify_filters`: accepting these
    // must not turn the moderation queue into something the reported party can
    // subscribe to.
    KIND_REPORT_1984,
    KIND_CLAIM_28934,
    KIND_WALLET_17375,
    KIND_WALLET_BACKUP_375,
    KIND_TOKEN_7375,
    KIND_SPENDING_HISTORY_7376,
    KIND_QUOTE_7374,
    KIND_NUTZAP_INFO_10019,
    KIND_NUTZAP_9321,
    KIND_GIFT_WRAP,
    KIND_MLS_KEY_PACKAGE,
    KIND_GENERAL_EVENT_DELETION,
    KIND_PUSH_REGISTRATION_3079,
    KIND_PUSH_DEREGISTRATION_3080,
    KIND_APP_MANIFEST_32390,
];

pub const ALL_GROUP_KINDS_EXCEPT_DELETE_AND_ADDRESSABLE: [Kind; 10] = [
    KIND_GROUP_CREATE_9007,
    KIND_GROUP_ADD_USER_9000,
    KIND_GROUP_REMOVE_USER_9001,
    KIND_GROUP_EDIT_METADATA_9002,
    KIND_GROUP_DELETE_EVENT_9005,
    KIND_GROUP_SET_ROLES_9006,
    KIND_GROUP_CREATE_INVITE_9009,
    KIND_GROUP_USER_JOIN_REQUEST_9021,
    KIND_GROUP_USER_LEAVE_REQUEST_9022,
    KIND_CLAIM_28934,
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupMetadata {
    pub name: String,
    pub about: Option<String>,
    pub picture: Option<String>,
    /// Optional banner URL — non-standard NIP-29 extension used by the
    /// Obelisk client to render a group/server banner image. We promote it
    /// out of `unknown_tags` so `generate_metadata_event` can emit it on
    /// every kind 39000 broadcast (preserves it across edit_metadata flows).
    pub banner: Option<String>,
    /// NIP-29 nesting: parent group id. When `Some`, this group is a
    /// child of the named container. Promoted out of `unknown_tags` so
    /// kind 39000 broadcasts always carry it — without this, a thread
    /// child created via 9007 would lose its parent the next time the
    /// relay rebuilt its 39000 broadcast and the obelisk-dex sidebar
    /// would stop rendering it under its forum container.
    pub parent: Option<String>,
    /// Channel-variant marker (`["t",<kind>]`) — `text`/`voice`/`voice-sfu`/
    /// `forum` in the obelisk client. Promoted for the same reason as
    /// `parent`: every 39000 needs to carry it or the client will see
    /// e.g. a forum container as a regular text channel.
    pub channel_kind: Option<String>,
    /// NIP-29: hide relay-generated group metadata from non-members.
    #[serde(default)]
    pub hidden: bool,
    /// Private = needs authentication to read
    pub private: bool,
    /// NIP-29: only members may publish group content.
    #[serde(default = "default_restricted")]
    pub restricted: bool,
    /// Closed = automatic creation of 9000 events when a 9021 comes
    pub closed: bool,
    /// Broadcast = only admins can publish content events (except join/leave)
    pub is_broadcast: bool,
    /// Store any unknown tags for preservation
    pub unknown_tags: Vec<Tag>,
}

fn default_restricted() -> bool {
    true
}

impl GroupMetadata {
    pub fn new(name: String) -> Self {
        Self {
            name,
            about: None,
            picture: None,
            banner: None,
            parent: None,
            channel_kind: None,
            hidden: false,
            private: true,
            restricted: true,
            closed: true,
            is_broadcast: false,
            unknown_tags: Vec::new(),
        }
    }

    /// Apply event tags to update metadata fields.
    pub fn apply_tags(&mut self, event: &Event) {
        let mut found_tags = std::collections::HashMap::new();
        let mut access_updated = false;
        let mut saw_hidden = false;
        let mut saw_restricted = false;
        let mut saw_open = false;
        let mut saw_closed = false;
        let mut saw_public = false;

        // Process all tags in one pass
        for tag in event.tags.iter() {
            match tag.kind() {
                TagKind::Name => {
                    if let Some(content) = tag.content() {
                        self.name = content.to_string();
                    }
                }
                TagKind::Custom(kind) => {
                    match kind.as_ref() {
                        "about" => {
                            if let Some(content) = tag.content() {
                                self.about = Some(content.to_string());
                            }
                        }
                        "picture" => {
                            if let Some(content) = tag.content() {
                                self.picture = Some(content.to_string());
                            }
                        }
                        "private" => {
                            self.private = true;
                            access_updated = true;
                        }
                        "public" => {
                            self.private = false;
                            saw_public = true;
                            access_updated = true;
                        }
                        "hidden" => saw_hidden = true,
                        "restricted" => saw_restricted = true,
                        "open" => {
                            self.closed = false;
                            saw_open = true;
                        }
                        "closed" => {
                            self.closed = true;
                            saw_closed = true;
                        }
                        "broadcast" => self.is_broadcast = true,
                        "nonbroadcast" => self.is_broadcast = false,
                        "banner" => {
                            if let Some(content) = tag.content() {
                                self.banner = Some(content.to_string());
                            }
                        }
                        "parent" => {
                            if let Some(content) = tag.content() {
                                self.parent = Some(content.to_string());
                            }
                        }
                        "t" => {
                            // Channel variant: "text" | "voice" | "voice-sfu" | "forum".
                            if let Some(content) = tag.content() {
                                self.channel_kind = Some(content.to_string());
                            }
                        }
                        "name" => {
                            if let Some(content) = tag.content() {
                                self.name = content.to_string();
                            }
                        }
                        "d" => {} // Identifier tag, ignore
                        "h" => {} // Group ID tag, ignore
                        _ => {
                            // Handle unknown tags
                            found_tags.insert(tag.kind(), tag.clone());
                        }
                    }
                }
                TagKind::SingleLetter(single) => {
                    // Handle single letter tags - h and d are special, others are unknown
                    use nostr_sdk::Alphabet;
                    match single.character {
                        Alphabet::H | Alphabet::D => {} // Group ID and identifier tags, ignore
                        _ => {
                            // All other single-letter tags are unknown (including 'g')
                            found_tags.insert(tag.kind(), tag.clone());
                        }
                    }
                }
                _ => {
                    // Other tag types are treated as unknown
                    found_tags.insert(tag.kind(), tag.clone());
                }
            }
        }

        if access_updated {
            // Legacy Obelisk clients used `private` without the newer explicit
            // access flags. Migrate that privacy-safe; `open` only controlled
            // joining and must not expose the group's metadata.
            //
            // The trailing clause on each line is the part that matters for
            // access control: an edit may *raise* these flags by implication, but
            // it may only *lower* one by carrying the tag that explicitly opens
            // the group up -- `open` for `restricted`, `public` for `hidden`.
            //
            // Without it, a 9002 carrying nothing but `["private"]` -- which is
            // exactly what the legacy clients this migration exists for send --
            // set `access_updated` with `saw_restricted` and `saw_closed` both
            // false and so cleared `restricted`, while `closed` kept its old
            // value. A private, closed group silently became one that any
            // non-member could post into, and then read their own events back
            // out of.
            self.hidden =
                saw_hidden || (self.private && !saw_restricted) || (self.hidden && !saw_public);
            self.restricted =
                saw_restricted || (saw_closed && !saw_open) || (self.restricted && !saw_open);
        } else {
            if saw_hidden {
                self.hidden = true;
            }
            if saw_restricted {
                self.restricted = true;
            }
        }

        // Update unknown tags, removing any that were replaced
        self.unknown_tags
            .retain(|tag| !found_tags.contains_key(&tag.kind()));
        self.unknown_tags.extend(found_tags.into_values());
    }
}

/// See `Group::snapshot_membership`.
struct MembershipSnapshot {
    members: HashMap<PublicKey, GroupMember>,
    join_requests: HashSet<PublicKey>,
}

#[derive(Display, Debug, Clone, Serialize, Deserialize, EnumIter, PartialEq, Eq, Hash)]
pub enum GroupRole {
    Admin,
    Member,
    Custom(String),
}

impl GroupRole {
    fn as_tuple(&self) -> (&str, &str) {
        match self {
            GroupRole::Admin => ("admin", "Can edit metadata and manage users"),
            GroupRole::Member => ("member", "Regular group member"),
            GroupRole::Custom(name) => (name, "Custom role"),
        }
    }
}

impl FromStr for GroupRole {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let s = s.trim().to_lowercase();
        if s.is_empty() {
            return Ok(GroupRole::Member);
        }

        match s.as_str() {
            "admin" => Ok(GroupRole::Admin),
            "member" => Ok(GroupRole::Member),
            custom if custom.trim().is_empty() => Ok(GroupRole::Member),
            custom => Ok(GroupRole::Custom(custom.to_string())),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupMember {
    pub pubkey: PublicKey,
    pub roles: HashSet<GroupRole>,
}

impl GroupMember {
    pub fn new(pubkey: PublicKey, roles: HashSet<GroupRole>) -> Self {
        Self { pubkey, roles }
    }

    pub fn is(&self, role: GroupRole) -> bool {
        self.roles.contains(&role)
    }

    pub fn new_admin(pubkey: PublicKey) -> Self {
        Self {
            pubkey,
            roles: HashSet::from([GroupRole::Admin]),
        }
    }

    pub fn new_member(pubkey: PublicKey) -> Self {
        Self {
            pubkey,
            roles: HashSet::from([GroupRole::Member]),
        }
    }
}

impl TryFrom<&Tag> for GroupMember {
    type Error = Error;

    fn try_from(tag: &Tag) -> Result<Self, Error> {
        if tag.kind() != TagKind::p() {
            return Err(Error::notice("Invalid tag kind"));
        }

        let [_, pubkey, roles @ ..] = tag.as_slice() else {
            return Err(Error::notice("Invalid tag format"));
        };

        let pubkey = PublicKey::parse(pubkey).map_err(|_| Error::notice("Invalid pubkey"))?;

        if roles.is_empty() {
            return Ok(Self {
                pubkey,
                roles: HashSet::from([GroupRole::Member]),
            });
        }

        Ok(Self {
            pubkey,
            roles: roles
                .iter()
                .map(|role| GroupRole::from_str(role))
                .collect::<Result<_, _>>()?,
        })
    }
}

/// Shortest invite code this relay will accept.
///
/// The code is chosen by the client and used verbatim, so without a floor a
/// client could create a 4-character invite and hand an attacker a guessable
/// door into a closed group. 16 characters of any sane alphabet is far past
/// what a guessing loop can reach, and clients already generate longer.
pub const MIN_INVITE_CODE_LEN: usize = 16;

/// Default lifetime of an invite. `Invite` had no expiry field at all, so a
/// reusable invite was valid forever, for unlimited uses -- a credential with no
/// end date, handed out in chat and never revoked.
pub const DEFAULT_INVITE_TTL_SECS: u64 = 60 * 60 * 24 * 30;

/// Cap on how many times a reusable invite can be redeemed, when the creator
/// does not set one. Bounded so an invite that leaks has a blast radius.
pub const DEFAULT_INVITE_MAX_USES: u32 = 100;

/// When the expiry and use-cap defaults started being applied (2026-09-19 UTC).
///
/// Invites are rebuilt on startup by replaying their 9009 events, and the
/// defaults live nowhere in those events -- they were applied in memory at
/// creation and lost at the next restart, so every invite came back uncapped
/// and immortal. Replay now re-applies them, but only to invites created after
/// this point: older ones never had a limit and stay grandfathered (see
/// docs/known-issues.md §15).
pub const INVITE_LIMITS_SINCE: u64 = 1_789_776_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Invite {
    pub event_id: EventId,
    pub roles: HashSet<GroupRole>,
    pub reusable: bool,
    pub redeemed_by: Option<(PublicKey, Timestamp)>,
    /// When this invite stops working. `None` only for invites deserialized from
    /// state written before expiry existed.
    #[serde(default)]
    pub expires_at: Option<Timestamp>,
    /// Redemptions so far, for reusable invites.
    #[serde(default)]
    pub uses: u32,
    /// Ceiling on `uses`. `None` means the pre-existing unlimited behaviour.
    #[serde(default)]
    pub max_uses: Option<u32>,
}

impl Invite {
    pub fn new(event_id: EventId, roles: HashSet<GroupRole>) -> Self {
        Self {
            event_id,
            roles,
            reusable: false,
            redeemed_by: None,
            expires_at: None,
            uses: 0,
            max_uses: None,
        }
    }

    pub fn is_expired(&self, now: Timestamp) -> bool {
        self.expires_at.is_some_and(|expiry| now >= expiry)
    }

    /// Whether this invite may be redeemed right now.
    ///
    /// Takes the current time so expiry is testable without sleeping, and so the
    /// caller's notion of "now" is the one that applies.
    pub fn can_use_at(&self, now: Timestamp) -> bool {
        if self.is_expired(now) {
            return false;
        }
        if let Some(max) = self.max_uses {
            if self.uses >= max {
                return false;
            }
        }
        self.reusable || self.redeemed_by.is_none()
    }

    pub fn can_use(&self) -> bool {
        self.can_use_at(Timestamp::now())
    }

    pub fn mark_used(&mut self, pubkey: PublicKey, timestamp: Timestamp) {
        // println!("[mark_used] Marking invite as used, reusable={}", self.reusable);
        // Counted for every invite, reusable or not: this is what `max_uses`
        // bounds, and a reusable invite previously had no record of use at all.
        self.uses = self.uses.saturating_add(1);
        if !self.reusable {
            // println!("[mark_used] Setting redeemed_by for single-use invite");
            self.redeemed_by = Some((pubkey, timestamp));
        } // else {
          // println!("[mark_used] Not setting redeemed_by for reusable invite");
          // }
          // println!("[mark_used] After marking: reusable={}, redeemed_by={:?}",
          //          self.reusable, self.redeemed_by.as_ref().map(|(pk, _)| pk.to_string()));
    }
}

fn default_scope() -> Scope {
    Scope::Default
}

/// A Nostr group that implements NIP-29 group management.
///
/// Groups have the following key characteristics:
/// - Must always have at least one admin
/// - Can be public (readable by anyone) or private (requires authentication)
/// - Can be open (anyone can join) or closed (requires invite)
/// - Supports role-based access control (admin, member, custom roles)
/// - Maintains state for members, invites, and join requests
#[derive(Clone, Serialize, Deserialize)]
pub struct Group {
    pub id: String,
    pub metadata: GroupMetadata,
    pub members: HashMap<PublicKey, GroupMember>,
    #[serde(default)]
    pub editors: HashSet<PublicKey>,
    #[serde(default)]
    pub banned: HashSet<PublicKey>,
    // A Nostr address can only advance once per timestamp. Allocate revisions
    // while the group is locked, before concurrent tasks can reorder saves.
    #[serde(skip)]
    state_clock: std::sync::Arc<parking_lot::Mutex<HashMap<Kind, u64>>>,
    #[serde(skip)]
    pub(crate) legacy_snapshots: HashMap<Kind, EventId>,
    pub join_requests: HashSet<PublicKey>,
    pub invites: HashMap<String, Invite>,
    pub roles: HashSet<GroupRole>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    #[serde(skip, default = "default_scope")]
    pub scope: Scope,
}

impl Default for Group {
    fn default() -> Self {
        Self {
            id: "".to_string(),
            metadata: GroupMetadata::new("".to_string()),
            state_clock: Default::default(),
            legacy_snapshots: Default::default(),
            editors: HashSet::new(),
            banned: HashSet::new(),
            members: HashMap::new(),
            join_requests: HashSet::new(),
            invites: HashMap::new(),
            roles: HashSet::new(),
            created_at: Timestamp::now(),
            updated_at: Timestamp::now(),
            scope: Scope::Default,
        }
    }
}

impl From<&Event> for Group {
    fn from(event: &Event) -> Self {
        let Some(group_id) = event
            .tags
            .iter()
            .find(|t| t.kind() == TagKind::h() || t.kind() == TagKind::d())
            .and_then(|t| t.content())
        else {
            return Self::default();
        };

        let mut group = Self {
            id: group_id.to_string(),
            metadata: GroupMetadata::new(group_id.to_string()),
            updated_at: event.created_at,
            ..Default::default()
        };

        // Apply tags to metadata to handle public/private, open/closed, etc.
        group.metadata.apply_tags(event);

        // Only set created_at for group creation events
        if event.kind == KIND_GROUP_CREATE_9007 {
            group.created_at = event.created_at;
        }

        group
    }
}

impl std::fmt::Debug for Group {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(f, "{{")?;
        writeln!(f, "  id: \"{}\",", self.id)?;
        writeln!(f, "  metadata: {{")?;
        writeln!(f, "    name: \"{}\",", self.metadata.name)?;
        if let Some(about) = &self.metadata.about {
            writeln!(f, "    about: \"{about}\",")?;
        }
        if let Some(picture) = &self.metadata.picture {
            writeln!(f, "    picture: \"{picture}\",")?;
        }
        writeln!(f, "    private: {},", self.metadata.private)?;
        writeln!(f, "    closed: {},", self.metadata.closed)?;
        writeln!(f, "    is_broadcast: {},", self.metadata.is_broadcast)?;
        writeln!(f, "  }},")?;
        writeln!(f, "  members: {{")?;
        for (pubkey, member) in &self.members {
            writeln!(
                f,
                "    {}: {{ roles: [{}] }},",
                pubkey,
                member
                    .roles
                    .iter()
                    .map(|r| format!("\"{r}\""))
                    .collect::<Vec<_>>()
                    .join(", ")
            )?;
        }
        writeln!(f, "  }},")?;
        writeln!(
            f,
            "  join_requests: [{}],",
            self.join_requests
                .iter()
                .map(|pk| format!("\"{pk}\""))
                .collect::<Vec<_>>()
                .join(", ")
        )?;
        writeln!(f, "  invites: {{")?;
        for (code, invite) in &self.invites {
            write!(f, "    {code}: {{ ")?;
            writeln!(
                f,
                "roles: [{}] }},",
                invite
                    .roles
                    .iter()
                    .map(|r| format!("\"{r}\""))
                    .collect::<Vec<_>>()
                    .join(", ")
            )?;
        }
        writeln!(f, "  }},")?;
        writeln!(
            f,
            "  roles: [{}],",
            self.roles
                .iter()
                .map(|r| format!("\"{r}\""))
                .collect::<Vec<_>>()
                .join(", ")
        )?;
        writeln!(f, "  created_at: {},", self.created_at.as_secs())?;
        writeln!(f, "  updated_at: {}", self.updated_at.as_secs())?;
        write!(f, "}}")
    }
}

impl Group {
    fn update_state(&mut self) {
        // println!("[update_state] Updating timestamp");
        self.updated_at = Timestamp::now();
        // Temporarily comment out the full state debug print to reduce noise
        info!(
            "Group state updated: {} ({} members)",
            self.id,
            self.members.len()
        );
        // println!("[update_state] Updated timestamp to {}", self.updated_at.as_secs());
    }

    /// Checks if an event kind is a group management kind that requires a managed group to exist
    pub fn is_group_management_kind(kind: Kind) -> bool {
        ADDRESSABLE_EVENT_KINDS.contains(&kind)
            || ALL_GROUP_KINDS_EXCEPT_DELETE_AND_ADDRESSABLE.contains(&kind)
    }

    pub fn new_with_id(id: String) -> Self {
        Self {
            id: id.clone(),
            metadata: GroupMetadata::new(id),
            state_clock: Default::default(),
            legacy_snapshots: Default::default(),
            editors: HashSet::new(),
            banned: HashSet::new(),
            members: HashMap::new(),
            join_requests: HashSet::new(),
            invites: HashMap::new(),
            roles: HashSet::new(),
            created_at: Timestamp::now(),
            updated_at: Timestamp::now(),
            scope: Scope::Default,
        }
    }

    pub fn new(event: &Event, scope: Scope) -> Result<Self, Error> {
        if event.kind != KIND_GROUP_CREATE_9007 {
            return Err(Error::event_error(
                "Invalid event kind for group creation",
                event.id,
            ));
        }

        let mut group = Self::from(event);
        if group.id.is_empty() {
            return Err(Error::event_error("Group ID not found", event.id));
        }

        // Set the scope for this group
        group.scope = scope;

        // Add the creator as an admin
        // NOTE: In production, if the creator is the relay, it will be filtered out
        // when generating events, so it won't appear in any 9000 or 39xxx events
        group
            .members
            .insert(event.pubkey, GroupMember::new_admin(event.pubkey));

        Ok(group)
    }

    pub fn delete_group_request(
        &self,
        delete_group_request_event: Box<Event>,
        relay_pubkey: &PublicKey,
    ) -> Result<Vec<StoreCommand>, Error> {
        if delete_group_request_event.kind != KIND_GROUP_DELETE_9008 {
            return Err(Error::notice("Invalid event kind for delete group"));
        }

        self.can_delete_group(relay_pubkey, &delete_group_request_event)?;

        // Delete all group kinds possible except this delete request (kind 9008)
        let non_addressable_filter =
            Filter::new().custom_tag(SingleLetterTag::lowercase(Alphabet::H), self.id.to_string());

        let addressable_filter =
            Filter::new().custom_tag(SingleLetterTag::lowercase(Alphabet::D), self.id.to_string());

        Ok(vec![
            StoreCommand::DeleteEvents(non_addressable_filter, self.scope.clone(), None),
            StoreCommand::DeleteEvents(addressable_filter, self.scope.clone(), None),
            StoreCommand::SaveSignedEvent(delete_group_request_event, self.scope.clone(), None),
        ])
    }

    pub fn delete_event_request(
        &mut self,
        delete_request_event: Box<Event>,
        relay_pubkey: &PublicKey,
    ) -> Result<Vec<StoreCommand>, Error> {
        if delete_request_event.kind != KIND_GROUP_DELETE_EVENT_9005 {
            return Err(Error::notice("Invalid event kind for delete event"));
        }

        // Get the event IDs from the tags
        let event_ids: Vec<_> = delete_request_event.tags.event_ids().copied().collect();
        if event_ids.is_empty() {
            return Err(Error::notice("No event IDs found in delete request"));
        }

        // For deletion events, we use the event's pubkey since it's signed
        // No need for NIP-42 authentication - the signature proves identity
        let deletion_pubkey = Some(delete_request_event.pubkey);
        self.can_delete_event(
            &deletion_pubkey,
            relay_pubkey,
            &delete_request_event,
            "event",
        )?;

        // We may be deleting invites, remove them from memory too.
        let codes_to_remove: Vec<_> = self
            .invites
            .iter()
            .filter_map(|(code, invite)| {
                if event_ids.contains(&invite.event_id) {
                    Some(code.clone())
                } else {
                    None
                }
            })
            .collect();

        for code in codes_to_remove {
            self.invites.remove(&code);
        }

        // Constrain the deletion to this group.
        //
        // `can_delete_event` only establishes that the signer is an admin *here*;
        // it says nothing about where the targeted events live. Without the `h`
        // tag below, the filter is "these event ids" and nothing more, so anyone
        // admitted to the relay could create a throwaway group -- 9007 makes its
        // creator the sole admin -- and then delete any event in the scope by id.
        // Pairing the ids with the group's own tag means a target that belongs to
        // another group simply does not match, and is left alone.
        let filter = Filter::new()
            .ids(event_ids)
            .custom_tag(SingleLetterTag::lowercase(Alphabet::H), self.id.to_string());

        Ok(vec![
            StoreCommand::DeleteEvents(filter, self.scope.clone(), None),
            StoreCommand::SaveSignedEvent(delete_request_event, self.scope.clone(), None),
        ])
    }

    pub fn add_members_from_event(
        &mut self,
        members_event: Box<Event>,
        relay_pubkey: &PublicKey,
    ) -> Result<Vec<StoreCommand>, Error> {
        if members_event.kind != KIND_GROUP_ADD_USER_9000 {
            return Err(Error::notice("Invalid event kind for add members"));
        }

        if !self.can_edit_members(&members_event.pubkey, relay_pubkey) {
            error!(
                "User {} is not authorized to add users to this group",
                members_event.pubkey
            );

            return Err(Error::notice(
                "User is not authorized to add users to this group",
            ));
        }

        let group_members = members_event
            .tags
            .filter(TagKind::p())
            .map(GroupMember::try_from)
            .filter_map(Result::ok);

        self.add_members(group_members)?;

        let mut events = vec![StoreCommand::SaveSignedEvent(
            members_event,
            self.scope.clone(),
            None,
        )];
        let admins_event = self.generate_admins_event(relay_pubkey)?;
        events.push(StoreCommand::SaveUnsignedEvent(
            admins_event,
            self.scope.clone(),
            None,
        ));
        let members_event = self.generate_members_event(relay_pubkey);
        events.push(StoreCommand::SaveUnsignedEvent(
            members_event,
            self.scope.clone(),
            None,
        ));

        Ok(events)
    }

    pub fn add_members(
        &mut self,
        group_members: impl Iterator<Item = GroupMember>,
    ) -> Result<(), Error> {
        let snapshot = self.snapshot_membership();

        for member in group_members {
            if self.banned.contains(&member.pubkey) {
                self.restore_membership(&snapshot);
                return Err(Error::notice("channel-banned"));
            }
            self.join_requests.remove(&member.pubkey);

            // If the member exists, check if we're removing the last admin
            if let Some(existing) = self.members.get(&member.pubkey) {
                // Prevent removing the last admin role.
                if self.admin_pubkeys().len() == 1
                    && existing.roles.contains(&GroupRole::Admin)
                    && !member.roles.contains(&GroupRole::Admin)
                {
                    self.restore_membership(&snapshot);
                    return Err(Error::notice("Notice: Cannot unset last admin role"));
                }
            }

            self.members.insert(member.pubkey, member);
        }

        self.update_roles();
        self.update_state();

        // Validate the group still has at least one admin
        if let Err(err) = self.validate_has_admin() {
            self.restore_membership(&snapshot);
            return Err(err);
        }

        self.editors.retain(|key| {
            self.members
                .get(key)
                .is_some_and(|m| !m.is(GroupRole::Admin))
        });
        Ok(())
    }

    pub fn add_pubkey(&mut self, pubkey: PublicKey) -> Result<(), Error> {
        let member = GroupMember::new_member(pubkey);
        self.add_members(vec![member].into_iter())
    }

    pub fn admin_pubkeys(&self) -> Vec<PublicKey> {
        self.members
            .values()
            .filter(|member| member.is(GroupRole::Admin))
            .map(|member| member.pubkey)
            .collect::<Vec<_>>()
    }

    /// Check if the group has at least one admin
    pub fn has_admin(&self) -> bool {
        self.members
            .values()
            .any(|member| member.is(GroupRole::Admin))
    }

    /// Validate that the group has at least one admin, return error if not
    pub fn validate_has_admin(&self) -> Result<(), Error> {
        if !self.has_admin() {
            return Err(Error::notice("Group must have at least one admin"));
        }
        Ok(())
    }

    /// Membership as it stood before a mutation, so a rejected one can be undone.
    ///
    /// The membership handlers mutate `self` as they walk the event's `p` tags and
    /// only check the group's invariants afterwards. The error propagates and no
    /// events are stored, but the handlers run against a `DashMap` `RefMut` -- the
    /// live group -- so the half-applied mutation stayed. One 9001 naming both
    /// remaining admins slipped past the per-tag last-admin guard (it snapshots
    /// `admins` before the loop, so the count never drops during it), removed
    /// both, and failed `validate_has_admin`. The group was left with zero admins
    /// and nobody who could edit it, until a restart rebuilt state from the
    /// stored events.
    fn snapshot_membership(&self) -> MembershipSnapshot {
        MembershipSnapshot {
            members: self.members.clone(),
            join_requests: self.join_requests.clone(),
        }
    }

    fn restore_membership(&mut self, snapshot: &MembershipSnapshot) {
        self.members = snapshot.members.clone();
        self.join_requests = snapshot.join_requests.clone();
        // Both are derived from `members`, so they have to be recomputed rather
        // than snapshotted.
        self.update_roles();
        self.update_state();
    }

    pub fn remove_members(
        &mut self,
        members_event: Box<Event>,
        relay_pubkey: &PublicKey,
    ) -> Result<Vec<StoreCommand>, Error> {
        if members_event.kind != KIND_GROUP_REMOVE_USER_9001 {
            return Err(Error::notice("Invalid event kind for remove members"));
        }

        if !self.can_edit_members(&members_event.pubkey, relay_pubkey) {
            error!(
                "User {} is not authorized to remove users from this group",
                members_event.pubkey
            );
            return Err(Error::notice(
                "User is not authorized to remove users from this group",
            ));
        }

        let admins = self.admin_pubkeys();
        let mut removed_admins = false;
        let snapshot = self.snapshot_membership();

        for tag in members_event.tags.filter(TagKind::p()) {
            let member = match GroupMember::try_from(tag) {
                Ok(member) => member,
                Err(err) => {
                    // A malformed tag halfway through the list would otherwise
                    // leave the earlier removals applied.
                    self.restore_membership(&snapshot);
                    return Err(err);
                }
            };
            let removed_pubkey = member.pubkey;

            // Exit early if this removal would remove the last admin.
            if admins.len() == 1 && admins.contains(&removed_pubkey) {
                self.restore_membership(&snapshot);
                return Err(Error::notice("Cannot remove last admin"));
            }

            // Skip if the member doesn't exist.
            if !self.members.contains_key(&removed_pubkey) {
                continue;
            }

            let is_admin = self.is_admin(&removed_pubkey);
            self.members.remove(&removed_pubkey);
            self.join_requests.remove(&removed_pubkey);

            if is_admin {
                removed_admins = true;
            }
        }

        self.update_roles();
        self.update_state();

        // Validate the group still has at least one admin after removal
        if let Err(err) = self.validate_has_admin() {
            self.restore_membership(&snapshot);
            return Err(err);
        }

        self.editors.retain(|key| self.members.contains_key(key));
        let mut events = vec![StoreCommand::SaveSignedEvent(
            members_event,
            self.scope.clone(),
            None,
        )];
        if removed_admins {
            let admins_event = self.generate_admins_event(relay_pubkey)?;
            events.push(StoreCommand::SaveUnsignedEvent(
                admins_event,
                self.scope.clone(),
                None,
            ));
        }
        let members_event = self.generate_members_event(relay_pubkey);
        events.push(StoreCommand::SaveUnsignedEvent(
            members_event,
            self.scope.clone(),
            None,
        ));

        Ok(events)
    }

    pub fn set_metadata(&mut self, event: &Event, relay_pubkey: &PublicKey) -> Result<(), Error> {
        self.edit_metadata(event, relay_pubkey, false)
    }

    pub(crate) fn edit_metadata(
        &mut self,
        event: &Event,
        relay_pubkey: &PublicKey,
        public_editor: bool,
    ) -> Result<(), Error> {
        if event.kind != KIND_GROUP_EDIT_METADATA_9002 {
            return Err(Error::notice("Invalid event kind for set metadata"));
        }

        if !self.can_edit_metadata(&event.pubkey, relay_pubkey) {
            let delegated = self.editors.contains(&event.pubkey) && self.is_member(&event.pubkey);
            let public = public_editor && !self.metadata.private && !self.metadata.hidden;
            if self.banned.contains(&event.pubkey) || !(delegated || public) {
                return Err(Error::event_error(
                    "channel-denied: User cannot edit metadata",
                    event.id,
                ));
            }
            // Validate the entire patch before mutating anything. In particular,
            // do not feed arbitrary extension tags into the metadata passthrough.
            let mut fields = HashSet::new();
            for tag in event.tags.iter() {
                let parts = tag.as_slice();
                if parts.len() != 2
                    || !matches!(
                        parts[0].as_str(),
                        "name" | "about" | "picture" | "h" | "client"
                    )
                    || !fields.insert(parts[0].as_str())
                {
                    return Err(Error::event_error(
                        "channel-fields: only name, about and picture may be edited",
                        event.id,
                    ));
                }
            }
            if !event.content.is_empty()
                || !fields
                    .iter()
                    .any(|k| matches!(*k, "name" | "about" | "picture"))
            {
                return Err(Error::event_error("channel-fields: invalid edit", event.id));
            }
            for tag in event.tags.iter() {
                let parts = tag.as_slice();
                match parts[0].as_str() {
                    "name" => self.metadata.name = parts[1].clone(),
                    "about" => self.metadata.about = Some(parts[1].clone()),
                    "picture" => self.metadata.picture = Some(parts[1].clone()),
                    _ => (),
                }
            }
            self.update_state();
            return Ok(());
        }

        self.metadata.apply_tags(event);
        self.update_state();
        Ok(())
    }

    /// An extension without p tags: older 9006 handlers cannot accidentally
    /// demote a target when they don't understand the requested action.
    fn channel_action(
        &mut self,
        event: Box<Event>,
        relay_pubkey: &PublicKey,
    ) -> Result<Vec<StoreCommand>, Error> {
        let invalid = || Error::event_error("channel-action: invalid target or action", event.id);
        let mut actions = event.tags.filter(TagKind::custom("channel-action"));
        let [_, action, target, relay] = actions.next().ok_or_else(invalid)?.as_slice() else {
            return Err(invalid());
        };
        let key = PublicKey::from_hex(target).map_err(|_| invalid())?;
        if actions.next().is_some()
            || event.tags.filter(TagKind::h()).count() != 1
            || event.tags.find(TagKind::p()).is_some()
            || relay != &relay_pubkey.to_hex()
            || key == event.pubkey
            || key == *relay_pubkey
            || self.is_admin(&key)
        {
            return Err(invalid());
        }
        match action.as_str() {
            "grant-editor" if self.is_member(&key) => {
                self.editors.insert(key);
            }
            "revoke-editor" => {
                self.editors.remove(&key);
            }
            "ban" => {
                self.editors.remove(&key);
                self.members.remove(&key);
                self.join_requests.remove(&key);
                self.banned.insert(key);
            }
            "unban" => {
                self.banned.remove(&key);
            }
            _ => return Err(invalid()),
        }
        drop(actions);
        self.update_roles();
        self.update_state();
        Ok(vec![
            StoreCommand::SaveSignedEvent(event, self.scope.clone(), None),
            StoreCommand::SaveUnsignedEvent(
                self.generate_members_event(relay_pubkey),
                self.scope.clone(),
                None,
            ),
        ])
    }

    /// Changes the roles of one or more group members.
    ///
    /// This method enforces several important constraints to maintain group integrity:
    /// 1. Only admins or the relay can change roles
    /// 2. The last admin's role cannot be changed to non-admin
    /// 3. The target users must already be members of the group
    ///
    /// # Arguments
    /// * `event` - The event containing role changes. Must have p-tags with pubkey and role.
    /// * `relay_pubkey` - The relay's public key, which has special permissions.
    ///
    /// # Returns
    /// * `Ok(())` if the roles were successfully updated
    /// * `Err` if:
    ///   - The user is not authorized to change roles
    ///   - Attempting to remove the last admin
    ///   - Invalid tag format
    pub fn set_roles(
        &mut self,
        event: Box<Event>,
        relay_pubkey: &PublicKey,
    ) -> Result<Vec<StoreCommand>, Error> {
        if event.kind != KIND_GROUP_SET_ROLES_9006 {
            return Err(Error::notice("Invalid event kind for set roles"));
        }

        if !self.can_edit_members(&event.pubkey, relay_pubkey) {
            return Err(Error::notice("User is not authorized to set roles"));
        }
        if event.tags.find(TagKind::custom("channel-action")).is_some() {
            return self.channel_action(event, relay_pubkey);
        }

        let current_admins = self.admin_pubkeys();
        for tag in event.tags.filter(TagKind::p()) {
            let member = GroupMember::try_from(tag)?;
            if !self.is_member(&member.pubkey) {
                return Err(Error::event_error(
                    "channel-action: target is not a member",
                    event.id,
                ));
            }
            if current_admins.len() == 1
                && current_admins.contains(&member.pubkey)
                && !member.roles.contains(&GroupRole::Admin)
            {
                return Err(Error::notice("Notice: Cannot unset last admin role"));
            }
        }

        // The loop above only rejects demoting the *sole* admin. An event that
        // demotes two of two admins clears that check tag by tag and is caught
        // only by `validate_has_admin` below -- after the roles have already been
        // written to the live group.
        let snapshot = self.snapshot_membership();

        for tag in event.tags.filter(TagKind::p()) {
            let member = GroupMember::try_from(tag)?;
            if let Some(existing_member) = self.members.get_mut(&member.pubkey) {
                existing_member.roles = member.roles;
            }
        }

        self.update_roles();
        self.update_state();

        // Validate the group still has at least one admin after role changes
        if let Err(err) = self.validate_has_admin() {
            self.restore_membership(&snapshot);
            return Err(err);
        }

        self.editors.retain(|key| {
            self.members
                .get(key)
                .is_some_and(|m| !m.is(GroupRole::Admin))
        });
        let roles_event = self.generate_roles_event(relay_pubkey);
        let members_event = self.generate_members_event(relay_pubkey);
        // Clients and startup recovery use 39001, not just the member list.
        let admins_event = self.generate_admins_event(relay_pubkey)?;

        Ok(vec![
            StoreCommand::SaveSignedEvent(event, self.scope.clone(), None),
            StoreCommand::SaveUnsignedEvent(roles_event, self.scope.clone(), None),
            StoreCommand::SaveUnsignedEvent(members_event, self.scope.clone(), None),
            StoreCommand::SaveUnsignedEvent(admins_event, self.scope.clone(), None),
        ])
    }

    /// Only a code-free request to a closed channel can become pending.
    /// Reject invalid credentials without storing them or consuming a slot.
    pub fn join_request(
        &mut self,
        event: Box<Event>,
        relay_pubkey: &PublicKey,
    ) -> Result<Vec<StoreCommand>, Error> {
        if event.kind != KIND_GROUP_USER_JOIN_REQUEST_9021 {
            return Err(Error::notice(format!(
                "Invalid event kind for join request {}",
                event.kind
            )));
        }

        if self.banned.contains(&event.pubkey) {
            return Err(Error::event_error("channel-banned", event.id));
        }
        // If user is already a member, reject with NIP-29 compliant error
        if self.members.contains_key(&event.pubkey) {
            info!("User {} is already a member", event.pubkey);
            return Err(Error::duplicate("User is already a member"));
        }

        let mut codes = event.tags.filter(TagKind::custom("code"));
        let code_tag = codes.next();
        if codes.next().is_some() || code_tag.is_some_and(|t| t.as_slice().len() != 2) {
            return Err(Error::event_error("channel-invite-invalid", event.id));
        }
        drop(codes);
        if let Some(tag) = code_tag {
            let invite = self
                .invites
                .get_mut(&tag.as_slice()[1])
                .filter(|i| i.can_use())
                .ok_or_else(|| Error::event_error("channel-invite-invalid", event.id))?;
            invite.mark_used(event.pubkey, event.created_at);
        } else if self.metadata.closed {
            self.join_requests.insert(event.pubkey);
            self.update_state();
            return self.create_join_request_commands(false, event, relay_pubkey);
        }
        // Invitation redemption conveys membership only, even after replay.
        self.members
            .insert(event.pubkey, GroupMember::new_member(event.pubkey));
        self.join_requests.remove(&event.pubkey);
        self.update_state();
        self.create_join_request_commands(true, event, relay_pubkey)
    }

    /// Handles group management events (add/remove users).
    /// Returns updated group events if the management action was successful.
    pub fn handle_group_content(
        &mut self,
        event: Box<Event>,
        relay_pubkey: &PublicKey,
    ) -> Result<Vec<StoreCommand>, Error> {
        let is_admin = self.is_admin(&event.pubkey);
        let is_member = self.is_member(&event.pubkey);
        let event_pubkey = event.pubkey;
        let event_kind = event.kind;
        let event_id = event.id;

        if self.banned.contains(&event.pubkey) {
            return Err(Error::event_error("channel-banned", event_id));
        }
        // Check broadcast restrictions first
        if self.metadata.is_broadcast
            && !is_admin
            && ![
                KIND_GROUP_USER_JOIN_REQUEST_9021,
                KIND_GROUP_USER_LEAVE_REQUEST_9022,
            ]
            .contains(&event_kind)
        {
            warn!(
                "Blocked non-admin event {} (kind {}) in broadcast group {}",
                event_id, event_kind, self.id
            );
            // Use Error::restricted as planned
            return Err(Error::restricted("Only admins can post in broadcast mode"));
        }

        let mut commands = vec![StoreCommand::SaveSignedEvent(
            event,
            self.scope.clone(),
            None,
        )];

        if self.metadata.restricted && !is_member {
            return Err(Error::restricted("Only members can post in this group"));
        }

        // Preserve legacy open-group auto-join behavior. Unrestricted closed
        // groups accept content without silently changing membership.
        if !self.metadata.closed && !is_member {
            self.add_pubkey(event_pubkey)?;
            commands.extend(
                self.generate_membership_events(relay_pubkey)?
                    .into_iter()
                    .map(|e| StoreCommand::SaveUnsignedEvent(e, self.scope.clone(), None)),
            );
        }

        Ok(commands)
    }

    fn create_join_request_commands(
        &self,
        auto_joined: bool,
        event: Box<Event>,
        relay_pubkey: &PublicKey,
    ) -> Result<Vec<StoreCommand>, Error> {
        // println!(
        //     "[create_join_request_commands] Starting, auto_joined={}",
        //     auto_joined
        // );
        if event.kind != KIND_GROUP_USER_JOIN_REQUEST_9021 {
            // println!(
            //     "[create_join_request_commands] Invalid event kind: {}",
            //     event.kind
            // );
            return Err(Error::notice(format!(
                "Invalid event kind for join request {}",
                event.kind
            )));
        }

        let mut commands = vec![StoreCommand::SaveSignedEvent(
            event,
            self.scope.clone(),
            None,
        )];
        // println!("[create_join_request_commands] Added SaveSignedEvent to commands");

        if auto_joined {
            // println!(
            //     "[create_join_request_commands] User auto-joined, generating membership events"
            // );
            let membership_events = self.generate_membership_events(relay_pubkey)?;
            // println!(
            //     "[create_join_request_commands] Generated {} membership events",
            //     membership_events.len()
            // );

            commands.extend(
                membership_events
                    .into_iter()
                    .map(|e| StoreCommand::SaveUnsignedEvent(e, self.scope.clone(), None)),
            );
            // println!(
            //     "[create_join_request_commands] Extended commands, now have {} total",
            //     commands.len()
            // );
        }

        // println!(
        //     "[create_join_request_commands] Returning {} commands",
        //     commands.len()
        // );
        Ok(commands)
    }

    pub fn create_invite(
        &mut self,
        invite_event: &Event,
        relay_pubkey: &PublicKey,
    ) -> Result<bool, Error> {
        if invite_event.kind != KIND_GROUP_CREATE_INVITE_9009 {
            return Err(Error::notice(format!(
                "Invalid event kind for create invite {}",
                invite_event.kind
            )));
        }

        if !self.can_create_invites(&invite_event.pubkey, relay_pubkey) {
            return Err(Error::notice("User is not authorized to create invites"));
        }

        let invite_code = invite_event
            .tags
            .find(TagKind::custom("code"))
            .and_then(|t| t.content())
            .ok_or_else(|| Error::notice("Invite code not found in tag"))?;

        // Check for duplicate invite code
        if self.invites.contains_key(invite_code) {
            return Err(Error::event_error(
                "Invite code already exists",
                invite_event.id,
            ));
        }

        // The code is whatever the client sent, so the relay is the only thing
        // standing between a four-character invite and a guessing loop.
        if invite_code.chars().count() < MIN_INVITE_CODE_LEN {
            return Err(Error::event_error(
                "Invite code is too short to be secret; use at least 16 characters",
                invite_event.id,
            ));
        }

        // Check if the invite is reusable
        let is_reusable = invite_event
            .tags
            .iter()
            .any(|t| t.kind() == TagKind::custom("reusable"));

        let mut invite = Invite::new(invite_event.id, HashSet::from([GroupRole::Member]));
        invite.reusable = is_reusable;
        Self::apply_invite_limits(&mut invite, invite_event, true);

        self.invites.insert(invite_code.to_string(), invite);
        self.update_state();
        Ok(true)
    }

    /// Expiry and use ceiling for an invite, from its 9009 event.
    ///
    /// Shared by creation and by startup replay so the two cannot drift: the
    /// replay path used to restore only the code and `reusable`, which is how
    /// every invite lost its limits on restart. `with_defaults` is false for
    /// grandfathered invites (see `INVITE_LIMITS_SINCE`), which then get only
    /// what their tags say.
    fn apply_invite_limits(invite: &mut Invite, invite_event: &Event, with_defaults: bool) {
        // Expiry, from an explicit `expiration` tag (NIP-40 spelling) or the
        // default. An invite is a credential; credentials expire.
        let explicit_expiry = invite_event
            .tags
            .find(TagKind::custom("expiration"))
            .and_then(|t| t.content())
            .and_then(|v| v.parse::<u64>().ok())
            .map(Timestamp::from);
        invite.expires_at = explicit_expiry.or_else(|| {
            with_defaults.then(|| {
                Timestamp::from(invite_event.created_at.as_secs() + DEFAULT_INVITE_TTL_SECS)
            })
        });

        // Only reusable invites need a use ceiling; a single-use invite is
        // already bounded by `redeemed_by`.
        if invite.reusable {
            let explicit_max = invite_event
                .tags
                .find(TagKind::custom("max_uses"))
                .and_then(|t| t.content())
                .and_then(|v| v.parse::<u32>().ok())
                .filter(|v| *v > 0);
            invite.max_uses =
                explicit_max.or_else(|| with_defaults.then_some(DEFAULT_INVITE_MAX_USES));
        }
    }

    pub fn leave_request(
        &mut self,
        event: Box<Event>,
        relay_pubkey: &PublicKey,
    ) -> Result<Vec<StoreCommand>, Error> {
        if event.kind != KIND_GROUP_USER_LEAVE_REQUEST_9022 {
            return Err(Error::notice(format!(
                "Invalid event kind for leave request {}",
                event.kind
            )));
        }

        self.join_requests.remove(&event.pubkey);

        // Check if the user is an admin and if they're the last admin
        let is_admin = self.is_admin(&event.pubkey);
        if is_admin && self.admin_pubkeys().len() == 1 {
            return Err(Error::notice("Cannot remove last admin"));
        }

        let removed = self.members.remove(&event.pubkey).is_some();
        self.editors.remove(&event.pubkey);
        self.update_state();

        if removed {
            let mut commands = vec![StoreCommand::SaveSignedEvent(
                event,
                self.scope.clone(),
                None,
            )];

            // If the user was an admin, also generate an updated admins event
            if is_admin {
                let admins_event = self.generate_admins_event(relay_pubkey)?;
                commands.push(StoreCommand::SaveUnsignedEvent(
                    admins_event,
                    self.scope.clone(),
                    None,
                ));
            }

            // Always generate a members event
            let members_event = self.generate_members_event(relay_pubkey);
            commands.push(StoreCommand::SaveUnsignedEvent(
                members_event,
                self.scope.clone(),
                None,
            ));

            Ok(commands)
        } else {
            Ok(vec![])
        }
    }

    pub fn is_admin(&self, pubkey: &PublicKey) -> bool {
        let member = self.members.get(pubkey);
        if let Some(member) = member {
            member.is(GroupRole::Admin)
        } else {
            false
        }
    }

    pub fn is_member(&self, pubkey: &PublicKey) -> bool {
        self.members.contains_key(pubkey)
    }

    // State loading methods - used during startup to rebuild state from stored events
    pub fn load_metadata_from_event(&mut self, event: &Event) -> Result<(), Error> {
        self.metadata.apply_tags(event);
        self.update_timestamps(event);
        Ok(())
    }

    pub fn load_members_from_event(&mut self, event: &Event) -> Result<(), Error> {
        let pubkey_and_roles = event
            .tags
            .iter()
            .filter(|t| t.kind() == TagKind::p())
            .filter_map(|t| {
                let [_, pubkey, roles @ ..] = t.as_slice() else {
                    return None;
                };

                let pubkey = PublicKey::parse(pubkey).ok()?;
                Some((pubkey, roles))
            })
            .collect::<Vec<_>>();

        // Handle based on event kind
        if event.kind == KIND_GROUP_MEMBERS_39002 {
            let keys = |name: &'static str| {
                event
                    .tags
                    .filter(TagKind::custom(name))
                    .filter_map(|t| PublicKey::from_hex(t.content()?).ok())
                    .collect()
            };
            self.editors = keys("editor");
            self.banned = keys("banned");
            // Kind 39002: Members list without roles
            // For each pubkey listed, ensure they have at least the Member role
            for (pubkey, _) in pubkey_and_roles {
                if let Some(existing_member) = self.members.get_mut(&pubkey) {
                    // Member exists - ensure they have Member role (in addition to any existing roles)
                    existing_member.roles.insert(GroupRole::Member);
                } else {
                    // New member without roles - default to Member role
                    self.members.insert(
                        pubkey,
                        GroupMember::new(pubkey, HashSet::from([GroupRole::Member])),
                    );
                }
            }
        } else {
            // Kind 39001 or other events: Include role information
            for (pubkey, roles) in pubkey_and_roles {
                let mut roles = roles.to_vec();
                if roles.is_empty() {
                    roles.push(GroupRole::Member.to_string());
                }

                let new_roles = roles
                    .iter()
                    .map(|r| GroupRole::from_str(r).unwrap_or(GroupRole::Member))
                    .collect::<HashSet<_>>();

                // Merge roles instead of replacing - if member already exists, combine their roles
                if let Some(existing_member) = self.members.get_mut(&pubkey) {
                    // Union the existing roles with the new roles
                    existing_member.roles.extend(new_roles);
                } else {
                    // New member, insert with the roles from this event
                    self.members
                        .insert(pubkey, GroupMember::new(pubkey, new_roles));
                }
            }
        }

        self.update_roles();
        self.update_timestamps(event);
        Ok(())
    }

    pub fn load_join_request_from_event(&mut self, event: &Event) -> Result<(), Error> {
        // Recount invite use from history. Replay must see the 9009s first
        // (see `Groups::load_groups`), or the code is not known yet.
        //
        // Counts every 9021 that named a known code, including ones refused at
        // the time because the invite was already spent. That can only
        // over-count, i.e. err towards an invite running out sooner, never
        // towards a spent invite coming back to life.
        if let Some(code) = event
            .tags
            .find(TagKind::custom("code"))
            .and_then(|t| t.content())
        {
            if let Some(invite) = self.invites.get_mut(code) {
                invite.mark_used(event.pubkey, event.created_at);
            }
            // A redeemed invite isn't a pending request after leave or kick.
            return Ok(());
        }
        if !self.members.contains_key(&event.pubkey) && !self.banned.contains(&event.pubkey) {
            self.join_requests.insert(event.pubkey);
            self.update_timestamps(event);
        }
        Ok(())
    }

    pub fn load_invite_from_event(&mut self, event: &Event) -> Result<(), Error> {
        if let Some(code) = event
            .tags
            .find(TagKind::custom("code"))
            .and_then(|t| t.content())
        {
            // Check if the invite is reusable
            let is_reusable = event
                .tags
                .iter()
                .any(|t| t.kind() == TagKind::custom("reusable"));

            let mut invite = Invite::new(event.id, HashSet::from([GroupRole::Member]));
            invite.reusable = is_reusable;
            Self::apply_invite_limits(
                &mut invite,
                event,
                event.created_at.as_secs() >= INVITE_LIMITS_SINCE,
            );

            self.invites.insert(code.to_string(), invite);
            self.update_timestamps(event);
        }
        Ok(())
    }

    // Helper methods
    pub fn update_roles(&mut self) {
        let unique_roles = self
            .members
            .values()
            .flat_map(|m| m.roles.iter().cloned())
            .collect::<HashSet<_>>();

        self.roles = unique_roles;
    }

    pub fn extract_group_id(event: &Event) -> Option<&str> {
        let result = match event.kind {
            k if k.is_addressable() => event.tags.find(TagKind::d()).and_then(|t| t.content()),
            _ => event.tags.find(TagKind::h()).and_then(|t| t.content()),
        };
        // println!("[extract_group_id] result: {:?}", result);
        result
    }

    pub fn extract_group_h_tag(event: &Event) -> Option<&str> {
        event.tags.find(TagKind::h()).and_then(|t| t.content())
    }

    pub fn verify_member_access(&self, pubkey: &PublicKey, event_kind: Kind) -> Result<(), Error> {
        if event_kind != KIND_GROUP_USER_JOIN_REQUEST_9021
            && self.metadata.closed
            && !self.is_member(pubkey)
        {
            return Err(Error::restricted(format!(
                "User {pubkey} is not a member of this group"
            )));
        }
        Ok(())
    }

    pub fn update_timestamps(&mut self, event: &Event) {
        // Only update created_at if this is a group creation event
        if event.kind == KIND_GROUP_CREATE_9007 {
            self.created_at = event.created_at;
        }
        // Always update updated_at to the latest timestamp
        self.updated_at = std::cmp::max(self.updated_at, event.created_at);
    }

    pub(crate) fn remember_state_time(&self, kind: Kind, at: Timestamp) {
        let mut clock = self.state_clock.lock();
        let last = clock.entry(kind).or_default();
        *last = (*last).max(at.as_secs());
    }

    pub(crate) fn is_current_legacy_snapshot(&self, event: &Event) -> bool {
        self.legacy_snapshots.get(&event.kind) == Some(&event.id)
            && self.state_clock.lock().get(&event.kind) == Some(&event.created_at.as_secs())
    }

    fn next_state_time(&self, kind: Kind) -> Timestamp {
        let mut clock = self.state_clock.lock();
        let last = clock.entry(kind).or_default();
        *last = Timestamp::now().as_secs().max(last.saturating_add(1));
        Timestamp::from(*last)
    }

    /// Generates all membership-related events for the group
    /// Returns moderation events (9000) for members and metadata events (39001, 39002)
    ///
    /// NOTE: When called during initial group creation, this generates kind:9000 events
    /// establishing each member's entry into the group (signed by relay).
    /// The 39001/39002 events reflect the current membership state.
    pub fn generate_membership_events(
        &self,
        relay_pubkey: &PublicKey,
    ) -> Result<Vec<UnsignedEvent>, Error> {
        let mut events = Vec::new();

        // Generate kind:9000 (put-user) events for each member to establish moderation history
        // These are signed by the relay on behalf of the system
        for member in self.members.values() {
            events.push(self.generate_put_user_event_for_member(relay_pubkey, member));
        }

        // Generate kind:39001 (admins) - relay-signed metadata reflecting current admin list
        events.push(self.generate_admins_event(relay_pubkey)?);

        // Generate kind:39002 (members) - relay-signed metadata reflecting current member list
        events.push(self.generate_members_event(relay_pubkey));

        Ok(events)
    }

    /// Generate a kind:9000 event for a specific member
    /// This is signed by the relay on behalf of the admin/system
    fn generate_put_user_event_for_member(
        &self,
        relay_pubkey: &PublicKey,
        member: &GroupMember,
    ) -> UnsignedEvent {
        // Determine the primary role for this member
        let role = if member.roles.contains(&GroupRole::Admin) {
            GroupRole::Admin
        } else {
            GroupRole::Member
        };

        UnsignedEvent::new(
            *relay_pubkey,
            Timestamp::now_with_supplier(&Instant::now()),
            KIND_GROUP_ADD_USER_9000,
            vec![
                Tag::custom(
                    TagKind::p(),
                    vec![member.pubkey.to_string(), role.as_tuple().0.to_string()],
                ),
                Tag::custom(TagKind::h(), [self.id.clone()]),
            ],
            "".to_string(),
        )
    }

    pub fn generate_admins_event(&self, relay_pubkey: &PublicKey) -> Result<UnsignedEvent, Error> {
        // Collect all admins (including relay if it's legitimately a member/admin)
        let admins: Vec<_> = self
            .members
            .values()
            .filter(|member| {
                // Only include members with Admin role
                member
                    .roles
                    .iter()
                    .any(|role| matches!(role, GroupRole::Admin))
            })
            .collect();

        let mut tags = Vec::new();
        tags.push(Tag::identifier(self.id.clone()));

        for admin in admins {
            let mut tag_vals: Vec<String> = vec![admin.pubkey.to_string()];
            // Only include admin-related roles (not Member role) in the 39001 event
            tag_vals.extend(
                admin
                    .roles
                    .iter()
                    .filter(|role| matches!(role, GroupRole::Admin))
                    .map(|role| format!("{role:?}")),
            );

            let tag = Tag::custom(TagKind::p(), tag_vals);
            tags.push(tag);
        }

        // Validate we have at least one admin
        if tags.len() <= 1 {
            return Err(Error::notice(
                "Cannot generate 39001 event: group has no admins",
            ));
        }

        Ok(UnsignedEvent::new(
            *relay_pubkey,
            self.next_state_time(KIND_GROUP_ADMINS_39001),
            KIND_GROUP_ADMINS_39001,
            tags,
            "".to_string(),
        ))
    }

    pub fn generate_members_event(&self, relay_pubkey: &PublicKey) -> UnsignedEvent {
        // Include all members (including relay if it's legitimately a member)
        let members: Vec<&PublicKey> = self.members.keys().collect();

        let mut tags = Vec::new();
        tags.push(Tag::identifier(self.id.clone()));

        for pubkey in members {
            tags.push(Tag::public_key(*pubkey));
        }
        for key in &self.editors {
            tags.push(Tag::custom(TagKind::custom("editor"), [key.to_hex()]));
        }
        for key in &self.banned {
            tags.push(Tag::custom(TagKind::custom("banned"), [key.to_hex()]));
        }

        UnsignedEvent::new(
            *relay_pubkey,
            self.next_state_time(KIND_GROUP_MEMBERS_39002),
            KIND_GROUP_MEMBERS_39002,
            tags,
            "".to_string(),
        )
    }

    /// Generates all metadata-related events for the group
    pub fn generate_metadata_events(
        &self,
        relay_pubkey: &PublicKey,
        relay_url: &str,
    ) -> Vec<UnsignedEvent> {
        vec![
            self.generate_metadata_event(relay_pubkey, relay_url),
            self.generate_roles_event(relay_pubkey),
        ]
    }

    /// Generates all group state events
    pub fn generate_all_state_events(
        &self,
        relay_pubkey: &PublicKey,
        relay_url: &str,
    ) -> Result<Vec<UnsignedEvent>, Error> {
        let mut events = self.generate_metadata_events(relay_pubkey, relay_url);
        events.extend(self.generate_membership_events(relay_pubkey)?);
        Ok(events)
    }
}

// Event generation based on current state
impl Group {
    pub fn generate_metadata_event(&self, pubkey: &PublicKey, relay_url: &str) -> UnsignedEvent {
        // Private = needs authentication to read
        let access = if self.metadata.private {
            "private"
        } else {
            "public"
        };

        // Open = automatic creation of 9000 events when a 9021 comes
        let visibility = if self.metadata.closed {
            "closed"
        } else {
            "open"
        };

        let mut tags = vec![
            Tag::identifier(self.id.clone()),
            Tag::custom(TagKind::Name, [self.metadata.name.clone()]),
            Tag::custom(TagKind::custom(access), &[] as &[String]),
            Tag::custom(TagKind::custom(visibility), &[] as &[String]),
        ];

        if let Some(about) = &self.metadata.about {
            tags.push(Tag::custom(TagKind::custom("about"), [about.clone()]));
        }

        if let Some(picture) = &self.metadata.picture {
            tags.push(Tag::custom(TagKind::custom("picture"), [picture.clone()]));
        }

        if let Some(banner) = &self.metadata.banner {
            tags.push(Tag::custom(TagKind::custom("banner"), [banner.clone()]));
        }

        if let Some(parent) = &self.metadata.parent {
            tags.push(Tag::custom(TagKind::custom("parent"), [parent.clone()]));
        }

        if let Some(channel_kind) = &self.metadata.channel_kind {
            tags.push(Tag::custom(TagKind::custom("t"), [channel_kind.clone()]));
        }

        if self.metadata.hidden {
            tags.push(Tag::custom(TagKind::custom("hidden"), &[] as &[String]));
        }

        if self.metadata.restricted {
            tags.push(Tag::custom(TagKind::custom("restricted"), &[] as &[String]));
        }

        // Add any unknown tags
        tags.extend(self.metadata.unknown_tags.iter().cloned());

        // Add original_relay tag
        tags.push(Tag::custom(
            TagKind::custom("original_relay"),
            [relay_url.to_string()],
        ));

        // Add broadcast tag if needed
        if self.metadata.is_broadcast {
            tags.push(Tag::custom(TagKind::custom("broadcast"), &[] as &[String]));
        } else {
            tags.push(Tag::custom(
                TagKind::custom("nonbroadcast"),
                &[] as &[String],
            ));
        }

        UnsignedEvent::new(
            *pubkey,
            self.next_state_time(KIND_GROUP_METADATA_39000),
            KIND_GROUP_METADATA_39000,
            tags,
            "".to_string(),
        )
    }

    pub fn generate_roles_event(&self, pubkey: &PublicKey) -> UnsignedEvent {
        let supported_roles: Vec<(String, String)> = GroupRole::iter()
            .map(|role| {
                let (name, description) = role.as_tuple();
                (name.to_string(), description.to_string())
            })
            .collect();

        let mut tags = Vec::new();
        tags.push(Tag::identifier(self.id.clone()));

        for (role_name, role_description) in supported_roles {
            tags.push(Tag::custom(
                TagKind::custom("role"),
                vec![role_name, role_description],
            ));
        }

        UnsignedEvent::new(
            *pubkey,
            self.next_state_time(KIND_GROUP_ROLES_39003),
            KIND_GROUP_ROLES_39003,
            tags,
            "List of roles supported by this group".to_string(),
        )
    }
}

// Authorization checks
impl Group {
    pub fn can_edit_members(&self, pubkey: &PublicKey, relay_pubkey: &PublicKey) -> bool {
        if pubkey == relay_pubkey {
            return true;
        }

        if !self.is_admin(pubkey) {
            return false;
        }

        true
    }

    pub fn can_edit_metadata(&self, pubkey: &PublicKey, relay_pubkey: &PublicKey) -> bool {
        if self.is_admin(pubkey) {
            return true;
        }

        // Relay pubkey can see all events
        if relay_pubkey == pubkey {
            debug!("Relay pubkey {} can edit metadata", relay_pubkey);
            return true;
        }

        false
    }

    pub fn can_create_invites(&self, pubkey: &PublicKey, relay_pubkey: &PublicKey) -> bool {
        if self.is_admin(pubkey) {
            return true;
        }

        // Relay pubkey can see all events
        if relay_pubkey == pubkey {
            debug!("Relay pubkey {} can create invites", relay_pubkey);
            return true;
        }

        false
    }

    pub fn can_delete_group(
        &self,
        relay_pubkey: &PublicKey,
        delete_group_event: &Event,
    ) -> Result<(), Error> {
        // For group deletion events, we use the event's pubkey since it's signed
        // No need for NIP-42 authentication - the signature proves identity
        let deletion_pubkey = Some(delete_group_event.pubkey);
        self.can_delete_event(&deletion_pubkey, relay_pubkey, delete_group_event, "group")
    }

    pub fn can_delete_event(
        &self,
        authed_pubkey: &Option<PublicKey>,
        relay_pubkey: &PublicKey,
        event: &Event,
        target: &str,
    ) -> Result<(), Error> {
        let Some(authed_pubkey) = authed_pubkey else {
            return Err(Error::auth_required(
                "Auth required: User is not authenticated",
            ));
        };

        // Relay pubkey can delete all events
        if relay_pubkey == authed_pubkey {
            debug!(
                "Relay pubkey {} can delete {} {}, kind {}",
                relay_pubkey, target, event.id, event.kind
            );
            return Ok(());
        }

        // Only admins can delete events
        if self.is_admin(authed_pubkey) {
            debug!(
                "Admin {} can delete {} {}, kind {}",
                authed_pubkey, target, event.id, event.kind
            );
            return Ok(());
        }

        Err(Error::restricted(
            "User is not authorized to delete this event",
        ))
    }

    pub fn can_see_event(
        &self,
        authed_pubkey: &Option<PublicKey>,
        relay_pubkey: &PublicKey,
        event: &Event,
    ) -> Result<bool, Error> {
        // A successful 9021 can carry the same reusable secret as a 9009.
        // Neither is public history, even in a discoverable channel.
        if event.kind == KIND_GROUP_CREATE_INVITE_9009
            || (event.kind == KIND_GROUP_USER_JOIN_REQUEST_9021
                && event.tags.find(TagKind::custom("code")).is_some())
        {
            return Ok(authed_pubkey.is_some_and(|pk| pk == *relay_pubkey || self.is_admin(&pk)));
        }
        // `hidden` controls relay-generated metadata discovery independently
        // from `private`, which controls group content reads.
        if ADDRESSABLE_EVENT_KINDS.contains(&event.kind) {
            if !self.metadata.hidden
                && (event.kind == KIND_GROUP_METADATA_39000 || !self.metadata.private)
            {
                return Ok(true);
            }
        } else if !self.metadata.private {
            debug!(
                "Public group, can see event {}, kind {}",
                event.id, event.kind
            );
            return Ok(true);
        }

        // Private groups need authentication
        let Some(authed_pubkey) = authed_pubkey else {
            warn!(
                "User is not authenticated, cannot see event {}, kind {}",
                event.id, event.kind
            );
            return Err(Error::auth_required(
                "Auth required: User is not authenticated",
            ));
        };

        // Relay pubkey can see all events
        if relay_pubkey == authed_pubkey {
            debug!(
                "Relay pubkey {} can see event {}, kind {}",
                relay_pubkey, event.id, event.kind
            );
            return Ok(true);
        }

        // Admins can see everything
        if self.is_admin(authed_pubkey) {
            debug!(
                "User {} is an admin, can see event {}, kind {}",
                authed_pubkey, event.id, event.kind
            );
            return Ok(true);
        }

        // Members can see everything except invites (if not, they can see the
        // un-used invite codes)
        if self.is_member(authed_pubkey) && event.kind != KIND_GROUP_CREATE_INVITE_9009 {
            debug!(
                "User {} is a member, can see event {}, kind {}",
                authed_pubkey, event.id, event.kind
            );
            return Ok(true);
        }

        debug!(
            "User {} is not a member, cannot see event {}, kind {}",
            authed_pubkey, event.id, event.kind
        );
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(test)]
    use crate::test_utils::TestGroupMetadata;
    use crate::test_utils::{
        add_member_to_group, create_test_delete_event, create_test_event, create_test_group,
        create_test_invite_event, create_test_keys, create_test_metadata_event,
        create_test_role_event, remove_member_from_group,
    };
    #[tokio::test]
    async fn test_group_creation() {
        let (admin_keys, _, _) = create_test_keys().await;
        let (group, group_id) = create_test_group(&admin_keys).await;

        assert_eq!(group.id, group_id);
        assert_eq!(group.metadata.name, group_id);
        assert!(group.is_admin(&admin_keys.public_key()));
        assert_eq!(group.members.len(), 1);
    }

    #[tokio::test]
    async fn test_add_members() {
        let (admin_keys, member_keys, _) = create_test_keys().await;
        let (mut group, group_id) = create_test_group(&admin_keys).await;

        add_member_to_group(&mut group, &admin_keys, &member_keys, &group_id).await;

        assert!(group.is_member(&member_keys.public_key()));
        assert!(!group.is_admin(&member_keys.public_key()));
    }

    #[tokio::test]
    async fn test_remove_members() {
        let (admin_keys, member_keys, _) = create_test_keys().await;
        let (mut group, group_id) = create_test_group(&admin_keys).await;

        // First add a member
        add_member_to_group(&mut group, &admin_keys, &member_keys, &group_id).await;
        assert!(group.is_member(&member_keys.public_key()));

        // Then remove them
        remove_member_from_group(&mut group, &admin_keys, &member_keys, &group_id).await;
        assert!(!group.is_member(&member_keys.public_key()));
    }

    #[tokio::test]
    async fn test_metadata_management() {
        let (admin_keys, _, _) = create_test_keys().await;
        let (mut group, group_id) = create_test_group(&admin_keys).await;

        let event = create_test_metadata_event(
            &admin_keys,
            &group_id,
            TestGroupMetadata {
                name: Some("test_name"),
                about: Some("test_about"),
                picture: Some("test_picture"),
                is_private: true,
                is_closed: true,
                is_broadcast: false,
            },
        )
        .await;

        assert!(group.set_metadata(&event, &admin_keys.public_key()).is_ok());
        assert_eq!(group.metadata.name, "test_name");
        assert_eq!(group.metadata.about, Some("test_about".to_string()));
        assert_eq!(group.metadata.picture, Some("test_picture".to_string()));
        assert!(group.metadata.private);
        assert!(group.metadata.closed);
    }

    #[tokio::test]
    async fn test_metadata_management_can_set_name() {
        let (admin_keys, _, _) = create_test_keys().await;
        let (mut group, group_id) = create_test_group(&admin_keys).await;

        let metadata_event = create_test_metadata_event(
            &admin_keys,
            &group_id,
            TestGroupMetadata {
                name: Some("New Group Name"),
                about: None,
                picture: None,
                is_private: true,
                is_closed: true,
                is_broadcast: false,
            },
        )
        .await;

        assert!(group
            .set_metadata(&metadata_event, &admin_keys.public_key())
            .is_ok());
        assert_eq!(group.metadata.name, "New Group Name");
    }

    #[tokio::test]
    async fn test_metadata_management_can_set_about() {
        let (admin_keys, _, _) = create_test_keys().await;
        let (mut group, group_id) = create_test_group(&admin_keys).await;

        let metadata_event = create_test_metadata_event(
            &admin_keys,
            &group_id,
            TestGroupMetadata {
                name: None,
                about: Some("About text"),
                picture: None,
                is_private: true,
                is_closed: true,
                is_broadcast: false,
            },
        )
        .await;

        assert!(group
            .set_metadata(&metadata_event, &admin_keys.public_key())
            .is_ok());
        assert_eq!(group.metadata.about, Some("About text".to_string()));
    }

    #[tokio::test]
    async fn test_metadata_management_can_set_picture() {
        let (admin_keys, _, _) = create_test_keys().await;
        let (mut group, group_id) = create_test_group(&admin_keys).await;

        let metadata_event = create_test_metadata_event(
            &admin_keys,
            &group_id,
            TestGroupMetadata {
                name: None,
                about: None,
                picture: Some("picture_url"),
                is_private: true,
                is_closed: true,
                is_broadcast: false,
            },
        )
        .await;

        assert!(group
            .set_metadata(&metadata_event, &admin_keys.public_key())
            .is_ok());
        assert_eq!(group.metadata.picture, Some("picture_url".to_string()));
    }

    #[tokio::test]
    async fn test_metadata_management_can_set_visibility() {
        let (admin_keys, _, _) = create_test_keys().await;
        let (mut group, group_id) = create_test_group(&admin_keys).await;

        // Test setting to public
        let public_event = create_test_metadata_event(
            &admin_keys,
            &group_id,
            TestGroupMetadata {
                name: None,
                about: None,
                picture: None,
                is_private: false,
                is_closed: true,
                is_broadcast: false,
            },
        )
        .await;

        assert!(group
            .set_metadata(&public_event, &admin_keys.public_key())
            .is_ok());
        assert!(!group.metadata.private);

        // Test setting back to private
        let private_event = create_test_metadata_event(
            &admin_keys,
            &group_id,
            TestGroupMetadata {
                name: None,
                about: None,
                picture: None,
                is_private: true,
                is_closed: true,
                is_broadcast: false,
            },
        )
        .await;

        assert!(group
            .set_metadata(&private_event, &admin_keys.public_key())
            .is_ok());
        assert!(group.metadata.private);
    }

    #[tokio::test]
    async fn test_metadata_management_can_set_multiple_fields() {
        let (admin_keys, _, _) = create_test_keys().await;
        let (mut group, group_id) = create_test_group(&admin_keys).await;

        let metadata_event = create_test_metadata_event(
            &admin_keys,
            &group_id,
            TestGroupMetadata {
                name: Some("New Group Name"),
                about: Some("About text"),
                picture: Some("picture_url"),
                is_private: false,
                is_closed: true,
                is_broadcast: false,
            },
        )
        .await;

        assert!(group
            .set_metadata(&metadata_event, &admin_keys.public_key())
            .is_ok());
        assert_eq!(group.metadata.name, "New Group Name");
        assert_eq!(group.metadata.about, Some("About text".to_string()));
        assert_eq!(group.metadata.picture, Some("picture_url".to_string()));
        assert!(!group.metadata.private);
    }

    #[tokio::test]
    async fn test_metadata_access_tags_round_trip() {
        let (admin_keys, _, _) = create_test_keys().await;
        let (mut group, group_id) = create_test_group(&admin_keys).await;

        let legacy_private_event = create_test_event(
            &admin_keys,
            KIND_GROUP_EDIT_METADATA_9002.into(),
            vec![
                Tag::custom(TagKind::h(), [&group_id]),
                Tag::custom(TagKind::custom("private"), &[] as &[String]),
                Tag::custom(TagKind::custom("closed"), &[] as &[String]),
            ],
        )
        .await;
        group
            .set_metadata(&legacy_private_event, &admin_keys.public_key())
            .unwrap();
        assert!(group.metadata.hidden);
        assert!(group.metadata.restricted);

        let legacy_private_open_event = create_test_event(
            &admin_keys,
            KIND_GROUP_EDIT_METADATA_9002.into(),
            vec![
                Tag::custom(TagKind::h(), [&group_id]),
                Tag::custom(TagKind::custom("private"), &[] as &[String]),
                Tag::custom(TagKind::custom("open"), &[] as &[String]),
            ],
        )
        .await;
        group
            .set_metadata(&legacy_private_open_event, &admin_keys.public_key())
            .unwrap();
        assert!(group.metadata.hidden);
        assert!(!group.metadata.restricted);

        let private_event = create_test_event(
            &admin_keys,
            KIND_GROUP_EDIT_METADATA_9002.into(),
            vec![
                Tag::custom(TagKind::h(), [&group_id]),
                Tag::custom(TagKind::custom("private"), &[] as &[String]),
                Tag::custom(TagKind::custom("hidden"), &[] as &[String]),
                Tag::custom(TagKind::custom("restricted"), &[] as &[String]),
                Tag::custom(TagKind::custom("closed"), &[] as &[String]),
            ],
        )
        .await;
        group
            .set_metadata(&private_event, &admin_keys.public_key())
            .unwrap();

        assert!(group.metadata.private);
        assert!(group.metadata.hidden);
        assert!(group.metadata.restricted);
        let generated =
            group.generate_metadata_event(&admin_keys.public_key(), "wss://relay.example");
        assert!(generated
            .tags
            .iter()
            .any(|tag| tag.kind() == TagKind::custom("hidden")));
        assert!(generated
            .tags
            .iter()
            .any(|tag| tag.kind() == TagKind::custom("restricted")));

        let public_event = create_test_event(
            &admin_keys,
            KIND_GROUP_EDIT_METADATA_9002.into(),
            vec![
                Tag::custom(TagKind::h(), [&group_id]),
                Tag::custom(TagKind::custom("public"), &[] as &[String]),
                Tag::custom(TagKind::custom("open"), &[] as &[String]),
            ],
        )
        .await;
        group
            .set_metadata(&public_event, &admin_keys.public_key())
            .unwrap();

        assert!(!group.metadata.private);
        assert!(!group.metadata.hidden);
        assert!(!group.metadata.restricted);
    }

    #[test]
    fn an_expired_invite_cannot_be_used() {
        let mut invite = Invite::new(EventId::all_zeros(), HashSet::from([GroupRole::Member]));
        invite.reusable = true;
        let now = Timestamp::now();
        invite.expires_at = Some(Timestamp::from(now.as_secs() - 1));

        assert!(
            !invite.can_use_at(now),
            "an invite past its expiry must be refused however reusable it is"
        );
    }

    #[test]
    fn a_reusable_invite_stops_at_its_use_limit() {
        // Reusable invites previously had no record of use at all, so one that
        // leaked was an unlimited, permanent door into the group.
        let mut invite = Invite::new(EventId::all_zeros(), HashSet::from([GroupRole::Member]));
        invite.reusable = true;
        invite.max_uses = Some(2);
        let now = Timestamp::now();

        assert!(invite.can_use_at(now));
        invite.mark_used(Keys::generate().public_key(), now);
        assert!(invite.can_use_at(now));
        invite.mark_used(Keys::generate().public_key(), now);

        assert!(
            !invite.can_use_at(now),
            "a reusable invite must stop once it has been redeemed max_uses times"
        );
    }

    fn reusable_invite_tags(group_id: &str, code: &str, max_uses: u32) -> Vec<Tag> {
        vec![
            Tag::custom(TagKind::h(), [group_id]),
            Tag::custom(TagKind::custom("code"), [code]),
            Tag::custom(TagKind::custom("reusable"), &[] as &[String]),
            Tag::custom(TagKind::custom("max_uses"), [max_uses.to_string()]),
        ]
    }

    async fn join_with_code(group_id: &str, code: &str) -> Box<Event> {
        let user = Keys::generate();
        Box::new(
            create_test_event(
                &user,
                9021,
                vec![
                    Tag::custom(TagKind::h(), [group_id]),
                    Tag::custom(TagKind::custom("code"), [code]),
                ],
            )
            .await,
        )
    }

    #[tokio::test]
    async fn a_reusable_invite_counts_each_join_and_runs_out() {
        // join_request used to call mark_used only for single-use invites, so a
        // reusable invite's counter never moved and max_uses never bit.
        let (admin_keys, _, _) = create_test_keys().await;
        let (mut group, group_id) = create_test_group(&admin_keys).await;
        let code = "reusable-capped-0123456789";
        let invite =
            create_test_event(&admin_keys, 9009, reusable_invite_tags(&group_id, code, 2)).await;
        group
            .create_invite(&invite, &admin_keys.public_key())
            .unwrap();

        for _ in 0..2 {
            let join = join_with_code(&group_id, code).await;
            let joiner = join.pubkey;
            group.join_request(join, &admin_keys.public_key()).unwrap();
            assert!(group.members.contains_key(&joiner));
        }
        assert_eq!(group.invites.get(code).unwrap().uses, 2);

        let late = join_with_code(&group_id, code).await;
        let late_pk = late.pubkey;
        assert!(group.join_request(late, &admin_keys.public_key()).is_err());
        assert!(!group.join_requests.contains(&late_pk));
        assert!(
            !group.members.contains_key(&late_pk),
            "the third join must not get in on a two-use invite"
        );
    }

    #[tokio::test]
    async fn a_replayed_invite_keeps_its_limits_and_its_use_count() {
        // Startup rebuilds invites from 9009 + 9021 history. It used to restore
        // only the code, so after any restart every invite was uncapped and
        // never expired.
        let (admin_keys, _, _) = create_test_keys().await;
        let (mut group, group_id) = create_test_group(&admin_keys).await;
        let code = "replayed-capped-0123456789";
        let mut tags = reusable_invite_tags(&group_id, code, 2);
        tags.push(Tag::custom(TagKind::custom("expiration"), ["4102444800"]));
        let invite = create_test_event(&admin_keys, 9009, tags).await;

        group.load_invite_from_event(&invite).unwrap();
        for _ in 0..2 {
            group
                .load_join_request_from_event(&*join_with_code(&group_id, code).await)
                .unwrap();
        }

        let restored = group.invites.get(code).unwrap();
        assert_eq!(restored.max_uses, Some(2));
        assert_eq!(restored.expires_at, Some(Timestamp::from(4102444800)));
        assert_eq!(restored.uses, 2);
        assert!(
            !restored.can_use(),
            "a spent invite must stay spent across a restart"
        );
    }

    #[tokio::test]
    async fn a_replayed_invite_without_tags_gets_the_defaults_unless_grandfathered() {
        let (admin_keys, _, _) = create_test_keys().await;
        let (mut group, group_id) = create_test_group(&admin_keys).await;
        let tags = |code: &str| {
            vec![
                Tag::custom(TagKind::h(), [group_id.as_str()]),
                Tag::custom(TagKind::custom("code"), [code]),
                Tag::custom(TagKind::custom("reusable"), &[] as &[String]),
            ]
        };

        let fresh = create_test_event(&admin_keys, 9009, tags("fresh-invite-0123456789")).await;
        group.load_invite_from_event(&fresh).unwrap();
        let restored = group.invites.get("fresh-invite-0123456789").unwrap();
        assert_eq!(restored.max_uses, Some(DEFAULT_INVITE_MAX_USES));
        assert_eq!(
            restored.expires_at,
            Some(Timestamp::from(
                fresh.created_at.as_secs() + DEFAULT_INVITE_TTL_SECS
            ))
        );

        let old = UnsignedEvent::new(
            admin_keys.public_key(),
            Timestamp::from(INVITE_LIMITS_SINCE - 86_400),
            Kind::Custom(9009),
            tags("old-invite-0123456789ab"),
            "",
        )
        .sign_with_keys(&admin_keys)
        .unwrap();
        group.load_invite_from_event(&old).unwrap();
        let grandfathered = group.invites.get("old-invite-0123456789ab").unwrap();
        assert_eq!(grandfathered.max_uses, None);
        assert_eq!(grandfathered.expires_at, None);
    }

    #[test]
    fn an_invite_without_limits_keeps_the_old_behaviour() {
        // State written before expiry existed deserializes with all three fields
        // absent; those invites must keep working exactly as they did.
        let mut invite = Invite::new(EventId::all_zeros(), HashSet::from([GroupRole::Member]));
        invite.reusable = true;
        let now = Timestamp::now();

        for _ in 0..1000 {
            assert!(invite.can_use_at(now));
            invite.mark_used(Keys::generate().public_key(), now);
        }
    }

    #[tokio::test]
    async fn a_guessable_invite_code_is_refused() {
        let (admin_keys, _, _) = create_test_keys().await;
        let (mut group, group_id) = create_test_group(&admin_keys).await;

        let short = create_test_invite_event(&admin_keys, &group_id, "letmein").await;
        assert!(
            group
                .create_invite(&short, &admin_keys.public_key())
                .is_err(),
            "a code short enough to guess must not be accepted"
        );

        let long =
            create_test_invite_event(&admin_keys, &group_id, "b5f2c1a09e7d43681f2ab4c7").await;
        assert!(
            group.create_invite(&long, &admin_keys.public_key()).is_ok(),
            "a code the shipping client would actually generate must be accepted"
        );
    }

    #[tokio::test]
    async fn a_created_invite_gets_an_expiry() {
        let (admin_keys, _, _) = create_test_keys().await;
        let (mut group, group_id) = create_test_group(&admin_keys).await;

        let code = "c3d9e1f70a2b48561c9df3a2";
        let event = create_test_invite_event(&admin_keys, &group_id, code).await;
        group
            .create_invite(&event, &admin_keys.public_key())
            .unwrap();

        let invite = group.invites.get(code).expect("invite was stored");
        assert!(
            invite.expires_at.is_some(),
            "every invite must carry an expiry, not just ones that ask for it"
        );
        assert!(invite.can_use_at(Timestamp::now()));
        assert!(
            !invite.can_use_at(Timestamp::from(
                Timestamp::now().as_secs() + DEFAULT_INVITE_TTL_SECS + 60
            )),
            "and it must actually lapse once that expiry passes"
        );
    }

    #[tokio::test]
    async fn a_rejected_removal_leaves_the_group_administrable() {
        let (admin_keys, second_admin_keys, _) = create_test_keys().await;
        let (mut group, group_id) = create_test_group(&admin_keys).await;

        // Two admins, so the per-tag "cannot remove last admin" guard -- which
        // snapshots the admin list before the loop -- never fires.
        group
            .add_members(vec![GroupMember::new_admin(second_admin_keys.public_key())].into_iter())
            .unwrap();
        assert_eq!(group.admin_pubkeys().len(), 2);

        // One 9001 naming both of them.
        let remove_both = create_test_event(
            &admin_keys,
            KIND_GROUP_REMOVE_USER_9001.into(),
            vec![
                Tag::custom(TagKind::h(), [&group_id]),
                Tag::public_key(admin_keys.public_key()),
                Tag::public_key(second_admin_keys.public_key()),
            ],
        )
        .await;

        let result = group.remove_members(Box::new(remove_both), &admin_keys.public_key());
        assert!(result.is_err(), "removing every admin must be refused");

        // The refusal is only meaningful if the group is also left intact: the
        // handlers mutate the live group, so a half-applied removal used to
        // survive the error and leave nobody able to administer it.
        assert!(
            group.has_admin(),
            "a refused removal must not strip the group of its admins"
        );
        assert!(group.members.contains_key(&admin_keys.public_key()));
        assert!(group.members.contains_key(&second_admin_keys.public_key()));
    }

    #[tokio::test]
    async fn a_lone_private_tag_cannot_unrestrict_a_closed_group() {
        let (admin_keys, _, _) = create_test_keys().await;
        let (mut group, group_id) = create_test_group(&admin_keys).await;

        // Establish a private, closed group the normal way.
        let setup = create_test_event(
            &admin_keys,
            KIND_GROUP_EDIT_METADATA_9002.into(),
            vec![
                Tag::custom(TagKind::h(), [&group_id]),
                Tag::custom(TagKind::custom("private"), &[] as &[String]),
                Tag::custom(TagKind::custom("closed"), &[] as &[String]),
            ],
        )
        .await;
        group
            .set_metadata(&setup, &admin_keys.public_key())
            .unwrap();
        assert!(group.metadata.restricted);
        assert!(group.metadata.closed);

        // A legacy client now edits the group sending only `private` -- no
        // `closed`, no `restricted`. This used to clear `restricted` while
        // leaving `closed` set, opening the group to non-member writes.
        let legacy_edit = create_test_event(
            &admin_keys,
            KIND_GROUP_EDIT_METADATA_9002.into(),
            vec![
                Tag::custom(TagKind::h(), [&group_id]),
                Tag::custom(TagKind::custom("private"), &[] as &[String]),
            ],
        )
        .await;
        group
            .set_metadata(&legacy_edit, &admin_keys.public_key())
            .unwrap();

        assert!(
            group.metadata.restricted,
            "an edit that never mentions access must not open the group to non-members"
        );
        assert!(group.metadata.hidden, "nor may it un-hide the group");
    }

    #[tokio::test]
    async fn test_metadata_management_handles_unknown_tags() {
        let (admin_keys, _, _) = create_test_keys().await;
        let (mut group, group_id) = create_test_group(&admin_keys).await;

        let tags = vec![
            Tag::custom(TagKind::h(), [&group_id]),
            Tag::custom(TagKind::Name, ["Test Group"]),
            Tag::custom(TagKind::custom("unknown_tag"), ["unknown_value"]),
        ];
        let event =
            create_test_event(&admin_keys, KIND_GROUP_EDIT_METADATA_9002.into(), tags).await;

        assert!(group.set_metadata(&event, &admin_keys.public_key()).is_ok());
        assert_eq!(group.metadata.name, "Test Group");

        let metadata_event =
            group.generate_metadata_event(&admin_keys.public_key(), "wss://test.relay.url");
        let unknown_tag = metadata_event
            .tags
            .iter()
            .find(|t| t.kind() == TagKind::custom("unknown_tag"));
        assert!(unknown_tag.is_some());
        assert_eq!(unknown_tag.unwrap().content(), Some("unknown_value"));
    }

    #[tokio::test]
    async fn test_invite_system() {
        let (admin_keys, _, _) = create_test_keys().await;
        let (mut group, group_id) = create_test_group(&admin_keys).await;

        let event =
            create_test_invite_event(&admin_keys, &group_id, "test_invite_1234567890ab").await;

        assert!(group
            .create_invite(&event, &admin_keys.public_key())
            .is_ok());
        assert_eq!(group.invites.len(), 1);
    }

    #[tokio::test]
    async fn test_invite_system_admin_can_create_invite() {
        let (admin_keys, _, _) = create_test_keys().await;
        let (mut group, group_id) = create_test_group(&admin_keys).await;

        let invite_code = "test_invite_1234567890ab";
        let create_invite_event =
            create_test_invite_event(&admin_keys, &group_id, invite_code).await;

        assert!(group
            .create_invite(&create_invite_event, &admin_keys.public_key())
            .unwrap());
        assert!(group.invites.contains_key(invite_code));
    }

    #[tokio::test]
    async fn test_invite_system_user_can_join_with_valid_invite() {
        let (admin_keys, member_keys, _) = create_test_keys().await;
        let (mut group, group_id) = create_test_group(&admin_keys).await;

        // Create invite
        let invite_code = "test_invite_1234567890ab";
        let create_invite_event =
            create_test_invite_event(&admin_keys, &group_id, invite_code).await;
        group
            .create_invite(&create_invite_event, &admin_keys.public_key())
            .unwrap();

        // Use invite
        let join_tags = vec![
            Tag::custom(TagKind::h(), [&group_id]),
            Tag::custom(TagKind::Custom("code".into()), [invite_code]),
        ];
        let join_event = create_test_event(&member_keys, 9021, join_tags).await;

        assert!(!group
            .join_request(Box::new(join_event), &member_keys.public_key())
            .unwrap()
            .is_empty());
        assert!(group.is_member(&member_keys.public_key()));
    }

    #[tokio::test]
    async fn test_join_request() {
        let (admin_keys, member_keys, _) = create_test_keys().await;
        let (mut group, group_id) = create_test_group(&admin_keys).await;

        let tags = vec![Tag::custom(TagKind::h(), [&group_id])];
        let event = create_test_event(&member_keys, 9021, tags).await;

        assert!(!group
            .join_request(Box::new(event), &member_keys.public_key())
            .unwrap()
            .is_empty());
        assert_eq!(group.join_requests.len(), 1);
    }

    #[tokio::test]
    async fn test_join_request_adds_to_join_requests() {
        let (admin_keys, member_keys, _) = create_test_keys().await;
        let (mut group, group_id) = create_test_group(&admin_keys).await;

        let join_tags = vec![Tag::custom(TagKind::h(), [&group_id])];
        let join_event = create_test_event(&member_keys, 9021, join_tags).await;

        assert!(!group
            .join_request(Box::new(join_event), &member_keys.public_key())
            .unwrap()
            .is_empty());
        assert!(group.join_requests.contains(&member_keys.public_key()));
    }

    #[tokio::test]
    async fn test_join_request_from_existing_member() {
        let (admin_keys, member_keys, _) = create_test_keys().await;
        let (mut group, group_id) = create_test_group(&admin_keys).await;

        // First add the member
        group.members.insert(
            member_keys.public_key(),
            GroupMember::new_member(member_keys.public_key()),
        );
        let initial_member_count = group.members.len();

        // Try to join again
        let join_tags = vec![Tag::custom(TagKind::h(), [&group_id])];
        let join_event = create_test_event(&member_keys, 9021, join_tags).await;

        // Should return error with message "duplicate: User is already a member" per NIP-29
        assert_eq!(
            group
                .join_request(Box::new(join_event), &member_keys.public_key())
                .unwrap_err()
                .to_string(),
            "Duplicate: User is already a member"
        );

        // Verify member is still there with same role
        let member = group.members.get(&member_keys.public_key()).unwrap();
        assert!(member.roles.contains(&GroupRole::Member));
        // Member count should not change
        assert_eq!(group.members.len(), initial_member_count);
    }

    #[tokio::test]
    async fn test_leave_request_removes_member() {
        let (admin_keys, member_keys, relay_pubkey) = create_test_keys().await;
        let (mut group, group_id) = create_test_group(&admin_keys).await;

        // Add member manually
        add_member_to_group(&mut group, &admin_keys, &member_keys, &group_id).await;
        assert!(group.is_member(&member_keys.public_key()));

        // Test leave request
        let leave_tags = vec![Tag::custom(TagKind::h(), [&group_id])];
        let leave_event = create_test_event(&member_keys, 9022, leave_tags).await;

        let result = group.leave_request(Box::new(leave_event), &relay_pubkey.public_key());

        assert!(!result.unwrap().is_empty());
        assert!(!group.is_member(&member_keys.public_key()));
    }

    #[tokio::test]
    async fn private_authorship_does_not_replace_membership() {
        let (admin_keys, member_keys, _) = create_test_keys().await;
        let (mut group, group_id) = create_test_group(&admin_keys).await;

        let tags = vec![Tag::custom(TagKind::h(), [&group_id])];
        let event = create_test_event(&member_keys, 11, tags).await;
        group.add_pubkey(member_keys.public_key()).unwrap();
        assert!(group
            .can_see_event(
                &Some(member_keys.public_key()),
                &admin_keys.public_key(),
                &event
            )
            .unwrap());
        group.members.remove(&member_keys.public_key());
        assert!(!group
            .can_see_event(
                &Some(member_keys.public_key()),
                &admin_keys.public_key(),
                &event
            )
            .unwrap());
    }

    #[tokio::test]
    async fn test_event_visibility_admin_can_see_events() {
        let (admin_keys, member_keys, _) = create_test_keys().await;
        let (group, group_id) = create_test_group(&admin_keys).await;

        let test_tags = vec![Tag::custom(TagKind::h(), [&group_id])];
        let test_event = create_test_event(&member_keys, 9, test_tags).await;

        assert!(group
            .can_see_event(
                &Some(admin_keys.public_key()),
                &admin_keys.public_key(),
                &test_event
            )
            .unwrap());
    }

    #[tokio::test]
    async fn test_event_visibility_member_can_see_events() {
        let (admin_keys, member_keys, _) = create_test_keys().await;
        let (mut group, group_id) = create_test_group(&admin_keys).await;

        // Add a member
        let add_tags = vec![
            Tag::custom(TagKind::h(), [&group_id]),
            Tag::public_key(member_keys.public_key()),
        ];
        let add_event = create_test_event(&admin_keys, 9000, add_tags).await;
        group
            .add_members_from_event(Box::new(add_event), &admin_keys.public_key())
            .unwrap();

        let test_tags = vec![Tag::custom(TagKind::h(), [&group_id])];
        let test_event = create_test_event(&member_keys, 9, test_tags).await;

        assert!(group
            .can_see_event(
                &Some(member_keys.public_key()),
                &admin_keys.public_key(),
                &test_event
            )
            .unwrap());
    }

    #[tokio::test]
    async fn test_event_visibility_non_member_cannot_see_events() {
        let (admin_keys, member_keys, non_member_keys) = create_test_keys().await;
        let (group, group_id) = create_test_group(&admin_keys).await;

        let test_tags = vec![Tag::custom(TagKind::h(), [&group_id])];
        let test_event = create_test_event(&member_keys, 9, test_tags).await;

        assert!(!group
            .can_see_event(
                &Some(non_member_keys.public_key()),
                &admin_keys.public_key(),
                &test_event
            )
            .unwrap());
    }

    #[tokio::test]
    async fn test_hidden_metadata_is_independent_from_private_content() {
        let (admin_keys, member_keys, non_member_keys) = create_test_keys().await;
        let (mut group, group_id) = create_test_group(&admin_keys).await;
        let metadata_event = create_test_event(
            &admin_keys,
            KIND_GROUP_METADATA_39000.as_u16(),
            vec![Tag::custom(TagKind::d(), [&group_id])],
        )
        .await;

        assert!(group
            .can_see_event(
                &Some(non_member_keys.public_key()),
                &admin_keys.public_key(),
                &metadata_event,
            )
            .unwrap());

        let members_event = create_test_event(
            &admin_keys,
            KIND_GROUP_MEMBERS_39002.as_u16(),
            vec![Tag::custom(TagKind::d(), [&group_id])],
        )
        .await;
        assert!(!group
            .can_see_event(
                &Some(non_member_keys.public_key()),
                &admin_keys.public_key(),
                &members_event,
            )
            .unwrap());

        group.metadata.hidden = true;
        assert!(!group
            .can_see_event(
                &Some(non_member_keys.public_key()),
                &admin_keys.public_key(),
                &metadata_event,
            )
            .unwrap());

        group.metadata.private = false;
        let message = create_test_event(
            &member_keys,
            9,
            vec![Tag::custom(TagKind::h(), [&group_id])],
        )
        .await;
        assert!(group
            .can_see_event(
                &Some(non_member_keys.public_key()),
                &admin_keys.public_key(),
                &message,
            )
            .unwrap());
    }

    #[tokio::test]
    async fn test_restricted_controls_non_member_writes() {
        let (admin_keys, _, non_member_keys) = create_test_keys().await;
        let (mut group, group_id) = create_test_group(&admin_keys).await;
        group.metadata.private = false;
        group.metadata.closed = true;
        group.metadata.restricted = true;

        let blocked = create_test_event(
            &non_member_keys,
            9,
            vec![Tag::custom(TagKind::h(), [&group_id])],
        )
        .await;
        assert!(group
            .handle_group_content(Box::new(blocked), &admin_keys.public_key())
            .is_err());

        group.metadata.restricted = false;
        let allowed = create_test_event(
            &non_member_keys,
            9,
            vec![Tag::custom(TagKind::h(), [&group_id])],
        )
        .await;
        assert!(group
            .handle_group_content(Box::new(allowed), &admin_keys.public_key())
            .is_ok());
        assert!(!group.is_member(&non_member_keys.public_key()));
    }

    #[tokio::test]
    async fn test_delete_event_request_without_auth_admin_can_delete() {
        let (admin_keys, member_keys, _) = create_test_keys().await;
        let (mut group, group_id) = create_test_group(&admin_keys).await;
        let relay_pubkey = admin_keys.public_key();

        let event = create_test_event(
            &member_keys,
            11,
            vec![Tag::custom(TagKind::h(), [&group_id])],
        )
        .await;
        let delete_event = create_test_delete_event(&admin_keys, &group_id, &event).await;

        // Admin should be able to delete without NIP-42 auth - signature is sufficient
        let result = group.delete_event_request(Box::new(delete_event.clone()), &relay_pubkey);

        assert!(result.is_ok());
        let commands = result.unwrap();
        assert_eq!(commands.len(), 2); // Delete command + save delete request event

        // Check the delete command
        match &commands[0] {
            StoreCommand::DeleteEvents(filter, _, None) => {
                // Check that the filter would match the deleted event
                assert!(filter.ids.as_ref().unwrap().contains(&event.id));
            }
            _ => panic!("Expected DeleteEvents command"),
        }

        // Check the save delete request event command
        match &commands[1] {
            StoreCommand::SaveSignedEvent(saved_event, _, None) => {
                assert_eq!(saved_event.id, delete_event.id);
                assert_eq!(saved_event.kind, KIND_GROUP_DELETE_EVENT_9005);
            }
            _ => panic!("Expected SaveSignedEvent command"),
        }
    }

    #[tokio::test]
    async fn a_9005_cannot_reach_outside_its_own_group() {
        // Being admin of one group used to be enough to delete any event in the
        // scope: the filter was built from the request's `e` tags alone, so a
        // throwaway group created with 9007 -- which makes its creator the sole
        // admin -- was a relay-wide delete primitive for anyone admitted.
        let (attacker_keys, victim_keys, _) = create_test_keys().await;
        let (mut attacker_group, attacker_group_id) = create_test_group(&attacker_keys).await;
        let relay_pubkey = attacker_keys.public_key();

        // An event that lives in somebody else's group.
        let foreign_event = create_test_event(
            &victim_keys,
            11,
            vec![Tag::custom(TagKind::h(), ["someone-elses-group"])],
        )
        .await;

        let delete_event =
            create_test_delete_event(&attacker_keys, &attacker_group_id, &foreign_event).await;

        // The request still succeeds -- the attacker is a legitimate admin of
        // their own group -- but the filter must not select the foreign event.
        let commands = attacker_group
            .delete_event_request(Box::new(delete_event), &relay_pubkey)
            .expect("an admin may issue a 9005 in their own group");

        match &commands[0] {
            StoreCommand::DeleteEvents(filter, _, None) => {
                let h_values = filter
                    .generic_tags
                    .get(&SingleLetterTag::lowercase(Alphabet::H))
                    .expect("the delete filter must be constrained to a group");
                assert!(
                    h_values.contains(&attacker_group_id.to_string()),
                    "the filter must be pinned to the group that issued the request"
                );
                assert!(
                    !h_values.contains(&"someone-elses-group".to_string()),
                    "the filter must never name the victim's group"
                );
            }
            _ => panic!("Expected DeleteEvents command"),
        }
    }

    #[tokio::test]
    async fn test_delete_event_request_wrong_kind() {
        let (admin_keys, member_keys, _) = create_test_keys().await;
        let (mut group, _group_id) = create_test_group(&admin_keys).await;
        let relay_pubkey = admin_keys.public_key();

        // Create a regular event to delete
        let event_to_delete = create_test_event(
            &member_keys,
            11, // Regular event
            vec![Tag::custom(TagKind::h(), [group.id.clone()])],
        )
        .await;

        // Create delete request with wrong kind (9 instead of 9005)
        let delete_request = create_test_event(
            &admin_keys,
            9, // Wrong kind - should be 9005
            vec![
                Tag::custom(TagKind::h(), [group.id.clone()]),
                Tag::event(event_to_delete.id),
            ],
        )
        .await;

        let result = group.delete_event_request(Box::new(delete_request), &relay_pubkey);
        assert!(result.is_err());
        assert_eq!(
            result.unwrap_err().to_string(),
            "Notice: Invalid event kind for delete event"
        );
    }

    #[tokio::test]
    async fn test_delete_event_request_non_member() {
        let (admin_keys, _, non_member_keys) = create_test_keys().await;
        let (mut group, group_id) = create_test_group(&admin_keys).await;
        let relay_pubkey = admin_keys.public_key();

        let event = create_test_event(
            &admin_keys,
            11,
            vec![Tag::custom(TagKind::h(), [&group_id])],
        )
        .await;
        let delete_event = create_test_delete_event(&non_member_keys, &group_id, &event).await;

        let result = group.delete_event_request(Box::new(delete_event), &relay_pubkey);

        assert!(result.is_err());
        assert_eq!(
            result.unwrap_err().to_string(),
            "Restricted: User is not authorized to delete this event"
        );
    }

    #[tokio::test]
    async fn test_remove_members_cannot_remove_last_admin() {
        let (admin_keys, _, _) = create_test_keys().await;
        let (mut group, group_id) = create_test_group(&admin_keys).await;

        let tags = vec![
            Tag::custom(TagKind::h(), [&group_id]),
            Tag::public_key(admin_keys.public_key()),
        ];
        let event = create_test_event(&admin_keys, 9001, tags).await;

        assert!(group
            .remove_members(Box::new(event), &admin_keys.public_key())
            .is_err());
    }

    #[tokio::test]
    async fn test_group_creation_always_has_admin() {
        let (admin_keys, _, _) = create_test_keys().await;
        let (group, _) = create_test_group(&admin_keys).await;

        // Verify there is exactly one admin
        let admins: Vec<_> = group
            .members
            .values()
            .filter(|member| member.is(GroupRole::Admin))
            .collect();
        assert_eq!(admins.len(), 1, "A new group should have exactly one admin");
        assert_eq!(
            admins[0].pubkey,
            admin_keys.public_key(),
            "The group creator should be the admin"
        );

        // Verify the group cannot be created without an admin
        let group_without_admin = Group {
            id: "test".to_string(),
            metadata: GroupMetadata::new("test".to_string()),
            members: HashMap::new(), // Empty members map = no admin
            ..Default::default()
        };
        assert!(
            group_without_admin.admin_pubkeys().is_empty(),
            "Group should have no admins"
        );
    }

    #[tokio::test]
    async fn test_set_roles_cannot_change_last_admin() {
        let (admin_keys, _, _) = create_test_keys().await;
        let (mut group, group_id) = create_test_group(&admin_keys).await;

        // Attempt to change the last admin to a regular member
        let event =
            create_test_role_event(&admin_keys, &group_id, admin_keys.public_key(), "member").await;

        // Should fail with "Cannot remove last admin" error
        let result = group.set_roles(Box::new(event), &admin_keys.public_key());
        assert!(result.is_err());
        assert_eq!(
            result.unwrap_err().to_string(),
            "Notice: Notice: Cannot unset last admin role"
        );

        // Verify the admin still has admin role
        assert!(group.is_admin(&admin_keys.public_key()));
    }

    #[tokio::test]
    async fn test_set_roles_can_change_admin_when_multiple_admins() {
        let (admin_keys, member_keys, _) = create_test_keys().await;
        let (mut group, group_id) = create_test_group(&admin_keys).await;

        // First add the user as a regular member
        add_member_to_group(&mut group, &admin_keys, &member_keys, &group_id).await;
        assert!(group.is_member(&member_keys.public_key()));

        // Then make them an admin
        let add_admin_event =
            create_test_role_event(&admin_keys, &group_id, member_keys.public_key(), "admin").await;
        let promotion = group
            .set_roles(Box::new(add_admin_event), &admin_keys.public_key())
            .unwrap();
        assert!(group.is_admin(&member_keys.public_key()));
        let published_admins = |commands: &[StoreCommand]| {
            commands
                .iter()
                .find_map(|cmd| match cmd {
                    StoreCommand::SaveUnsignedEvent(event, _, _)
                        if event.kind == KIND_GROUP_ADMINS_39001 =>
                    {
                        let admins = event
                            .tags
                            .filter(TagKind::p())
                            .map(|tag| PublicKey::from_hex(tag.content().unwrap()).unwrap())
                            .collect::<HashSet<_>>();
                        Some(admins)
                    }
                    _ => None,
                })
                .expect("role changes must publish the current admin roster")
        };
        assert_eq!(
            published_admins(&promotion),
            HashSet::from([admin_keys.public_key(), member_keys.public_key()])
        );

        // Now we can change the original admin to a member since there's another admin
        let event =
            create_test_role_event(&admin_keys, &group_id, admin_keys.public_key(), "member").await;

        // Should succeed
        let result = group.set_roles(Box::new(event), &admin_keys.public_key());
        assert!(result.is_ok());
        assert!(!group.is_admin(&admin_keys.public_key()));
        assert!(group.is_admin(&member_keys.public_key()));
        assert_eq!(
            published_admins(&result.unwrap()),
            HashSet::from([member_keys.public_key()])
        );
    }

    #[tokio::test]
    async fn test_delete_event_request_deleting_invite() {
        let (admin_keys, _, _) = create_test_keys().await;
        let (mut group, group_id) = create_test_group(&admin_keys).await;
        let relay_pubkey = admin_keys.public_key();

        // Create an invite
        let invite_code = "test_invite_1234567890ab";
        let create_invite_event =
            create_test_invite_event(&admin_keys, &group_id, invite_code).await;
        group
            .create_invite(&create_invite_event, &relay_pubkey)
            .unwrap();
        assert!(group.invites.contains_key(invite_code));

        // Delete the invite event
        let delete_event =
            create_test_delete_event(&admin_keys, &group_id, &create_invite_event).await;
        let result = group.delete_event_request(Box::new(delete_event), &relay_pubkey);
        assert!(result.is_ok());
        assert!(
            !group.invites.contains_key(invite_code),
            "Invite should be removed from the invites map after deletion"
        );
    }

    #[tokio::test]
    async fn test_handle_remove_user_admin_removes_member() {
        let (admin_keys, member_keys, _) = create_test_keys().await;
        let (mut group, group_id) = create_test_group(&admin_keys).await;
        let relay_pubkey = admin_keys.public_key();

        // First add a member
        let add_tags = vec![
            Tag::custom(TagKind::h(), [&group_id]),
            Tag::public_key(member_keys.public_key()),
        ];
        let add_event = create_test_event(&admin_keys, 9000, add_tags).await;
        group
            .add_members_from_event(Box::new(add_event), &relay_pubkey)
            .unwrap();
        assert!(group.is_member(&member_keys.public_key()));

        // Then remove them
        let remove_tags = vec![
            Tag::custom(TagKind::h(), [&group_id]),
            Tag::public_key(member_keys.public_key()),
        ];
        let remove_event = create_test_event(&admin_keys, 9001, remove_tags).await;

        let result = group.remove_members(Box::new(remove_event), &relay_pubkey);

        assert!(!result.unwrap().is_empty());
        assert!(!group.is_member(&member_keys.public_key()));
    }

    #[tokio::test]
    async fn test_add_pubkey_propagates_errors() {
        let (admin_keys, _, _) = create_test_keys().await;
        let (mut group, _) = create_test_group(&admin_keys).await;

        // Try to add the existing admin as a regular member, which should fail
        // because it would remove the last admin role
        let result = group.add_pubkey(admin_keys.public_key());
        assert!(result.is_err());
        assert_eq!(
            result.unwrap_err().to_string(),
            "Notice: Notice: Cannot unset last admin role"
        );

        // Verify admin still has admin role
        let stored_member = group.members.get(&admin_keys.public_key()).unwrap();
        assert!(stored_member.roles.contains(&GroupRole::Admin));
    }

    #[tokio::test]
    async fn test_add_members_allows_role_downgrades() {
        let (admin_keys, member_keys, _) = create_test_keys().await;
        let (mut group, _) = create_test_group(&admin_keys).await;

        // First add a second admin
        let mut admin_roles = HashSet::new();
        admin_roles.insert(GroupRole::Admin);
        let second_admin = GroupMember::new(member_keys.public_key(), admin_roles);
        assert!(group.add_members(vec![second_admin].into_iter()).is_ok());

        // Now downgrade the second admin to a regular member (should succeed since we have another admin)
        let member_basic = GroupMember::new_member(member_keys.public_key());
        let result = group.add_members(vec![member_basic].into_iter());
        assert!(result.is_ok());

        // Verify member was downgraded to just Member role
        let stored_member = group.members.get(&member_keys.public_key()).unwrap();
        assert_eq!(stored_member.roles.len(), 1);
        assert!(stored_member.roles.contains(&GroupRole::Member));
        assert!(!stored_member.roles.contains(&GroupRole::Admin));

        // Verify original admin still has admin role
        let original_admin = group.members.get(&admin_keys.public_key()).unwrap();
        assert!(original_admin.roles.contains(&GroupRole::Admin));
    }

    #[tokio::test]
    async fn test_add_members_prevents_last_admin_downgrade() {
        let (admin_keys, _, _) = create_test_keys().await;
        let (mut group, _) = create_test_group(&admin_keys).await;

        // Try to downgrade the only admin to a regular member (should fail)
        let member_basic = GroupMember::new_member(admin_keys.public_key());
        let result = group.add_members(vec![member_basic].into_iter());
        assert!(result.is_err());
        assert_eq!(
            result.unwrap_err().to_string(),
            "Notice: Notice: Cannot unset last admin role"
        );

        // Verify admin still has admin role
        let stored_member = group.members.get(&admin_keys.public_key()).unwrap();
        assert!(stored_member.roles.contains(&GroupRole::Admin));
    }

    #[tokio::test]
    async fn test_load_metadata_from_event_handles_unknown_tags() {
        let (admin_keys, _, _) = create_test_keys().await;
        let (mut group, group_id) = create_test_group(&admin_keys).await;

        // Create an event with both known and unknown tags
        let tags = vec![
            Tag::custom(TagKind::d(), [&group_id]),
            Tag::custom(TagKind::Name, ["Test Group"]),
            Tag::custom(TagKind::custom("about"), ["About text"]),
            Tag::custom(TagKind::custom("picture"), ["picture_url"]),
            Tag::custom(TagKind::custom("private"), Vec::<String>::new()),
            Tag::custom(TagKind::custom("closed"), Vec::<String>::new()),
            Tag::custom(TagKind::custom("unknown_tag"), ["unknown_value"]),
        ];
        let event = create_test_event(&admin_keys, KIND_GROUP_METADATA_39000.as_u16(), tags).await;

        // Load metadata from the event
        assert!(group.load_metadata_from_event(&event).is_ok());

        // Verify only unknown tags were stored in unknown_tags
        assert_eq!(group.metadata.unknown_tags.len(), 1);
        let unknown_tag = group.metadata.unknown_tags.first().unwrap();
        assert_eq!(unknown_tag.kind(), TagKind::custom("unknown_tag"));
        assert_eq!(unknown_tag.content(), Some("unknown_value"));

        // Verify known fields were set correctly
        assert_eq!(group.metadata.name, "Test Group");
        assert_eq!(group.metadata.about, Some("About text".to_string()));
        assert_eq!(group.metadata.picture, Some("picture_url".to_string()));
        assert!(group.metadata.private);
        assert!(group.metadata.closed);
    }

    #[tokio::test]
    async fn test_load_metadata_from_event_preserves_unknown_tags_across_updates() {
        let (admin_keys, _, _) = create_test_keys().await;
        let (mut group, group_id) = create_test_group(&admin_keys).await;

        // First metadata update with unknown tags
        let tags1 = vec![
            Tag::custom(TagKind::d(), [&group_id]),
            Tag::custom(TagKind::custom("unknown_tag"), ["initial_value"]),
            Tag::custom(TagKind::Name, ["first_name"]),
        ];
        let event1 =
            create_test_event(&admin_keys, KIND_GROUP_METADATA_39000.as_u16(), tags1).await;
        assert!(group.load_metadata_from_event(&event1).is_ok());

        // Verify the unknown tag was stored
        assert_eq!(group.metadata.unknown_tags.len(), 1);
        let unknown_tag = group
            .metadata
            .unknown_tags
            .iter()
            .find(|t| t.kind() == TagKind::custom("unknown_tag"));
        assert!(unknown_tag.is_some());
        assert_eq!(unknown_tag.unwrap().content(), Some("initial_value"));

        // Second metadata update with different fields (but not touching the unknown tag)
        let tags2 = vec![
            Tag::custom(TagKind::d(), [&group_id]),
            Tag::custom(TagKind::custom("about"), ["new_about"]),
            Tag::custom(TagKind::Name, ["second_name"]),
        ];
        let event2 =
            create_test_event(&admin_keys, KIND_GROUP_METADATA_39000.as_u16(), tags2).await;
        assert!(group.load_metadata_from_event(&event2).is_ok());

        // Verify that the unknown tag is still preserved
        assert_eq!(
            group.metadata.unknown_tags.len(),
            1,
            "Unknown tag should still be present"
        );
        let unknown_tag = group
            .metadata
            .unknown_tags
            .iter()
            .find(|t| t.kind() == TagKind::custom("unknown_tag"));
        assert!(
            unknown_tag.is_some(),
            "Original unknown tag should be preserved"
        );
        assert_eq!(
            unknown_tag.unwrap().content(),
            Some("initial_value"),
            "Unknown tag value should be unchanged"
        );

        // Verify that the other metadata fields were updated
        assert_eq!(group.metadata.name, "second_name", "Name should be updated");
        assert_eq!(
            group.metadata.about,
            Some("new_about".to_string()),
            "About should be updated"
        );
    }

    #[tokio::test]
    async fn test_metadata_management_preserves_tags_across_updates() {
        let (admin_keys, _, _) = create_test_keys().await;
        let (mut group, group_id) = create_test_group(&admin_keys).await;

        // First metadata update with name, about, and unknown tag
        let tags1 = vec![
            Tag::custom(TagKind::h(), [&group_id]),
            Tag::custom(TagKind::Name, ["first_name"]),
            Tag::custom(TagKind::custom("about"), ["first_about"]),
            Tag::custom(TagKind::custom("unknown_tag"), ["initial_value"]),
        ];
        let event1 =
            create_test_event(&admin_keys, KIND_GROUP_EDIT_METADATA_9002.as_u16(), tags1).await;
        assert!(group
            .set_metadata(&event1, &admin_keys.public_key())
            .is_ok());

        // Verify initial state
        assert_eq!(group.metadata.name, "first_name");
        assert_eq!(group.metadata.about, Some("first_about".to_string()));
        assert_eq!(group.metadata.unknown_tags.len(), 1);
        let unknown_tag = group
            .metadata
            .unknown_tags
            .iter()
            .find(|t| t.kind() == TagKind::custom("unknown_tag"));
        assert!(unknown_tag.is_some());
        assert_eq!(unknown_tag.unwrap().content(), Some("initial_value"));

        // Second metadata update with only name change
        let tags2 = vec![
            Tag::custom(TagKind::h(), [&group_id]),
            Tag::custom(TagKind::Name, ["second_name"]),
        ];
        let event2 =
            create_test_event(&admin_keys, KIND_GROUP_EDIT_METADATA_9002.as_u16(), tags2).await;
        assert!(group
            .set_metadata(&event2, &admin_keys.public_key())
            .is_ok());

        // Verify that only name was updated, other fields preserved
        assert_eq!(group.metadata.name, "second_name", "Name should be updated");
        assert_eq!(
            group.metadata.about,
            Some("first_about".to_string()),
            "About should be preserved"
        );

        // Verify unknown tag is still preserved
        assert_eq!(
            group.metadata.unknown_tags.len(),
            1,
            "Unknown tag should still be present"
        );
        let unknown_tag = group
            .metadata
            .unknown_tags
            .iter()
            .find(|t| t.kind() == TagKind::custom("unknown_tag"));
        assert!(
            unknown_tag.is_some(),
            "Original unknown tag should be preserved"
        );
        assert_eq!(
            unknown_tag.unwrap().content(),
            Some("initial_value"),
            "Unknown tag value should be unchanged"
        );

        // Third update with only about field
        let tags3 = vec![
            Tag::custom(TagKind::h(), [&group_id]),
            Tag::custom(TagKind::custom("about"), ["new_about"]),
        ];
        let event3 =
            create_test_event(&admin_keys, KIND_GROUP_EDIT_METADATA_9002.as_u16(), tags3).await;
        assert!(group
            .set_metadata(&event3, &admin_keys.public_key())
            .is_ok());

        // Verify that only about was updated, other fields preserved
        assert_eq!(
            group.metadata.name, "second_name",
            "Name should be preserved"
        );
        assert_eq!(
            group.metadata.about,
            Some("new_about".to_string()),
            "About should be updated"
        );

        // Verify unknown tag is still preserved
        assert_eq!(
            group.metadata.unknown_tags.len(),
            1,
            "Unknown tag should still be present"
        );
        let unknown_tag = group
            .metadata
            .unknown_tags
            .iter()
            .find(|t| t.kind() == TagKind::custom("unknown_tag"));
        assert!(
            unknown_tag.is_some(),
            "Original unknown tag should be preserved"
        );
        assert_eq!(
            unknown_tag.unwrap().content(),
            Some("initial_value"),
            "Unknown tag value should be unchanged"
        );
    }

    #[tokio::test]
    async fn test_broadcast_mode_restrictions() {
        let (admin_keys, member_keys, non_member_keys) = create_test_keys().await;
        let relay_keys = Keys::generate(); // For generating state events
        let (mut group, group_id) = create_test_group(&admin_keys).await;

        // Add member
        add_member_to_group(&mut group, &admin_keys, &member_keys, &group_id).await;

        // --- Scenario 1: Broadcast Mode Enabled ---
        // Setup: Update metadata via kind:9002 to include ["broadcast"] tag.
        let broadcast_metadata_event = create_test_metadata_event(
            &admin_keys,
            &group_id,
            TestGroupMetadata {
                name: None,
                about: None,
                picture: None,
                is_private: false,
                is_closed: false,
                is_broadcast: true,
            },
        )
        .await;
        assert!(group
            .set_metadata(&broadcast_metadata_event, &admin_keys.public_key())
            .is_ok());
        assert!(group.metadata.is_broadcast);

        // Test Admin Publishing (succeeds)
        let admin_text_note = create_test_event(
            &admin_keys,
            Kind::TextNote.as_u16(),
            vec![Tag::custom(TagKind::h(), [group_id.clone()])],
        )
        .await;
        assert!(group
            .handle_group_content(Box::new(admin_text_note), &relay_keys.public_key())
            .is_ok());

        // Test Member Publishing Standard Content (blocked)
        let member_text_note = create_test_event(
            &member_keys,
            Kind::TextNote.as_u16(),
            vec![Tag::custom(TagKind::h(), [group_id.clone()])],
        )
        .await;
        let result =
            group.handle_group_content(Box::new(member_text_note), &relay_keys.public_key());
        assert!(matches!(result, Err(Error::Restricted { .. }))); // Use Error::Restricted
        assert_eq!(
            result.unwrap_err().to_string(),
            "Restricted: Only admins can post in broadcast mode"
        );

        // Test Non-Member Publishing Standard Content (blocked, handled by membership check)
        let non_member_text_note = create_test_event(
            &non_member_keys,
            Kind::TextNote.as_u16(),
            vec![Tag::custom(TagKind::h(), [group_id.clone()])],
        )
        .await;
        let result_non_member =
            group.handle_group_content(Box::new(non_member_text_note), &relay_keys.public_key());
        // In a closed, broadcast group, the broadcast restriction for non-admins takes precedence
        assert!(matches!(result_non_member, Err(Error::Restricted { .. })));
        assert_eq!(
            result_non_member.unwrap_err().to_string(),
            "Restricted: Only admins can post in broadcast mode" // Broadcast check happens first
        );

        // Test Member Publishing Join Request (allowed)
        // Note: A member trying to join again is pointless, but the broadcast check shouldn't block it.
        // We need a separate test for the join_request function's logic.
        // Here, we just test if handle_group_content would block it based on broadcast.
        // Let's assume, hypothetically, join requests went through handle_group_content.
        // We know they don't, but this checks the broadcast logic isolation.
        let _member_join_request = create_test_event(
            &member_keys,
            KIND_GROUP_USER_JOIN_REQUEST_9021.as_u16(),
            vec![Tag::custom(TagKind::h(), [group_id.clone()])],
        )
        .await;
        // We expect this *not* to fail with Error::Restricted, but it might fail other checks.
        // The `handle_group_content` doesn't handle join/leave, so we can't directly assert here.
        // We rely on the code inspection: the check explicitly allows these kinds.

        // Test Member Publishing Leave Request (allowed)
        // Similar to join requests, leave requests are handled separately.
        let _member_leave_request = create_test_event(
            &member_keys,
            KIND_GROUP_USER_LEAVE_REQUEST_9022.as_u16(),
            vec![Tag::custom(TagKind::h(), [group_id.clone()])],
        )
        .await;
        // We expect this *not* to fail with Error::Restricted.

        // --- Scenario 2: Broadcast Mode Disabled (Default) ---
        // Setup: Create a new group without the broadcast tag.
        let (admin_keys_2, member_keys_2, _) = create_test_keys().await;
        let (mut group_2, group_id_2) = create_test_group(&admin_keys_2).await;
        add_member_to_group(&mut group_2, &admin_keys_2, &member_keys_2, &group_id_2).await;
        assert!(!group_2.metadata.is_broadcast); // Should be false by default

        // Test Member Publishing (succeeds)
        let member_text_note_2 = create_test_event(
            &member_keys_2,
            Kind::TextNote.as_u16(),
            vec![Tag::custom(TagKind::h(), [group_id_2.clone()])],
        )
        .await;
        assert!(group_2
            .handle_group_content(Box::new(member_text_note_2), &relay_keys.public_key())
            .is_ok());

        // --- Scenario 3: Disabling Broadcast Mode ---
        // Setup: Enable broadcast mode, then disable it.
        let (admin_keys_3, member_keys_3, _) = create_test_keys().await;
        let (mut group_3, group_id_3) = create_test_group(&admin_keys_3).await;
        add_member_to_group(&mut group_3, &admin_keys_3, &member_keys_3, &group_id_3).await;

        // Enable broadcast
        let broadcast_metadata_event_3 = create_test_metadata_event(
            &admin_keys_3,
            &group_id_3,
            TestGroupMetadata {
                name: None,
                about: None,
                picture: None,
                is_private: false,
                is_closed: false,
                is_broadcast: true,
            },
        )
        .await;
        assert!(group_3
            .set_metadata(&broadcast_metadata_event_3, &admin_keys_3.public_key())
            .is_ok());
        assert!(group_3.metadata.is_broadcast);

        // Disable broadcast by sending metadata event *without* the broadcast tag
        let no_broadcast_metadata_event_3 = create_test_metadata_event(
            &admin_keys_3,
            &group_id_3,
            TestGroupMetadata {
                name: None,
                about: None,
                picture: None,
                is_private: false,
                is_closed: false,
                is_broadcast: false,
            },
        )
        .await;
        assert!(group_3
            .set_metadata(&no_broadcast_metadata_event_3, &admin_keys_3.public_key())
            .is_ok());
        assert!(!group_3.metadata.is_broadcast);

        // Test Member Publishing (succeeds again)
        let member_text_note_3 = create_test_event(
            &member_keys_3,
            Kind::TextNote.as_u16(),
            vec![Tag::custom(TagKind::h(), [group_id_3.clone()])],
        )
        .await;
        assert!(group_3
            .handle_group_content(Box::new(member_text_note_3), &relay_keys.public_key())
            .is_ok());
    }

    #[tokio::test]
    async fn test_leave_request_admin_behavior() {
        let (admin_keys, member_keys, relay_pubkey) = create_test_keys().await;
        let (mut group, group_id) = create_test_group(&admin_keys).await;

        // Add a regular member
        add_member_to_group(&mut group, &admin_keys, &member_keys, &group_id).await;
        assert!(group.is_member(&member_keys.public_key()));

        // Make the member an admin
        let add_admin_event =
            create_test_role_event(&admin_keys, &group_id, member_keys.public_key(), "admin").await;
        group
            .set_roles(Box::new(add_admin_event), &admin_keys.public_key())
            .unwrap();
        assert!(group.is_admin(&member_keys.public_key()));

        // Now we have two admins
        assert_eq!(group.admin_pubkeys().len(), 2);

        // Test 1: When an admin (not the last one) leaves, both admins and members events are generated
        let leave_tags = vec![Tag::custom(TagKind::h(), [&group_id])];
        let leave_event = create_test_event(&member_keys, 9022, leave_tags).await;

        let result = group.leave_request(Box::new(leave_event), &relay_pubkey.public_key());
        assert!(result.is_ok());

        let commands = result.unwrap();
        assert_eq!(
            commands.len(),
            3,
            "Should generate 3 events: original leave request, updated admins, and updated members"
        );

        // Test 2: When the last admin tries to leave, it should fail
        let last_admin_leave_tags = vec![Tag::custom(TagKind::h(), [&group_id])];
        let last_admin_leave_event =
            create_test_event(&admin_keys, 9022, last_admin_leave_tags).await;

        let last_admin_result =
            group.leave_request(Box::new(last_admin_leave_event), &relay_pubkey.public_key());
        assert!(last_admin_result.is_err());
        assert_eq!(
            last_admin_result.unwrap_err().to_string(),
            "Notice: Cannot remove last admin"
        );
    }

    #[tokio::test]
    async fn test_single_use_invite_creation() {
        let (admin_keys, _, _) = create_test_keys().await;
        let (mut group, group_id) = create_test_group(&admin_keys).await;

        // Create a single-use invite (no reusable tag)
        let invite_code = "test_single_use_01234567";
        let create_invite_event =
            create_test_invite_event(&admin_keys, &group_id, invite_code).await;

        assert!(group
            .create_invite(&create_invite_event, &admin_keys.public_key())
            .unwrap());

        let invite = group.invites.get(invite_code).unwrap();
        assert!(!invite.reusable, "Invite should be single-use by default");
        assert_eq!(
            invite.redeemed_by, None,
            "New invite should not be used yet"
        );
    }

    #[tokio::test]
    async fn test_reusable_invite_creation() {
        let (admin_keys, _, _) = create_test_keys().await;
        let (mut group, group_id) = create_test_group(&admin_keys).await;

        // Create a reusable invite with the tag
        let invite_code = "test_reusable_0123456789";

        let tags = vec![
            Tag::custom(TagKind::h(), [&group_id]),
            Tag::custom(TagKind::Custom("code".into()), [invite_code]),
            // Add reusable tag
            Tag::custom(TagKind::Custom("reusable".into()), Vec::<String>::new()),
        ];

        let reusable_invite_event = create_test_event(&admin_keys, 9009, tags).await;

        assert!(group
            .create_invite(&reusable_invite_event, &admin_keys.public_key())
            .unwrap());

        let invite = group.invites.get(invite_code).unwrap();
        assert!(invite.reusable, "Invite should be marked as reusable");
    }

    #[tokio::test]
    async fn test_using_single_use_invite() {
        let (admin_keys, user1_keys, user2_keys) = create_test_keys().await;
        let (mut group, group_id) = create_test_group(&admin_keys).await;
        let relay_keys = Keys::generate();

        // Create a single-use invite
        let invite_code = "test_single_use_01234567";
        let create_invite_event =
            create_test_invite_event(&admin_keys, &group_id, invite_code).await;

        group
            .create_invite(&create_invite_event, &admin_keys.public_key())
            .unwrap();

        // First user joins with the invite
        let join_tags = vec![
            Tag::custom(TagKind::h(), [&group_id]),
            Tag::custom(TagKind::Custom("code".into()), [invite_code]),
        ];
        let join_event = create_test_event(&user1_keys, 9021, join_tags).await;

        let result = group.join_request(Box::new(join_event), &relay_keys.public_key());
        assert!(result.is_ok());
        assert!(group.is_member(&user1_keys.public_key()));

        // Verify the invite is marked as used
        let invite = group.invites.get(invite_code).unwrap();
        assert!(invite.redeemed_by.is_some());
        let (redeemed_by, _) = invite.redeemed_by.unwrap();
        assert_eq!(redeemed_by, user1_keys.public_key());

        // Second user tries to use the same invite
        let join_tags2 = vec![
            Tag::custom(TagKind::h(), [&group_id]),
            Tag::custom(TagKind::Custom("code".into()), [invite_code]),
        ];
        let join_event2 = create_test_event(&user2_keys, 9021, join_tags2).await;

        let result2 = group.join_request(Box::new(join_event2), &relay_keys.public_key());
        assert!(result2.is_err());
        assert!(!group.is_member(&user2_keys.public_key()));
        assert!(!group.join_requests.contains(&user2_keys.public_key()));
    }

    #[tokio::test]
    async fn test_using_reusable_invite() {
        let (admin_keys, user1_keys, user2_keys) = create_test_keys().await;
        let (mut group, group_id) = create_test_group(&admin_keys).await;
        let relay_keys = Keys::generate();

        // Create a reusable invite
        let invite_code = "test_reusable_0123456789";

        let tags = vec![
            Tag::custom(TagKind::h(), [&group_id]),
            Tag::custom(TagKind::Custom("code".into()), [invite_code]),
            // Add reusable tag
            Tag::custom(TagKind::Custom("reusable".into()), Vec::<String>::new()),
        ];

        let reusable_invite_event = create_test_event(&admin_keys, 9009, tags).await;

        group
            .create_invite(&reusable_invite_event, &admin_keys.public_key())
            .unwrap();

        // First user joins with the invite
        let join_tags = vec![
            Tag::custom(TagKind::h(), [&group_id]),
            Tag::custom(TagKind::Custom("code".into()), [invite_code]),
        ];
        let join_event = create_test_event(&user1_keys, 9021, join_tags).await;

        let result = group.join_request(Box::new(join_event), &relay_keys.public_key());
        assert!(result.is_ok());
        assert!(group.is_member(&user1_keys.public_key()));

        // Verify the invite is still reusable
        let invite = group.invites.get(invite_code).unwrap();
        assert!(invite.reusable);
        assert_eq!(
            invite.redeemed_by, None,
            "Reusable invite should not track usage"
        );

        // Second user tries to use the same invite
        let join_tags2 = vec![
            Tag::custom(TagKind::h(), [&group_id]),
            Tag::custom(TagKind::Custom("code".into()), [invite_code]),
        ];
        let join_event2 = create_test_event(&user2_keys, 9021, join_tags2).await;

        let result2 = group.join_request(Box::new(join_event2), &relay_keys.public_key());
        assert!(result2.is_ok());

        // Second user should also be added as a member
        assert!(group.is_member(&user2_keys.public_key()));
    }

    #[tokio::test]
    async fn test_load_invite_state_from_events() {
        let (admin_keys, _, _) = create_test_keys().await;
        let (mut group, group_id) = create_test_group(&admin_keys).await;

        // Create a single-use invite event
        let single_use_code = "single_use";
        let single_use_event =
            create_test_invite_event(&admin_keys, &group_id, single_use_code).await;

        // Create a reusable invite event
        let reusable_code = "reusable";
        let reusable_tags = vec![
            Tag::custom(TagKind::h(), [&group_id]),
            Tag::custom(TagKind::Custom("code".into()), [reusable_code]),
            Tag::custom(TagKind::Custom("reusable".into()), Vec::<String>::new()),
        ];
        let reusable_event = create_test_event(&admin_keys, 9009, reusable_tags).await;

        // Load invite state from events
        group.load_invite_from_event(&single_use_event).unwrap();
        group.load_invite_from_event(&reusable_event).unwrap();

        // Verify single-use invite properties
        let single_use_invite = group.invites.get(single_use_code).unwrap();
        assert!(!single_use_invite.reusable);
        assert_eq!(single_use_invite.redeemed_by, None);

        // Verify reusable invite properties
        let reusable_invite = group.invites.get(reusable_code).unwrap();
        assert!(reusable_invite.reusable);
        assert_eq!(reusable_invite.redeemed_by, None);
    }
}
