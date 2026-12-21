CREATE TABLE uploads (
  id uuid PRIMARY KEY,
  token_hash bytea NOT NULL UNIQUE,
  record_id uuid NOT NULL,
  version_id uuid NOT NULL,
  existing boolean NOT NULL,
  project uuid REFERENCES records (id) ON DELETE CASCADE,
  path text,
  name text NOT NULL,
  mime text NOT NULL,
  attach_to uuid REFERENCES records (id) ON DELETE CASCADE,
  author jsonb NOT NULL,
  created_at timestamptz NOT NULL,
  expires_at timestamptz NOT NULL,
  started_at timestamptz,
  completed_at timestamptz
);

CREATE TABLE blob_deletions (
  key text PRIMARY KEY,
  queued_at timestamptz NOT NULL DEFAULT now(),
  attempts integer NOT NULL DEFAULT 0,
  last_error text
);
