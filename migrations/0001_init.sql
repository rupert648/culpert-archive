-- Initial schema for culpert-archive.
--
-- Apply locally (against the wrangler dev sim):
--   wrangler d1 execute culpert-archive --local --file=migrations/0001_init.sql
--
-- Apply to production (one-time, after `wrangler d1 create culpert-archive`):
--   wrangler d1 execute culpert-archive --remote --file=migrations/0001_init.sql

-- One row per uploaded profile, keyed by the commit SHA. Re-uploading
-- the same SHA replaces the row (and overwrites the R2 object). For a
-- given commit we keep at most one profile — matches typical CI usage.
CREATE TABLE IF NOT EXISTS profiles (
    commit_sha   TEXT PRIMARY KEY,
    branch       TEXT,
    uploaded_at  INTEGER NOT NULL,  -- unix epoch seconds
    size_bytes   INTEGER NOT NULL   -- size of the .pb.gz blob in R2
);

-- Supports the common "latest profile for branch X" query that CI runs
-- to fetch a baseline. The `branch` column is nullable; nulls sort last
-- so they don't pollute branch-filtered results.
CREATE INDEX IF NOT EXISTS idx_branch_time
    ON profiles(branch, uploaded_at DESC);
