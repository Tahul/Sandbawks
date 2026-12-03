# Withhold resume after a capacity re-park; clear capacity state on promotion

Issue #86 (Task 5 of the resume-unschedulable-capacity plan, part of #81).

- `derive_trigger` no longer emits `ResumeRequested` for a `Paused` sandbox whose
  `status.resumeParkedAt` is at or after its activity baseline
  (`resume_parked_since_last_activity`). The controller never writes `spec`, so a
  re-parked sandbox keeps `desiredPhase=Running`; without this gate it would
  loop through doomed resumes. `/connect` stamps fresh activity first, so the
  next real connect gets exactly one new attempt.
- `Action::ResumeToRunning` now calls `clear_resume_capacity_state`: it flips
  `ResumeBlocked` and `AwaitingCapacity` to `False` (when true) and clears
  `resumeParkedAt` and `capacityEvictedMember`. Because the clearing lives on the
  `(Resuming, PodReady)` action, it also covers a Pod that goes straight to Ready
  and never passes through `filesystem_resuming_trigger`, in both persistence
  modes. This closes the gap raised on #97.
- Tests: unit tests for the gate (park after, equal to, before activity; never
  parked; malformed stamp; no baseline) and for the clearing helper; integration
  tests for the re-park then fresh-activity cycle and for promotion in
  filesystem and snapshot modes.
