# Diary, 2026-12

```json
{"format":1,"project":"01939a4e-0000-7000-8000-0000000000a0","month":"2026-12","records":1}
```

## task: Second title

```json
{
  "author": {
    "agent": "reviewer",
    "label": "laptop",
    "session": "session-1",
    "token": "01939a4e-0000-7000-8000-000000000001"
  },
  "claude_session": "claude-1",
  "created_at": "2026-12-19T23:59:59.123456Z",
  "current_version": "01939a4e-0000-7000-8000-0000000000c2",
  "events": [
    {
      "action": "status",
      "at": "2026-12-21T09:00:00Z",
      "author": {
        "agent": "reviewer",
        "label": "laptop",
        "session": "session-1",
        "token": "01939a4e-0000-7000-8000-000000000001"
      },
      "detail": {
        "from": "todo",
        "to": "done"
      }
    }
  ],
  "frozen": true,
  "id": "01939a4e-0000-7000-8000-0000000000b1",
  "kind": "task",
  "links": [
    {
      "author": {
        "agent": "reviewer",
        "label": "laptop",
        "session": "session-1",
        "token": "01939a4e-0000-7000-8000-000000000001"
      },
      "created_at": "2026-12-21T08:00:00Z",
      "kind": "blocks",
      "to": "01939a4e-0000-7000-8000-0000000000b2"
    }
  ],
  "pinned": true,
  "project": "01939a4e-0000-7000-8000-0000000000a0",
  "refs": [
    {
      "extra": {
        "repository": "owner/name"
      },
      "from_case": true,
      "kind": "commit",
      "value": "abc123"
    }
  ],
  "tags": [
    {
      "key": "area",
      "value": "a:b"
    }
  ],
  "versions": 2
}
```

### 2026-12-19T23:59:59.123456Z

```json
{
  "author": {
    "agent": "reviewer",
    "label": "laptop",
    "session": "session-1",
    "token": "01939a4e-0000-7000-8000-000000000001"
  },
  "created_at": "2026-12-19T23:59:59.123456Z",
  "data": null,
  "id": "01939a4e-0000-7000-8000-0000000000c1",
  "name": null,
  "path": null,
  "record_id": "01939a4e-0000-7000-8000-0000000000b1",
  "status": null,
  "title": "First title",
  "type": null
}
```

````text
first body
````

### 2026-12-21T09:30:00Z

```json
{
  "author": {
    "agent": "reviewer",
    "label": "laptop",
    "session": "session-1",
    "token": "01939a4e-0000-7000-8000-000000000001"
  },
  "created_at": "2026-12-21T09:30:00Z",
  "data": {
    "size": 10
  },
  "id": "01939a4e-0000-7000-8000-0000000000c2",
  "name": "notes.md",
  "path": "docs/notes.md",
  "record_id": "01939a4e-0000-7000-8000-0000000000b1",
  "status": "done",
  "title": "Second title",
  "type": "note"
}
```

````text
```rust
fn main() {}
```
````
