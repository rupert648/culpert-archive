# culpert-archive

Cloudflare Worker that stores [`culpert`](https://github.com/rupert648/culpert) heap-allocation profiles in R2, indexed by commit SHA in D1. The CLI (`culpert diff`) runs locally in CI — this worker is just dumb byte storage for the artefacts.

## What it's for

A typical CI flow with culpert ends up wanting to compare two profiles: "the profile I just took on this PR's branch" vs "the latest profile on main". You need somewhere to put the main-branch profile so subsequent CI runs can fetch it. That's all this is.

- CI uploads the just-captured profile under the commit SHA after each build.
- Subsequent CI runs pull the latest profile for the base branch as a baseline.
- `culpert diff baseline.pb.gz current.pb.gz` runs locally (in the CI step), gates the build, and posts a markdown summary to the PR.

The worker **never parses uploaded pprof bytes**. Everything that matters about a profile (sample rate, embedded metadata, span attribution) is read client-side via `culpert info` / `culpert report` / `culpert diff`. R2 holds the bytes, D1 holds (`commit_sha`, `branch`, `uploaded_at`, `size_bytes`) — enough to answer "give me the latest for branch X" without scanning R2.

## HTTP surface

| Method | Path | Auth | Notes |
|---|---|---|---|
| `GET`  | `/v1/health` | none | liveness check |
| `GET`  | `/v1/auth/test` | required | bearer-token smoke test |
| `POST` | `/v1/profiles/{sha}?branch=<name>` | required | upload `.pb.gz` (body: raw bytes) |
| `GET`  | `/v1/profiles/{sha}` | required | download the raw `.pb.gz` |
| `GET`  | `/v1/profiles/{sha}/info` | required | metadata only — D1 row as JSON |
| `GET`  | `/v1/profiles/latest?branch=<name>` | required | most recent profile on a branch (raw bytes) |
| `GET`  | `/v1/profiles?branch=<name>&limit=<n>` | required | list, newest first; default limit 20, max 100 |

All non-health endpoints require `Authorization: Bearer <AUTH_TOKEN>`. SHAs must be lowercase hex, length 1–64 (so they can't escape the R2 key namespace via `/` or `..`).

### Limits

- Body size: 50 MB (rejected with 413 above that — well under any plan's body limit).
- List endpoint capped at `limit=100`. No pagination cursor in v0.1.
- One profile per commit SHA: re-uploading the same SHA overwrites both the R2 object and the D1 row.

## Local development

```sh
# One-time
rustup target add wasm32-unknown-unknown
cargo install worker-build

# wrangler is a Node/TypeScript CLI, not a Rust crate. `cargo install wrangler`
# would pull the abandoned Rust-based wrangler 1.x — don't.
npm install -g wrangler          # or use: npx wrangler@latest <cmd>

# Local copy of the wrangler config — gitignored so your future
# database_id doesn't end up in the repo. For local dev the placeholder
# id in the template is fine; wrangler --local ignores the id and only
# uses the database_name.
cp wrangler.toml.example wrangler.toml

# Local auth token for `wrangler dev`. `.dev.vars` is gitignored.
echo 'AUTH_TOKEN=local-dev-secret' > .dev.vars

# Apply the schema to the local D1 sim (idempotent — safe to re-run).
wrangler d1 execute culpert-archive --local --file=migrations/0001_init.sql

# Run locally. Uses .wrangler/state/ as simulated R2/D1 — no CF account
# needed for the local flow.
wrangler dev
```

Smoke test:

```sh
# No auth required.
curl http://localhost:8787/v1/health
# → {"status":"ok","version":"0.0.1"}

# Auth-flow check.
curl -H "Authorization: Bearer local-dev-secret" \
     http://localhost:8787/v1/auth/test
# → {"message":"authenticated"}

# Upload an existing pprof (e.g. one captured by culpert's example-macros).
SHA=$(echo -n "demo" | shasum -a 256 | cut -d' ' -f1)   # any hex string works
curl -i -X POST \
  -H "Authorization: Bearer local-dev-secret" \
  -H "Content-Type: application/octet-stream" \
  --data-binary @/tmp/example-macros.pb.gz \
  "http://localhost:8787/v1/profiles/$SHA?branch=main"
# → HTTP/1.1 201 Created
# → {"commit_sha":"...","branch":"main","uploaded_at":...,"size_bytes":...}

# Round-trip — download it back, bytes should be identical.
curl -s -H "Authorization: Bearer local-dev-secret" \
     -o /tmp/roundtrip.pb.gz \
     "http://localhost:8787/v1/profiles/$SHA"
shasum /tmp/example-macros.pb.gz /tmp/roundtrip.pb.gz   # same hash

# Latest on main (the CI baseline-fetch shape).
curl -s -H "Authorization: Bearer local-dev-secret" \
     -o /tmp/latest.pb.gz \
     "http://localhost:8787/v1/profiles/latest?branch=main"

# List with metadata.
curl -s -H "Authorization: Bearer local-dev-secret" \
     "http://localhost:8787/v1/profiles?branch=main&limit=10" | jq
```

## Deploying to Cloudflare

```sh
# 0. Make a real wrangler.toml from the template (gitignored — your
#    database_id stays out of the repo).
cp wrangler.toml.example wrangler.toml

# 1. Auth + resources (one-time per account).
wrangler login
wrangler r2 bucket create culpert-profiles
wrangler d1 create culpert-archive
# → paste the printed `database_id` into your local wrangler.toml.

# 2. Apply schema to the remote DB.
wrangler d1 execute culpert-archive --remote --file=migrations/0001_init.sql

# 3. Set the production auth token. The token below goes to clients
#    (CI, anything that pushes/pulls). Don't lose it.
TOKEN=$(openssl rand -hex 32)
echo "$TOKEN" | wrangler secret put AUTH_TOKEN
echo "client token (save this somewhere): $TOKEN"

# 4. Deploy.
wrangler deploy
# → printed URL is your $CULPERT_ARCHIVE for the CI snippet below.
```

Post-deploy smoke:

```sh
WORKER=https://culpert-archive.<your-subdomain>.workers.dev
TOKEN=<the token you saved>

curl -s "$WORKER/v1/health"
curl -s -H "Authorization: Bearer $TOKEN" "$WORKER/v1/auth/test"
```

If `auth/test` returns `{"message":"authenticated"}`, you're good.

## Protecting with Cloudflare Access (optional, recommended for internal-only)

For internal-only deployments, put **Cloudflare Access** in front of the worker on top of the existing bearer-token check. Two layers of auth: Access at the edge (identity-provider login for humans, service tokens for CI), then the worker's bearer-token check runs after Access passes.

The Cloudflare Worker code doesn't change — Access enforces at the edge before forwarding requests. The CLI side picks up two extra headers when configured.

### Dashboard setup

1. Decide between two hostname patterns:

   - **Disable `workers_dev` + use a custom domain** (recommended for production internal tools). Edit `wrangler.toml` to add `workers_dev = false` and bind a `routes` entry to the custom domain you want (e.g. `culpert-archive.internal.example.com`). Redeploy.
   - **Keep `workers_dev = true`** and apply Access to the `<worker>.<account>.workers.dev` URL directly. Quicker; fine for non-production.

2. Zero Trust → **Access controls → Applications → Create new application → Self-hosted and private**. Set the public hostname to the worker URL (or your custom domain).

3. Add **Policy 1** for human access (skip if CI-only):
   - Action: `Allow`
   - Rule: `Emails ending in @example.com` (or whatever identity provider rule fits)

4. Add **Policy 2** for CI:
   - Action: `Service Auth`
   - Rule: `Service Token` = (the token created in the next step)

5. Zero Trust → **Service credentials → Service Tokens → Create**. Name it something like `culpert-archive-ci`. Copy the **Client ID** and **Client Secret** — the secret is shown once.

### Client-side configuration

Install `culpert-cli` with the optional Access feature:

```sh
cargo install --locked --features cloudflare-access culpert-cli
```

The `cloudflare-access` feature adds `--cf-access-client-id` and `--cf-access-client-secret` flags to `upload` and `pull`, with `CF_ACCESS_CLIENT_ID` / `CF_ACCESS_CLIENT_SECRET` env-var fallbacks. Default builds don't carry these flags (so non-Access deployments stay unchanged).

In CI workflows for an Access-protected archive:

```yaml
- name: Install culpert CLI (with Cloudflare Access support)
  run: cargo install --locked --features cloudflare-access culpert-cli

- name: culpert-diff
  uses: rupert648/culpert/.github/actions/culpert-diff@v0.1.1
  with:
    archive-url:          ${{ vars.CULPERT_ARCHIVE }}
    archive-token:        ${{ secrets.CULPERT_TOKEN }}
    profile:              /tmp/my-profile.pb.gz
    # Forwarded as CF_ACCESS_CLIENT_ID / CF_ACCESS_CLIENT_SECRET env
    # vars to every culpert-cli call.
    access-client-id:     ${{ secrets.CF_ACCESS_CLIENT_ID }}
    access-client-secret: ${{ secrets.CF_ACCESS_CLIENT_SECRET }}
```

For raw `curl`:

```sh
curl -X POST \
  -H "Authorization: Bearer $CULPERT_TOKEN" \
  -H "CF-Access-Client-Id: $CF_ACCESS_CLIENT_ID" \
  -H "CF-Access-Client-Secret: $CF_ACCESS_CLIENT_SECRET" \
  --data-binary @/tmp/profile.pb.gz \
  "$CULPERT_ARCHIVE/v1/profiles/$GITHUB_SHA?branch=$GITHUB_REF_NAME"
```

### How the headers flow

```
client                 Cloudflare edge                 worker
──────                 ───────────────                 ──────
sends:                 validates CF-Access-*,          sees:
  Authorization        strips them, injects              Authorization
  CF-Access-Client-Id  Cf-Access-Jwt-Assertion           Cf-Access-Jwt-Assertion
  CF-Access-Client-S.  in the forwarded request.         (NOT the Client-Id/Secret)
                                                       runs existing bearer check
                                                       on Authorization
```

The worker never sees the Access service-token secret — Cloudflare strips it at the edge. The worker could verify the injected JWT for defence in depth; not done in v0.1.x (the bearer-token check inside the worker is the after-Access gate, and the edge has already enforced Access policy).

## CI integration

The recommended path uses the [published `culpert-cli`](https://crates.io/crates/culpert-cli) plus the [`culpert-diff` composite action](https://github.com/rupert648/culpert/tree/main/.github/actions/culpert-diff) shipped from the main culpert repo. That action wraps upload + pull baseline + diff + sticky PR comment in a single `uses:` block.

Setup:

1. **Repo variable** `CULPERT_ARCHIVE` = your worker URL (e.g. `https://culpert-archive.<your-subdomain>.workers.dev`).
2. **Repo secret** `CULPERT_TOKEN` = the `AUTH_TOKEN` you set via `wrangler secret put`.
3. Add the workflow steps below.

```yaml
- name: Install culpert CLI
  run: cargo install --locked culpert-cli

- name: Capture profile
  run: |
    # Whatever produces your .pb.gz — bench harness, instrumented
    # binary that snapshots with `culpert::snapshot`, etc. The action
    # is content-agnostic; it just needs a path.
    cargo run --release -p my-bench > /tmp/profile.pb.gz

- name: culpert-diff (upload + pull baseline + diff + sticky comment)
  uses: rupert648/culpert/.github/actions/culpert-diff@v0.1.1
  with:
    archive-url:   ${{ vars.CULPERT_ARCHIVE }}
    archive-token: ${{ secrets.CULPERT_TOKEN }}
    profile:       /tmp/profile.pb.gz
    # Warn-only first; flip to "true" once main has a stable baseline.
    fail-on-regression: "false"
```

On `pull_request` events, the diff posts as a sticky comment on the PR (edited in place across pushes). On `push` events it lands in the workflow run's Summary tab. See the action's [`action.yml`](https://github.com/rupert648/culpert/blob/main/.github/actions/culpert-diff/action.yml) for all the inputs (baseline-branch, thresholds, sticky-comment toggle, override branch / commit-sha, etc.).

### Or roll your own with `curl`

If you'd rather not pull in the CLI (e.g. non-Rust service, or want full control of the workflow shape), the same flow with raw `curl` and `culpert` invocations is also fine — the worker's HTTP surface is straightforward:

```yaml
- name: Upload
  run: |
    curl --fail-with-body -X POST \
      -H "Authorization: Bearer $CULPERT_TOKEN" \
      --data-binary @/tmp/profile.pb.gz \
      "$CULPERT_ARCHIVE/v1/profiles/${GITHUB_SHA}?branch=${GITHUB_HEAD_REF:-$GITHUB_REF_NAME}"
  env:
    CULPERT_ARCHIVE: ${{ vars.CULPERT_ARCHIVE }}
    CULPERT_TOKEN:   ${{ secrets.CULPERT_TOKEN }}

- name: Pull latest main as baseline
  run: |
    curl --fail-with-body -o /tmp/baseline.pb.gz \
      -H "Authorization: Bearer $CULPERT_TOKEN" \
      "$CULPERT_ARCHIVE/v1/profiles/latest?branch=main"
  env:
    CULPERT_ARCHIVE: ${{ vars.CULPERT_ARCHIVE }}
    CULPERT_TOKEN:   ${{ secrets.CULPERT_TOKEN }}

- name: Diff
  run: |
    culpert diff /tmp/baseline.pb.gz /tmp/profile.pb.gz \
      --format markdown >> "$GITHUB_STEP_SUMMARY"
    culpert diff /tmp/baseline.pb.gz /tmp/profile.pb.gz \
      --threshold-bytes 1048576 --threshold-pct 10  # exit 1 = regression
```

The diff itself runs in the CI runner, not in the worker. The worker stays a dumb store — no pprof parsing, no symbol resolution, no threshold math. That keeps the wasm bundle tiny and the security surface flat (no decompression / proto decode on hostile input).

## Architecture

```
                      Bearer token                  R2 key:
                          │                         profiles/{sha}.pb.gz
                          ▼                         ┌───────────────┐
  ┌──────────────┐   ┌─────────┐   put_profile ───▶│  R2 bucket    │
  │ CI / curl /  │──▶│ Worker  │                   │  PROFILES     │
  │ culpert CLI  │   │ (this)  │   index row ────┐ └───────────────┘
  └──────────────┘   └─────────┘                 │
                          ▲                      ▼
                          │             ┌───────────────────┐
                          └──────────── │  D1 database DB   │
                                        │  profiles table   │
                                        └───────────────────┘
```

R2 stores opaque bytes — content type, sample count, embedded metadata are all unknown to the worker. D1 holds the small searchable index (commit_sha PK, branch, uploaded_at, size_bytes) so "latest on branch X" is one indexed query instead of a bucket scan.

### Why dumb storage (no server-side pprof parsing)

The cost of having the worker parse uploaded pprof files would be:

- **Attack surface.** Every parse path is a potential CPU / memory / panic exploit. A malformed pprof or gzip bomb could trip Workers' tight CPU and memory budgets (10 ms CPU on free tier, 128 MB heap). Auth doesn't help — a single legitimate user uploading a corrupt file would crash the worker for everyone.
- **wasm bundle bloat.** `prost` + `flate2` together are a meaningful chunk against the 1 MB compressed bundle cap on the free tier.
- **Protocol coupling.** Every change to the pprof comment format would force a co-ordinated client+server update.

The trade-off is that D1 doesn't have searchable fields beyond commit/branch/timestamp/size. If you want "all profiles where embedded `service=foo`", you fetch and parse client-side. v0.1 doesn't expect that to be needed.

## Repo layout

```
culpert-archive/
├── Cargo.toml                # cdylib + worker 0.8 + serde + subtle
├── wrangler.toml.example     # template — `cp` to wrangler.toml (gitignored)
├── rust-toolchain.toml       # pin 1.95
├── migrations/
│   └── 0001_init.sql         # D1 schema
├── src/
│   ├── lib.rs                # #[event] fetch entry; Router dispatch
│   ├── auth.rs               # bearer-token check (constant-time)
│   └── store.rs              # R2 + D1 wrappers
└── .dev.vars                 # local AUTH_TOKEN, gitignored
```

## License

Dual-licensed under MIT or Apache-2.0, matching `culpert`.
