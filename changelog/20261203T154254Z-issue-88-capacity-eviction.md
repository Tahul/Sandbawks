# Same-pool capacity eviction (issue #88, resume capacity 7/10)

Date: 2026-12-03T15:42:54Z

`seek_capacity` now frees capacity for a claimed sandbox whose resume Pod is
`Unschedulable` past the eviction grace.

- New `capacity_eviction.rs`: pure selection. Candidates are unclaimed,
  non-deleting members of the same warm pool and `templateRef`, whose Pod is
  bound (`status.assignedNode`) and whose `nodeSelector` is a superset of the
  resuming sandbox's. Youngest wins, then smallest name. Unbound members are
  never chosen.
- `reconcile::seek_capacity`: sets `AwaitingCapacity=True` before any delete,
  does nothing without a pool owner, waits while any pool member has a
  `deletionTimestamp` (one eviction in flight, judged from apiserver state so
  it survives crashes, failed bookkeeping patches and lost delete responses),
  deletes the chosen member with its listed `resourceVersion` (409 means a
  claim won; skip), then records `capacityEvictedMember`, emits a
  `CapacityEviction` event and counts `capacity_eviction`.
- `FakeSandboxStore::arm_list_pool_members_failure` for the list-failure test.

The epic-level entry is owned by Task 10.
