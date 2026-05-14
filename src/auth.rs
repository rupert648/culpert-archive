//! Bearer-token authentication.
//!
//! Single shared token, stored as a Worker secret. Set in production via:
//!
//! ```sh
//! openssl rand -hex 32 | wrangler secret put AUTH_TOKEN
//! ```
//!
//! For local `wrangler dev`, drop the value in a `.dev.vars` file at the
//! repo root (gitignored):
//!
//! ```text
//! AUTH_TOKEN=local-dev-secret
//! ```
//!
//! Constant-time comparison via `subtle` guards against timing attacks.
//! The realistic attack surface here is small (single shared token, low
//! request rate, no scoping per route), but the cost is negligible and
//! it's the right default.

use subtle::ConstantTimeEq;
use worker::*;

/// Verify the request carries a valid `Authorization: Bearer <token>`
/// header matching the configured `AUTH_TOKEN` secret.
///
/// Returns `Ok(())` on success and `Err(Response)` on any failure —
/// callers handle that by returning the response directly (mapping the
/// error back into the handler's `Result<Response>` return type).
///
/// Distinguishes three error cases for the response body so that
/// debugging is easier; an attacker can already tell the difference
/// between "auth missing" and "auth wrong" from a black-box test, so
/// surfacing the reason doesn't leak anything.
pub fn require_auth(req: &Request, env: &Env) -> std::result::Result<(), Response> {
    let expected = match env.secret("AUTH_TOKEN") {
        Ok(s) => s.to_string(),
        Err(_) => return Err(error_response(500, "AUTH_TOKEN secret not configured")),
    };

    let raw = match req.headers().get("Authorization") {
        Ok(Some(v)) => v,
        Ok(None) => return Err(error_response(401, "missing Authorization header")),
        Err(_) => return Err(error_response(401, "missing Authorization header")),
    };

    let Some(token) = raw.strip_prefix("Bearer ") else {
        return Err(error_response(
            401,
            "Authorization header must be `Bearer <token>`",
        ));
    };

    // `ct_eq` returns a `subtle::Choice` regardless of length match —
    // converting via `.into()` to bool gives the constant-time result.
    let matches: bool = token.as_bytes().ct_eq(expected.as_bytes()).into();
    if matches {
        Ok(())
    } else {
        Err(error_response(401, "invalid token"))
    }
}

fn error_response(status: u16, message: &str) -> Response {
    let body = serde_json::json!({ "error": message });
    match Response::from_json(&body) {
        Ok(r) => r.with_status(status),
        Err(_) => {
            // `from_json` only fails on serde error (won't happen for a
            // static-shape map). Static-text fallback so the client at
            // least sees something.
            Response::error(message.to_string(), status).unwrap_or_else(|_| {
                Response::empty().expect("Response::empty cannot fail in worker 0.8")
            })
        }
    }
}
