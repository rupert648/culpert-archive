//! culpert-archive — a Cloudflare Worker that stores culpert pprof
//! profiles in R2, indexed by commit SHA in D1.
//!
//! Dumb byte storage: the worker never parses uploaded pprof bytes. The
//! uploader (`curl` from CI, or `culpert upload`) supplies the commit
//! SHA in the path and an optional branch as a query param; everything
//! else lives inside the file and is the CLI's problem to decode.
//!
//! See the README for the deployment recipe and the HTTP surface.

use worker::*;

/// Single Worker entry point. `worker-build` wires this into the JS
/// shim Workers invokes; the `#[event]` macro generates the FFI
/// plumbing.
#[event(fetch)]
async fn main(req: Request, _env: Env, _ctx: Context) -> Result<Response> {
    // For now: route on the URL path. We'll switch to a `Router` once
    // there's more than one real endpoint.
    match req.path().as_str() {
        "/v1/health" => health(),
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
