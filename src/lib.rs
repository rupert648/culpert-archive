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
#[event(fetch)]
async fn fetch(mut req: Request, env: Env, _ctx: Context) -> Result<Response> {
    let method = req.method();
    let path = req.path();

    match (method, path.as_str()) {
        // Health — no auth.
        (Method::Get, "/v1/health") => health(),

        // Auth-flow smoke test (kept around as doc-by-example).
        (Method::Get, "/v1/auth/test") => {
            if let Err(resp) = auth::require_auth(&req, &env) {
                return Ok(resp);
            }
            auth_test()
        }

        // POST /v1/profiles/{commit_sha}[?branch=...] — upload.
        (Method::Post, p) if p.starts_with("/v1/profiles/") => {
            if let Err(resp) = auth::require_auth(&req, &env) {
                return Ok(resp);
            }
            let commit_sha = p
                .strip_prefix("/v1/profiles/")
                .unwrap_or("")
                .to_string();
            handle_upload(&mut req, &env, &commit_sha).await
        }

        _ => Response::error("not_found", 404),
    }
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

/// Handle `POST /v1/profiles/{commit_sha}`. The body is the raw `.pb.gz`
/// bytes; the worker never decodes them.
///
/// Status codes:
/// - 201 on successful upload (returns the stored metadata as JSON).
/// - 400 for an invalid commit SHA or empty body.
/// - 401 for missing/wrong bearer token.
/// - 413 for an oversized body.
/// - 500 for R2/D1 failures.
async fn handle_upload(req: &mut Request, env: &Env, commit_sha: &str) -> Result<Response> {
    // Optional `branch=<name>` query param. cloned out before we touch
    // `req.bytes()` (which consumes the request body).
    let branch: Option<String> = req
        .url()
        .ok()
        .and_then(|u| {
            u.query_pairs()
                .find(|(k, _)| k == "branch")
                .map(|(_, v)| v.into_owned())
        })
        .filter(|s| !s.is_empty());

    // `req.bytes()` consumes the whole body into memory. Workers cap
    // body size; we add our own check in `store::put_profile`.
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
