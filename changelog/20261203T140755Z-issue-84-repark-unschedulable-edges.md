# Resume capacity 3/10: ResumeUnschedulable trigger and re-park edges (issue #84)

Part of #81. Task 3 of `docs/superpowers/plans/2026-12-03-resume-unschedulable-capacity.md`.

- `Trigger::ResumeUnschedulable { message }` and `Action::ReparkUnschedulable`.
- State-machine edges `(Resuming, ResumeUnschedulable) -> (Paused, ReparkUnschedulable)`
  (both persistence modes) and the re-drive self-loop
  `(Paused, ResumeUnschedulable) -> (Paused, ReparkUnschedulable)`.
- Dispatch arm deletes the resume Pod and clears its identity fields; PVCs and
  `snapshotRef` are kept. A missing Pod is a no-op, so the re-drive is idempotent.
- `RecoveryOutcome::ResumeReparked` (`resume_reparked`) is counted once, on the
  `Resuming -> Paused` edge only.
- Events: `ResumeUnschedulable` on the first re-park, `ReparkCleanupRetried` on re-drive.
- Nothing emits the trigger yet; the probe lands in Task 4 (#85).
- Review follow-up: the `resume_reparked` count moved before the fallible Pod delete so a failed first delete no longer loses it; direct fake-backed dispatch tests added (table over Resuming/Paused x delete ok/err, absent Pod, fail-then-retry counted once); plan corrected.
