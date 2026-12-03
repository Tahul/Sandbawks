# Resumes that can't be scheduled re-park instead of hanging

Date: 2026-12-03T12:00:00Z

## Problem

A claimed sandbox could wait in `Resuming` forever when its resume Pod was
`Unschedulable`. Filesystem resumes never stamped `resumeLastAttempt`, so their
readiness deadline could not be measured, and they had no schedule deadline at
all. Snapshot resumes recreated an unschedulable Pod until the restart budget
ran out and then failed terminally, although the sandbox had only lacked
capacity. A warm-pool member could also take the slot a resuming claimed
sandbox needed.

## Change

- Filesystem resumes now stamp `resumeLastAttempt` and reset
  `resumeRestartCount` on `Paused → Resuming`. A `Resuming` sandbox without the
  stamp measures from `lastTransitionTime`, so sandboxes stuck before the
  upgrade recover on the first reconcile.
- One Unschedulable probe for both persistence modes:
  - Past `SANDBAWKS_RESUME_EVICTION_GRACE_SECS` (default 10 s), the controller
    sets `AwaitingCapacity=True`.
  - Past the schedule deadline it re-parks the sandbox. The new
    `(Resuming, ResumeUnschedulable) → (Paused, ReparkUnschedulable)` edge
    deletes the resume Pod, keeps PVCs and `snapshotRef`, sets
    `ResumeBlocked=True` and `resumeParkedAt`, and emits a Warning Event `ResumeUnschedulable`. A failed Pod delete is retried
    through a `(Paused, ResumeUnschedulable)` self-loop that emits a Warning
    Event `ReparkCleanupRetried` on each retry.
  - Snapshot resumes no longer recreate an unbound Pod.
- `desiredPhase=Running` doesn't resume a re-parked sandbox again until fresher
  client activity arrives (a `/connect`). Promotion to `Running` clears every
  capacity breadcrumb.
- For a claimed sandbox, the controller deletes one unclaimed same-pool,
  same-template member whose Pod is bound to a node (youngest first; unbound
  members are never chosen) and whose Pod's `nodeSelector` includes every entry
  of the resume Pod's. Both selectors are read from the actual Pods. An
  unreadable candidate Pod is skipped, and an unreadable resume Pod means no
  eviction this pass. The delete carries a `resourceVersion` precondition so a
  concurrent claim wins. While any pool member is terminating, no further
  eviction starts, so a resuming sandbox has one eviction in flight.
- Only an acknowledged delete counts. It increments the `capacity_eviction`
  recovery outcome and emits a Normal `CapacityEviction` Event, before the
  informational `capacityEvictedMember` patch. A 404, a 409 and a lost delete
  response are neither counted nor announced.
- `reconcile_pool` creates no members while a sandbox it owns is `Resuming`
  with `AwaitingCapacity=True` (Normal Event `RefillHeld`). The pool controller watches only Sandboxes
  labelled as warm-pool members and a claim removes that label, so a claimed
  sandbox's `AwaitingCapacity` clearing doesn't wake the pool: refill resumes
  on its next periodic pass (`WARM_POOL_REQUEUE`, 10 s). The eviction's own
  delete of a labelled member does wake it. A prompt requeue is issue #104.
- The envd proxy answers "no capacity to resume this sandbox; call connect again
  later" for a re-parked sandbox, without the silent park.
- New status fields `resumeParkedAt` and `capacityEvictedMember` (CRD
  regenerated). New Helm value `controller.restore.evictionGraceSeconds`
  (chart version 0.1.32). New
  recovery metric outcomes `resume_reparked` and `capacity_eviction`.
- Status merge patches now send an explicit `null` for `podStatus`,
  `resumeParkedAt` and `capacityEvictedMember`, so clearing them reaches the
  apiserver.

## Deviations from the design

- A failed re-park Pod delete doesn't roll back the phase. Status is patched
  before side effects (invariant #1), so a parked sandbox whose Pod survived
  re-drives the delete through a `(Paused, ResumeUnschedulable)` self-loop.
- "Bound to a node that satisfies the resume Pod's nodeSelector" is
  approximated without reading Nodes. The member must have an assigned node,
  and the resume Pod's `nodeSelector` must be a subset of the member Pod's
  (both read from the existing Pods, not re-derived from the template).
