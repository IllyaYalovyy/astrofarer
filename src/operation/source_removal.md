# Why a move may remove a source file

This covers `may_remove_source` in `source_removal.rs` and its one caller, the
`Remove` step in `recursive.rs`.

## Rule

A stamp is `(id, len, mtime)` of a directory entry, symlinks not followed, with
`id = (device, inode)`. Let `e` be the stamp of the source now, and `s` the one
recorded with the commit. For a verified copy, `t` is the stamp of the copy that
was compared and `f` the stamp found there now.

```text
may_remove_source(stopped, c, e, f)  ⇔  ¬stopped ∧ ( (c = Linked(s) ∧ e.id = s.id)
                                      ∨ (c = Copied(s) ∧ e = s)
                                      ∨ (c = Verified(s, t) ∧ e = s ∧ f = t) )
```

## Claim

The claim and proof apply only under the storage assumptions below and outside
the [unsupported states](#unsupported-states).

Call the bytes of a file, or the target of a symlink, its *content*. When a move
removes a source `p`, the destination `d` holds the content of `p`. The folder
entry `d` and the data of any copy are on storage. The move does not save the
data of a hard-linked file, which stays as durable as it was under `p`.

## Storage assumptions

- **A1, identity.** The platform is Unix, and `(device, inode)` stays the same
  for one file and differs between files that exist at the same time. Elsewhere
  `id` is `(0, 0)`, so the `Linked` comparison is always true and nothing here
  applies. FUSE and network filesystems may not keep this promise.
- **A2, links.** A hard link and its source are one file: a write through one
  name shows through the other, and removing one name keeps the file. Linking a
  symlink links the symlink itself.
- **A3, visible changes** (`Copied` only). A change of content changes `id`,
  `len` or `mtime`. This is the weakest assumption. A same-length write can go
  unseen with a coarse `mtime` (FAT keeps 2 s), within one kernel clock tick,
  after `mtime` is set back, through a memory map before `mtime` is updated, or
  with cached network attributes. Without any `mtime`, only `id` and `len` count.
- **A4, copying.** A copy that reaches the end of an unchanged file without an
  error holds all its bytes.
- **A5, saving.** A successful `fsync` of a file saves its data. One of a folder
  saves its entries, and with a new symlink's entry also its target. The hardware
  keeps these promises. `rename` is atomic. Adding or removing a name of a file
  does not make its data less durable. The destination folder existed before the
  move (only the direct parents of destinations are saved).
- **A6, GVFS fallback.** An `fsync` on the reopened destination applies to
  the data written by `gio_file_copy`. The move requires the open and save to
  succeed before removing sources.
- **A7, no interference.** Nobody else removes, replaces or writes `d` before
  `p` is removed. Nobody changes `p` between the last stamp and `remove_file`:
  the two are separate system calls. A listed regular file is not turned into a
  symlink before it is stamped. A replaced `p` never gets its old `id` back, by
  being renamed back or by reuse of the inode number. The move reserves the
  plain names before publishing anything and numbers exact duplicates.
  If a later item's target matches an entry already delivered by the move,
  quick rename and recursive move give that item a free name before writing.
  A merge that reuses a source entry's path waits for its destination to be
  saved and its old entry removed, including within a single selected folder.
  When a child needs its ancestor directory's name, the move saves it under a
  free sibling name first. It stays there if the final rename is interrupted
  before publication or the final name is taken.
  A source directory must be empty before removal. Cleanup keeps directories
  used by the destination and directories containing skipped entries.
  See [Unsupported states](#unsupported-states) for the broader limits on
  changes by other processes or users during copy and move.

## Unsupported states

Astrofarer makes no promise about copy or move behavior in these states.

- A destination reaches a source of the same operation through a symlinked
  folder or a bind mount.
- Two differently spelled names resolve to the same entry, as can happen in
  case-insensitive folders, with VFAT short names, or when trailing dots or
  spaces are ignored.
- Another process or user changes a source or destination while the operation
  or its dialog is open.
- The host cannot read `/proc` or the mount table.
- In a shared folder, another user renames or replaces entries the operation
  created.

Existing refusals in these states remain best effort. File any review finding
that depends on one of these states as a follow-up. Such findings never block
another task.

## Proof

Only the `Remove` step unlinks a source file, and only after the rule returns
true. Directories are removed with `remove_dir`, which refuses non-empty ones.
The rule is false for a stopped move and for `Incomplete`, the initial commit.
An op and its removal share one commit, so it belongs to this source. It is set
in three places, which give all the cases in which removal is allowed. The one for
a copied file sets `Verified` instead of `Copied` when verification was asked for.

**Case 1, `Linked(s)`.** `s` was taken, then `hard_link` of `p` succeeded, under
`d` or under a temporary name then renamed to `d`. On retry, `s` comes from the
source metadata used to verify that `d` is a separate link to that inode. The
move checks the reused destination again before unlinking the source. The
rule gives `e.id = s.id`.
Had `p` been replaced since `s`, the ids would differ (A1, A7). So `d` was linked
to the file now at `p`, and by A2 and A7 they are still one file. `d` has its
content, including later writes, which is why `len` and `mtime` are not compared.
In the scope of this proof, `d` is a different directory entry from `p`. Linking
never overwrites an entry, and reuse checks that the destination avoids paths
scheduled for cleanup. Removing `p` keeps `d`.

**Case 2, `Copied(s)` of a file.** This covers moves that fall back to copying,
including across devices and on FAT. `s` was taken before the first read, and the
commit was set only after the copy, and the rename if replacing, succeeded.
The rule gives `e = s`, so the content did not change since before the copy
(A3, A7). By A4, `d` holds it.

**Case 3, `Copied(s)` of a symlink.** `s` was taken, then the target of `p` was
read, and the commit was set only if it equalled the target given to `d`. The
rule gives `e = s`, so `p` is still the entry that was read (A1, A7). A symlink's
target cannot be edited in place, so `d` has the same target. A retry can reuse
a symlink with identical target text when its path and reachable target
components survive cleanup. For both files and links, a drag configured to
copy across mounts keeps the source.

**Case 4, `Verified(s, t)`.** Asked for by the user, for the files of case 2. `s`
was taken before the first read. After the copy, its data was saved (A5, and A6
for GIO), the cache of it was advised away, and the copy and the source were read
to their ends. The commit is set only if every byte was equal, the copy kept its
stamp meanwhile, and the rename if replacing succeeded. A copy that fails this is
removed like any failed copy, before it replaces anything. The rule gives `e = s`
and `f = t`, so case 2 holds and, in addition, `d` was seen to hold the content,
without relying on A4, and shows no change since (as A3 reads for `d`). When
replacing, `t` is taken after the rename, so A7 covers the rename. Reading back
shows what the system returns, which on a filesystem that ignores the advice can
still be its cache.

**Saved before removal.** The move normally publishes all copies and links before
starting removals. When a merge needs an occupied source path, it publishes
that entry first, saves its destination and clears its old path. Directory
removal follows cleanup of its children. Before any removal the move saves
outstanding copies and their destination parent folders. A save error stops
the move before that removal.
So when `p` is removed, the entry `d` is on storage in every case (A5), and:

- In case 1 the move never saves the file itself. By A5 its data is as durable
  under `d` as it was under `p`: data not yet on storage before the move can
  still be lost in a crash.
- In cases 2 and 4 the data of the copy is on storage too, by A5 and, for a
  GIO copy, A6.
- In case 3 the target of `d` is on storage with its entry (A5). ∎

**Interruption and retry.** A crash, cancel or error before a removal keeps that
source. Files already removed satisfied the claim. The removal itself is not
saved, so a crash can bring a source back beside its destination. Retrying a
same-device move with Replace reuses the links left behind and continues through
the normal save and removal steps
(`move_cancelled_before_removal_keeps_source_and_can_be_retried`).
If a merge has reused an earlier item's source path, that path now holds the
merged item. Check the original source paths and their destinations before
selecting the items that still need to move.

**Lost answers.** Mounted storage can do a step and fail to say so. A copy, link,
rename into place or save that gets no answer (`unanswered` in `destination.rs`)
stops the recursive move before removing the source for that step. Earlier
removals may have completed, and the uncertain write may have reused one of
their source paths. The failure names the uncertain destination, the source
when known, and the most recent completed move if there was one. A quick rename
with a lost answer may have moved the item already. The dialog asks users to
check both sides before retrying.

## Conditions and regression tests

Tests are in `source_removal.rs` (U), `recursive.rs` (R) and
`characterization.rs` (C).

| Required condition | Regression test |
| --- | --- |
| Allowed: `Linked` or `Copied`, unchanged and not stopped | U `an_unchanged_committed_source_may_be_removed` |
| Case 1 end to end | R `same_device_move_removes_source_tree`, `replace_move_success_replaces_destination_and_removes_source` |
| Case 2 end to end (needs `/dev/shm` on another device) | R `move_by_copying_removes_only_a_source_not_written_to_since` |
| Case 3 end to end | R `same_device_move_removes_source_tree` |
| Not stopped | U `a_stopped_move_keeps_the_source` |
| The caller passes a cancel on to the rule | R `move_cancelled_between_removals_keeps_the_rest` |
| Commit is not `Incomplete` | U `an_incomplete_destination_keeps_the_source` |
| `Linked`: same device and same inode | U `a_linked_source_is_kept_only_when_another_file_took_its_place`; R `move_keeps_a_file_that_replaced_the_source` |
| `Copied`: same device, inode, `len` and `mtime` | U `a_changed_copied_source_is_kept`; R `move_by_copying_removes_only_a_source_not_written_to_since` |
| A failed copy stays `Incomplete` | R `replace_cross_device_move_fallback_failing_keeps_both_files` |
| The stamp is taken before the link or target is read | R `move_keeps_a_source_replaced_between_stamp_and_link` |
| A link's stamp is from before it is committed (cases 1 and 3) | R `move_keeps_a_source_replaced_while_its_link_was_made` |
| A copy's stamp is from before reading | R `a_source_written_to_while_copied_does_not_match_its_commit` |
| A symlink commits only the target it was given | R `move_keeps_a_symlink_pointed_elsewhere_since_it_was_listed` |
| `d` is not `p` itself | R `replace_with_same_file_through_symlinked_directory_is_refused` |
| A skipped file is not removed | C `move_onto_existing_file_skip_keeps_both` |
| Nothing is removed unless saving succeeded | R `move_keeps_the_source_when_the_destination_is_not_saved` |
| A GIO fallback copy is saved before removing the source | R `move_saves_the_gio_copy_before_removing_the_source` (local files) |
| A lost answer during a recursive write keeps the affected source | R `lost_ack_*`; `app.rs` `lost_ack_of_a_pasted_move_keeps_the_source_and_asks_to_check` |
| A lost answer after a merge reuses a source path reports the completed move | `app.rs` `lost_ack_after_reusing_a_move_source_reports_partial_completion` |
| Case 4: a copy with other content is not committed | R `a_changed_destination_fails_verification_and_keeps_the_move_source`, `one_changed_destination_keeps_every_source_of_the_move`; `verify.rs` `only_identical_content_is_the_same` |
| Case 4: a copy changed since is not trusted | U `a_verified_source_needs_both_files_unchanged`; R `a_destination_changed_after_verification_keeps_the_move_source` |
| Case 4: a stopped comparison commits nothing | R `cancelling_while_verifying_keeps_the_source_and_discards_the_copy` |

The save tests inject failures and check that the source stays in place.
They establish ordering. Durability still depends on the storage assumptions.

## Outside this proof

- Permissions, owner, ACLs, extended attributes and times. Copies keep some of
  them on a best-effort basis, and the rule compares none beyond `mtime`.
- Items moved by one `rename` before the recursive move starts, and files a
  recursive move renames because the filesystem has no hard links (`Renamed`).
  The source entry is the destination then, so they never reach the rule.
- Drag and drop across devices keeps every source, as a choice of behaviour. The
  claim does not depend on it.
