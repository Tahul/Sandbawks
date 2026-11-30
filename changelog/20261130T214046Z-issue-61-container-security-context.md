# Container securityContext on SandboxTemplate, Kata only (issue #61)

Date: 2026-11-30T21:40:46Z

## Problem

A template could set only pod-level security context fields, so no template
could run a Docker daemon (needs `privileged`, or `SYS_ADMIN` and
`NET_ADMIN`). Part of epic #65.

## Change

- `sandbawks-types`: `ContainerSecurityContext` (`privileged`,
  `capabilities.add/drop`, `allowPrivilegeEscalation`) as
  `SandboxTemplateSpec.containerSecurityContext` and the matching
  `SandboxSpec.containerSecurityContext` override. `validate_for_runtime_class`
  rejects `privileged: true` and capability adds outside Docker's default set
  unless the class is Kata (`is_kata_runtime_class`).
- Controller: `resolve_pod_inputs` fills an empty Sandbox slot from the
  template and runs the check next to the persistence-mode check, so the error
  surfaces the same way. `pod_spec_for` sets the workload container's
  `securityContext`.
- API gateway: create rejects it with a 400 `unsupported_container_security_context`.
- CRDs regenerated; docs updated (Sandbox and SandboxTemplate reference, Kata
  how-to, including `privileged_without_host_devices = true`).

## Decisions

- Field name `containerSecurityContext`, to sit beside `securityContext`.
- Capability names compare case-insensitively with an optional `CAP_` prefix.
- `privileged: false`, `drop` and `allowPrivilegeEscalation` are never gated.
- An unset runtime class counts as non-Kata.
