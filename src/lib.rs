//! culpert-archive — a Cloudflare Worker that stores culpert pprof
//! profiles in R2, indexed by commit SHA in D1.
//!
//! Dumb byte storage: the worker never parses uploaded pprof bytes. The
//! uploader (`curl` from CI, or `culpert upload`) supplies the commit
//! SHA in the path and an optional branch as a query param; everything
//! else lives inside the file and is the CLI's problem to decode.
//!
//! See the README for the deployment recipe and the HTTP surface.

mod auth;
mod store;

use worker::*;

/// Single Worker entry point. `worker-build` wires this into the JS
/// shim Workers invokes; the `#[event]` macro generates the FFI
/// plumbing.
///
/// The router is built fresh on each request — cheap (it's just a few
/// `matchit::Router::insert` calls into a small radix tree) and saves
/// us from sharing the router across the wasm boundary.
#[event(fetch)]
async fn fetch(req: Request, env: Env, _ctx: Context) -> Result<Response> {
    Router::new()
        // No auth: liveness check.
        .get("/v1/health", |_, _| health())
        // Auth-flow smoke test (kept as doc-by-example).
        .get_async("/v1/auth/test", |req, ctx| async move {
            if let Err(resp) = auth::require_auth(&req, &ctx.env) {
                return Ok(resp);
            }
            auth_test()
        })
        // List, newest first. Optional ?branch and ?limit.
        .get_async("/v1/profiles", |req, ctx| async move {
            if let Err(resp) = auth::require_auth(&req, &ctx.env) {
                return Ok(resp);
            }
            handle_list(&req, &ctx.env).await
        })
        // Most recent profile for a branch. Requires ?branch=<name>.
        // Pattern is matched BEFORE the generic :sha route — matchit
        // prefers literal segments over params, so order in this builder
        // doesn't matter, but listing literals first is clearer to read.
        .get_async("/v1/profiles/latest", |req, ctx| async move {
            if let Err(resp) = auth::require_auth(&req, &ctx.env) {
                return Ok(resp);
            }
            handle_latest(&req, &ctx.env).await
        })
        // Metadata only — D1 row as JSON, no R2 read.
        .get_async("/v1/profiles/:sha/info", |req, ctx| async move {
            if let Err(resp) = auth::require_auth(&req, &ctx.env) {
                return Ok(resp);
            }
            let Some(sha) = ctx.param("sha").cloned() else {
                return Response::error("missing :sha path parameter", 400);
            };
            handle_info(&ctx.env, &sha).await
        })
        // Download the raw `.pb.gz` bytes.
        .get_async("/v1/profiles/:sha", |req, ctx| async move {
            if let Err(resp) = auth::require_auth(&req, &ctx.env) {
                return Ok(resp);
            }
            let Some(sha) = ctx.param("sha").cloned() else {
                return Response::error("missing :sha path parameter", 400);
            };
            handle_download(&ctx.env, &sha).await
        })
        // Upload a profile under the given SHA. Body is raw `.pb.gz`.
        .post_async("/v1/profiles/:sha", |mut req, ctx| async move {
            if let Err(resp) = auth::require_auth(&req, &ctx.env) {
                return Ok(resp);
            }
            let Some(sha) = ctx.param("sha").cloned() else {
                return Response::error("missing :sha path parameter", 400);
            };
            handle_upload(&mut req, &ctx.env, &sha).await
        })
        .run(req, env)
        .await
}

fn health() -> Result<Response> {
    let body = serde_json::json!({
        "status": "ok",
        "version": env!("CARGO_PKG_VERSION"),
    });
    Response::from_json(&body)
}

fn auth_test() -> Result<Response> {
    let body = serde_json::json!({ "message": "authenticated" });
    Response::from_json(&body)
}

// ----- upload --------------------------------------------------------

/// Handle `POST /v1/profiles/{commit_sha}`. The body is the raw `.pb.gz`
/// bytes; the worker never decodes them.
async fn handle_upload(req: &mut Request, env: &Env, commit_sha: &str) -> Result<Response> {
    let branch = first_query_param(req, "branch");

    let bytes = match req.bytes().await {
        Ok(b) => b,
        Err(e) => return Response::error(format!("read body: {e}"), 400),
    };

    match store::put_profile(env, commit_sha, branch.as_deref(), &bytes).await {
        Ok(info) => {
            let body = serde_json::to_value(&info).map_err(|e| Error::from(e.to_string()))?;
            Ok(Response::from_json(&body)?.with_status(201))
        }
        Err(resp) => Ok(resp),
    }
}

// ----- download / info / latest / list -------------------------------

/// `GET /v1/profiles/{sha}` — raw `.pb.gz` bytes.
async fn handle_download(env: &Env, commit_sha: &str) -> Result<Response> {
    let bytes = match store::get_profile(env, commit_sha).await {
        Ok(Some(b)) => b,
        Ok(None) => return Response::error("not_found", 404),
        Err(resp) => return Ok(resp),
    };

    let resp = Response::from_bytes(bytes)?;
    // worker::Headers uses interior mutability — the underlying JS
    // Headers object is what's actually being poked.
    let headers = Headers::new();
    headers.set("Content-Type", "application/octet-stream")?;
    // Hint to clients that this is a binary blob, not a page to render.
    // Filename uses the commit SHA so `curl -O` lands somewhere sensible.
    headers.set(
        "Content-Disposition",
        &format!("attachment; filename=\"{commit_sha}.pb.gz\""),
    )?;
    Ok(resp.with_headers(headers))
}

/// `GET /v1/profiles/{sha}/info` — D1 row as JSON. No R2 access.
async fn handle_info(env: &Env, commit_sha: &str) -> Result<Response> {
    match store::get_info(env, commit_sha).await {
        Ok(Some(info)) => Response::from_json(&info),
        Ok(None) => Response::error("not_found", 404),
        Err(resp) => Ok(resp),
    }
}

/// `GET /v1/profiles/latest?branch=...` — most recent profile for a
/// branch. Requires `?branch`; without it returns 400 (the unqualified
/// "latest" across all branches isn't a useful query — use
/// `/v1/profiles` instead).
async fn handle_latest(req: &Request, env: &Env) -> Result<Response> {
    let Some(branch) = first_query_param(req, "branch") else {
        return Response::error("missing required ?branch query parameter", 400);
    };

    let info = match store::latest_for_branch(env, &branch).await {
        Ok(Some(info)) => info,
        Ok(None) => return Response::error("not_found", 404),
        Err(resp) => return Ok(resp),
    };

    handle_download(env, &info.commit_sha).await
}

/// `GET /v1/profiles?branch=...&limit=...` — list, newest first.
async fn handle_list(req: &Request, env: &Env) -> Result<Response> {
    let branch = first_query_param(req, "branch");
    let limit = first_query_param(req, "limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(20);

    let rows = match store::list_profiles(env, branch.as_deref(), limit).await {
        Ok(rows) => rows,
        Err(resp) => return Ok(resp),
    };

    let body = serde_json::json!({ "profiles": rows });
    Response::from_json(&body)
}

// ----- helpers -------------------------------------------------------

/// Extract the first occurrence of `name` from the request's query
/// string. `None` if absent or empty. Cheap-and-cheerful — we don't
/// need order preservation, comma-separation, etc.
fn first_query_param(req: &Request, name: &str) -> Option<String> {
    req.url()
        .ok()
        .and_then(|u| {
            u.query_pairs()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.into_owned())
        })
        .filter(|s| !s.is_empty())
}
