CREATE TYPE status_category AS ENUM ('open', 'active', 'done', 'dropped');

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
