use crate::error::CoreError;
use crate::ids::RecordId;
use crate::model::{CallContext, Category, ProjectArg, Tag};
use crate::store::{Query, Scope, Store, sql};
use sea_orm::{ConnectionTrait, FromQueryResult, TransactionTrait};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use time::OffsetDateTime;
use uuid::Uuid;

const LIST_LIMIT: i64 = 50;
const RRF_K: f64 = 60.0;
const DROPPED_FACTOR: f64 = 0.5;
const PINNED_FACTOR: f64 = 1.1;
const TRIGRAM_THRESHOLD: &str = "0.3";
const SNIPPET_CHARS: usize = 160;
const SNIPPET_LEAD: usize = 40;
pub(crate) const NOT_A_HOOK_RUN: &str =
    "NOT EXISTS (SELECT 1 FROM record_versions run WHERE run.id = r.current_version_id
    AND r.kind = 'test_run' AND run.data->>'recorded_by' = 'hook')";

pub(crate) fn leave_hook_runs_out(filters: &mut Query, kind: Option<&str>) {
    if kind != Some("test_run") {
        filters.conditions.push(NOT_A_HOOK_RUN.to_string());
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SearchQuery {
    pub query: String,
    pub project: Option<ProjectArg>,
    pub kind: Option<String>,
    pub tags: Vec<Tag>,
    pub since: Option<OffsetDateTime>,
    pub until: Option<OffsetDateTime>,
    pub status: Option<Category>,
    pub history: bool,
    pub limit: u32,
}

impl Default for SearchQuery {
    fn default() -> Self {
        Self {
            query: String::new(),
            project: None,
            kind: None,
            tags: Vec::new(),
            since: None,
            until: None,
            status: None,
            history: false,
            limit: 10,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Hit {
    pub id: RecordId,
    pub kind: String,
    pub project: Option<String>,
    pub title: Option<String>,
    pub status: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
    pub snippet: String,
    pub link: String,
    pub via_comment: bool,
    pub working_solution: Option<String>,
}

#[derive(FromQueryResult)]
struct Candidate {
    target: Uuid,
    source: Uuid,
    pinned: bool,
    dropped: bool,
}

#[derive(FromQueryResult)]
struct HitRow {
    record_id: Uuid,
    kind: String,
    project: Option<String>,
    title: Option<String>,
    status: Option<String>,
    updated_at: OffsetDateTime,
    text: String,
    working_solution: Option<String>,
}

struct Found {
    source: Uuid,
    position: usize,
    via_comment: bool,
    pinned: bool,
    dropped: bool,
}

pub fn rrf(lists: &[Vec<RecordId>], k: f64) -> Vec<(RecordId, f64)> {
    let mut scores: Vec<(RecordId, f64)> = Vec::new();
    let mut index: HashMap<RecordId, usize> = HashMap::new();
    for list in lists {
        for (position, id) in list.iter().enumerate() {
            let score = 1.0 / (k + position as f64 + 1.0);
            match index.get(id) {
                Some(&at) => scores[at].1 += score,
                None => {
                    index.insert(*id, scores.len());
                    scores.push((*id, score));
                }
            }
        }
    }
    scores.sort_by(|left, right| right.1.total_cmp(&left.1).then(right.0.cmp(&left.0)));
    scores
}

struct Ranking {
    kind: &'static str,
    joins: &'static str,
    condition: &'static str,
    order: &'static str,
}

const EXACT: Ranking = Ranking {
    kind: "exact",
    joins: "JOIN record_refs rr ON rr.record_id = m.record_id",
    condition: "rr.value = $1",
    order: "m.updated_at DESC, m.record_id DESC",
};

const BM25_PT: Ranking = Ranking {
    kind: "bm25",
    joins: "",
    condition: "(m.search_text <@> to_bm25query($1::text, 'record_current_bm25_pt')) < 0",
    order: "m.search_text <@> to_bm25query($1::text, 'record_current_bm25_pt')",
};

const BM25_EN: Ranking = Ranking {
    kind: "bm25",
    joins: "",
    condition: "(m.search_text <@> to_bm25query($1::text, 'record_current_bm25_en')) < 0",
    order: "m.search_text <@> to_bm25query($1::text, 'record_current_bm25_en')",
};

const TRIGRAM: Ranking = Ranking {
    kind: "trigram",
    joins: "",
    condition: "$1 <% m.trgm_text",
    order: "word_similarity($1, m.trgm_text) DESC, m.updated_at DESC",
};

const HISTORY: Ranking = Ranking {
    kind: "history",
    joins: "JOIN records mr ON mr.id = m.record_id
            JOIN record_versions hv ON hv.record_id = m.record_id",
    condition: "hv.id <> mr.current_version_id AND (hv.body ILIKE $2 OR hv.title ILIKE $2)",
    order: "hv.created_at DESC, m.record_id DESC",
};

fn like_pattern(text: &str) -> String {
    let escaped = text
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    format!("%{escaped}%")
}

fn fold(character: char) -> char {
    match character {
        'á' | 'à' | 'â' | 'ã' | 'ä' => 'a',
        'é' | 'è' | 'ê' | 'ë' => 'e',
        'í' | 'ì' | 'î' | 'ï' => 'i',
        'ó' | 'ò' | 'ô' | 'õ' | 'ö' => 'o',
        'ú' | 'ù' | 'û' | 'ü' => 'u',
        'ç' => 'c',
        other => other,
    }
}

fn folded(text: &str) -> Vec<char> {
    text.chars()
        .map(|character| fold(character.to_lowercase().next().unwrap_or(character)))
        .collect()
}

fn find_term(haystack: &[char], term: &[char]) -> Option<usize> {
    if term.is_empty() || term.len() > haystack.len() {
        return None;
    }
    haystack
        .windows(term.len())
        .position(|window| window == term)
}

fn snippet(text: &str, query: &str) -> String {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let characters: Vec<char> = flat.chars().collect();
    let haystack = folded(&flat);
    let first = query
        .split_whitespace()
        .filter_map(|word| find_term(&haystack, &folded(word)))
        .min();
    let start = first.map_or(0, |at| at.saturating_sub(SNIPPET_LEAD));
    let end = (start + SNIPPET_CHARS).min(characters.len());
    let excerpt: String = characters[start..end].iter().collect();
    let head = if start > 0 { "..." } else { "" };
    let tail = if end < characters.len() { "..." } else { "" };
    format!("{head}{excerpt}{tail}")
}

impl Store {
    pub async fn search(
        &self,
        ctx: &CallContext,
        search: SearchQuery,
    ) -> Result<Vec<Hit>, CoreError> {
        let text = search.query.trim();
        if text.is_empty() {
            return Err(CoreError::InvalidArgument(
                "query must not be empty".to_string(),
            ));
        }
        let scope = match &search.project {
            Some(arg) => self.scope(ctx, arg).await?,
            None => Scope::Everywhere,
        };
        let limit = search.limit.clamp(1, LIST_LIMIT as u32) as usize;
        let txn = self.db.begin().await?;
        txn.execute_raw(sql(
            "SELECT set_config('pg_trgm.word_similarity_threshold', $1, true)",
            vec![TRIGRAM_THRESHOLD.into()],
        ))
        .await?;
        let mut rankings = vec![&EXACT, &BM25_PT, &BM25_EN, &TRIGRAM];
        if search.history {
            rankings.push(&HISTORY);
        }
        let mut lists = Vec::with_capacity(rankings.len());
        let mut found: HashMap<RecordId, Found> = HashMap::new();
        let mut exact_ids: Vec<RecordId> = Vec::new();
        for ranking in rankings {
            let exact = ranking.kind == "exact";
            let rows = ranked(&txn, ranking, scope, &search, text).await?;
            let mut list: Vec<RecordId> = Vec::with_capacity(rows.len());
            for row in rows {
                let id = RecordId::from(row.target);
                if list.contains(&id) {
                    continue;
                }
                remember(&mut found, id, list.len(), &row);
                if exact {
                    exact_ids.push(id);
                }
                list.push(id);
            }
            lists.push(list);
        }
        let mut merged = rrf(&lists, RRF_K);
        for (id, score) in &mut merged {
            let entry = &found[id];
            if entry.dropped {
                *score *= DROPPED_FACTOR;
            }
            if entry.pinned {
                *score *= PINNED_FACTOR;
            }
        }
        merged.sort_by(|left, right| {
            exact_ids
                .contains(&right.0)
                .cmp(&exact_ids.contains(&left.0))
                .then(right.1.total_cmp(&left.1))
                .then(right.0.cmp(&left.0))
        });
        merged.truncate(limit);
        let pairs: Vec<Value> = merged
            .iter()
            .map(
                |(id, _)| json!({"target": id.to_string(), "source": found[id].source.to_string()}),
            )
            .collect();
        let mut rows: HashMap<Uuid, HitRow> = HitRow::find_by_statement(sql(
            "SELECT c.record_id, c.kind, pr.title AS project,
                    COALESCE(c.title, NULLIF(split_part(tv.body, E'\\n', 1), '')) AS title,
                    c.status, c.updated_at,
                    COALESCE(NULLIF(sv.body, ''), s.search_text) AS text,
                    (SELECT COALESCE(ss.title, split_part(ssv.body, E'\\n', 1))
                       FROM links l
                       JOIN record_current ss ON ss.record_id = l.from_id
                       JOIN records ssr ON ssr.id = ss.record_id
                       JOIN record_versions ssv ON ssv.id = ssr.current_version_id
                      WHERE c.kind = 'error' AND l.to_id = c.record_id AND l.kind = 'solves'
                        AND ss.status = 'works'
                      ORDER BY ss.updated_at DESC LIMIT 1) AS working_solution
             FROM jsonb_to_recordset($1::jsonb) AS p(target uuid, source uuid)
             JOIN record_current c ON c.record_id = p.target
             JOIN records tr ON tr.id = c.record_id
             JOIN record_versions tv ON tv.id = tr.current_version_id
             JOIN record_current s ON s.record_id = p.source
             JOIN records sr ON sr.id = p.source
             JOIN record_versions sv ON sv.id = sr.current_version_id
             LEFT JOIN record_current pr ON pr.record_id = c.project",
            vec![Value::Array(pairs).into()],
        ))
        .all(&txn)
        .await?
        .into_iter()
        .map(|row| (row.record_id, row))
        .collect();
        txn.commit().await?;
        Ok(merged
            .into_iter()
            .filter_map(|(id, _)| {
                let row = rows.remove(&Uuid::from(id))?;
                Some(Hit {
                    id,
                    kind: row.kind,
                    project: row.project,
                    title: row.title,
                    status: row.status,
                    updated_at: row.updated_at,
                    snippet: snippet(&row.text, text),
                    link: format!("dedoduro://{id}"),
                    via_comment: found[&id].via_comment,
                    working_solution: row.working_solution,
                })
            })
            .collect())
    }
}

fn remember(found: &mut HashMap<RecordId, Found>, id: RecordId, position: usize, row: &Candidate) {
    let via_comment = row.source != row.target;
    let better = match found.get(&id) {
        None => true,
        Some(known) => {
            position < known.position
                || (position == known.position && known.via_comment && !via_comment)
        }
    };
    if !better {
        return;
    }
    found.insert(
        id,
        Found {
            source: row.source,
            position,
            via_comment,
            pinned: row.pinned,
            dropped: row.dropped,
        },
    );
}

async fn ranked<C: ConnectionTrait>(
    conn: &C,
    ranking: &Ranking,
    scope: Scope,
    search: &SearchQuery,
    text: &str,
) -> Result<Vec<Candidate>, CoreError> {
    let mut filters = Query::default();
    filters.bind(text.to_string());
    if ranking.kind == "history" {
        filters.bind(like_pattern(text));
    }
    filters.project(scope);
    if let Some(kind) = &search.kind {
        filters.filter("c.kind = {}", kind.clone());
    }
    if let Some(status) = search.status {
        filters.filter("c.category = {}::status_category", status);
    }
    leave_hook_runs_out(&mut filters, search.kind.as_deref());
    filters.tags(&search.tags);
    filters.window(search.since, search.until);
    filters.conditions.insert(0, ranking.condition.to_string());
    let statement = format!(
        "SELECT c.record_id AS target, m.record_id AS source, c.pinned, COALESCE(c.category = 'dropped', false) AS dropped
         FROM record_current m
         {}
         LEFT JOIN links l ON l.from_id = m.record_id AND l.kind = 'comments_on'
         JOIN record_current c ON c.record_id = COALESCE(l.to_id, m.record_id)
         JOIN records r ON r.id = c.record_id
         WHERE {}
         ORDER BY {}
         LIMIT {LIST_LIMIT}",
        ranking.joins,
        filters.sql(),
        ranking.order
    );
    Ok(
        Candidate::find_by_statement(sql(&statement, filters.values))
            .all(conn)
            .await?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rrf_rewards_presence_in_several_lists() {
        let (a, b, c) = (RecordId::new(), RecordId::new(), RecordId::new());

        let merged = rrf(&[vec![a, b], vec![c, b]], 60.0);

        assert_eq!(merged[0].0, b);
        assert!((merged[0].1 - (1.0 / 62.0 + 1.0 / 62.0)).abs() < 1e-12);
        assert_eq!(merged.len(), 3);
    }
}
