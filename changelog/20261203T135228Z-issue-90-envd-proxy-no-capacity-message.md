# Resume capacity 9/10: envd proxy "no capacity" message (issue #90)

Date: 2026-12-03T13:52:28Z

## Change

When a `Paused` sandbox carries `ResumeBlocked=True` (the controller re-parked it
because no node had capacity for its resume Pod), the envd proxy's not-ready
reply now says "no capacity to resume this sandbox; call connect again later".
The status code and error code are unchanged.

- `CachedSandbox.resume_blocked` and `NotReady.resume_blocked` carry the condition
  (`envd_cache.rs`).
- `NotReady::can_serve_within_silent_window` returns `false` for a blocked,
  `Paused` sandbox: no resume runs until the caller connects again, so the
  gateway answers at once instead of parking silently.
- `not_ready_message` returns the notice only for a non-terminal, `Paused`
  sandbox; once `Resuming`, the generic restoring notice applies
  (`routes/envd_proxy.rs`).

## Tests

- `readiness_paused_resume_blocked_is_flagged_and_not_parked`
- `not_ready_message_resume_blocked_says_no_capacity`
- `not_ready_message_resume_blocked_only_applies_while_paused`

Each was run and seen to fail (compile error: no `resume_blocked` field) before
the implementation. No plan divergence.
