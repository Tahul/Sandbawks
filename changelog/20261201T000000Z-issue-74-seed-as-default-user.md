# Seed populate-from volumes as the default user (issue #74)

Date: 2026-12-01T00:00:00Z

## Problem

A template that runs envd as root (needed for Docker on Kata) and seeds a home
with `sandbawks.dev/populate-from` got a copy owned by root, because envd chowned
only to the pod's `runAsUser`/`fsGroup`. The template's `defaultUser` could not
write to its own home. Part of epic #65.

## Change

- envd `populate`: when envd is root, the entry names no non-root uid, and
  `SANDBAWKS_ENVD_DEFAULT_USER` is set, the copy (including symlinks and the
  `.sandbawks-populated` marker) is owned by that user's uid and primary gid from
  `/etc/passwd`. A missing account logs a warning and seeds as before.
- Docs: Kata how-to gains the root-envd explanation, seeded-home ownership, a
  complete Docker template and an (unrun, illustrative) SDK session; reference
  pages and the persistent-volumes how-to describe the ownership rules.

## Decisions

- Resolved in envd, not the controller: envd has the image's account database,
  the controller does not. No CRD or controller wire-format change.
- Precedence: non-root `runAsUser` > default user > pod ids as today. `runAsUser: 0`
  counts as no preference. Without `defaultUser` the SDK fallback `user` is not
  used, so existing templates are unchanged.
