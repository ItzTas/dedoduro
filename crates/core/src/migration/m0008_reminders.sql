CREATE TABLE reminder_deliveries (
  reminder_id uuid NOT NULL REFERENCES records (id) ON DELETE CASCADE,
  occurrence timestamptz NOT NULL,
  channel text NOT NULL CHECK (channel IN ('desktop', 'inbox')),
  delivered_at timestamptz NOT NULL,
  PRIMARY KEY (reminder_id, occurrence, channel)
);
