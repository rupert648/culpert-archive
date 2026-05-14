//! Thin wrappers around the R2 and D1 bindings.
//!
//! All HTTP-shaped errors (`Err(Response)`) are constructed here so
//! handlers can `?`-bubble them up without each one re-inventing the
//! 4xx / 5xx response shape.
//!
//! The worker never parses uploaded bytes — see the project README for
//! the rationale. R2 stores the file as opaque bytes under
//! `profiles/{commit_sha}.pb.gz`; D1 stores the searchable metadata
//! (commit_sha, branch, uploaded_at, size_bytes).

use serde::{Deserialize, Serialize};
use wasm_bindgen::JsValue;
use worker::*;

/// Hard cap on the upload body. Workers themselves enforce a body-size
/// limit (100 MB on paid, 10 MB on free at time of writing), but we
/// reject earlier so badly-configured CI runs get a clean 413 instead
/// of a generic Workers error.
const MAX_UPLOAD_BYTES: usize = 50 * 1024 * 1024;

/// R2 key prefix. Keeping a folder-style namespace makes future
/// additions (e.g. `metadata/`, `diffs/`) easier to coexist in one
/// bucket without conflicts.
const R2_PREFIX: &str = "profiles/";

/// One row's worth of profile metadata. Returned by every read /
/// write path; serialised into JSON for the `info` / `list` /
/// upload-success responses, and deserialised directly from D1 via
/// `D1PreparedStatement::first` / `.all().results()`.
///
/// Field names match the SQLite column names (see
/// `migrations/0001_init.sql`), so the serde-wasm-bindgen mapping is
/// direct.
#[derive(Debug, Serialize, Deserialize)]
pub struct ProfileInfo {
    pub commit_sha: String,
    pub branch: Option<String>,
    pub uploaded_at: i64,
    pub size_bytes: i64,
}

/// Upload a profile: write to R2, upsert the D1 row.
///
/// `INSERT OR REPLACE`: re-uploading the same commit overwrites both
/// the R2 object and the D1 row. Avoids dual-write inconsistency if a
/// CI job retries.
pub async fn put_profile(
    env: &Env,
    commit_sha: &str,
    branch: Option<&str>,
    bytes: &[u8],
) -> std::result::Result<ProfileInfo, Response> {
    if bytes.is_empty() {
        return Err(error(400, "empty body"));
    }
    if bytes.len() > MAX_UPLOAD_BYTES {
        return Err(error(
            413,
            &format!(
                "payload too large: {} bytes (max {})",
                bytes.len(),
                MAX_UPLOAD_BYTES
            ),
        ));
    }
    if !is_valid_commit_sha(commit_sha) {
        return Err(error(
            400,
            "commit_sha must be a non-empty hex string up to 64 chars",
        ));
    }

    let bucket = env
        .bucket("PROFILES")
        .map_err(|e| error(500, &format!("R2 binding missing: {e}")))?;
    let db = env
        .d1("DB")
        .map_err(|e| error(500, &format!("D1 binding missing: {e}")))?;

    // R2 first. If R2 succeeds but D1 fails the object is orphaned; not
    // ideal but acceptable for v0.1 (next upload of the same SHA cleans
    // it up). D1-first would risk an index row pointing at a missing
    // blob, which surfaces as a 404 on download — worse user-visible
    // behaviour.
    let key = r2_key(commit_sha);
    bucket
        .put(&key, bytes.to_vec())
        .execute()
        .await
        .map_err(|e| error(500, &format!("R2 put failed: {e}")))?;

    let now_secs = (Date::now().as_millis() / 1000) as f64;
    let size = bytes.len() as f64;

    // D1's prepared-statement bind takes `&[JsValue]`. We convert each
    // value here; integers via f64 (safe up to 2^53, our timestamps and
    // file sizes are nowhere near that).
    let branch_value = match branch {
        Some(s) if !s.is_empty() => JsValue::from_str(s),
        _ => JsValue::NULL,
    };

    db.prepare(
        "INSERT OR REPLACE INTO profiles
         (commit_sha, branch, uploaded_at, size_bytes)
         VALUES (?, ?, ?, ?)",
    )
    .bind(&[
        JsValue::from_str(commit_sha),
        branch_value,
        JsValue::from_f64(now_secs),
        JsValue::from_f64(size),
    ])
    .map_err(|e| error(500, &format!("D1 bind failed: {e}")))?
    .run()
    .await
    .map_err(|e| error(500, &format!("D1 run failed: {e}")))?;

    Ok(ProfileInfo {
        commit_sha: commit_sha.to_string(),
        branch: branch.filter(|s| !s.is_empty()).map(String::from),
        uploaded_at: now_secs as i64,
        size_bytes: size as i64,
    })
}

/// Fetch the raw bytes of a previously-uploaded profile.
///
/// Returns `Ok(None)` when the key isn't in R2 (translates to 404 at
/// the handler layer). `Err(Response)` only fires on R2 connectivity
/// failures — already 5xx-shaped.
pub async fn get_profile(
    env: &Env,
    commit_sha: &str,
) -> std::result::Result<Option<Vec<u8>>, Response> {
    if !is_valid_commit_sha(commit_sha) {
        return Err(error(400, "invalid commit_sha"));
    }
    let bucket = env
        .bucket("PROFILES")
        .map_err(|e| error(500, &format!("R2 binding missing: {e}")))?;

    let object = bucket
        .get(r2_key(commit_sha))
        .execute()
        .await
        .map_err(|e| error(500, &format!("R2 get failed: {e}")))?;

    let Some(object) = object else {
        return Ok(None);
    };

    let body = object
        .body()
        .ok_or_else(|| error(500, "R2 object had no body"))?;
    let bytes = body
        .bytes()
        .await
        .map_err(|e| error(500, &format!("R2 body read failed: {e}")))?;
    Ok(Some(bytes))
}

/// D1-only lookup: return the indexed metadata for a single profile.
/// No R2 access. Returns `Ok(None)` if the SHA isn't in the index.
pub async fn get_info(
    env: &Env,
    commit_sha: &str,
) -> std::result::Result<Option<ProfileInfo>, Response> {
    if !is_valid_commit_sha(commit_sha) {
        return Err(error(400, "invalid commit_sha"));
    }
    let db = env
        .d1("DB")
        .map_err(|e| error(500, &format!("D1 binding missing: {e}")))?;

    let info: Option<ProfileInfo> = db
        .prepare(
            "SELECT commit_sha, branch, uploaded_at, size_bytes
             FROM profiles
             WHERE commit_sha = ?",
        )
        .bind(&[JsValue::from_str(commit_sha)])
        .map_err(|e| error(500, &format!("D1 bind failed: {e}")))?
        .first(None)
        .await
        .map_err(|e| error(500, &format!("D1 query failed: {e}")))?;

    Ok(info)
}

/// Most recent profile for the given branch. CI's main use case:
/// fetch the baseline for the branch being merged into before running
/// `culpert diff`.
///
/// `Some(_)` if at least one row matches, `None` if not. R2 access
/// doesn't happen here — handlers chain this with `get_profile` for
/// the bytes.
pub async fn latest_for_branch(
    env: &Env,
    branch: &str,
) -> std::result::Result<Option<ProfileInfo>, Response> {
    let db = env
        .d1("DB")
        .map_err(|e| error(500, &format!("D1 binding missing: {e}")))?;

    let info: Option<ProfileInfo> = db
        .prepare(
            "SELECT commit_sha, branch, uploaded_at, size_bytes
             FROM profiles
             WHERE branch = ?
             ORDER BY uploaded_at DESC
             LIMIT 1",
        )
        .bind(&[JsValue::from_str(branch)])
        .map_err(|e| error(500, &format!("D1 bind failed: {e}")))?
        .first(None)
        .await
        .map_err(|e| error(500, &format!("D1 query failed: {e}")))?;

    Ok(info)
}

/// Caps the list endpoint to a sensible page size. v0.1 has no
/// pagination cursor — callers paginate by re-querying with a tighter
/// `before` time filter, which we don't expose yet either. If anyone
/// asks, v0.1.1 adds `?before=<timestamp>&limit=<n>`.
pub const MAX_LIST_LIMIT: usize = 100;

/// List profiles newest-first. Optionally filter to a single branch.
pub async fn list_profiles(
    env: &Env,
    branch: Option<&str>,
    limit: usize,
) -> std::result::Result<Vec<ProfileInfo>, Response> {
    let limit = limit.clamp(1, MAX_LIST_LIMIT) as f64;

    let db = env
        .d1("DB")
        .map_err(|e| error(500, &format!("D1 binding missing: {e}")))?;

    // SQLite's `WHERE (?1 IS NULL OR branch = ?1)` neatly handles the
    // "no filter" case in one prepared statement.
    let stmt = db
        .prepare(
            "SELECT commit_sha, branch, uploaded_at, size_bytes
             FROM profiles
             WHERE (?1 IS NULL OR branch = ?1)
             ORDER BY uploaded_at DESC
             LIMIT ?2",
        )
        .bind(&[
            match branch {
                Some(s) if !s.is_empty() => JsValue::from_str(s),
                _ => JsValue::NULL,
            },
            JsValue::from_f64(limit),
        ])
        .map_err(|e| error(500, &format!("D1 bind failed: {e}")))?;

    let result = stmt
        .all()
        .await
        .map_err(|e| error(500, &format!("D1 query failed: {e}")))?;

    let rows: Vec<ProfileInfo> = result
        .results()
        .map_err(|e| error(500, &format!("D1 result decode failed: {e}")))?;
    Ok(rows)
}

/// A commit SHA is one of git's hash flavours; both SHA-1 (40 chars)
/// and SHA-256 (64 chars) are lowercase hex. We accept any length up
/// to 64 to leave room for future hash variants, but require strict hex
/// so an attacker can't use slashes / dots / nulls to escape the R2 key
/// namespace.
pub fn is_valid_commit_sha(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.chars().all(|c| c.is_ascii_hexdigit())
}

fn r2_key(commit_sha: &str) -> String {
    format!("{R2_PREFIX}{commit_sha}.pb.gz")
}

/// Build an `Err(Response)` with a JSON `{"error": "..."}` body and
/// the given status code. Mirrors `auth::error_response`; deduplicating
/// these into one shared `error` helper is a v0.1.1 polish item.
fn error(status: u16, message: &str) -> Response {
    let body = serde_json::json!({ "error": message });
    match Response::from_json(&body) {
        Ok(r) => r.with_status(status),
        Err(_) => Response::error(message.to_string(), status)
            .unwrap_or_else(|_| Response::empty().expect("Response::empty cannot fail")),
    }
}
