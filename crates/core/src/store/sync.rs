use super::delete::title_of;
use super::{CallContext, CoreError, Store, redactor_of, sql};
use crate::entity::record_refs;
use crate::error::UnclearRepository;
use crate::ids::{RecordId, VersionId};
use crate::model::{
    FileChange, NewRecord, ProjectArg, SyncBatch, SyncOutcome, SyncResult, SyncedDocument,
    SyncedDocuments, VersionPatch, normalize_path,
};
use crate::redact::Redactor;
use crate::resolve::{self, normalize_remote, trim_folder};
use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter};
use serde_json::json;
use std::collections::BTreeSet;
use uuid::Uuid;

const ROOT: &str = "docs/superpowers/";
const CURRENT: &str = "current";
const OBSOLETE: &str = "obsolete";

struct Shelf {
    project: RecordId,
    prefix: String,
    redactor: Redactor,
}

struct Document {
    id: RecordId,
    frozen: bool,
    version: VersionId,
    status: Option<String>,
    body: String,
}

#[derive(PartialEq)]
struct Place {
    path: String,
    name: String,
}

struct Entry {
    path: String,
    name: String,
    body: Option<String>,
    keep_existing: bool,
    place: Result<Place, String>,
}

struct Applied {
    record: Option<RecordId>,
    result: SyncResult,
    redacted: Vec<&'static str>,
}

impl Applied {
    fn untouched(record: Option<RecordId>, result: SyncResult) -> Self {
        Self {
            record,
            result,
            redacted: Vec::new(),
        }
    }
}

impl Store {
    pub async fn sync_documents(
        &self,
        ctx: &CallContext,
        batch: SyncBatch,
    ) -> Result<Vec<SyncOutcome>, CoreError> {
        let shelf = self.shelf(ctx).await?;
        let entries: Vec<Entry> = batch
            .changes
            .into_iter()
            .map(|change| entry(&shelf.prefix, change))
            .collect();
        let (waiting, in_turn): (Vec<usize>, Vec<usize>) =
            (0..entries.len()).partition(|&index| waits_for_moves(&entries, index));
        let mut settled = vec![false; entries.len()];
        let mut outcomes: Vec<Option<SyncOutcome>> = entries.iter().map(|_| None).collect();
        for index in in_turn.into_iter().chain(waiting) {
            if settled[index] {
                continue;
            }
            let applied = self
                .apply(ctx, &shelf, &entries, index, &mut settled)
                .await
                .or_else(refused)?;
            settled[index] = true;
            outcomes[index] = Some(SyncOutcome {
                path: entries[index].path.clone(),
                name: entries[index].name.clone(),
                record: applied.record,
                result: applied.result,
                redacted: applied.redacted,
            });
        }
        Ok(outcomes.into_iter().flatten().collect())
    }

    pub async fn synced_documents(
        &self,
        ctx: &CallContext,
        with_obsolete: bool,
    ) -> Result<SyncedDocuments, CoreError> {
        let shelf = self.shelf(ctx).await?;
        let rows = self
            .db
            .query_all_raw(sql(
                "SELECT c.record_id, c.path, c.name, c.status = $3, v.body
                 FROM record_current c
                 JOIN records r ON r.id = c.record_id
                 LEFT JOIN record_versions v
                   ON v.id = r.current_version_id AND (c.status = $2 OR $5)
                 WHERE c.kind = 'document' AND c.project = $1 AND c.status IN ($2, $3)
                   AND c.name IS NOT NULL AND starts_with(c.path, $4)
                 ORDER BY c.path, c.name",
                vec![
                    Uuid::from(shelf.project).into(),
                    CURRENT.into(),
                    OBSOLETE.into(),
                    format!("{}{ROOT}", shelf.prefix).into(),
                    with_obsolete.into(),
                ],
            ))
            .await?;
        let mut documents = Vec::with_capacity(rows.len());
        let mut obsolete_count = 0;
        for row in rows {
            let record: Uuid = row.try_get_by_index(0)?;
            let stored: String = row.try_get_by_index(1)?;
            let name: String = row.try_get_by_index(2)?;
            let obsolete: bool = row.try_get_by_index(3)?;
            let body: Option<String> = row.try_get_by_index(4)?;
            let path = stored[shelf.prefix.len()..].to_string();
            if place_of("", &path, &name).is_err() {
                continue;
            }
            obsolete_count += usize::from(obsolete);
            let Some(body) = body else {
                continue;
            };
            documents.push(SyncedDocument {
                path,
                name,
                record: record.into(),
                redacted: body.contains("[REDACTED:"),
                body,
                obsolete,
            });
        }
        Ok(SyncedDocuments {
            documents,
            obsolete: obsolete_count,
        })
    }

    async fn shelf(&self, ctx: &CallContext) -> Result<Shelf, CoreError> {
        let project =
            resolve::resolve(&self.db, ctx)
                .await?
                .ok_or_else(|| CoreError::NoProject {
                    cwd: ctx.cwd.clone(),
                })?;
        let refs = record_refs::Entity::find()
            .filter(record_refs::Column::RecordId.eq(Uuid::from(project)))
            .filter(record_refs::Column::Kind.is_in(["git", "path"]))
            .all(&self.db)
            .await?;
        let title = title_of(&self.db, project)
            .await?
            .unwrap_or_else(|| project.to_string());
        Ok(Shelf {
            project,
            prefix: prefix_of(ctx, &refs, title)?,
            redactor: redactor_of(&self.db).await?,
        })
    }

    async fn apply(
        &self,
        ctx: &CallContext,
        shelf: &Shelf,
        entries: &[Entry],
        index: usize,
        settled: &mut [bool],
    ) -> Result<Applied, CoreError> {
        let entry = &entries[index];
        let place = match &entry.place {
            Ok(place) => place,
            Err(reason) => {
                let reason = reason.clone();
                return Ok(Applied::untouched(None, SyncResult::Refused { reason }));
            }
        };
        let Some(body) = &entry.body else {
            return self.remove(ctx, shelf, place).await;
        };
        if let Some(document) = self.document_at(shelf, place).await? {
            if entry.keep_existing && differs(shelf, &document, body) {
                return Ok(Applied::untouched(Some(document.id), SyncResult::Kept));
            }
            return self.rewrite(ctx, shelf, document, body).await;
        }
        let Some((source, document)) = self.move_source(shelf, entries, body, settled).await?
        else {
            return self.create(ctx, shelf, place, body).await;
        };
        let patch = VersionPatch {
            path: Some(Some(place.path.clone())),
            name: Some(Some(place.name.clone())),
            status: revived(&document),
            body: Some(body.clone()),
            ..VersionPatch::default()
        };
        let written = self.edit(ctx, document.id, document.version, patch).await?;
        settled[source] = true;
        Ok(Applied {
            record: Some(document.id),
            result: SyncResult::Moved {
                from_path: entries[source].path.clone(),
                from_name: entries[source].name.clone(),
            },
            redacted: written.redacted,
        })
    }

    async fn create(
        &self,
        ctx: &CallContext,
        shelf: &Shelf,
        place: &Place,
        body: &str,
    ) -> Result<Applied, CoreError> {
        let input = NewRecord {
            kind: "document".to_string(),
            project: ProjectArg::Id(shelf.project),
            path: Some(place.path.clone()),
            name: Some(place.name.clone()),
            title: None,
            status: None,
            r#type: None,
            body: body.to_string(),
            data: json!({}),
            tags: Vec::new(),
            refs: Vec::new(),
            links: Vec::new(),
            distinct: false,
        };
        let written = self.add(ctx, input).await?;
        Ok(Applied {
            record: Some(written.id),
            result: SyncResult::Added,
            redacted: written.redacted,
        })
    }

    async fn rewrite(
        &self,
        ctx: &CallContext,
        shelf: &Shelf,
        document: Document,
        body: &str,
    ) -> Result<Applied, CoreError> {
        if document.frozen {
            return Ok(frozen(shelf, &document, body));
        }
        let patch = VersionPatch {
            status: revived(&document),
            body: Some(body.to_string()),
            ..VersionPatch::default()
        };
        let written = self.edit(ctx, document.id, document.version, patch).await?;
        let result = if written.version == document.version {
            SyncResult::Unchanged
        } else {
            SyncResult::Updated
        };
        Ok(Applied {
            record: Some(document.id),
            result,
            redacted: written.redacted,
        })
    }

    async fn remove(
        &self,
        ctx: &CallContext,
        shelf: &Shelf,
        place: &Place,
    ) -> Result<Applied, CoreError> {
        let Some(document) = self.document_at(shelf, place).await? else {
            return Ok(Applied::untouched(None, SyncResult::Missing));
        };
        if document.frozen {
            return Ok(Applied::untouched(Some(document.id), SyncResult::Frozen));
        }
        if document.status.as_deref() == Some(OBSOLETE) {
            return Ok(Applied::untouched(Some(document.id), SyncResult::Unchanged));
        }
        let patch = VersionPatch {
            status: Some(OBSOLETE.to_string()),
            ..VersionPatch::default()
        };
        let written = self.edit(ctx, document.id, document.version, patch).await?;
        Ok(Applied {
            record: Some(document.id),
            result: SyncResult::Obsolete,
            redacted: written.redacted,
        })
    }

    async fn document_at(
        &self,
        shelf: &Shelf,
        place: &Place,
    ) -> Result<Option<Document>, CoreError> {
        let row = self
            .db
            .query_one_raw(sql(
                "SELECT c.record_id, c.frozen, r.current_version_id, c.status, v.body
                 FROM record_current c
                 JOIN records r ON r.id = c.record_id
                 JOIN record_versions v ON v.id = r.current_version_id
                 WHERE c.kind = 'document' AND c.project = $1 AND c.path = $2 AND c.name = $3",
                vec![
                    Uuid::from(shelf.project).into(),
                    shelf.redactor.redact(&place.path).text.into(),
                    shelf.redactor.redact(&place.name).text.into(),
                ],
            ))
            .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        Ok(Some(Document {
            id: row.try_get_by_index::<Uuid>(0)?.into(),
            frozen: row.try_get_by_index(1)?,
            version: row.try_get_by_index::<Uuid>(2)?.into(),
            status: row.try_get_by_index(3)?,
            body: row.try_get_by_index(4)?,
        }))
    }

    async fn move_source(
        &self,
        shelf: &Shelf,
        entries: &[Entry],
        body: &str,
        settled: &[bool],
    ) -> Result<Option<(usize, Document)>, CoreError> {
        let deletions: Vec<(usize, &Place)> = entries
            .iter()
            .enumerate()
            .filter(|(index, entry)| entry.body.is_none() && !settled[*index])
            .filter_map(|(index, entry)| Some((index, entry.place.as_ref().ok()?)))
            .collect();
        if deletions.is_empty() {
            return Ok(None);
        }
        let body = shelf.redactor.redact(body).text;
        for (index, place) in deletions {
            let Some(document) = self.document_at(shelf, place).await? else {
                continue;
            };
            if !document.frozen && document.body == body {
                return Ok(Some((index, document)));
            }
        }
        Ok(None)
    }
}

fn repository(remote: &str) -> String {
    normalize_remote(remote).unwrap_or_else(|| trim_folder(remote.trim()).to_string())
}

fn name_of(repository: &str) -> &str {
    repository
        .rsplit_once('/')
        .map_or(repository, |(_, name)| name)
}

fn prefix_of(
    ctx: &CallContext,
    refs: &[record_refs::Model],
    project: String,
) -> Result<String, UnclearRepository> {
    let of_kind = |kind: &'static str| refs.iter().filter(move |row| row.kind == kind);
    let listed: BTreeSet<String> = of_kind("git").map(|row| repository(&row.value)).collect();
    let Some(remote) = &ctx.git_remote else {
        let folders: BTreeSet<&str> = of_kind("path").map(|row| trim_folder(&row.value)).collect();
        let whole_project = ctx
            .cwd
            .as_deref()
            .is_some_and(|cwd| folders == BTreeSet::from([trim_folder(cwd)]));
        if listed.is_empty() && whole_project {
            return Ok(String::new());
        }
        return Err(UnclearRepository::NoRemote { project });
    };
    let asking = repository(remote);
    if !listed.contains(&asking) {
        return Err(UnclearRepository::NotListed { project });
    }
    let name = name_of(&asking);
    let same_name: Vec<String> = listed
        .iter()
        .filter(|found| name_of(found) == name)
        .cloned()
        .collect();
    if same_name.len() > 1 {
        return Err(UnclearRepository::SameName {
            project,
            refs: same_name,
        });
    }
    if listed.len() < 2 {
        return Ok(String::new());
    }
    Ok(format!("{name}/"))
}

fn entry(prefix: &str, change: FileChange) -> Entry {
    let (path, name, body, keep_existing) = match change {
        FileChange::Present {
            path,
            name,
            body,
            keep_existing,
        } => (path, name, Some(body), keep_existing),
        FileChange::Deleted { path, name } => (path, name, None, false),
    };
    let place = if body.as_deref().is_some_and(|body| body.contains('\0')) {
        Err("the content has a NUL character".to_string())
    } else {
        place_of(prefix, &path, &name)
    };
    Entry {
        path,
        name,
        body,
        keep_existing,
        place,
    }
}

fn place_of(prefix: &str, path: &str, name: &str) -> Result<Place, String> {
    let folder = normalize_path(path)
        .map_err(|error| error.to_string())?
        .unwrap_or_default();
    if !folder.starts_with(ROOT) || !name.ends_with(".md") {
        return Err(format!("only .md files under {ROOT} are synced"));
    }
    let unsafe_character = |c: char| c == '\\' || c.is_control();
    if folder.contains(unsafe_character) {
        return Err("the path may not have a backslash or a control character".to_string());
    }
    if name.starts_with('.') || name.contains('/') || name.contains(unsafe_character) {
        return Err(
            "the file name may not start with a dot or have a slash, a backslash or a control character"
                .to_string(),
        );
    }
    Ok(Place {
        path: format!("{prefix}{folder}"),
        name: name.to_string(),
    })
}

fn waits_for_moves(entries: &[Entry], index: usize) -> bool {
    let entry = &entries[index];
    let Ok(place) = &entry.place else {
        return false;
    };
    entry.body.is_none()
        && !entries.iter().any(|other| {
            other.body.is_some() && other.place.as_ref().is_ok_and(|found| found == place)
        })
}

fn differs(shelf: &Shelf, document: &Document, body: &str) -> bool {
    if document.frozen {
        return false;
    }
    document.status.as_deref() == Some(OBSOLETE)
        || shelf.redactor.redact(body).text != document.body
}

fn frozen(shelf: &Shelf, document: &Document, body: &str) -> Applied {
    let sent = shelf.redactor.redact(body);
    let same = document.status.as_deref() != Some(OBSOLETE) && sent.text == document.body;
    if !same {
        return Applied::untouched(Some(document.id), SyncResult::Frozen);
    }
    Applied {
        record: Some(document.id),
        result: SyncResult::Unchanged,
        redacted: sent.hits,
    }
}

fn revived(document: &Document) -> Option<String> {
    (document.status.as_deref() == Some(OBSOLETE)).then(|| CURRENT.to_string())
}

fn refused(error: CoreError) -> Result<Applied, CoreError> {
    if let CoreError::Db(_) = error {
        return Err(error);
    }
    let reason = error.to_string();
    Ok(Applied::untouched(None, SyncResult::Refused { reason }))
}
