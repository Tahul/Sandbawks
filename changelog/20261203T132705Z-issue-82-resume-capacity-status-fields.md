# Resume capacity 1/10: status fields and condition constants (issue #82)

Date: 2026-12-03T13:27:05Z

## Change

First task of the resume-unschedulable-capacity epic (#81), in
`sandbawks-types` only. No controller behaviour changes yet.

- `SandboxStatus.resumeParkedAt` (A4) and `SandboxStatus.capacityEvictedMember`
  (B3): optional strings, omitted when unset.
- Constants `RESUME_BLOCKED_CONDITION`, `AWAITING_CAPACITY_CONDITION` and
  `INSUFFICIENT_CAPACITY_REASON`, re-exported from the crate root.
- `SandboxStatus::condition_is_true(kind)`: true only for a condition of that
  type with status `"True"`. Conditions are cleared by flipping to `"False"`,
  never removed, so presence alone is not enough.
- CRD regenerated (`deploy/crds/sandboxes.sandbawks.dev.yaml`).

## Tests

Three tests in `crates/sandbawks-types/tests/sandbox.rs`: camelCase
serialization and omission, `condition_is_true` semantics, and the CRD schema
carrying both fields.
