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

## HTTP surface (v0.1)

| Method | Path | Auth | Notes |
|---|---|---|---|
| `GET`  | `/v1/health` | none | liveness check |
| `GET`  | `/v1/auth/test` | required | bearer-token smoke test |
| `POST` | `/v1/profiles/{sha}?branch=...` | required | upload a `.pb.gz` profile |
| `GET`  | `/v1/profiles/{sha}` | required | download the raw `.pb.gz` |
| `GET`  | `/v1/profiles/{sha}/info` | required | metadata only — D1 row as JSON |
| `GET`  | `/v1/profiles/latest?branch=main` | required | most recent profile on a branch |
| `GET`  | `/v1/profiles?branch=main&limit=20` | required | list, newest first |

### CI-flow recipe

```sh
# In CI: upload the just-captured profile under this commit
curl --fail-with-body -X POST \
  -H "Authorization: Bearer $CULPERT_TOKEN" \
  --data-binary @/tmp/profile.pb.gz \
  "$CULPERT_ARCHIVE/v1/profiles/$GITHUB_SHA?branch=$GITHUB_HEAD_REF"

# Pull the latest main as a baseline
curl --fail-with-body -o /tmp/baseline.pb.gz \
  -H "Authorization: Bearer $CULPERT_TOKEN" \
  "$CULPERT_ARCHIVE/v1/profiles/latest?branch=main"

# Diff (the CLI does the math; the worker is just storage)
culpert diff /tmp/baseline.pb.gz /tmp/profile.pb.gz \
  --format markdown >> "$GITHUB_STEP_SUMMARY"
culpert diff /tmp/baseline.pb.gz /tmp/profile.pb.gz \
  --threshold-bytes 1048576 --threshold-pct 10
# ↑ exit 1 => fail the build on regression
```

## Deploying

Full recipe (R2 bucket creation, D1 setup, secret, deploy) lands with the storage handlers. For now this repo only knows how to serve `/v1/health`.
