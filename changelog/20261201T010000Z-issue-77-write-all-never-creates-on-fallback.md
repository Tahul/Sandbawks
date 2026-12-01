# envd write_all: the overwrite fallback never creates a file (issue #77)

Date: 2026-12-01T01:00:00Z

## Problem

`write_all` created a file with an exclusive create and chowned it to the
requested user. On `AlreadyExists` it fell back to an open with `create(true)`.
If the file was unlinked between the two opens, the fallback created a new file
as envd (root) and never chowned it, leaving the user a root-owned file it could
not rewrite. Part of epic #65, found on milestone PR #76.

## Change

- envd `filesystem`: new `open_for_write` helper takes the two open operations
  as closures. The fallback opens without `create`; on `NotFound` it goes back to
  the exclusive create, so whoever creates the file owns it. Retries are bounded
  (8 rounds), then an error is returned. Only a file this call created is chowned.
- Unit tests drive the helper with fake opens (no root, no timing): fresh create,
  overwrite of an existing file, unlink between opens, the retry bound, and
  non-retried errors, plus one real-file test that an overwrite keeps the inode
  and owner.

## Audit of other create-on-behalf-of-user paths

- `make_dir`: creates each missing component with `create_dir` (exclusive) and
  ignores `AlreadyExists`; no create-capable fallback. No change.
- `move`: `rename` only; creates nothing new. No change.
- HTTP `/files` in sandbawks-api: forwards to envd `WriteAll` / `MakeDir`, opens no
  files itself. No change.
