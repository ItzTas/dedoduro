---
name: dedoduro
description: Use when recording work in the dedoduro diary, such as logging what happened, saving something worth knowing, noting an error and its fix, or writing the session handoff before stopping.
---

# Recording work in dedoduro

The dedoduro tools already describe their own parameters. This skill covers when to write
what.

The plugin's hook fills in the session, folder and git remote on every call. Leave `session`,
`cwd`, `agent` and `git_remote` out of your arguments.

## Log or note

- A `log` says what happened: a deploy ran, a migration finished, a test run failed. It lands
  on the project timeline.
- A `note` says what to know: a decision and its reason, a quirk of a tool, a convention. It
  becomes part of the project's knowledge.
- A log with `level: error` is not an `error` record. If the failure has a cause worth keeping,
  also write an `error`.

## Errors and solutions

`search` for the message before adding an `error`. Without `project` it searches every project,
because a fix recorded in another project often works here too. The existing record may already
hold the fix, and the commit or issue that fixed it belongs in `refs`. Record the fixes that did not work as
well, so nobody tries them twice.

## Handoff

Before you stop, if you created or changed records, write the handoff on your own session:
`edit(id: "current", body: ...)`. Say what was done, where you stopped, and the next step. The
next session reads it in its project panel. The Stop hook reminds you once if you forgot.

## Which project

The folder picks the project. Pass `project` only when the folder matches none, or more than one.
Use `project: none` for the personal diary: things that belong to the owner and not to this
project.

To register a project, `add` a `project` record. Its title is its name, and its `refs` tell the
server which folders belong to it: a `path` ref holds the folder, a `git` ref the remote URL.
Write a folder under the home folder as `~/...`, the way the hook sends it: `~/Workspace/app`,
never `/home/<user>/Workspace/app`.

## Custom kinds

When no kind fits, check `kinds` before inventing one. A new kind goes through `define`.
