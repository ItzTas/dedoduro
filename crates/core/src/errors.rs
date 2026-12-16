use crate::error::CoreError;
use crate::ids::RecordId;
use crate::model::{ErrorMatch, VersionPatch};
use crate::store::{Writer, lock_record, revise, sql};
use regex::{Captures, Regex};
use sea_orm::ConnectionTrait;
use std::collections::BTreeSet;
use std::sync::LazyLock;
use time::OffsetDateTime;
use uuid::Uuid;

pub const DUPLICATE_THRESHOLD: f32 = 0.7;

const MAX_MATCHES: usize = 3;
const MAX_CANDIDATES: i64 = 20;

fn pattern(source: &str) -> Regex {
    Regex::new(source).expect("the pattern is a constant")
}

static UUID: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r"(?i)\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b")
});
static TIMESTAMP: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r"(?i)\d{4}-\d{2}-\d{2}[t ]\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:z|[+-]\d{2}:?\d{2})?")
});
static CLOCK: LazyLock<Regex> = LazyLock::new(|| pattern(r"\b\d{2}:\d{2}:\d{2}\b"));
static PATH: LazyLock<Regex> =
    LazyLock::new(|| pattern(r#"(^|[\s'"(=\[:])(?:~/|/[^/\s'"():,;<>\]])[^\s'"():,;<>\]]*"#));
static QUOTED: LazyLock<Regex> =
    LazyLock::new(|| pattern(r#"(?:^|[^\w])'([^']*)'|"([^"]*)"|`([^`]*)`"#));
static CODE: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r"\b(?:(?:status|code|errno|exit|sqlstate|http)[\s:=]*\d+|[0-9a-z_]*\d[0-9a-z_]*)\b")
});
static DIGITS: LazyLock<Regex> = LazyLock::new(|| pattern(r"\d+"));
static HEX_PREFIXED: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?i)\b0x[0-9a-f]+\b"));
static HEX_RUN: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?i)\b[0-9a-f]{7,}\b"));
static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r"(?i)((?:status|code|errno|exit|sqlstate|http)[\s:=]*\d+)|[0-9a-z_]+")
});

pub fn normalize_message(message: &str) -> String {
    let text = UUID.replace_all(message, "<uuid>");
    let text = TIMESTAMP.replace_all(&text, "<time>");
    let text = CLOCK.replace_all(&text, "<time>");
    let text = PATH.replace_all(&text, "${1}<path>");
    let text = HEX_PREFIXED.replace_all(&text, "<hex>");
    let text = HEX_RUN.replace_all(&text, |found: &Captures| hex_or_word(&found[0]));
    let text = TOKEN.replace_all(&text, |found: &Captures| number_or_token(found));
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn number_or_token(found: &Captures) -> String {
    let token = &found[0];
    if found.get(1).is_some() {
        return token.to_string();
    }
    if token.bytes().all(|byte| byte.is_ascii_digit()) {
        return "<n>".to_string();
    }
    let code = token.starts_with(|first: char| first.is_ascii_uppercase())
        && token.bytes().any(|byte| byte.is_ascii_digit());
    if code {
        return token.to_string();
    }
    DIGITS.replace_all(token, "<n>").into_owned()
}

fn hex_or_word(run: &str) -> String {
    let mixed = run.bytes().any(|byte| byte.is_ascii_digit())
        && run.bytes().any(|byte| byte.is_ascii_alphabetic());
    if mixed {
        return "<hex>".to_string();
    }
    run.to_string()
}

pub fn salient_compatible(left: &BTreeSet<String>, right: &BTreeSet<String>) -> bool {
    left.is_subset(right) || right.is_subset(left)
}

pub fn salient_tokens(normalized: &str) -> BTreeSet<String> {
    let quoted = QUOTED
        .captures_iter(normalized)
        .filter_map(|found| found.iter().skip(1).flatten().next())
        .map(|content| content.as_str().to_string());
    let codes = CODE
        .find_iter(normalized)
        .filter(|found| {
            found
                .as_str()
                .bytes()
                .any(|byte| byte.is_ascii_alphabetic())
        })
        .map(|found| found.as_str().to_string());
    quoted.chain(codes).collect()
}

pub async fn find_duplicates<C: ConnectionTrait>(
    db: &C,
    message: &str,
) -> Result<Vec<ErrorMatch>, CoreError> {
    let normalized = normalize_message(message);
    let wanted = salient_tokens(&normalized);
    let rows = db
        .query_all_raw(sql(
            "SELECT c.record_id, p.title, c.title, c.status, c.trgm_text,
                    COALESCE((SELECT array_agg(COALESCE(s.title, split_part(sv.body, E'\\n', 1)) ORDER BY s.updated_at DESC)
                              FROM links l
                              JOIN record_current s ON s.record_id = l.from_id
                              JOIN records sr ON sr.id = s.record_id
                              JOIN record_versions sv ON sv.id = sr.current_version_id
                              WHERE l.to_id = c.record_id AND l.kind = 'solves'
                                AND s.status = 'works'), '{}'),
                    (SELECT l.created_at
                       FROM links l
                       JOIN record_current s ON s.record_id = l.from_id
                      WHERE l.to_id = c.record_id AND l.kind = 'solves'
                        AND s.status = 'works'
                      ORDER BY s.updated_at DESC
                      LIMIT 1)
             FROM record_current c
             LEFT JOIN record_current p ON p.record_id = c.project
             WHERE c.kind = 'error' AND similarity(c.trgm_text, $1) >= $2::real
             ORDER BY similarity(c.trgm_text, $1) DESC, c.updated_at DESC
             LIMIT $3",
            vec![
                normalized.into(),
                DUPLICATE_THRESHOLD.into(),
                MAX_CANDIDATES.into(),
            ],
        ))
        .await?;
    let mut matches = Vec::with_capacity(MAX_MATCHES);
    for row in rows {
        let candidate: String = row.try_get_by_index(4)?;
        if !salient_compatible(&salient_tokens(&candidate), &wanted) {
            continue;
        }
        let id: Uuid = row.try_get_by_index(0)?;
        matches.push(ErrorMatch {
            id: id.into(),
            project: row.try_get_by_index(1)?,
            title: row.try_get_by_index(2)?,
            status: row.try_get_by_index(3)?,
            working_solutions: row.try_get_by_index(5)?,
            solved_at: row.try_get_by_index(6)?,
        });
        if matches.len() == MAX_MATCHES {
            break;
        }
    }
    Ok(matches)
}

pub(crate) async fn refresh_status(writer: &mut Writer, error: RecordId) -> Result<(), CoreError> {
    let record = lock_record(&writer.txn, error).await?;
    if record.frozen {
        return Ok(());
    }
    let row = writer
        .txn
        .query_one_raw(sql(
            "SELECT status FROM record_current WHERE record_id = $1",
            vec![Uuid::from(error).into()],
        ))
        .await?
        .ok_or(CoreError::NotFound(error))?;
    let current: Option<String> = row.try_get_by_index(0)?;
    let wanted = computed_status(&writer.txn, error).await?;
    if current.as_deref() == Some("ignored") || current.as_deref() == Some(wanted) {
        return Ok(());
    }
    let patch = VersionPatch {
        status: Some(wanted.to_string()),
        ..VersionPatch::default()
    };
    revise(writer, &record, patch).await?;
    Ok(())
}

pub(crate) async fn computed_status<C: ConnectionTrait>(
    db: &C,
    error: RecordId,
) -> Result<&'static str, CoreError> {
    let row = db
        .query_one_raw(sql(
            "SELECT EXISTS (
                 SELECT 1 FROM links l JOIN record_current s ON s.record_id = l.from_id
                 WHERE l.to_id = $1 AND l.kind = 'solves' AND s.status = 'works')",
            vec![Uuid::from(error).into()],
        ))
        .await?
        .ok_or(CoreError::NotFound(error))?;
    let solved: bool = row.try_get_by_index(0)?;
    Ok(if solved { "solved" } else { "open" })
}

pub async fn seen<C: ConnectionTrait>(
    db: &C,
    error: RecordId,
) -> Result<(u32, Option<OffsetDateTime>), CoreError> {
    let row = db
        .query_one_raw(sql(
            "SELECT count(*), max((v.data->>'occurred_at')::timestamptz)
             FROM links l
             JOIN records r ON r.id = l.from_id
             JOIN record_versions v ON v.id = r.current_version_id
             WHERE l.to_id = $1 AND l.kind = 'seen_again'",
            vec![Uuid::from(error).into()],
        ))
        .await?
        .ok_or(CoreError::NotFound(error))?;
    let count: i64 = row.try_get_by_index(0)?;
    let last: Option<OffsetDateTime> = row.try_get_by_index(1)?;
    Ok((u32::try_from(count).unwrap_or(u32::MAX), last))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    #[test]
    fn normalize_message_strips_paths_numbers_hex_uuids_times() {
        let normalized = normalize_message(
            "ERROR 2026-12-03T14:22:05Z at 08:41:57 job 7C1F2A90-3B4E-4D5F-8A6B-1C2D3E4F5A6B \
             in /home/ana/src/main.rs:31:20 and ~/work/lib.rs line 42, commit 3f9c2a7d41be at 0xdeadBEEF \
             with 7 retries: error[E0382] TS2339 exit status 137 (SQLSTATE: 23505) HTTP 503 on db1 and web_1",
        );

        assert_eq!(
            normalized,
            "error <time> at <time> job <uuid> in <path>:<n>:<n> and <path> line <n>, commit <hex> at <hex> with <n> retries: error[e0382] ts2339 exit status 137 (sqlstate: 23505) http 503 on db<n> and web_<n>"
        );
    }

    #[test]
    fn salient_tokens_are_quoted_contents_and_codes() {
        let normalized = normalize_message(
            "error[E0382]: borrow of `Config` in 'src/a.rs' at \"db1\" exit status 137 http 503 on /srv/x:12 retry 3",
        );

        assert_eq!(
            salient_tokens(&normalized),
            tokens(&[
                "config",
                "src/a.rs",
                "db<n>",
                "e0382",
                "status 137",
                "http 503"
            ])
        );
        assert!(salient_tokens("plain message <path>:<n>").is_empty());
    }

    #[test]
    fn salient_sets_match_when_one_contains_the_other() {
        let small = tokens(&["a"]);
        let large = tokens(&["a", "b"]);

        assert!(salient_compatible(&small, &large));
        assert!(salient_compatible(&large, &small));
        assert!(salient_compatible(&BTreeSet::new(), &large));
        assert!(!salient_compatible(&tokens(&["a", "c"]), &large));
    }
}
