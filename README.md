# dedoduro

A diary for you and your coding agents, served over MCP. Agents write logs, notes, errors and
their fixes, tasks and session handoffs into one Postgres database. You read it back from the
terminal with `dedo`, and the next agent session picks up where the last one stopped.

- `dedodurod`: the server. MCP lives at `/mcp`, a JSON API at `/api/v1`, both behind bearer tokens.
- `dedo`: the command line. It logs in, shows the project panel, searches, lists, builds reports
  and runs the Claude Code hooks.
- `plugin/`: a Claude Code plugin that connects the two.

## Build

No image is published yet, so build from source with a Rust toolchain (`rust-toolchain.toml` pins it):

```sh
cargo build --release -p dedodurod      # the server, at target/release/dedodurod
cargo install --path crates/cli         # the dedo command
```

## Run the server

The server needs Postgres 18 with the `pg_trgm`, `unaccent`, `pg_textsearch` and `vector`
extensions. For development, `compose.yaml` starts one on `127.0.0.1:5433`. It builds the image
from a `postgres-search` Dockerfile that has to sit next to this repository
(`build.context: ../../Dockerfiles/postgres-search`), and `compose/initdb` creates the
`dedoduro_template` database with the extensions installed.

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

`DATABASE_URL` in the environment works instead of `database_url_file`; `.env.example` has a
value for the compose database. Then:

```sh
export DEDODUROD_CONFIG=/path/to/dedodurod.toml
dedodurod migrate                  # `serve` also migrates, but `token create` does not
dedodurod token create --label laptop   # prints the token once
dedodurod serve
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

The plugin adds the MCP server `dedoduro`, which authenticates with the token from `dedo login`.
Four hooks call `dedo`. Before each dedoduro tool call, one adds the session id, folder and git
remote, so the server knows which project and session wrote a record. At session start, one puts
the project panel into the agent's context. At stop, one asks for a handoff, once, if the session
wrote records and left none. When the session ends, one closes its session record. A skill tells
the agent when to write each kind of record.

A folder matches a project by its path or its git remote. Add a `project` record to register one.
Without a match, the agent writes to the personal diary only when it passes `project: none`.

## Develop

```sh
export TEST_DATABASE_URL='postgres://dedoduro:<password>@127.0.0.1:5433/dedoduro?sslmode=disable'
make check
```

The tests need the compose Postgres up, with the `dedoduro_template` database that
`compose/initdb` creates. `.env.example` has the same URL; use your `POSTGRES_PASSWORD` in it. They make one scratch database per test from it. Without
`TEST_DATABASE_URL`, the tests that need Postgres skip themselves.

## Container image

The `Dockerfile` builds `dedodurod` for amd64 and arm64 on a musl target. The image runs as a
non-root user, listens on port 8080 and reads its config from `/etc/dedoduro/dedodurod.toml`. It
checks itself against `/healthz` on that port, so a different `bind` port needs a matching `healthcheck` override in compose.

`deploy/compose.example.yaml` shows it next to the Postgres image, with the config file and the
file named by `database_url_file` mounted read-only. Fill in the placeholders first. The server
runs as uid 65532, so give that user read access to both mounted files, for example with
`chown 65532:65532` and `chmod 0440`.
