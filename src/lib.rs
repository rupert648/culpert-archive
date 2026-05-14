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

use worker::*;

/// Single Worker entry point. `worker-build` wires this into the JS
/// shim Workers invokes; the `#[event]` macro generates the FFI
/// plumbing.
#[event(fetch)]
async fn fetch(req: Request, env: Env, _ctx: Context) -> Result<Response> {
    // For now: route on the URL path. We'll switch to a `Router` once
    // there's more than one real authenticated handler.
    match req.path().as_str() {
        // Health check — no auth, so monitoring / uptime checkers can hit
        // it without sharing the token.
        "/v1/health" => health(),

        // Stub auth-test endpoint. Exists so the deployer can confirm
        // the bearer-token flow works end-to-end before any real storage
        // handlers land:
        //
        //   curl -H "Authorization: Bearer $TOKEN" \
        //        https://your-worker.dev/v1/auth/test
        //
        // Removes itself once the real handlers are in (or stays as a
        // doc-by-example — TBD).
        "/v1/auth/test" => {
            if let Err(resp) = auth::require_auth(&req, &env) {
                return Ok(resp);
            }
            auth_test()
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
    let body = serde_json::json!({
        "message": "authenticated",
    });
    Response::from_json(&body)
}
