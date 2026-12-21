use crate::error::CoreError;
use crate::store::sql;
use sea_orm::{ConnectionTrait, DbErr};

pub async fn quota_used(db: &impl ConnectionTrait) -> Result<u64, CoreError> {
    let row = db
        .query_one_raw(sql(
            "SELECT COALESCE(sum((v.data ->> 'size')::bigint), 0)::bigint FROM record_versions v JOIN records r ON r.id = v.record_id WHERE r.kind = 'file'",
            vec![],
        ))
        .await?
        .ok_or_else(|| DbErr::Custom("the quota query returned no row".into()))?;
    let used: i64 = row.try_get_by_index(0)?;
    Ok(u64::try_from(used).unwrap_or(0))
}

pub async fn queue_deletion(db: &impl ConnectionTrait, keys: &[String]) -> Result<(), CoreError> {
    if keys.is_empty() {
        return Ok(());
    }
    db.execute_raw(sql(
        "INSERT INTO blob_deletions (key) SELECT unnest($1::text[]) ON CONFLICT (key) DO NOTHING",
        vec![keys.to_vec().into()],
    ))
    .await?;
    Ok(())
}

pub async fn due_deletions(
    db: &impl ConnectionTrait,
    limit: u32,
) -> Result<Vec<String>, CoreError> {
    let rows = db
        .query_all_raw(sql(
            "SELECT key FROM blob_deletions ORDER BY attempts, queued_at, key LIMIT $1",
            vec![i64::from(limit).into()],
        ))
        .await?;
    let mut keys = Vec::with_capacity(rows.len());
    for row in rows {
        keys.push(row.try_get_by_index(0)?);
    }
    Ok(keys)
}

pub async fn deleted(db: &impl ConnectionTrait, key: &str) -> Result<(), CoreError> {
    db.execute_raw(sql(
        "DELETE FROM blob_deletions WHERE key = $1",
        vec![key.into()],
    ))
    .await?;
    Ok(())
}

pub async fn deletion_failed(
    db: &impl ConnectionTrait,
    key: &str,
    error: &str,
) -> Result<(), CoreError> {
    db.execute_raw(sql(
        "UPDATE blob_deletions SET attempts = attempts + 1, last_error = $2 WHERE key = $1",
        vec![key.into(), error.into()],
    ))
    .await?;
    Ok(())
}
