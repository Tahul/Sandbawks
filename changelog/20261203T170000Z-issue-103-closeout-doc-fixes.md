# Close-out doc fixes for resume capacity (issue #103)

Date: 2026-12-03T17:00:00Z

Docs only; no behaviour change.

- Spec B4 and the milestone changelog claimed the pool "refills as soon as the
  condition clears". The pool controller watches only warm-pool-labelled
  Sandboxes and a claim removes the label, so refill resumes on the next
  periodic pass (`WARM_POOL_REQUEUE`, 10 s). The eviction's delete of a labelled
  member does wake the pool. The prompt requeue is tracked in issue #104.
- `reference/events.md` gains `ResumeUnschedulable`, `ReparkCleanupRetried` and
  `CapacityEviction` (Sandbox) and `RefillHeld` (SandboxWarmPool). `RestorePodLost`
  no longer says an unbound Pod is recreated: that case is re-parked.
- Spec A4/error handling and the milestone changelog now name
  `ReparkCleanupRetried`.
- Plan Task 7 records that `node_selector_must_be_a_subset_of_the_candidates`
  shipped as `selector_subset_rule` and
  `candidates_are_ordered_youngest_first_then_by_name_and_skip_unbound`.
