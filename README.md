# culpert-archive

Cloudflare Worker that stores [`culpert`](https://github.com/rupert648/culpert) heap-allocation profiles in R2, indexed by commit SHA in D1.

> **Status:** v0.1 in progress. Only `/v1/health` is wired up so far.

## What it's for

A dumb storage layer for culpert pprof artefacts:

- CI uploads a profile after each build, keyed by the commit SHA.
- Subsequent CI runs pull the latest profile for the base branch as a baseline.
- `culpert diff baseline.pb.gz current.pb.gz` runs locally (in CI) to gate on regressions.

The worker never parses the pprof bytes — it just holds onto them. Everything that matters about the file (sample rate, embedded metadata, span attribution) is read client-side via `culpert info` / `culpert report`.

## Local development

```sh
# One-time
rustup target add wasm32-unknown-unknown
cargo install worker-build

# wrangler is a Node/TypeScript CLI, not a Rust crate. `cargo install
# wrangler` would pull the abandoned Rust-based wrangler 1.x — don't.
npm install -g wrangler          # or: npx wrangler@latest <cmd>

# Local auth token for `wrangler dev`. `.dev.vars` is gitignored.
echo 'AUTH_TOKEN=local-dev-secret' > .dev.vars

# Apply the schema to the *local* D1 sim (idempotent — re-running is safe).
wrangler d1 execute culpert-archive --local --file=migrations/0001_init.sql

# Run locally. Uses .wrangler/state/ as simulated R2/D1 — no Cloudflare
# account needed for the local flow.
wrangler dev
```

Then:

```sh
# No auth required.
curl http://localhost:8787/v1/health
# → {"status":"ok","version":"0.0.1"}

# Auth-flow smoke test.
curl -H "Authorization: Bearer local-dev-secret" \
     http://localhost:8787/v1/auth/test
# → {"message":"authenticated"}

# Upload a profile keyed by commit SHA (raw .pb.gz body).
#   --data-binary preserves the bytes; -H sets the content-type so
#   workers doesn't try to parse the body as form data.
SHA=$(echo -n "demo" | shasum -a 256 | cut -d' ' -f1)   # any hex string
curl -i -X POST \
  -H "Authorization: Bearer local-dev-secret" \
  -H "Content-Type: application/octet-stream" \
  --data-binary @/tmp/example-macros.pb.gz \
  "http://localhost:8787/v1/profiles/$SHA?branch=main"
# → HTTP/1.1 201 Created
# → {"commit_sha":"...","branch":"main","uploaded_at":...,"size_bytes":...}
```

## Deploying to Cloudflare

```sh
# 1. Auth + resources
wrangler login
wrangler r2 bucket create culpert-profiles
wrangler d1 create culpert-archive
# → copy the printed database_id into wrangler.toml's [[d1_databases]] block

# 2. Apply schema to the remote DB
wrangler d1 execute culpert-archive --remote --file=migrations/0001_init.sql

# 3. Set the production auth token
openssl rand -hex 32 | tee /tmp/culpert-token
cat /tmp/culpert-token | wrangler secret put AUTH_TOKEN
# Save /tmp/culpert-token securely — clients need it. Then `rm /tmp/culpert-token`.

# 4. Deploy
wrangler deploy
```

## HTTP surface (v0.1, in progress)

| Method | Path | Auth | Notes |
|---|---|---|---|
| `GET`  | `/v1/health` | none | liveness check |
| `GET`  | `/v1/auth/test` | required | bearer-token smoke test |
| `POST` | `/v1/profiles/{commit_sha}?branch=...` | required | upload a `.pb.gz` profile |

Coming next: `GET /v1/profiles/{commit_sha}`, `GET /v1/profiles/{commit_sha}/info`, `GET /v1/profiles/latest?branch=...`, `GET /v1/profiles` (list).

## Deploying

Full recipe (R2 bucket creation, D1 setup, secret, deploy) lands with the storage handlers. For now this repo only knows how to serve `/v1/health`.
