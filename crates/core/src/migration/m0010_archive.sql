CREATE TABLE archive_files (
  path text PRIMARY KEY,
  content_hash bytea NOT NULL,
  pushed_at timestamptz NOT NULL
);

CREATE TABLE archive_state (
  "only" boolean PRIMARY KEY DEFAULT true CHECK ("only"),
  watched_since timestamptz NOT NULL,
  succeeded_at timestamptz,
  last_commit text,
  failed_at timestamptz,
  last_error text
);
