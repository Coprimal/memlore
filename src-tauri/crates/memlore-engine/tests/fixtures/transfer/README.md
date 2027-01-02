# Files an older build wrote

**Never regenerate these files.** They stand for what an older build wrote and a
user may have kept. When a test on them fails, the code is what changed.

The tests are in `src-tauri/src/test_support/transfer_commands.rs`. Two ignored
tests there wrote the files once, on 2026-12-30, on top of commit `12b1f47b`
plus the changes of mobile plan M7, Phase 1. They fail when the file exists.
The archive's manifest says 2026-12-31, because its date is in UTC.

| File | Written by | With |
| --- | --- | --- |
| `golden-v2.memlore.zip` | `generate_golden_archive` | `export_data`, scope all, app version 0.3.0 |
| `recovery-sheet-v1.pdf` | `generate_golden_recovery_sheet` | `render_recovery_sheet` |

## golden-v2.memlore.zip

An export (`schema_version` 2) of the made-up vault of `fill_golden_vault`: five
entries, two journals, two tags and four attachments. Nothing in it comes from a
real journal. The locked entry is in `entries.jsonl`; the trashed and the
invisible one are only in `full_snapshot.json`, which copies whole tables.

The paths in the snapshot's media rows start with `/tmp/memlore-golden-vault/`,
a folder that existed only for the export.

The snapshot has these settings, all `true`, and no other:

- `ai_audit_log_device_name`
- `ai_audit_log_v2_composite_pk`
- `ai_reviews_period_pk`
- `ai_v11_provider_split_migrated`
- `ai_v12_credential_registry_migrated`
- `emotions_v2_3_state_migrated`
- `keyring_v2_check_constraints_applied_v2`
- `sync_v2_media_and_journal_repushed`
- `sync_v3_journals_first_push`
- `voice_memos_v2_attachments_only_migrated`

One test compares a fresh export of that vault with this file, apart from the
five fields that exports after v0.3.0 add to each attachment. The vault's
documents and texts are built with today's Markdown import and text extraction,
so a change there (or in how `yrs` encodes a document) fails that test too,
though the archive format did not change: look at the fixture builder first.

One test restores the snapshot with "Replace all" into a vault that syncs: the
entries arrive, and the vault keeps its own device id and is disconnected.

## recovery-sheet-v1.pdf

The sheet of a public BIP39 test vector: "abandon" 23 times, then "art". It is
nobody's phrase. The PDF's Info dictionary holds the title "Memlore recovery
sheet" and the date 1970-01-01; its author, creator and producer are empty.
