use crate::error::CoreError;
use crate::ids::RecordId;
use crate::model::{CallContext, ProjectArg};
use sea_orm::{ConnectionTrait, DbBackend, Statement};
use uuid::Uuid;

fn sql(text: &str, values: Vec<sea_orm::Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, text, values)
}

pub fn normalize_remote(url: &str) -> Option<String> {
    let url = url.trim();
    let (host, path) = match url.split_once("://") {
        Some((_, rest)) => rest.split_once('/')?,
        None => match url.split_once(':') {
            Some((host, path)) if !host.contains('/') => (host, path),
            _ => url.split_once('/').filter(|(host, _)| host.contains('.'))?,
        },
    };
    let host = host.rsplit_once('@').map_or(host, |(_, host)| host);
    let host = match host.split_once(':') {
        Some((host, _)) => host,
        None => host,
    };
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    if host.is_empty() || path.is_empty() {
        return None;
    }
    Some(format!("{}/{path}", host.to_lowercase()))
}

fn trim_folder(path: &str) -> &str {
    path.trim_end_matches('/')
}

fn inside(folder: &str, cwd: &str) -> bool {
    let folder = trim_folder(folder);
    let cwd = trim_folder(cwd);
    !folder.is_empty()
        && cwd
            .strip_prefix(folder)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

struct Candidate {
    id: Uuid,
    title: String,
    folder: Option<usize>,
    git: bool,
}

fn winners(found: Vec<Candidate>) -> Vec<Candidate> {
    let best = found.iter().filter_map(|candidate| candidate.folder).max();
    let mut winners: Vec<Candidate> = found
        .into_iter()
        .filter(|candidate| candidate.git || (best.is_some() && candidate.folder == best))
        .collect();
    winners.sort_by_key(|candidate| candidate.id);
    winners
}

async fn candidates<C: ConnectionTrait>(
    conn: &C,
    cwd: Option<&str>,
    remote: Option<&str>,
) -> Result<Vec<Candidate>, CoreError> {
    let remote = remote.and_then(normalize_remote);
    let rows = conn
        .query_all_raw(sql(
            "SELECT c.record_id, COALESCE(c.title, ''), f.kind, f.value
             FROM record_refs f JOIN record_current c ON c.record_id = f.record_id
             WHERE c.kind = 'project' AND f.kind IN ('path', 'git')",
            vec![],
        ))
        .await?;
    let mut found: Vec<Candidate> = Vec::new();
    for row in rows {
        let id: Uuid = row.try_get_by_index(0)?;
        let title: String = row.try_get_by_index(1)?;
        let kind: String = row.try_get_by_index(2)?;
        let value: String = row.try_get_by_index(3)?;
        let (folder, git) = match kind.as_str() {
            "path" if cwd.is_some_and(|cwd| inside(&value, cwd)) => {
                (Some(trim_folder(&value).len()), false)
            }
            "git" if remote.is_some() && normalize_remote(&value) == remote => (None, true),
            _ => continue,
        };
        match found.iter_mut().find(|candidate| candidate.id == id) {
            Some(candidate) => {
                candidate.folder = candidate.folder.max(folder);
                candidate.git |= git;
            }
            None => found.push(Candidate {
                id,
                title,
                folder,
                git,
            }),
        }
    }
    Ok(found)
}

async fn remembered<C: ConnectionTrait>(
    conn: &C,
    session: &str,
    cwd: &str,
) -> Result<Option<Uuid>, CoreError> {
    let row = conn
        .query_one_raw(sql(
            "SELECT project FROM session_choices WHERE session = $1 AND cwd = $2",
            vec![session.into(), cwd.into()],
        ))
        .await?;
    Ok(row.map(|row| row.try_get_by_index(0)).transpose()?)
}

pub async fn remember<C: ConnectionTrait>(
    conn: &C,
    session: &str,
    cwd: &str,
    project: RecordId,
) -> Result<(), CoreError> {
    conn.execute_raw(sql(
        "INSERT INTO session_choices (session, cwd, project) VALUES ($1, $2, $3)
         ON CONFLICT (session, cwd) DO UPDATE SET project = excluded.project",
        vec![session.into(), cwd.into(), Uuid::from(project).into()],
    ))
    .await?;
    Ok(())
}

async fn from_context<C: ConnectionTrait>(
    conn: &C,
    ctx: &CallContext,
) -> Result<Option<RecordId>, CoreError> {
    let no_project = || CoreError::NoProject {
        cwd: ctx.cwd.clone(),
    };
    let session = ctx.author.session.as_deref();
    if let (Some(session), Some(cwd)) = (session, ctx.cwd.as_deref())
        && let Some(project) = remembered(conn, session, cwd).await?
    {
        return Ok(Some(project.into()));
    }
    let mut winners =
        winners(candidates(conn, ctx.cwd.as_deref(), ctx.git_remote.as_deref()).await?);
    match winners.len() {
        0 => Err(no_project()),
        1 => Ok(Some(winners.remove(0).id.into())),
        _ => Err(CoreError::AmbiguousProject {
            candidates: winners
                .into_iter()
                .map(|candidate| (candidate.id.into(), candidate.title))
                .collect(),
        }),
    }
}

async fn by_id<C: ConnectionTrait>(conn: &C, id: RecordId) -> Result<RecordId, CoreError> {
    let row = conn
        .query_one_raw(sql(
            "SELECT 1 FROM records WHERE id = $1 AND kind = 'project'",
            vec![Uuid::from(id).into()],
        ))
        .await?;
    row.map(|_| id).ok_or(CoreError::NotFound(id))
}

async fn by_name<C: ConnectionTrait>(conn: &C, name: &str) -> Result<RecordId, CoreError> {
    let row = conn
        .query_one_raw(sql(
            "SELECT record_id FROM record_current WHERE kind = 'project' AND lower(title) = lower($1)",
            vec![name.into()],
        ))
        .await?;
    let Some(row) = row else {
        return Err(unknown_project(conn, name).await?);
    };
    Ok(Uuid::into(row.try_get_by_index(0)?))
}

async fn unknown_project<C: ConnectionTrait>(conn: &C, name: &str) -> Result<CoreError, CoreError> {
    let rows = conn
        .query_all_raw(sql(
            "SELECT title FROM record_current WHERE kind = 'project' AND title IS NOT NULL
             ORDER BY title LIMIT 20",
            vec![],
        ))
        .await?;
    let known = rows
        .iter()
        .map(|row| row.try_get_by_index(0))
        .collect::<Result<Vec<String>, _>>()?;
    Ok(CoreError::UnknownProject {
        name: name.to_string(),
        known,
    })
}

async fn remember_choice<C: ConnectionTrait>(
    conn: &C,
    ctx: &CallContext,
    project: RecordId,
) -> Result<(), CoreError> {
    let (Some(session), Some(cwd)) = (ctx.author.session.as_deref(), ctx.cwd.as_deref()) else {
        return Ok(());
    };
    let tied = winners(candidates(conn, Some(cwd), ctx.git_remote.as_deref()).await?);
    let ambiguous = tied.len() > 1 && tied.iter().any(|c| c.id == Uuid::from(project));
    if !ambiguous {
        return Ok(());
    }
    remember(conn, session, cwd, project).await
}

pub async fn resolve_arg<C: ConnectionTrait>(
    conn: &C,
    ctx: &CallContext,
    arg: &ProjectArg,
) -> Result<Option<RecordId>, CoreError> {
    let project = match arg {
        ProjectArg::None => return Ok(None),
        ProjectArg::FromContext => return from_context(conn, ctx).await,
        ProjectArg::Id(id) => by_id(conn, *id).await?,
        ProjectArg::Named(name) => by_name(conn, name).await?,
    };
    remember_choice(conn, ctx, project).await?;
    Ok(Some(project))
}

pub async fn resolve<C: ConnectionTrait>(
    conn: &C,
    ctx: &CallContext,
) -> Result<Option<RecordId>, CoreError> {
    resolve_arg(conn, ctx, &ctx.project).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_remote_forms() {
        for url in [
            "git@github.com:x/y.git",
            "https://github.com/x/y",
            "https://github.com/x/y.git/",
            "ssh://git@github.com/x/y",
            "ssh://git@GitHub.com:22/x/y.git",
            "https://user:token@github.com/x/y",
            "github.com/x/y",
            "GitHub.com/x/y.git/",
        ] {
            let normalized = normalize_remote(url);
            assert_eq!(normalized.as_deref(), Some("github.com/x/y"), "{url}");
            assert_eq!(normalize_remote(&normalized.clone().unwrap()), normalized);
        }
        for url in [
            "",
            "foo/bar",
            "my.app",
            "/home/me/repo",
            "file:///home/me/repo",
            "https://github.com",
        ] {
            assert_eq!(normalize_remote(url), None, "{url}");
        }
    }

    #[test]
    fn folders_match_at_segment_boundaries() {
        assert!(inside("~/Workspace/a", "~/Workspace/a"));
        assert!(inside("~/Workspace/a/", "~/Workspace/a/src/"));
        assert!(!inside("~/Workspace/a", "~/Workspace/abc"));
        assert!(!inside("/", "~/Workspace"));
    }
}
