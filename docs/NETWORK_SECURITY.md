# Network listeners and authentication

## kore-server (PostgreSQL wire protocol)

Listens on `127.0.0.1:5433`. It does not start without an authentication choice.

| Setting | Meaning |
|---|---|
| `KORE_SERVER_PASSWORD` | Password every client must send |
| `KORE_SERVER_USER` | Optional; if set, the user name must match too |
| `--bind <ip:port>` / `KORE_SERVER_ADDR` | Listen address. Non-loopback requires a password |
| `--insecure-no-auth` | No password; loopback only |

```bash
KORE_SERVER_PASSWORD="$(openssl rand -hex 24)" kore-server
PGPASSWORD=... psql "host=127.0.0.1 port=5433 user=me sslmode=disable"
```

The password exchange is PostgreSQL cleartext-password and there is **no TLS**.
For non-loopback use, tunnel the connection (SSH, VPN or a TLS proxy).

## kore-api (REST)

Listens on `127.0.0.1:8080`. Configure at least one credential.

| Setting | Meaning |
|---|---|
| `KORE_API_TOKEN` | Static bearer token, admin role (16 bytes or more) |
| `KORE_API_PASSWORD` + `KORE_JWT_SECRET` | `POST /auth/login` returns a 24 h JWT (8 / 32 bytes or more) |
| `KORE_API_USER` | Login user name, default `admin` |
| `--bind <ip>` / `KORE_BIND`, `KORE_PORT` | Listen address. Non-loopback requires a credential |
| `KORE_CORS_ORIGINS` | Comma-separated exact origins; none by default, `*` rejected |
| `--insecure-no-auth` | No authentication; loopback only |

Every `/api/v1/*` route needs `Authorization: Bearer <token>`. `/health`,
`/openapi.json` and `/auth/*` are public. LDAP is not implemented. There is no TLS.

## Other listeners

| Binary | Default bind | Authentication |
|---|---|---|
| `kore-coord` | `127.0.0.1:7878` (`KORE_COORD_BIND` or first argument) | none |
| `kore-worker` task port | `127.0.0.1` (`KORE_WORKER_BIND`) | none |
| `kore-worker-node` | `127.0.0.1:9001` (`--bind <ip>`, `--port`) | none |
| `kore-mcp --http` | `127.0.0.1` | `KORE_MCP_TOKEN`, required off loopback |

Cluster protocols have no usable authentication and no TLS. Bind them to another
address only on a trusted, firewalled network. `KORE_AUTH_REQUIRED=1` makes the
coordinator check tokens, but the binary cannot issue any, so it then rejects
every client and worker.

## Helm chart

The chart in `deploy/helm/kore` needs the coordinator and workers to listen on
the pod network, without authentication. It refuses to render unless you set
`allowUnauthenticatedCluster=true`. It creates NetworkPolicies that admit only
this release's pods, and clients labelled `kore-client: "true"`, to the cluster
ports. NetworkPolicies do nothing if the cluster's network plugin does not
enforce them.

## Open

- `kore-coord` authentication.
- TLS for `kore-server`, `kore-api` and the cluster.
- Authentication for the `kore-cluster` and `kore-node` listeners.

## Breaking changes

kore-server
- Default address is `127.0.0.1:5433` (was `0.0.0.0:5433`).
- Will not start without `KORE_SERVER_PASSWORD` or `--insecure-no-auth`.
- `KORE_SERVER_ADDR` must be `ip:port` or `localhost:port`; other host names are rejected.
- Unknown command-line arguments are an error.
- Library: `KoreServer::serve` returns `io::Result<()>` and refuses unless
  `with_password` or `allow_no_auth` was called.

kore-api
- Default address is `127.0.0.1` (was `0.0.0.0`).
- Will not start without credentials or `--insecure-no-auth`.
- The built-in default JWT secret is gone.
- `/auth/login` checks the password; the `user` and `viewer` names no longer log in.
- The LDAP mock accounts are gone; `/auth/ldap-login` returns 501 and
  `KORE_LDAP_URL` stops start-up.
- `/api/v1/*` requires a bearer token.
- Permissive CORS is gone.
- `/health` no longer lists security features or a layer count.

Cluster
- `kore-worker` task port defaults to `127.0.0.1` (was `0.0.0.0`). Multi-host or
  container clusters must set `KORE_WORKER_BIND` as well as `KORE_WORKER_ADVERTISE`.
- The Helm chart needs `allowUnauthenticatedCluster=true`.
- `kore-worker-node` defaults to `127.0.0.1` (was `0.0.0.0`); pass `--bind`.
