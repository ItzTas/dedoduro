const ADD_KINDS: &str = "Create a record; answers its id and version. kind is one of:
- note: something to know; no project = personal diary
- log: what happened; data level, occurred_at
- error: a problem hit; data message, cause. A near duplicate is refused: link a log with seen_again, or pass distinct: true
- solution: a fix; link solves to the error; status works, workaround or failed
- task: work that outlives the session; data due_at, priority, who
- reminder: bring something back up at a time; data at (RFC 3339, required), repeat (daily|weekly|monthly|yearly), who (owner|agent|anyone); status done on a repeating one moves at to the next date and answers next; link reminds_about to any record
- document: page, plan or decision, with path and name
- test_run: a test run; data mode (automated|manual), command, cases; link executes to its procedure. junit: id of an uploaded JUnit XML (request_upload, mime application/xml) fills the counts and failed cases
- file: made by request_upload, not by add; link it to the record or error it proves
- session: one agent session; its body is the handoff
- project: title is its name; refs path (~/...) or git find it
- comment: needs a comments_on link
- folder: keeps a path, even empty";

const ADD_FOOTER: &str =
    "kinds(name) lists every field. project: name, id or none (default: from the folder).";

pub const EDIT: &str = "Add a version with what changes (path, name, title, status, type, body, data; null clears). To snooze a reminder, edit it with its current data and the new at. base_version is the version you read. id current is this session's record, whose body is the handoff. An error's open and solved come from its solutions; status open on an ignored error stops ignoring it.";

pub const GET: &str = "Read a record with links and comments, or one version. On a project, its panel. On a file, also an image, the first 20 KB of a text file, or its name, size and download link. id current is this session's record.";

pub const HISTORY: &str = "A record's versions and events.";

pub const LIST: &str = "List records by project, kind, path (like ls), status category, tags or period. view report with since builds the project's report. Runs recorded by the plugin are listed only with kind: test_run.";

pub const SEARCH: &str = "Ranked search of titles, bodies, error messages and refs (SEI numbers, uuids, commits) across every project, or only in project. Runs recorded by the plugin are found only with kind: test_run.";

pub const DELETE: &str = "Delete a record once the owner confirms.";

pub const LINK: &str = "Link two records, or remove: true to unlink.";

pub const SET: &str =
    "Change what takes no version: pinned, frozen, tags, refs, project (moves the record).";

pub const MOVE: &str = "Move or rename a folder with all it holds.";

pub const KINDS: &str = "The kinds; with name, its fields, statuses, link kinds and type rules.";

pub const DEFINE: &str = "Register a kind (name, summary, schema), status (kind, name, category, project), link_kind (name, from_kinds, to_kinds), type_rule (pattern, type, project) or secret_exception (rule, value).";

pub const REQUEST_UPLOAD: &str = "An upload URL for a new file (name, mime, project, path, attach_to) or a new version of one (record). Send the bytes with curl -T <file> to the URL; its answer is the new record id.";

pub fn add(custom: &[(String, String)]) -> String {
    let mut text = ADD_KINDS.to_string();
    for (name, summary) in custom {
        text.push_str(&format!("\n- {name}: {summary}"));
    }
    text.push('\n');
    text.push_str(ADD_FOOTER);
    text
}
