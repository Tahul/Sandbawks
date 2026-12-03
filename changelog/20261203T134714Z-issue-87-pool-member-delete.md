# Issue #87: pool-member listing, guarded foreground delete, claims skip deleting members

Resume capacity 6/10 (Part of #81, plan Task 6).

- `StoreError::Conflict` for a failed `resourceVersion` delete precondition.
- `SandboxStore::list_pool_members` (label `sandbawks.dev/warm-pool=<pool>`) and
  `SandboxStore::delete_if_unchanged` (precondition delete with foreground
  propagation, so the Sandbox outlives its Pod and "gone" implies "capacity
  released"; 404 is success, 409 is `Conflict`).
- `status_merge_patch` extracted from `KubeSandboxStore::patch_status`; it now
  also sends explicit nulls for `podStatus`, `resumeParkedAt` and
  `capacityEvictedMember`, so a merge patch can clear them.
- `FakeSandboxStore` models foreground deletion (`deletionTimestamp`, new
  `resourceVersion`, `finish_deletion`) and can inject a conflict, a lost delete
  response and a failed status patch.
- `claim_for` skips candidates with a `deletionTimestamp`, so a member being
  evicted is never handed out.

Plan divergences: none.
