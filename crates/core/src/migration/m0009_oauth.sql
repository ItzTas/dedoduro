CREATE TYPE oauth_token_kind AS ENUM ('access', 'refresh');

CREATE TABLE oauth_clients (
  id text PRIMARY KEY,
  name text NOT NULL,
  redirect_uris jsonb NOT NULL,
  metadata_document boolean NOT NULL,
  created_at timestamptz NOT NULL,
  fetched_at timestamptz,
  used_at timestamptz
);

CREATE TABLE oauth_requests (
  id uuid PRIMARY KEY,
  client_id text NOT NULL REFERENCES oauth_clients (id) ON DELETE CASCADE,
  redirect_uri text NOT NULL,
  code_challenge text NOT NULL,
  state text,
  resource text NOT NULL,
  created_at timestamptz NOT NULL,
  expires_at timestamptz NOT NULL,
  oidc_state_hash bytea UNIQUE,
  oidc_nonce text,
  oidc_verifier text,
  finished_at timestamptz
);

CREATE INDEX oauth_requests_client ON oauth_requests (client_id);
CREATE INDEX oauth_requests_expiry ON oauth_requests (expires_at);
CREATE INDEX oauth_requests_unfinished_age ON oauth_requests (created_at, id) WHERE finished_at IS NULL;

CREATE TABLE oauth_codes (
  hash bytea PRIMARY KEY,
  request_id uuid NOT NULL REFERENCES oauth_requests (id) ON DELETE CASCADE,
  expires_at timestamptz NOT NULL,
  used_at timestamptz,
  token_id uuid REFERENCES tokens (id) ON DELETE CASCADE
);

CREATE INDEX oauth_codes_request ON oauth_codes (request_id);

CREATE TABLE oauth_grants (
  token_id uuid PRIMARY KEY REFERENCES tokens (id) ON DELETE CASCADE,
  client_id text NOT NULL REFERENCES oauth_clients (id),
  resource text NOT NULL
);

CREATE TABLE oauth_tokens (
  hash bytea PRIMARY KEY,
  token_id uuid NOT NULL REFERENCES tokens (id) ON DELETE CASCADE,
  kind oauth_token_kind NOT NULL,
  created_at timestamptz NOT NULL,
  expires_at timestamptz NOT NULL,
  used_at timestamptz
);

CREATE INDEX oauth_tokens_token ON oauth_tokens (token_id);
CREATE INDEX oauth_tokens_expiry ON oauth_tokens (expires_at);
