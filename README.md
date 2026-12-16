# dedoduro

A diary for you and your coding agents, served over MCP. Agents write logs, notes, errors and
their fixes, tasks and session handoffs into one Postgres database. You read it back from the
terminal with `dedo`, and the next agent session picks up where the last one stopped.

- `dedodurod`: the server. MCP lives at `/mcp`, a JSON API at `/api/v1`, both behind bearer tokens.
- `dedo`: the command line. It logs in, shows the project panel, searches, lists, builds reports
  and runs the Claude Code hooks.
- `plugin/`: a Claude Code plugin that connects the two.

## Run the server

You need Postgres with the `pg_trgm`, `unaccent`, `pg_textsearch` and `vector` extensions. For
development, `compose.yaml` starts one on `127.0.0.1:5433`:

```sh
cp .env.example .env   # then set POSTGRES_PASSWORD
make up
```

Write a config file for the server:

```toml
bind = "127.0.0.1:8080"
public_url = "http://127.0.0.1:8080"
database_url_file = "/path/to/file/holding/the/database/url"
```

`DATABASE_URL` in the environment works instead of `database_url_file`. Then:

```sh
export DEDODUROD_CONFIG=/path/to/dedodurod.toml
cargo run -p dedodurod -- serve                       # migrates, then listens
cargo run -p dedodurod -- token create --label laptop # prints the token once
```

## Log in

```sh
cargo build
export PATH="$PWD/target/debug:$PATH"
dedo login --server http://127.0.0.1:8080   # paste the token when asked
dedo status                                  # the panel for the current folder
```

The token goes to the system keyring, not to a file. `dedo logout` removes it.

## Claude Code plugin

`dedo` has to be on your `PATH`, because the plugin's hooks and its auth header call it. Set the
server address, then load the plugin:

```sh
export DEDODURO_URL=http://127.0.0.1:8080
claude --plugin-dir plugin
```

What it adds:

- The MCP server `dedoduro`, authenticated with the token from `dedo login`.
- A `PreToolUse` hook that adds the session id, folder and git remote to every dedoduro tool
  call, so the server knows which project and which session wrote a record.
- A `SessionStart` hook that prints the project panel into the agent's context.
- A `Stop` hook that asks for a handoff once, when the session wrote records and left none.
- A skill that tells the agent when to write a log, a note, an error and its solution, and the
  handoff.

A folder matches a project by its path or its git remote. Add a `project` record to register one.
Without a match, the agent writes to the personal diary only when it passes `project: none`.

## Develop

```sh
export TEST_DATABASE_URL=postgres://dedoduro:<password>@127.0.0.1:5433/postgres
make check
```

Without `TEST_DATABASE_URL`, the tests that need Postgres skip themselves.
