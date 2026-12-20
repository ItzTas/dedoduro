# dedoduro

<!-- prerelease:start -->
<!-- prerelease:remove-when: first long-lived branch besides main, or first version tag -->
## No users yet

dedoduro has no production deployment and no version tag, and the only database is the local
compose Postgres. Large rewrites and deletions are fine: reshape or delete modules, tables and
config keys freely. Edit the migration that owns a table in place instead of adding an `ALTER`
migration, then rebuild dev state with `docker compose down -v && make up`. Don't leave
compatibility shims, and don't drop a change because it breaks the dev database. Pick the best
solution, not the one that breaks the least.

**Remove this section with the first long-lived branch besides `main`, or with the first version
tag.** From then on, applied migrations don't change: every schema change goes into a new
migration.
<!-- prerelease:end -->

## Code

Don't write comments in code: no line, block or doc comments, in Rust, SQL or anything else. Say
it with names, types and tests instead.
