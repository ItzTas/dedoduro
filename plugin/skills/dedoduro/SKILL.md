---
name: dedoduro
description: >-
  Use when recording work in the dedoduro diary, such as logging what happened, saving something
  worth knowing, noting an error and its fix, or writing the session handoff before stopping. Also
  use when asked to run a runbook, and when writing or looking for superpowers specs and plans
  (docs/superpowers/).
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
hold the fix, and the commit or issue that fixed it belongs in `refs`. Record the fixes that did
not work as well, so nobody tries them twice.

## Handoff

Before you stop, if you created or changed records, write the handoff on your own session:
`edit(id: "current", body: ...)`. Say what was done, where you stopped, and the next step. The
next session reads it in its project panel. The Stop hook reminds you once if you forgot.

## Attachments

To attach a file, call `request_upload` and send the bytes with `curl -T <file> '<url>'`. The URL
works once and expires after 15 minutes. Never put file contents in a tool call as base64.

Link a screenshot or log to the run or error it proves, with `attach_to` on the upload. When you
read a file with `get`, images come back as images and text files as their first 20 KB.

## Test runs

Write a manual test procedure as a `document`. Record each run as a `test_run` that `executes` the
document, with one case per step you checked and its result.

The plugin records the test commands you run with Bash in the foreground by itself, so don't
`add` or import those again. When you pipe the tests to another command, the run is recorded
only if the output left over still shows the result, so run the test command on its own if the run
matters. That also clears a last run that still shows as failed after a fix. A call in which no test
ran, such as one with a mistyped name, is usually not recorded. Find recorded runs with `search` or
`list` and `kind: test_run`; without it, both leave them out.

Import the runs the plugin does not see, such as tests run in the background or inside a script.
The runs the plugin records don't count towards the project's flaky tests. When a test looks flaky,
run it with a JUnit report and import the report in the same Bash call, with the same `--command`
each time: `pytest --junitxml=r.xml; dedo test import r.xml --command pytest`. The plugin leaves
such a call to the import, so the run is recorded once.
For an automated run, import its JUnit XML instead of typing the cases. From a terminal, use
`dedo test import <report.xml>`. Through the tools, upload the report with `request_upload` (mime
`application/xml`), then `add(kind: "test_run", junit: <upload id>)`. Fields you pass in `data`
override what the import found.

## Runbooks

A runbook is a `document` of type `runbook`, and its code blocks marked `{step=<name>}` are the
steps. To run one, `get` the runbook and run each step's script with the Bash tool, one call per
step, so the owner approves each.

After each step, `add` a `log` in the runbook's project, or with `project: none` if it has none.
Set `data.level` to `info` for exit code 0 and `error` otherwise, put the step name and the exit
code in the body, add the output when it is short, and link it to the runbook with `relates_to`.

Never call `dedo runbook`: it waits for the owner's keyboard.

## Superpowers documents

The files under `docs/superpowers/` reach the diary by themselves at the end of each turn, so
don't copy them with `add`. To find an old plan, `search` for it, or `list` the project's
`docs/superpowers/` folders.

## Reminders

When something has to be checked later, add a `reminder`. Its `data.at` is the time, and
`data.who` says who it is for: `agent` for you or the next session, `owner` for the person, or
`anyone`. Link it to the record it is about with `reminds_about`.

Reminders for the agent show up at the start of a prompt, under `dedoduro reminders:`. Handle each
one, then mark it done. A repeating reminder moves to its next date.

`get` the reminder before you change it, because `edit` needs the `base_version` that `get`
returned. Mark it done with `edit(id: ..., base_version: ..., status: "done")`. To put it off,
`edit` it with its current `data` and the new `at`. `edit` replaces `data` whole, so leaving out
`repeat` or `who` drops them, and `who` falls back to `owner`.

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
