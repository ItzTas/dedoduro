# dedoduro

A diary for you and your coding agents, served over MCP. Agents write logs, notes, errors and
their fixes, tasks and session handoffs into one Postgres database. You read it back from the
terminal with `dedo`, and the next agent session picks up where the last one stopped.

- `dedodurod`: the server. MCP lives at `/mcp`, a JSON API at `/api/v1`, both behind bearer tokens.
- `dedo`: the command line. It logs in, shows the project panel, searches, lists, builds reports
  and runs the Claude Code hooks.
- `plugin/`: a Claude Code plugin that connects the two.

## Install

The server is published as an image, `ghcr.io/itztas/dedoduro:latest`, for amd64 and arm64.
`deploy/compose.example.yaml` runs it next to Postgres.

The `dedo` command has no image. Build it from source with a Rust toolchain
(`rust-toolchain.toml` pins it), and build the server the same way if you want it outside a
container:

```sh
cargo install --path crates/server   # the dedodurod server
cargo install --path crates/cli      # the dedo command
```

Both land in `~/.cargo/bin`, which has to be on your `PATH`.

## Run the server

The server needs Postgres 18 with the `pg_trgm`, `unaccent`, `pg_textsearch` and `vector`
extensions. The `ghcr.io/itztas/postgres-search` image has all four. For development,
`compose.yaml` starts it on `127.0.0.1:5433`, and `compose/initdb` creates the
`dedoduro_template` database with the extensions installed.

```sh
cp .env.example .env   # then set POSTGRES_PASSWORD
make up
```

Compose reads `.env`, while the server and the tests take their variables from your shell.

Write a config file for the server:

```toml
bind = "127.0.0.1:8080"
public_url = "http://localhost:8080"
database_url_file = "/path/to/file/holding/the/database/url"
```

`DATABASE_URL` in the environment works instead of `database_url_file`; `.env.example` has a
value for the compose database.

`time_zone` is optional: an IANA name such as `"America/Sao_Paulo"`, `"UTC"` by default. Reminders
follow it, so a daily 09:00 reminder stays at 09:00 local time across daylight-saving changes and
a monthly one on the 31st falls on the last day of shorter months.

With the config written, migrate the database, create a token and start the server:

```sh
export DEDODUROD_CONFIG=/path/to/dedodurod.toml
dedodurod migrate                  # `serve` also migrates, but `token create` does not
dedodurod token create --label laptop   # prints the token once
dedodurod serve
```

## Log in

```sh
dedo login --server http://localhost:8080   # paste the token when asked
dedo status                                 # the panel for the current folder
```

The token goes to the system keyring, not to a file. `dedo logout` removes it.

## Sign in with OAuth

A client on a machine without `dedo` can sign in with OAuth instead of pasting a token. Machines
that have `dedo` keep using the plugin and its machine token. In Claude Code, add the server:

```sh
claude mcp add --transport http dedoduro https://<host>/mcp
```

Then run `/mcp`, choose Authenticate, and confirm with your passkey in the browser. Register the
passkey first (see Confirming deletes).

OAuth needs HTTPS. `public_url` has to be an `https://` address at the root of its host, without a
path. Plain HTTP is accepted only for loopback hosts, and of those the passkey button works only
on `localhost`. The server does not terminate TLS, so put a reverse proxy such as Caddy in front
of it. With any other `public_url` the OAuth routes are absent, and machine tokens keep working.

A client identifies itself with a Client ID Metadata Document (an `https` URL as its client id)
or registers itself at `/oauth/register`.

Each sign-in is a grant. `dedo token list` shows it under the client's name (`Claude Code`, then
`Claude Code (2)` while the first is active), and you revoke it like any other token, with
`dedo token revoke "Claude Code"`. Revoking it stops all of its access and refresh tokens.

A grant does not expire by itself. An access token lasts an hour. A refresh token is replaced each
time it is used and lasts 30 days from then, so a client left unused for 30 days has to sign in
again. Using a refresh token or an authorization code a second time revokes the grant. The server
deletes them about a day after they expire, and from then on a reuse is refused without revoking
anything.

## Sign in through an OIDC provider

The consent page can also let you sign in with an OpenID Connect provider, such as Keycloak or
Zitadel, in place of a passkey. dedoduro still issues its own code and tokens; the provider only
says who you are. This needs OAuth (see above) to be on. With OAuth off, the server logs a warning
at startup and ignores the section.

At the provider, create a confidential client that uses the authorization code flow, and register
`https://<host>/oauth/oidc/callback` as its redirect URI, where `https://<host>` is your
`public_url`. Then add this to the server config:

```toml
[auth.oidc]
issuer = "https://<provider>/<path>"
client_id = "dedoduro"
client_secret_file = "/path/to/client/secret"
subject = "<your sub claim>"
name = "Keycloak"
only = false
```

- `issuer` has to match the `issuer` in the provider's `/.well-known/openid-configuration`
  character for character, trailing slash included. It must be `https`, or `http` on a loopback
  host.
- The client secret comes from `client_secret_file` or from `OIDC_CLIENT_SECRET` in the
  environment; when both are set, the environment wins. The server sends it to the token endpoint
  with HTTP Basic authentication (`client_secret_basic`).
- `subject` is the `sub` claim of your account, the value the provider puts in the ID tokens it
  issues for you. Any other account is refused. In Zitadel it is the User ID on the account's page
  in the console. In Keycloak it is the ID on the Details tab of the user, unless the client has a
  pairwise subject mapper.
- `name` is the text on the button, `Sign in with <name>`. It defaults to the issuer's host.
- `only = true` hides the passkey button on the consent page. Confirming deletes still uses a
  passkey.

The sign-in has to finish in the browser that started it, within the 10 minutes the consent page
lasts. The server checks this with a cookie. Over HTTPS it is a `__Host-` cookie, which only an
HTTPS server on your `public_url` host can set. On a loopback HTTP address, servers on other ports
of the same host share cookies with dedoduro, so the check holds only if you trust them. The server
connects to the provider directly and does not use `HTTP_PROXY` or `HTTPS_PROXY`.

## Claude Code plugin

`dedo` has to be on your `PATH`, because the plugin's hooks and its auth header call it. Set the
server address, then load the plugin:

```sh
export DEDODURO_URL=http://localhost:8080
claude --plugin-dir plugin
```

The plugin adds the MCP server `dedoduro`, which authenticates with the token from `dedo login`.
Eight hooks call `dedo`. Before each dedoduro tool call, one adds the session id, folder and git
remote, so the server knows which project and session wrote a record. At session start, one puts
the project panel into the agent's context. Before each prompt, one adds the reminders meant for
the agent (see Reminders). After the agent writes or edits a file, one marks the repository to be
synced if the file is under `docs/superpowers/`. Two more run in the background after a Bash
command, one when it succeeds and one when it fails, and record the run if the command ran tests
(see Runs recorded by the plugin). At stop, one sends the changed specs and plans (see Superpowers
specs and plans) and asks for a handoff, once, if the session wrote records and left none. When the
session ends, one closes its session record. A skill tells the agent when to write each kind of
record.

A folder matches a project by its path or its git remote. Without a match, the agent writes to the
personal diary only when it passes `project: none`.

## Register a project

A project is a `project` record. Its title is the project's name, and its refs say which folders
belong to it. Write a `path` ref relative to your home folder (`~/...`), because the hooks send
the folder in that form; the server refuses `/home/...` and `/Users/...`. A `git` ref takes the
remote URL, so every clone of the repository matches. Ask the agent to `add` it, or send it to the
API yourself:

```sh
curl -H "$(dedo auth header)" -H 'Content-Type: application/json' \
  -d '{"kind": "project", "title": "billing",
       "refs": [{"kind": "path", "value": "~/Workspace/billing"},
                {"kind": "git", "value": "git@github.com:example/billing.git"}]}' \
  http://localhost:8080/api/v1/add
```

## Superpowers specs and plans

The specs and plans that the superpowers skills write under `docs/superpowers/` can live in the
diary instead of in git. The Claude Code plugin sends them as you work, and `dedo pull` writes
them back on another machine. Only `.md` files are synced, each at most 1 MiB of UTF-8, and
symbolic links are not followed. The diary's copy has its secrets redacted, like any other record.

### Set it up

Give each repository's project a `git` ref with the URL of its `origin` remote (see Register a
project), so that every clone reaches the same documents. To add one to a project you already
have, ask the agent to `set` it with `add_refs`.

Next, define the two type rules, once for the whole diary. Do it before the first sync, so the
imported documents get their type:

```sh
curl -H "$(dedo auth header)" -H 'Content-Type: application/json' \
  -d '{"what": "type_rule", "pattern": "**/docs/superpowers/plans/*.md", "type": "plan"}' \
  http://localhost:8080/api/v1/define
curl -H "$(dedo auth header)" -H 'Content-Type: application/json' \
  -d '{"what": "type_rule", "pattern": "**/docs/superpowers/specs/*.md", "type": "spec"}' \
  http://localhost:8080/api/v1/define
```

Then import what already exists: run `dedo sync` in each repository. It takes a path too, as in
`dedo sync ~/Workspace/billing`.

With the documents in the diary, take the folder out of git. Add `docs/superpowers/` to your
global git ignore. `git config --global core.excludesFile` shows where that file is; when it
prints nothing, Git reads `~/.config/git/ignore`. In each repository that already tracks the
folder, run this once and commit:

```sh
git rm -r --cached docs/superpowers
```

In your other clones of the repository, pulling that commit deletes the files. Run `dedo pull`
there right after it, before a turn ends, or their documents may become `obsolete`.

### Repositories the diary refuses

A project also matches by folder, so the server checks which of its repositories is asking. It
refuses to sync or pull in these cases:

- The repository's `origin` remote is not one of the project's `git` refs. A `path` ref on a
  parent folder is not enough, because every repository inside it matches. Add the `git` ref.
- The repository has no `origin` remote. This works only for a project with no `git` ref and a
  single `path` ref, which has to be the repository's own folder.
- Two `git` refs of the project end in the same name, such as `a/billing` and `b/billing`. Both
  repositories are refused until you move one of them to another project.

`dedo sync` and `dedo pull` print the reason and exit 1.

### Before you visit an older branch

Git overwrites and deletes ignored files without asking. A branch or commit from before the one
that untracked the folder still has its own `docs/superpowers/`. Checking it out replaces your
newer files, and going back deletes them. The next time a turn ends, the documents of the deleted
files become `obsolete`.

- Run `dedo sync` before you check out such a branch, so the diary has your latest text.
- Merge the untracking commit into the branches you still work on.
- To get the files back, return to your branch and run `dedo pull --obsolete`. It writes every
  document whose file is missing, including the ones you deleted on purpose.

If a turn ended while you were on the older branch, its text was saved as the latest version of
those documents. The newer text is still in each document's history, where the agent can read it.

### What happens each turn

When the agent writes or edits a file under `docs/superpowers/`, a hook marks that repository.
When the turn ends, another hook looks at the folder in the session's repository and in every
marked one, and sends what changed since the last sync. It compares the files themselves, so it
also sees what a shell command wrote, moved or deleted. Warnings show up as messages that start
with `dedoduro:`.

If the server cannot be reached, the changes go at the end of a later turn. A marked repository
that has no project in the diary, or that the diary refuses, leaves the marked list with a warning
that gives the reason. Run `dedo sync` there once you have fixed it.

- A deleted file makes its document `obsolete`, and creating the file again makes it `current`.
  The hook names the documents it marked, up to five of them. A file moved without changes keeps
  its record. Removing the whole `docs/superpowers/` folder marks nothing.
- A frozen document is not overwritten. The hook says so once and does not send that content
  again by itself.
- The automatic sync never replaces a document with a file that is new to that folder and has
  other content, as happens with a second clone, a worktree or a merge. It says so and leaves the
  document alone until the file changes. `dedo sync` sends the local version.
- `dedo sync` sends a file again, even unchanged, if the diary redacted a secret in it. That is how
  the real text gets in after you add a `secret_exception`. If the document changed on another
  machine since, this file replaces that version, which stays in the history.
- A linked worktree never marks documents obsolete. A file renamed there becomes a new document.
- When a project has two or more `git` refs, each repository's documents go under a folder with
  the repository's name, such as `billing/docs/superpowers/`. Documents synced before you added
  the second repository keep their old path, which sync and `dedo pull` no longer look at, until
  you `move` them under that folder.

### On another machine

`dedo pull` writes the diary's current specs and plans into the repository you are in, or into the
one that holds the path you give it.

- It creates the files that are missing and leaves the ones that already match.
- It updates a file that has not changed there since the last sync or pull. The exception is a
  file in which the diary redacted a secret when that folder sent it: it may hold the only copy,
  so it is kept.
- It keeps a file that has other changes, and says which case it is. When only the file changed,
  the next sync sends it, unless the automatic sync already left that change alone; then it takes
  `dedo sync`. When the diary changed too, or `dedo pull` cannot tell, the automatic sync leaves
  the file alone until it changes again, and `dedo sync` sends it right away.
- `dedo pull --force` overwrites kept files with the diary's version, except as described in the
  next item. That includes a file whose secret exists only there, so save the secret first. The
  message about the kept file warns you when that may be the case.
- A document with redacted secrets is written with `[REDACTED:...]` in their place, for you to
  fill in by hand. It never replaces a file with other content, not even with `--force`, because
  that file may hold the only copy of the secret.
- `dedo pull --obsolete` also writes the obsolete documents whose file is missing. It never
  replaces an existing file with one, not even with `--force`. The next sync sends the files it
  wrote, and their documents are `current` again.

`dedo pull` never deletes a local file. It ends with a count such as
`2 written, 5 already there, 1 kept`, followed by how many obsolete documents it did not write, if
there are any. If a file cannot be read or written, it names the file, goes on with the others and
exits with an error.

To take the diary's redacted copy anyway, delete the file and run `dedo pull` before the turn
ends. Otherwise the automatic sync sends the deletion and the document becomes `obsolete`.

What a folder last synced is remembered for one server. After you point `dedo` at another one,
everything is sent to the new server, and `dedo pull` does not treat any file as unchanged.

After you restore an older backup of the database, that memory describes a diary that no longer
exists. On each machine, remove the folder `~/.local/state/dedoduro/sync/` and run `dedo sync` in
every repository, which sends all the files again. Do it before any `dedo pull`, or files that did
not change since the last sync are replaced with the older text. A document whose file you deleted
after the backup is `current` again in the restored database, so mark it `obsolete` by hand.

## Attachments

An attachment is a `file` record. Its bytes live in an S3-compatible store (SeaweedFS in the
compose files), and the record keeps the key, MIME type, size and SHA-256. Attachments need a
`[storage]` section in the server config; without it, `request_upload` answers 503.

```toml
[storage]
endpoint = "http://127.0.0.1:8333"
bucket = "dedoduro"
region = "us-east-1"
access_key_id_file = "/path/to/access/key"
secret_access_key_file = "/path/to/secret/key"
quota_bytes = 3000000000
```

`endpoint` and both keys are required. Each key comes from its file or from `S3_ACCESS_KEY_ID` and
`S3_SECRET_ACCESS_KEY` in the environment; when both are set, the environment wins. `quota_bytes`
caps the total size of all attachments (3 GB by default); a single file is limited to 50 MB. Past
80% of the quota the `request_upload` answer carries a warning, and at 100% it refuses new
uploads. `deploy/compose.example.yaml` shows a SeaweedFS service next to the server.

To attach a file, the agent calls `request_upload` and gets a one-time URL that works for 15
minutes. The file goes through the server, so the bucket is never exposed:

```sh
curl -T screenshot.png 'https://<your-host>/upload/<id>?token=<token>'
```

Text files are scanned for secrets before they are stored. When the agent reads a file with `get`,
an image comes back as an image (scaled to at most 2576 px on the long edge and 5 MB), a text file
as its first 20 KB, and anything else as its name, size and a download link. Download with
`curl -H "$(dedo auth header)" -OJ <link>`; `GET /files/<record>` serves the current version and
`GET /files/<record>/<version>` an older one.

Back up the SeaweedFS volume together with the database. The database dump holds the records, but
the bytes exist only in the bucket, so the volume belongs in the same restic backup (Backrest) as
the dump.

## Test runs and JUnit import

A `test_run` record keeps one run of a test suite: its result, counts and the cases that failed.
An agent can write one by hand (`mode: manual`, with every case it checked), or hand over a JUnit
XML report and let the server fill it in. Importing needs the `[storage]` section from the
previous chapter, because the report is uploaded first.

From a terminal, run your tests with a JUnit report (for nextest, add `[profile.ci.junit]` with
`path = "junit.xml"` to `.config/nextest.toml`) and import it from the project's folder:

```sh
cargo nextest run --profile ci
dedo test import target/nextest/ci/junit.xml --command "cargo nextest run" --environment ci
```

`dedo test import` prints a line such as `test run <id>: failed (3 failed, 120 passed, 2
skipped)`. Options: `--executes <id>` links the run to the procedure it executed, `--project`
picks a project other than the one the folder belongs to, and `--title` replaces the default
`<command or file name> on <environment or local>`. The XML is kept as a `file` record under
`test-runs/`, linked to the run with `attached_to`, and secrets in it are redacted like any other
text attachment.

An agent does the same in two calls: `request_upload` with `mime: application/xml`, send the
report to the URL, then `add` with `kind: test_run` and `junit: <upload id>`. Fields sent in
`data` (such as `command` or `environment`) win over what the import found. The import reads
`failure` and `error` elements as failed cases and `skipped` as skipped. Only failed cases are
stored, named `<classname>::<name>`, and a timestamp without an offset is read as UTC. nextest,
pytest, vitest and Playwright reports are covered by tests.

Over the HTTP API, `POST /api/v1/request_upload` answers JSON with `upload`, `url`, `expires_at`,
`quota` and `text` (the same line the MCP tool answers).

### Runs recorded by the plugin

When Claude Code runs a test command with its Bash tool, the plugin records a `test_run` titled
`<command> on local`. It does not need the `[storage]` section.

These commands count as test runs: `cargo test`, `cargo nextest run`, `pytest`,
`python -m pytest`, `python -m unittest`, `vitest`, `jest`, `playwright test`, `go test`,
`deno test`, `node --test`, `npm`, `pnpm`, `yarn` or `bun` with `test` (or `run` and a script named
`test` or `test:...`), `make test`, `make check`, `just test`, `mix test`, `rspec`, `phpunit`,
`dotnet test`, `gradle test`, `mvn test` and `ctest`, also behind wrappers such as `timeout`, `env`,
`npx` or `uv run`. Several test commands in one call make one run.

The folder picks the project, by its path or git remote, as for any record. It is the folder the
tests ran in, so `cd ../other && cargo test` counts for the other project.

The plugin records a result only when it can tell what it was:

- The exit code decides when it belongs to the test command. For a failure of `cargo test`,
  `cargo nextest run`, `go test`, `pytest`, `vitest`, `jest` or `playwright test`, when that is the
  only test command in the call, the output must also show a trace of the tests: the runner's
  summary, a compile, collection or load error, or the `running N tests` line of `cargo test`.
  `cargo test -p <typo>` leaves none of them, so it is not recorded. If part of the output is
  missing (redirected, filtered or too long), the exit code is enough.
- When it doesn't, as in `cargo test | tail -20`, the plugin reads the summary in the output of
  cargo, nextest, go, pytest, vitest, jest or Playwright. A visible failure counts as failed. The
  output shows a pass only when it keeps the whole end of a passing run, which `| grep` does not.
- A JUnit report written during the run adds to that result and never overrules it. A report with
  a failure goes with a failed run, and when neither the exit code nor the output shows a result it
  records a failed run by itself. A passed run takes a report only when the report has no failure
  and the output gave no counts. A report never turns a run into a passed one, and it does not
  bring back a run the plugin leaves out.

The plugin looks for the report at the path in the command (`--junitxml`, `--outputFile`,
`--log-junit` and the like), then at `junit.xml`, `test-results/junit.xml`, `reports/junit.xml` and
`target/nextest/*/junit.xml`, from the folder up to the repository's root. Reports over 4 MiB are
skipped.

When there are no totals to read, as with `go test` without `-v`, the counts of the run are all
zero, which means "not known".

Nothing is recorded for:

- a command sent to the background, moved there by its timeout, or interrupted;
- a command killed by a signal or a timeout, or that the shell could not find or run;
- a passing run of one of the seven runners above whose output shows that no test ran, because a
  filter matched nothing or every test was skipped. `cargo test | tail -5` can look like that when
  the last crate has no doc tests;
- a failure of one of those runners that leaves no such trace in the output. That happens when a
  setup step for the whole suite fails (`globalSetup` in jest and Playwright), when a test ends the
  process (`os._exit` under pytest), or when the reporter prints no summary (`go test -json`,
  `vitest --reporter=junit`);
- a `pytest` exit code from 2 to 5, and `python -m unittest` exiting 5;
- a script that `npm`, `pnpm`, `yarn` or `bun` does not have, and a target or recipe that `make` or
  `just` does not have;
- a script or target such as `npm test` that exits 0 while its output shows failed tests or a
  compile error;
- a test command inside a script, a subshell, a loop, `bash -c`, `ssh` or a container;
- options that run no test or hide failures, such as `--no-run`, `--help` or `make -k`;
- a call that also runs `dedo test import`, which already records the run;
- a folder the plugin cannot work out, as after `cd "$DIR"` or `cd ..`, after `cd pkg` when
  `pkg/pkg` also exists and the shell is already in `pkg`, or a test command with an argument that
  points elsewhere (an absolute path, `~`, `..`, or a path that starts with a variable, such as
  `$HOME/other`);
- a failed call whose `cd` names the folder the shell was already in, when the output has a `cd:`
  error and shows no failed test, which usually means no test ran;
- a folder in no project, or in more than one;
- a run while the server cannot be reached. It is not sent later. `claude -p` also stops the hook if
  it is still running when the session ends.

Some results still come out wrong:

- `tail` can cut off the reason a run failed after its tests passed. A coverage limit set only in a
  config file, or `pytest --max-warnings=0 | tail -1`, can then be recorded as passed.
- `deno test`, `node --test`, `mvn test`, `npm test` and the other commands outside those seven
  runners are recorded as failed when they exit with an error, even if no test ran, apart from the
  cases in the list above. The same goes for a call with several test commands.

A failure is easier to recognise than a pass, so the last run can stay failed after the tests are
fixed, until a pass is certain. Running the tests without a pipe settles it.

The command's output is not sent. The plugin sends the test command without its variable assignments
and redirections, with whatever follows an `=` replaced by `…`, credentials in a URL removed, cut at
300 characters. A value passed as a separate word, as in `--token abc`, is sent as typed. The server
redacts only the token formats it knows, so any other value stays readable in the run's title, the
report and the project panel. The plugin also sends the result, the counts, the start and finish
times, the session and subagent ids, the folder and the git remote. A JUnit report, when one goes
with the run, is sent whole, including any output the runner wrote into it, and the diary keeps its
totals and failed cases, not the file.

`search` and `list` leave these runs out unless you ask for `kind: test_run`, and so do
`dedo search`, `dedo ls` and `dedo tree` (`dedo search <text> --kind test_run` finds them). The
report sums them up in one line per title. They don't make the plugin ask for a handoff. The project
panel's last test run is the newest one, whoever recorded it, but a failed run recorded by the
plugin does not add to the items that need attention.

They don't count towards flaky tests either, because the code changes between them. That list is
built from the runs you import or add, compared by their procedure or command. If a test looks
flaky, import a JUnit report of each run, always with the same `--command`.

The defaults, in `~/.config/dedoduro/config.toml`:

```toml
[test_runs]
record = true
commands = []
reports = []
```

`record = false` turns recording off. `commands` adds test commands, such as `["make e2e"]`, and
`reports` adds report paths, such as `["out/e2e.xml"]`, looked for in the folder and in its parents
up to the repository's root.

## Runbooks

A runbook is a `document` of type `runbook`. Each fenced `bash` or `sh` block marked
`{step=<name>}` is a step:

````markdown
## 3. Restart the service
```bash {step=restart}
ssh app-server docker restart billing
```
````

A step name takes letters, digits, `_` and `-`, and can appear once per runbook. Code blocks
without the mark are ignored, and so are indented ones. A step in another language, a repeated
name or a `{step` mark written any other way is an error, so a typo does not silently drop a step.

Steps never run on the server. Run them from a terminal, in the folder they should run in:

```sh
dedo runbook <id> --list           # name, shell and heading of each step
dedo runbook <id>                  # ask about every step, in order
dedo runbook <id> --step restart   # only this one; repeat --step for more
```

`<id>` is the record id, with or without `dedoduro://` in front. Steps chosen with `--step` keep
the order of the document. Before each step, `dedo` prints the heading and the script and asks
`run step <name>? [y/N/q]`: `y` runs it, `q` or the end of the input stops, and anything else
skips it. With the terminal in its normal line mode, anything typed before the question appears is
thrown away, so keys pressed while a step runs do not answer the next one. Control characters other
than newline and tab, and invisible or bidirectional characters such as a zero-width space, are
printed escaped (`\u{1b}`). The script itself runs unchanged.

A step runs with `bash -c` or `sh -c`:

- Its exit code is that of the last command. Put `set -e` at the top to stop at the first failure.
- It gets no keyboard input.
- A process it leaves in the background has to redirect its output (`>/dev/null 2>&1`), or the
  run waits for it.
- Ctrl-C ends `dedo` too, and that step is not logged.

Each step that runs becomes a `log` in the runbook's project (or in the personal diary if it has
none), with a `relates_to` link to the runbook. The log records the runbook version, the step,
the exit code and how long it took, at level `info` for exit code 0 and `error` otherwise. The
output, standard error included, is attached as `<step>-<log id>.txt` under `runbook-runs/`; only
the last 1 MiB is kept, and secrets in it are redacted. If storage is off, the last 20 KB go into
the log's body instead. The same happens when the upload fails for another reason, with a warning.
A skipped step leaves no log.

A step that exits with anything but 0 (a signal counts as -1) stops the run, and `dedo` exits 1.
It also stops if a log cannot be saved, or if the server's answer leaves that in doubt, and says
which step ran and how it exited.

In a Claude Code session, Claude runs the steps with its own Bash tool, one call per step, so your
usual permission prompts apply. The plugin's skill tells it to log each run.

## Reminders

A `reminder` record says when to bring something back up. `data` has `at` (RFC 3339, required),
`repeat` (`daily`, `weekly`, `monthly` or `yearly`) and `who` (`owner` by default, `agent` or
`anyone`). A reminder is `waiting` until someone marks it `done` or `dropped`, and marking a
repeating one done moves `at` to the next date. Link it to what it is about with `reminds_about`.

To snooze a reminder, `get` it and `edit` it with its current `data` and the new `at`. `edit`
replaces `data` whole, so leaving out `repeat` or `who` drops them, and `who` falls back to
`owner`. `edit` also needs the `base_version` that `get` returned, for a snooze and for
`status: "done"` alike.

Dates follow the server's `time_zone`, so a daily 09:00 reminder stays at 09:00 local time. List
what is due, for every project or one:

```sh
dedo due
dedo due --project billing
```

Notifications run on your laptop. `dedo notify install` writes a systemd user timer that runs
`dedo notify` every 15 minutes. Each run asks the server what comes due soon and schedules a
transient timer for the exact time, so a 14:00 reminder fires at 14:00. When one fires, `dedo`
writes a line to the inbox, `~/.local/state/dedoduro/inbox.jsonl`, and shows a desktop popup for
the reminders meant for you. `dedo notify uninstall` removes the timer.

Set the options in `~/.config/dedoduro/config.toml`; these are the defaults:

```toml
[notify]
interval_minutes = 15
desktop = true
inbox = true
desktop_who = ["owner", "anyone"]
urgency = "normal"
```

`interval_minutes` is how often the timer refreshes the schedule. `desktop` and `inbox` turn each
channel on or off. `desktop_who` picks which `who` values get a popup, `urgency` is `low`,
`normal` or `critical`, and `quiet_hours`, unset by default and written like `"22:00-08:00"`,
holds popups back inside that window. Run `dedo notify install` again after changing the
interval.

The Claude Code plugin reads the inbox before each prompt. Reminders with `who: agent` or
`anyone` for the session's project, and not shown to it yet, go into the agent's context as
`dedoduro reminders:` followed by one line per reminder. A session gets a reminder only if it
fired after the session started or was still due when the session started, so a new session
skips old reminders that are no longer due. The hook reads only local files and never calls the
server. The agent marks the reminder `done` once it has dealt with it.

The inbox fills only while the `dedo notify` timer runs. The prompt hook stays silent in a
session whose start could not reach the server or ran logged out.

## Archive on GitHub

The server can keep a copy of the diary in a private GitHub repository, encrypted with
[age](https://age-encryption.org). It holds every record, grouped by project and UTC month, as a
Markdown file with all the fields, versions, tags, refs, links and history, plus the attachments up
to `max_attachment_bytes`. Every file is compressed with zstd and then encrypted to two keys: the
server's own and a recovery key that you keep.

It does not replace the restic backup of the database and the attachment store. The archive holds
records only, so custom statuses, type rules and kinds are not in it, and an archived status name
comes without its category. Nothing loads an archive back into a database. `archive export` writes
it into a folder of files, and restoring the diary is still a job for the database backup.

### Set it up

1. Make the two keys, one for the server and one for recovery:

   ```sh
   umask 077
   dedodurod archive keygen > server.key
   dedodurod archive keygen > recovery.key
   ```

   Without a local `dedodurod`, replace the command with
   `docker run --rm ghcr.io/itztas/dedoduro:latest archive keygen`. Save both files in a password
   manager before the first run, because a lost key cannot be made again. The `age1pq1...` text on
   the `# public key:` line of `recovery.key` goes into the config below (it is about 2000
   characters long). Then delete `recovery.key` from disk. The server never needs it.

2. Create a private repository that has a first commit. The server does not push to an empty or
   a public one.

   ```sh
   gh repo create <name> --private --add-readme
   ```

3. Create a fine-grained personal access token for that repository only, with "Contents: Read and
   write". When the token expires the pushes stop, and the project panel says so after 48 hours.

4. Add the section to the server config, and put the token and the contents of `server.key` in the
   two files it names:

   ```toml
   [archive]
   repository = "<owner>/<name>"
   token_file = "/run/secrets/archive_token"
   identity_file = "/run/secrets/archive_identity"
   recovery_recipient = "age1pq1..."
   times = ["03:00"]
   max_attachment_bytes = 10000000
   ```

   `times` are in the server's `time_zone`, and `["03:00"]` is the default.
   `max_attachment_bytes` defaults to 10 MB and can be set up to 35 MB, because GitHub refuses
   larger uploads through its API. Attachments above the limit are left out. The environment
   variables `ARCHIVE_GITHUB_TOKEN` and `ARCHIVE_IDENTITY` win over the two files.

   For the container, add these lines under `volumes` of `dedodurod` in the compose file:

   ```yaml
         - ./archive_token.secret:/run/secrets/archive_token:ro
         - ./archive_identity.secret:/run/secrets/archive_identity:ro
   ```

   `deploy/compose.example.yaml` leaves them out because Docker creates a folder in place of a
   mounted file that does not exist. Like the other mounted files, both have to be readable by uid
   65532 (`chown 65532:65532` and `chmod 0440`).

5. Restart the server so that it reads the config, then do the first push:

   ```sh
   docker compose up -d dedodurod
   docker compose exec dedodurod dedodurod archive run
   ```

   Outside a container, run `dedodurod archive run` with the server's config. GitHub limits how
   fast files can be uploaded, so the first push takes about an hour for every 500 files. The
   command waits when GitHub asks it to and then goes on.

From then on the server pushes at each of the `times`, and only what changed. A run that fails is
tried again up to three times, ten minutes apart. A time missed by more than ten minutes, for
example because the server was off, waits for the next one. When the last good run is more than 48
hours old, the project panel ends with a line about it, so you see it in `dedo status` and at the
start of a session. The server connects to GitHub directly and does not use `HTTP_PROXY` or
`HTTPS_PROXY`. It does not follow redirects either: after renaming or moving the repository, update
`repository` in `[archive]` and restart the server. A move to another owner also needs a new
token.

A file can still be refused: GitHub rejects the upload, or an attachment or a month of records is
too large to encrypt. The run then pushes the other files and ends with an error that names the
month or the attachment's version id. The server tries that file again at every run, and the run
does not count as a good one until the file goes through.

`dedodurod archive status` prints the last successful run, the last commit, since when runs have
been failing and why, and the next run. When the last successful run skipped attachments or found
files unknown to the server, it prints those counts too, so you can see them after a scheduled
run.

### What GitHub can see

Record text, titles, project names and attachment names are only inside the encrypted files. The
files themselves have opaque names, and every commit is called `sync`. GitHub still sees how many
files there are under `records/` and `files/`, their sizes, when the commits happen and which files
change in each one.

### Deleting

The latest commit follows the diary: a record deleted there leaves the repository's files at the
next run. Its encrypted text stays in the git history. To remove it for good, move to a new
repository:

1. Create it like the first one, private and with a first commit.
2. Give the token access to it, or make a new token. The old one covers only the old repository.
3. Point `repository` at it and restart the server, or its scheduled runs keep pushing to the old
   one.
4. Run `archive run`, then delete the old repository. If the run reports skipped attachments, the
   old repository may hold the only archived copy of them.

A run deletes only files that this database remembers pushing. A file can end up outside that
memory: a run stops after its commit and before the database records it, and the record is deleted
later, or the database is lost or restored from an older backup. Such files stay in the repository.
`archive run` counts them, as files under `records/` and `files/` that match nothing in the diary
and that the database has no note of. It prints the number as "files unknown to the server", and the
server writes it to its log. Files that something else put in those two folders are counted too.
Remove them by hand in a clone, or move to a new repository as above.

### After restoring the database

A run makes the latest commit follow the database it runs on. After you restore an older backup,
the next run writes the older months over the newer ones in the repository. The newer text stays in
the git history, and you can save it first:

1. Keep the archive off on the server: leave it stopped, or remove `[archive]` from its config
   before it starts on the restored database.
2. Note the id of the last commit, from `git log` or the repository's page. `archive status` knows
   only what the restored database knows.
3. Export that commit with `dedodurod archive export <folder> --commit <full commit id>`. The export
   does not need the database, so it can run on your computer (see Read it back).
4. Turn the archive on again.

Give each diary a repository of its own. Two databases that push to one repository with the same
identity write over each other's "no project" months.

### Changing a key

Put the new identity or the new `recovery_recipient` in place, restart the server and run
`archive run`. Every file is encrypted and uploaded again, and a new server identity also renames
all of them.

Keep the old key. Files under older commits still open only with the keys they were written for,
and so does an old copy of an attachment that could not be uploaded again (gone from the bucket, or
now above the size limit). `archive export` with a new identity reports such a leftover by its path
as a file it cannot use. If a key leaked, changing it does not protect what is already in the
history: move to a new repository (see Deleting).

### Read it back

```sh
dedodurod archive export <folder>
dedodurod archive export <folder> --commit <full commit id>
```

The folder has to be empty or absent, and its parent has to exist. Records go to
`<folder>/<project uuid or "no-project">/<YYYY-MM>.md` and attachments to
`<folder>/files/<version uuid>/<name>`. A name that cannot be a file name becomes `file`. Folders
get mode `0700` and files `0600`, and they are not encrypted. `--commit` reads the repository as it
was at that commit, which is how you get back a record deleted since.

Each file that cannot be used is reported with its path in the repository: one that is damaged or
under another file's name, an attachment that no record names, and an attachment whose content does
not match the SHA-256 in its record. The others are still written, and the command exits with 1.
When a month of records is damaged, its attachments are reported too.

The last line counts what was written. It also counts as missing the attachments that a record
names and the repository does not hold, such as those above `max_attachment_bytes`. Missing
attachments alone do not make the command fail.

A GitHub rate limit ends the export. It does not resume, so run it again later into a new folder,
from the beginning. If the archive does not fit in GitHub's hourly limit, use `git clone` and `age`
as below.

The command needs the server's identity, because the file names are derived from it. It reads
`[archive]` from the config and does not connect to the database, although the config still needs
`public_url` and a database URL. A token with "Contents: Read-only" is enough. The container's
filesystem is read-only, so the simplest way is to run it on your own computer with such a config.
After a change of identity, commits from before the change need a config with the old one.

### Without dedoduro

With either key, `git`, `zstd` and age 1.3 or later are enough:

```sh
git clone https://github.com/<owner>/<name>.git
cd <name>
age -d -i /path/to/recovery.key records/<file>.md.zst.age | zstd -d > month.md
```

Attachments open the same way from `files/<file>.zst.age`. Their names say nothing without the
server's identity. To tell which is which, run `sha256sum` on an opened attachment and look for
that value in the `sha256` fields of the Markdown.

## Confirming deletes

Deleting a record, unfreezing one and revoking a token all need your confirmation. The agent's
tool call, or `dedo token revoke`, answers with a pending action and a link to `/confirm/<id>`.
Nothing runs until you confirm, and the pending action expires after 10 minutes.

Confirm with a passkey. Register one first:

```sh
dedodurod passkey code   # prints a one-time code and the registration link
```

Open the link in a browser within 15 minutes and create the passkey. After that, `dedo confirm
<id>` opens the confirmation page for a pending action, where you confirm with the passkey or
decline.

Browsers allow passkeys only over HTTPS or on `localhost`. If `public_url` is plain HTTP on any
other host, including an IP address such as `127.0.0.1`, the page shows no passkey button, so use
`http://localhost:8080` as `public_url` for a local server. Without a usable passkey, confirm where
the server runs, with the same config. In the container:

```sh
docker compose exec dedodurod dedodurod confirm <id>
```

## Develop

```sh
export TEST_DATABASE_URL='postgres://dedoduro:<password>@127.0.0.1:5433/dedoduro?sslmode=disable'
make check
```

The tests need the compose Postgres up, with the `dedoduro_template` database that
`compose/initdb` creates. `.env.example` has the same URL; use your `POSTGRES_PASSWORD` in it.
They make one scratch database per test from it. Without `TEST_DATABASE_URL`, the tests that
need Postgres skip themselves.

## Container image

The `Dockerfile` builds `dedodurod` for amd64 and arm64 on a musl target. The image runs as a
non-root user, listens on port 8080 and reads its config from `/etc/dedoduro/dedodurod.toml`. It
checks itself against `/healthz` on that port, so a different `bind` port needs a matching
`healthcheck` override in compose.

`deploy/compose.example.yaml` runs it next to the Postgres image and SeaweedFS. Keep real secrets
out of the compose file. It expects these files in the same folder, with your values in place of
the placeholders:

- `dedodurod.toml`: the server config, with `public_url = "https://<your-host>"`,
  `database_url_file = "/run/secrets/database_url"` and the `[storage]` section below.
- `database_url.secret`: `postgres://dedoduro:<password>@postgres:5432/dedoduro?sslmode=disable`
- `postgres.env`: `POSTGRES_PASSWORD=<password>`
- `s3.json.secret`: the S3 identity SeaweedFS accepts, shown below.
- `s3_access_key.secret`: `<access key id>`, the same value as in `s3.json.secret`.
- `s3_secret_key.secret`: `<secret access key>`, the same value as in `s3.json.secret`.

Secrets can also come from the environment: `DATABASE_URL`, `S3_ACCESS_KEY_ID`,
`S3_SECRET_ACCESS_KEY`, `OIDC_CLIENT_SECRET`, `ARCHIVE_GITHUB_TOKEN` and `ARCHIVE_IDENTITY` each
win over the matching file. For an OIDC provider, either set `OIDC_CLIENT_SECRET` or mount the
secret file into the container and name it in `client_secret_file`; the user with uid 65532 has to
be able to read it.

`s3.json.secret` looks like this:

```json
{
  "identities": [
    {
      "name": "dedoduro",
      "credentials": [{"accessKey": "<access key id>", "secretKey": "<secret access key>"}],
      "actions": ["Admin", "Read", "Write", "List", "Tagging"]
    }
  ]
}
```

The `[storage]` section in `dedodurod.toml` points at the SeaweedFS service and the mounted keys:

```toml
[storage]
endpoint = "http://seaweedfs:8333"
access_key_id_file = "/run/secrets/s3_access_key"
secret_access_key_file = "/run/secrets/s3_secret_key"
quota_bytes = 3000000000
```

The server runs as uid 65532, so give that user read access to the four files mounted into it:

```sh
chown 65532:65532 dedodurod.toml database_url.secret s3_access_key.secret s3_secret_key.secret
chmod 0440 dedodurod.toml database_url.secret s3_access_key.secret s3_secret_key.secret
```

After the first start, create the bucket once:

```sh
docker compose exec seaweedfs sh -c \
  "echo 's3.bucket.create -name dedoduro' | weed shell -master=localhost:9333 -filer=localhost:8888"
```
