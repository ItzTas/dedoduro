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

CREATE INDEX links_to_kind ON links (to_id, kind);

CREATE INDEX events_record_at ON events (record_id, at);
