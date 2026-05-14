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
# Any non-empty string works locally; pick something memorable.
echo 'AUTH_TOKEN=local-dev-secret' > .dev.vars

# Run locally — uses .wrangler/state/ as simulated R2/D1, no deploy needed.
wrangler dev
```

Then:

```sh
# No auth required.
curl http://localhost:8787/v1/health
# → {"status":"ok","version":"0.0.1"}

# Requires the AUTH_TOKEN from .dev.vars.
curl -H "Authorization: Bearer local-dev-secret" \
     http://localhost:8787/v1/auth/test
# → {"message":"authenticated"}

# Without the header, or with a wrong token:
curl -i http://localhost:8787/v1/auth/test
# → HTTP/1.1 401 Unauthorized
# → {"error":"missing Authorization header"}
```

## Deploying

Full recipe (R2 bucket creation, D1 setup, secret, deploy) lands with the storage handlers. For now this repo only knows how to serve `/v1/health`.
