# E11 exit tests (registered before implementation; not to be changed afterwards)

Baseline at 0a934425: kore-api does not compile (axum-server 0.6 trait error).

Pass criterion: every test below passes, and all tests of the crates touched
(kore-api, kore-server, kore-net, kore-mcp, kore-dist-net) pass.

- `kore-server/tests/security.rs`: default bind is loopback; non-loopback and
  missing auth refuse to start; `--insecure-no-auth` is loopback-only; PG password
  check (right, wrong, wrong user, query before password); no password in logs;
  bad startup length rejected.
- `kore-api/tests/security.rs`: same bind/auth rules; LDAP gives "not implemented";
  every /api/v1 route needs a token; login needs the configured password; tokens
  signed with the old default secret are rejected; roles enforced; no CORS headers
  by default and no wildcard; no credential in logs.
- `kore-net` `worker_bind_default_is_loopback` (in `kore-net/tests/bind_default.rs`).
- Existing `kore-mcp` HTTP token tests stay green.
- Static check: no mock credential comparison remains in kore-api/src.

All sockets in tests are on 127.0.0.1 with an ephemeral port. Non-loopback
addresses are only passed to configurations that must refuse before binding, or
are parsed without binding.
