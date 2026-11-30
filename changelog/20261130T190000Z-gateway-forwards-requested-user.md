# The gateway forwards the SDK's requested user to envd (issue #67)

Since #63 envd runs work as the user a request names, but the gateway builds
its own envd requests and dropped the name, so every request through Sandbawks
ran as the default user whatever the SDK asked for.

## What changed

- `envd_client.rs`: the pool's clients take an optional user
  (`filesystem_as`, `process_as`, `process_streaming_as`). The interceptor
  adds it as `authorization: Basic base64("<user>:")`, exactly what
  `envd::user::basic_auth_username` parses. The old constructors send no user.
- `routes/envd_proxy.rs`: every proxied Connect-RPC handler reads the user
  from the incoming Basic `Authorization` header. `GET` and `POST /files` read
  the `username` query parameter first and fall back to that header.
- Docs: removed the "gateway doesn't forward the user" caution from
  `reference/e2b-api.md`, "Running as a user", and described the forwarding.

## Decisions

- The Basic header is only a name. Authentication stays on `X-Access-Token` or
  a `/files` signature; nothing in the gateway's auth path reads
  `Authorization`. The password half is never forwarded.
- On `/files` the query parameter wins over the header (it is the part a
  signed URL covers). An empty value counts as no user.
- A `/files` request authorised only by a URL signature takes the signed
  `username` alone; the unsigned `Authorization` header is ignored, so a
  URL holder cannot pick a different user (review of #69). The header fallback
  applies only when `X-Access-Token` authenticated the request.
- Forwarding exposed a gap in #63: an unmodified SDK always sends the user
  `user`, and a root envd treated it as a named user, so an image without a
  `user` account failed every exec and file call with `invalid username:
  'user'` (kind-smoke, PR #69). `user::decide` now treats the configured
  default user (`SANDBAWKS_ENVD_DEFAULT_USER`, else `user`) the same whether
  named or not: if the image lacks it, envd runs the work as itself, as the
  non-root branch already did. Any other named user the image lacks is still
  `invalid_argument`.
- No user means no metadata, so envd applies its own default.
- Not forwarded: `GET /health` (its `Process.List` probe runs as nobody) and
  the API-key `/files/{sandbox_id}/...` routes and token `/files/upload` and
  `/files/download` routes, which have no SDK user to forward.

## Testing

`tests/envd_proxy_user.rs` boots a real envd in process with a recording
interceptor and asserts what it receives for a process start, a unary
filesystem call, a file write, a file read where the query and header disagree,
and a signed `/files` URL, each with and without a user. It also checks that
`Authorization` (Basic with the token as password, or Bearer) does not
authenticate.
