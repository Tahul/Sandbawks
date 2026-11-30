# envd runs work as the requested user when it is root (issue #63)

Docker-in-sandbox (epic #65) needs envd to run as root, which would make every
agent command and every file it writes root-owned. envd now honours the user
the E2B SDK asks for.

## What changed

- New `crates/envd/src/user.rs`: parses `/etc/passwd` and `/etc/group` (plain
  files, no NSS), reads the requested user from the Basic `authorization`
  gRPC metadata, and decides who a request runs as (`decide`, pure and unit
  tested).
- `process.rs`: pipe and PTY children get `setgroups`/`setgid`/`setuid` in
  `pre_exec`, `HOME`/`USER`/`LOGNAME` (before the request's own envs, so they
  can override), and the user's home as default cwd. The PTY slave is chowned
  to the user.
- `filesystem.rs`: `WriteAll` chowns a file it creates, `MakeDir` chowns the
  directories it creates. An overwrite keeps the file's owner.
- Docs: `reference/e2b-api.md`, "Running as a user".

## Decisions

- Default user: `SANDBAWKS_ENVD_DEFAULT_USER`, else `user`. A defaulted user
  missing from the image means "run as envd's own uid"; a user the request
  named that is missing is an error.
- Non-root envd accepts no user, its own user, or the default user name (an
  unmodified SDK sends `user`, so refusing it would break existing sandboxes);
  any other user is `permission_denied`.
- `Move` is a rename and creates nothing, so ownership is unchanged.
- File reads and writes still use envd's own privileges; only ownership is
  set. Permission checks as the user are not enforced (the sandbox is the
  boundary).

## Not in this change

The gateway does not yet forward the SDK's `Authorization` header (or the
`/files` `username` query parameter) to envd as `authorization` metadata, so
until it does every request takes the default-user path. That lives in
`sandbawks-api`, outside this issue's scope. The `defaultUser` template field
is #64.

## Testing

Unit tests cover parsing, group resolution, the decision table and Basic-auth
decoding. Integration tests cover the non-root refusal and acceptance paths.
The root-only tests (chown, `pre_exec` switch) skip when not root.
