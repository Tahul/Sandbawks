# Filesystem resumes arm the resume clock (issue #83)

Date: 2026-12-03T13:47:21Z

Part of #81, Task 2 of the resume-unschedulable-capacity plan.

- `Action::CreatePod` run as a resume (`Paused` to `Resuming`) now stamps
  `status.resumeLastAttempt` and resets `resumeRestartCount`, as
  `CreateRestorePod` does. Before, filesystem resumes never armed the clock, so
  the readiness deadline could not fire.
- New helpers `resume_wait_anchor` and `resume_elapsed`: deadlines measure from
  `resumeLastAttempt`, falling back to `lastTransitionTime` for sandboxes that
  entered `Resuming` before the stamp existed, so stuck sandboxes recover after
  upgrade. A malformed stamp counts as absent.
- Fixed the wrong doc comment on `filesystem_resuming_trigger`.
- Tests: `resume_wait_anchor_prefers_last_attempt_then_transition_time`,
  `filesystem_resume_without_last_attempt_measures_from_transition_time`, and
  `filesystem_resume_stamps_resume_last_attempt_and_resets_count` (new
  `tests/resume_capacity.rs`).
