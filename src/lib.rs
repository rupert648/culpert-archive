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

        // GET /v1/profiles — list. Optional ?branch=...&limit=...
        (Method::Get, "/v1/profiles") => {
            if let Err(resp) = auth::require_auth(&req, &env) {
                return Ok(resp);
            }
            handle_list(&req, &env).await
        }

        // GET /v1/profiles/latest — latest for a given branch. ?branch=main
        (Method::Get, "/v1/profiles/latest") => {
            if let Err(resp) = auth::require_auth(&req, &env) {
                return Ok(resp);
            }
            handle_latest(&req, &env).await
        }

        // GET /v1/profiles/{sha}        → raw .pb.gz
        // GET /v1/profiles/{sha}/info   → JSON metadata only
        (Method::Get, p) if p.starts_with("/v1/profiles/") => {
            if let Err(resp) = auth::require_auth(&req, &env) {
                return Ok(resp);
            }
            let rest = &p["/v1/profiles/".len()..];
            if let Some(sha) = rest.strip_suffix("/info") {
                if store::is_valid_commit_sha(sha) {
                    return handle_info(&env, sha).await;
                }
            } else if store::is_valid_commit_sha(rest) {
                return handle_download(&env, rest).await;
            }
            Response::error("not_found", 404)
        }

        // POST /v1/profiles/{sha}[?branch=...] — upload.
        (Method::Post, p) if p.starts_with("/v1/profiles/") => {
            if let Err(resp) = auth::require_auth(&req, &env) {
                return Ok(resp);
            }
            let commit_sha = p.strip_prefix("/v1/profiles/").unwrap_or("").to_string();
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
    // worker::Headers uses interior mutability; the underlying JS
    // Headers object is what's actually being poked.
    let headers = Headers::new();
    headers.set("Content-Type", "application/octet-stream")?;
    // Recommended hint to clients that this is a binary blob, not a
    // page to render. Filename uses the commit SHA so `curl -O` lands
    // somewhere sensible.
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
