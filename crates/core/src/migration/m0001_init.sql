CREATE TEXT SEARCH CONFIGURATION public.dedoduro_pt (COPY = portuguese);
ALTER TEXT SEARCH CONFIGURATION public.dedoduro_pt
  ALTER MAPPING FOR hword, hword_part, word WITH unaccent, portuguese_stem;
CREATE TEXT SEARCH CONFIGURATION public.dedoduro_en (COPY = english);
ALTER TEXT SEARCH CONFIGURATION public.dedoduro_en
  ALTER MAPPING FOR hword, hword_part, word WITH unaccent, english_stem;

CREATE TABLE kinds (
  name text PRIMARY KEY,
  builtin boolean NOT NULL,
  summary text NOT NULL,
  schema jsonb,
  created_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE link_kinds (
  name text PRIMARY KEY,
  from_kinds text[],
  to_kinds text[],
  builtin boolean NOT NULL
);

CREATE TABLE records (
  id uuid PRIMARY KEY,
  kind text NOT NULL REFERENCES kinds (name),
  project uuid REFERENCES records (id),
  created_at timestamptz NOT NULL,
  author jsonb NOT NULL,
  pinned boolean NOT NULL DEFAULT false,
  frozen boolean NOT NULL DEFAULT false,
  current_version_id uuid,
  claude_session text UNIQUE
);

CREATE TABLE statuses (
  id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
  kind text NOT NULL REFERENCES kinds (name),
  project uuid REFERENCES records (id),
  name text NOT NULL,
  category text NOT NULL CHECK (category IN ('open', 'active', 'done', 'dropped')),
  position integer NOT NULL,
  UNIQUE NULLS NOT DISTINCT (kind, project, name)
);

CREATE TABLE type_rules (
  id uuid PRIMARY KEY,
  project uuid REFERENCES records (id),
  pattern text NOT NULL,
  type text NOT NULL,
  author jsonb NOT NULL,
  created_at timestamptz NOT NULL
);

CREATE TABLE secret_exceptions (
  id uuid PRIMARY KEY,
  rule text NOT NULL,
  value_hash bytea NOT NULL,
  author jsonb NOT NULL,
  created_at timestamptz NOT NULL
);

CREATE TABLE record_versions (
  id uuid PRIMARY KEY,
  record_id uuid NOT NULL REFERENCES records (id) ON DELETE CASCADE,
  created_at timestamptz NOT NULL,
  author jsonb NOT NULL,
  path text,
  name text,
  title text,
  status text,
  type text,
  body text NOT NULL,
  data jsonb NOT NULL
);

CREATE TABLE record_current (
  record_id uuid PRIMARY KEY REFERENCES records (id) ON DELETE CASCADE,
  project uuid,
  kind text NOT NULL,
  path text,
  name text,
  title text,
  status text,
  category text,
  type text,
  pinned boolean NOT NULL,
  frozen boolean NOT NULL,
  updated_at timestamptz NOT NULL,
  search_text text NOT NULL,
  trgm_text text NOT NULL
);

CREATE TABLE record_tags (
  record_id uuid NOT NULL REFERENCES records (id) ON DELETE CASCADE,
  key text NOT NULL,
  value text NOT NULL,
  PRIMARY KEY (record_id, key, value)
);

CREATE TABLE record_refs (
  record_id uuid NOT NULL REFERENCES records (id) ON DELETE CASCADE,
  kind text NOT NULL,
  value text NOT NULL,
  extra jsonb,
  from_case boolean NOT NULL,
  PRIMARY KEY (record_id, kind, value)
);

CREATE TABLE links (
  id uuid PRIMARY KEY,
  from_id uuid NOT NULL REFERENCES records (id) ON DELETE CASCADE,
  to_id uuid NOT NULL REFERENCES records (id) ON DELETE CASCADE,
  kind text NOT NULL REFERENCES link_kinds (name),
  author jsonb NOT NULL,
  created_at timestamptz NOT NULL,
  UNIQUE (from_id, to_id, kind)
);

CREATE TABLE events (
  id uuid PRIMARY KEY,
  record_id uuid NOT NULL REFERENCES records (id) ON DELETE CASCADE,
  at timestamptz NOT NULL,
  author jsonb NOT NULL,
  action text NOT NULL,
  detail jsonb
);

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

CREATE TABLE session_choices (
  session text NOT NULL,
  cwd text NOT NULL,
  project uuid NOT NULL REFERENCES records (id) ON DELETE CASCADE,
  PRIMARY KEY (session, cwd)
);

CREATE UNIQUE INDEX tokens_active_label ON tokens (label) WHERE revoked_at IS NULL;

CREATE UNIQUE INDEX record_current_path_name ON record_current (project, path, name) NULLS NOT DISTINCT
  WHERE name IS NOT NULL;
CREATE UNIQUE INDEX record_current_project_title ON record_current (lower(title))
  WHERE kind = 'project';
CREATE INDEX record_current_bm25_pt ON record_current USING bm25 (search_text)
  WITH (text_config = 'public.dedoduro_pt');
CREATE INDEX record_current_bm25_en ON record_current USING bm25 (search_text)
  WITH (text_config = 'public.dedoduro_en');
CREATE INDEX record_current_trgm ON record_current USING gin (trgm_text gin_trgm_ops);
CREATE INDEX record_refs_value ON record_refs (value);
CREATE INDEX links_to_kind ON links (to_id, kind);
CREATE INDEX records_project_kind ON records (project, kind);
CREATE INDEX record_versions_record_created ON record_versions (record_id, created_at);
CREATE INDEX events_record_at ON events (record_id, at);

INSERT INTO kinds (name, builtin, summary) VALUES
  ('task', true, 'Work that must outlive the session'),
  ('reminder', true, 'Something to be reminded of at a given time'),
  ('test_run', true, 'One run of a test suite'),
  ('error', true, 'A problem that was hit'),
  ('solution', true, 'A fix for one or more errors'),
  ('document', true, 'A document, plan or decision'),
  ('session', true, 'One agent session and its handoff'),
  ('project', true, 'A project that groups other records'),
  ('note', true, 'A free-form note'),
  ('log', true, 'A captured log excerpt'),
  ('comment', true, 'A comment on another record'),
  ('folder', true, 'A folder that groups records by path'),
  ('file', true, 'An attached file');

INSERT INTO statuses (kind, project, name, category, position) VALUES
  ('task', NULL, 'todo', 'open', 0),
  ('task', NULL, 'doing', 'active', 1),
  ('task', NULL, 'blocked', 'active', 2),
  ('task', NULL, 'done', 'done', 3),
  ('task', NULL, 'dropped', 'dropped', 4),
  ('reminder', NULL, 'waiting', 'open', 0),
  ('reminder', NULL, 'done', 'done', 1),
  ('reminder', NULL, 'dropped', 'dropped', 2),
  ('test_run', NULL, 'running', 'active', 0),
  ('test_run', NULL, 'finished', 'done', 1),
  ('test_run', NULL, 'aborted', 'dropped', 2),
  ('error', NULL, 'open', 'open', 0),
  ('error', NULL, 'solved', 'done', 1),
  ('error', NULL, 'ignored', 'dropped', 2),
  ('solution', NULL, 'works', 'done', 0),
  ('solution', NULL, 'workaround', 'active', 1),
  ('solution', NULL, 'failed', 'dropped', 2),
  ('document', NULL, 'current', 'active', 0),
  ('document', NULL, 'obsolete', 'dropped', 1),
  ('session', NULL, 'open', 'active', 0),
  ('session', NULL, 'closed', 'done', 1),
  ('project', NULL, 'ongoing', 'active', 0),
  ('project', NULL, 'paused', 'open', 1),
  ('project', NULL, 'archived', 'done', 2);

INSERT INTO link_kinds (name, from_kinds, to_kinds, builtin) VALUES
  ('comments_on', '{comment}', NULL, true),
  ('attached_to', '{file}', NULL, true),
  ('solves', '{solution}', '{error}', true),
  ('seen_again', '{log}', '{error}', true),
  ('executes', '{test_run}', '{document}', true),
  ('part_of', '{task,project}', '{task,document,project}', true),
  ('reminds_about', '{reminder}', NULL, true),
  ('uses', '{project}', '{project}', true),
  ('copy_of', '{project}', '{project}', true),
  ('relates_to', NULL, NULL, true);
