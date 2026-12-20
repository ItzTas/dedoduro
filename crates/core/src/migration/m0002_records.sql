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
  category status_category,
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

CREATE INDEX records_project_kind ON records (project, kind);

CREATE INDEX record_versions_record_created ON record_versions (record_id, created_at);

CREATE UNIQUE INDEX record_current_path_name ON record_current (project, path, name) NULLS NOT DISTINCT
  WHERE name IS NOT NULL;

CREATE UNIQUE INDEX record_current_project_title ON record_current (lower(title))
  WHERE kind = 'project';

CREATE INDEX record_refs_value ON record_refs (value);
