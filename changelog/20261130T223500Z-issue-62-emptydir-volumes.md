# Extra emptyDir volumes on SandboxTemplate (issue #62)

Date: 2026-11-30T22:35:00Z

## Problem

A template could add volumes only as PVCs. Docker on Kata needs
`/var/lib/docker` on a memory-backed `emptyDir`: Kata shares the rootfs and
disk-backed `emptyDir`s into the guest over virtio-fs, and overlayfs rejects a
virtio-fs upper layer (`failed to mount ... overlay ... invalid argument`).
Part of epic #65.

## Change

- `sandbawks-types`: `EmptyDirVolume` (`name`, `mountPath`, `emptyDir.medium`,
  `emptyDir.sizeLimit`) as `SandboxTemplateSpec.volumes` and the matching
  `SandboxSpec.volumes` override. `validate_volumes` checks names and mount paths.
  `ENVD_BIN_DIR`, `ENVD_BIN_VOLUME`, `VCT_MOUNT_PATH_ANNOTATION`,
  `vct_mount_path` and `is_dns1123_label` moved here from the controller so the
  gateway and controller share them.
- Controller: `resolve_pod_inputs` fills an empty Sandbox slot from the template
  and validates the result against the merged claims; `pod_spec_for` renders the
  volumes and mounts.
- API gateway: create returns 400 `invalid_volumes` for a bad template.
- CRDs regenerated; Sandbox and SandboxTemplate reference and the Kata how-to updated.

## Decisions

- `volumes` on both the template and the Sandbox; a Sandbox list (even empty)
  replaces the template's, like `containerSecurityContext`.
- `emptyDir` is optional and defaults to node disk; only `medium: Memory` exists.
- `sizeLimit` is optional, even for `Memory` (the pod memory limit still bounds it).
- Collisions: equal mount paths among volumes and claims are rejected; envd's
  `/sandbawks/bin` and `/var/tmp/envd/run` are rejected when equal, nested or an
  ancestor (so `/` too).
- The pod memory limit is not padded for a memory-backed volume; the template's
  `defaultResources.memory` is where to size it. Documented.
- A volume does not change the inferred persistence mode (only claims do).
- `volumes` is rejected when the effective persistence mode is `snapshot`
  (gateway 400 `invalid_volumes`, controller `resolve_pod_inputs`): the node's
  pause-time mount-set check (#237) fails on a writable gofer-backed bind such as an emptyDir.
