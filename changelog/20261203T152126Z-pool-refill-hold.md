# Warm-pool refill hold while an owned resume awaits capacity (issue #89)

Part of #81, resume capacity task 8 (design B4).

- `reconcile_pool` now lists the sandboxes the pool controls by owner
  reference (claimed ones included, since claims strip the pool label) when a
  pass would mint members, and creates none while `refill_held` is true.
- `refill_held` is true only for an owned sandbox that is in phase
  `Resuming`, has no deletion timestamp, and has `AwaitingCapacity=True`.
  A stale condition on a `Failed`, `Paused`, `Running` or deleting sandbox
  never holds refills.
- A held pass records a Normal `RefillHeld` event.
- New `WarmPoolStore::list_owned`, implemented for the kube and fake stores.
- Tests: `refill_held_*`, `refill_not_held_by_a_stale_condition_outside_resuming`,
  `is_controlled_by_*`, and three reconcile-level tests in `warm_pool.rs`.
- No plan divergence.
