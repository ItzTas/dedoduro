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

CREATE TABLE session_choices (
  session text NOT NULL,
  cwd text NOT NULL,
  project uuid NOT NULL REFERENCES records (id) ON DELETE CASCADE,
  PRIMARY KEY (session, cwd)
);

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
