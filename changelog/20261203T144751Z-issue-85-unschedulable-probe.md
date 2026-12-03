# Resume capacity 4/10: shared Unschedulable probe, re-park stamping and re-drive (issue #85)

Part of #81. Task 4 of `docs/superpowers/plans/2026-12-03-resume-unschedulable-capacity.md`.

- One probe, `unbound_resume_trigger`, serves both persistence modes for a
  `Resuming` sandbox whose Pod is not bound to a node. Past
  `SANDBAWKS_RESUME_EVICTION_GRACE_SECS` (default 10s) and reported
  `Unschedulable` it sets `AwaitingCapacity=True`; past the schedule deadline it
  emits `ResumeUnschedulable`. A bound Pod flips `AwaitingCapacity` to `False`.
- Snapshot mode no longer recreates an unbound restore Pod (the recreate could
  not fit either); filesystem mode gains a schedule deadline it never had.
- `ResumeBlocked` and `resumeParkedAt` are stamped before the phase patch, only
  on the `Resuming -> Paused` edge, so they survive a failed Pod delete.
- `derive_trigger` re-drives a failed re-park delete (`repark_redrive_trigger`)
  ahead of any desired-phase arm, so a fresh `/connect` cannot start a resume
  while the old Pod survives. The `ResumeReparked` metric stays in the dispatch
  arm (issue #84); nothing here counts it again.
- `FakeRuntimeAdapter` gains `with_pod_status_summary`, `with_delete_pod_error`
  and `deleted_pods`.
- Tests: `restore_pod_pending_past_deadline_is_bounded_to_failed` becomes a
  re-park test, and `restore_config` now drives the terminal-Pod recovery.
