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

1. `search` for the message first. A near duplicate is refused anyway, and the existing error
   may already hold the fix.
2. If it exists and came back, add a `log` linked to it with `seen_again`. Pass `distinct: true`
   only when it is really a different error.
3. If it is new, add an `error` with the message as it appeared, as one line someone would paste
   into search. Put the command and the stack trace in the body.
4. Write each fix as a `solution` linked to the error with `solves`. A fix that did not work is
   still worth a `solution` with status `failed`, so nobody tries it twice.
5. Put the commit or issue that fixed it in `refs`.

## Handoff

Before you stop, if you created or changed records, write the handoff on your own session:
`edit(id: "current", body: ...)`. Say what was done, where you stopped, and the next step. The
next session reads it in its project panel. The Stop hook reminds you once if you forgot.

## Which project

The folder picks the project. Pass `project` only when the folder matches none, or more than one.
Use `project: none` for the personal diary: things that belong to the owner and not to this
project.

## Custom kinds

When no kind fits, check `kinds` before inventing one. A new kind goes through `define`.
