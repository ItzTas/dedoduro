CREATE TABLE tokens (
  id uuid PRIMARY KEY,
  label text NOT NULL,
  hash bytea NOT NULL UNIQUE,
  client text,
  created_at timestamptz NOT NULL,
  last_used_at timestamptz,
  revoked_at timestamptz
);

CREATE TABLE passkeys (
  id uuid PRIMARY KEY,
  label text NOT NULL,
  credential jsonb NOT NULL,
  created_at timestamptz NOT NULL,
  last_used_at timestamptz
);

CREATE TABLE passkey_codes (
  id uuid PRIMARY KEY,
  hash bytea NOT NULL,
  expires_at timestamptz NOT NULL,
  used_at timestamptz
);

CREATE TABLE pending_actions (
  id uuid PRIMARY KEY,
  action jsonb NOT NULL,
  summary text NOT NULL,
  requested_by uuid REFERENCES tokens (id),
  created_at timestamptz NOT NULL,
  expires_at timestamptz NOT NULL,
  decided_at timestamptz,
  outcome text
);

CREATE UNIQUE INDEX tokens_active_label ON tokens (label) WHERE revoked_at IS NULL;
