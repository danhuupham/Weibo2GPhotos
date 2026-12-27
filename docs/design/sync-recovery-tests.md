# Offline sync recovery campaign

[Reproduce](#reproduce) · [What can be guaranteed](#what-can-be-guaranteed)

The [campaign](../../crates/w2g-sync/tests/it/recovery_stress.rs) drives the real
album commit path with already-screened synthetic bytes. It creates two
disposable SQLite databases. One uses the application's schema and stores
queue state. The other belongs to the fake provider. A second forced commit of
the same bytes creates a **second object** there; the fake does not deduplicate
away the failure under test. Album membership is idempotent by object ID.
The fake records forbidden create, metadata, reorder, trash, restore, archive
and removal calls before failing, so a swallowed worker panic cannot hide
them. There are no sockets, provider accounts, credentials or personal photos.

| Interruption | Evidence checked after reopening |
| :--- | :--- |
| Before staging or library commit | Discovered photo remains pending; no remote object or album membership. |
| Remote commit accepted but reply lost | Lookup uses the stored payload hash; a confirmed object is attached without staging again. |
| Intent, key checkpoint or final settlement transaction fails | Actual SQLite trigger aborts on the second photo. Neither row advances past that transaction. |
| Another SQLite writer holds the database after remote commit | An independent writer gets SQLite BUSY and a reader still sees only the intent. Once the lock releases, normal checkpoint and attachment complete without another upload. |
| Attachment unavailable or accepted just before exit | The confirmed key survives. A restart attaches only to the original destination. |
| A recovered key returns 404 | If the exact stored hash is found or lookup fails, no replacement upload is issued. Other attachable siblings still settle. A newly discovered key for the same hash becomes the next attachment checkpoint; a rejected SQLite write preserves the old key. Credential refusal stops further work. |
| Graceful stop between commit chunks or during binary splitting | Acknowledged objects finish attachment if the album lock is available. A busy lock leaves their keys pending for attachment on restart without staging again. Unissued commits stay pending. |
| Partial server commit with out-of-order work and lost reply | Check each stored media key against the object's exact filename, content hash and target membership; check pending counts after each cycle. |

The child-process test exits without unwinding at seven named points, then
starts a new process against the same files. It also executes successive cuts
on one library. A process exit is not a simulated power loss or evidence about
a particular disk controller. Separate SQLite transaction failures verify
atomicity inside a checkpoint.

Three full-engine cases use a generated JPEG, disposable scoped bindings, mock
Weibo/media transports and the same durable provider:

- Reject a discovery write, then verify the actual cursor, queue and
  destination on retry.
- Exit the child process after staging, before the library commit. Verify the
  persisted intent and unfinished run receipt, then restart: the old run is
  interrupted, the new run completes, and only one object is attached.
- Abort the final run-receipt write *after* a successful upload and
  attachment. A success result must not be reported.

Studio's scheduler admission tests separately exercise concurrent manual and
scheduled requests at the real job lock. They do not use live services.

## Reproduce

Run the default campaign:

```sh
cargo test --locked -p w2g-sync --test it recovery_stress::
```

The default gate uses four separate tests of 32 independent synthetic
payloads each. Each batch goes through two lossy epochs and a clean recovery. It checks real
persisted state, not a standalone retry model. For a longer run, set
`W2G_RECOVERY_BATCHES=2048` (65,536 item histories). To rerun one batch, use
the decimal seed printed by a failing assertion. Filter to the named campaign
entry point when replaying or expanding it:

```sh
W2G_RECOVERY_SEED=5339689 cargo test --locked -p w2g-sync --test it recovery_stress::seeded_partial_batches
W2G_RECOVERY_BATCHES=2048 cargo test --locked -p w2g-sync --test it recovery_stress::seeded_partial_batches
```

The smallest permanent case is the single-item accepted commit followed by an
unusable reply. It needs no randomness or timing to detect a duplicate.

## What can be guaranteed

An acknowledged media key is sufficient to retry membership without creating
another object. With no key, recovery depends on the provider's lookup of the
recorded payload hash. An unavailable lookup is **not** proof of absence.
A transiently invisible commit cannot be distinguished from a real miss if
the provider returns the same empty result for both. A later run may reupload
on a confirmed miss; exactly-once delivery under arbitrary provider lag or
out-of-band deletion is not guaranteed. None of these tests establish live
provider response behavior.
