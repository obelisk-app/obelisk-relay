# Channel moderation v1

## Operating policy

The relay evaluates the author of each signed write. Admission, blacklist and rate limits still apply. `relay.admin_pubkeys` and `relay.moderator_pubkeys` can edit the name, description and picture of any public, non-hidden channel, including closed channels created by others. This does not promote them to channel admin. A moderator key is not a whitelist entry or a console login. For example, add to the existing `relay` block and restart:

```yaml
moderator_pubkeys: ["<64 hexadecimal characters>"]
```

Remove the key and restart to revoke this configuration grant. Review independent channel grants separately. For relay administrators, remove runtime grants in the console and remove any matching configured administrator entry before restarting. A key still in configuration is admitted again at startup. A relay admin's existing private read access is distinct from permission to edit. For private or hidden channels, admit the person and delegate editing within that channel. Normal channel admins retain full management, including membership and access. Custom role strings and NIP-78 display badges never grant editing.

## Shared categories (pending integration verification)

`channel_moderation.signed_layouts: true` extends the public editor policy to category names, ordering and channel placement. Only an authenticated relay administrator, configured server moderator or the service identity itself can write the shared layout. A single-channel role is insufficient. NIP-11 contact alone grants no write access. Confirm the owner is an administrator before enabling this change.

Send kind 30078 with empty content, one `d` equal to `obelisk:layout:<configured relay URL without trailing slash>`, and only `category` or `channel` tags of four fields each. The signer must match AUTH. The service signs a snapshot for readers. Check snapshot readback; the original ACK alone does not prove durability. All layout tags are shared, so never include confidential channel names or identifiers. Concurrent writes can conflict within a second. The old operator-only clients cannot display delegated updates.

## Client contract

1. Read NIP-11. `channel_moderation.version = 1` advertises the extension independently of indexed bootstrap. `public_editors` contains lowercase SHA-256 digests of UTF-8 `<relay signing hex>:<account hex>`. This avoids listing raw admin keys, but anyone with a candidate key can check it. The digest enables UI discovery, never authorization. Use the NIP-11 `pubkey`, not `contact`, for the signing identity.
2. Authenticate the acting channel admin via NIP-42. Sign kind 9006, empty content, `[["h", channel], ["channel-action", action, targetHex, relaySigningHex], ["request", freshUUID]]`. The request tag distinguishes repeated decisions within a second. Use exactly one action, no `p` tag. Never send extensions to an unadvertised relay. A different relay key, self-target, channel admin target, or mixed role change is rejected. A stored action ID is rejected before applying it again. This is not compare-and-swap: a newly signed action is evaluated against current authority.
3. `grant-editor` requires an existing member. `revoke-editor` removes only this grant. `ban` removes the target, editor grant and pending request; it blocks joins, invitations, admin re-adds and channel posts until `unban`. Lifting a ban does not add anyone. Ordinary 9001 is a kick, so an open channel permits immediate re-entry. Public reads remain public. Remove admin status before banning an admin; the last admin is protected.
4. Read relay-signed 39002 for the same `d`. `p` lists members; `editor` and `banned` tags carry individual hex keys. These tags are visible to roster readers, including the public on public channels. 39001 lists admins. Promote using 9000 or 9006 with `["p", hex, "admin"]`; demote an existing admin with 9006 and `["p", hex, "member"]`. Check updated lists, not just the write acknowledgment.
5. An editor sends 9002 with `h` and any of `name`, `about`, `picture`, each once, optionally `client`. Omit access, banner, parent, type, routing and arbitrary extensions. The relay rejects the entire mixed patch. Inspect 39000 for the result. Editing does not authorize removal, role changes, deletion, invitation issuance or media routing.

Kind 9021 without a code can still be a pending request. A supplied invalid, expired or spent code fails instead of becoming pending. The latest 39002 must contain the joining key before showing admission. Channel invitations differ from relay admission. Redeeming one grants membership only; ignore `role` tags even after restart. The relay restricts 9009 and code-bearing 9021 reads to channel and relay administrators. After leaving or removal, a private author has no special right to fetch earlier posts, even by event ID. This is read authorization, not encryption or erasure of downloaded copies.

Group denials return `OK` with the original event ID, `false` and a reason such as `channel-denied`, `channel-fields`, `channel-action`, `channel-banned`, `channel-last-admin` or `channel-invite-invalid`. Do not treat these as relay-wide whitelist failures. Save the ID and reason when troubleshooting; never log invite codes, private keys or message bodies.

## Persistence and rollout

The relay signs generated channel snapshots before submitting them for storage. This bypasses the upstream unsigned-event buffer that does not distinguish `d` values. Each channel and kind advances its timestamp under the group lock, including when changes arrive within one second. Burst revisions may lead wall time; do not treat their timestamps as a moderation audit clock. The original event ACK and the derived state writes are separate. Verify readback after a restart. This is not an atomic transaction across a crash.

Before rollout back up the stopped database, configuration and signing key. Startup defaults to 39000 through 39003 signed by the current relay key. Keep that key stable. No schema rewrite is performed.

For an existing **default scope** that previously rotated its signing key, inventory the stored snapshots before upgrading. When a current snapshot is missing, an operator can pin the exact event IDs that were already in use in a local `config/legacy-group-state.json`: `{"relay":"wss://example.org","pubkey":"<current relay hex>","events":["<reviewed event ID>"]}`. This file is authority-bearing configuration. Keep it out of source control and backup exports intended for other identities. Require independent review of old admin and member lists, especially any formerly shared relay key. Never pin an entire key or infer a grant from a badge. Skip this file for fresh deployments.

At startup only stored, signature-verified 39000, 39001 or 39002 snapshots with one channel address are eligible. A current-key snapshot always wins for its kind and address. No legacy editor or ban tags are accepted. An identity mismatch or conflicting fallback stops startup. Deleted records are never re-created. Remove obsolete pins after verifying current-key replacements. Compare channel counts, access flags and rosters before serving traffic; keep the previous image and configuration available.

1. Use an authorized account to read 39001 and 39002 by `#d` and signing author. Compare admins with the operator's intended list, especially after historic 9006 changes. Do not infer grants from old labels or from creation alone.
2. A trusted current channel admin should add any missing intended administrator first (9000), verify the fresh 39001, then demote unintended admins (9006). Stop and use operator recovery if no trusted administrator remains. Do not edit LMDB directly.
3. Verify each affected roster from a second connection and again after restart. Confirm that the revoked key cannot write. Console removals persist new snapshots directly; reconnect clients to reload the roster.
4. Deploy the relay first, verify signed state using isolated accounts, then enable the client. Roll back client first. Older relay versions ignore editor/ban tags and may overwrite them: suspend writes and reconcile or restore the matching backup before serving users. Never run two versions on the same database.
