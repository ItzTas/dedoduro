CREATE TABLE archive_files (
  path text PRIMARY KEY,
  subject text NOT NULL,
  content_hash bytea NOT NULL,
  blob text NOT NULL,
  pushed_at timestamptz NOT NULL
);

CREATE TABLE archive_state (
  singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
  watched_since timestamptz NOT NULL,
  succeeded_at timestamptz,
  last_commit text,
  failed_at timestamptz,
  last_error text,
  skipped_attachments bigint NOT NULL DEFAULT 0,
  unknown_files bigint NOT NULL DEFAULT 0
);
