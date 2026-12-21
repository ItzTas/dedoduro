use crate::entity::reminder_deliveries;
use crate::error::CoreError;
use crate::ids::RecordId;
use crate::kinds::{self, InvalidData, KindDef, ReminderData, Repeat, Who};
use crate::schedule::{self, TimeZone};
use crate::store::sql;
use sea_orm::ActiveValue::Set;
use sea_orm::{ConnectionTrait, DbErr, EntityTrait, FromQueryResult, TryInsertResult};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::OffsetDateTime;
use uuid::Uuid;

pub(crate) const WAITING: &str = "waiting";
pub(crate) const COMPLETED_ACTION: &str = "reminder_completed";

const AT: &str = "CASE WHEN c.kind = 'reminder' THEN (v.data->>'at')::timestamptz END";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    Desktop,
    Inbox,
}

impl Channel {
    const ALL: [Channel; 2] = [Channel::Desktop, Channel::Inbox];

    fn name(self) -> &'static str {
        match self {
            Self::Desktop => "desktop",
            Self::Inbox => "inbox",
        }
    }

    fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|channel| channel.name() == name)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DueReminder {
    pub id: RecordId,
    pub project: Option<String>,
    pub title: String,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    pub who: Who,
    pub repeat: Option<Repeat>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OccurrenceProject {
    pub id: RecordId,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Occurrence {
    pub reminder: RecordId,
    #[serde(with = "time::serde::rfc3339")]
    pub occurrence: OffsetDateTime,
    pub project: Option<OccurrenceProject>,
    pub title: String,
    pub who: Who,
    pub delivered: Vec<Channel>,
}

#[derive(FromQueryResult)]
struct DueRow {
    id: Uuid,
    project: Option<String>,
    title: String,
    at: OffsetDateTime,
    who: String,
    repeat: Option<String>,
}

#[derive(FromQueryResult)]
struct OccurrenceRow {
    id: Uuid,
    project_id: Option<Uuid>,
    project_name: Option<String>,
    title: String,
    at: OffsetDateTime,
    who: String,
    delivered: Vec<String>,
}

fn decode<T: serde::de::DeserializeOwned>(name: &str) -> Result<T, CoreError> {
    serde_json::from_value(Value::String(name.to_string()))
        .map_err(|error| DbErr::Json(error.to_string()).into())
}

fn refused_anchor(kind: &KindDef) -> CoreError {
    CoreError::InvalidData(InvalidData {
        kind: kind.name.clone(),
        errors: vec![
            "anchor is set by the server; leave it out, or send back the stored one".to_string(),
        ],
        fields: kinds::fields(kind),
    })
}

pub(crate) fn settle(
    kind: &KindDef,
    data: &Value,
    previous: Option<&Value>,
    zone: &TimeZone,
) -> Result<Value, CoreError> {
    let mut reminder: ReminderData =
        serde_json::from_value(data.clone()).map_err(|error| DbErr::Json(error.to_string()))?;
    let earlier =
        previous.and_then(|value| serde_json::from_value::<ReminderData>(value.clone()).ok());
    let stored = earlier.as_ref().and_then(|earlier| earlier.anchor);
    if reminder.anchor.is_some() && reminder.anchor != stored {
        return Err(refused_anchor(kind));
    }
    let kept = earlier
        .filter(|earlier| earlier.repeat == reminder.repeat)
        .and_then(|earlier| earlier.anchor);
    reminder.anchor = match kept {
        Some(anchor) => Some(anchor),
        None => Some(zone.anchor_of(reminder.at)?),
    };
    Ok(serde_json::to_value(&reminder).map_err(|error| DbErr::Json(error.to_string()))?)
}

pub(crate) struct Completion {
    pub data: Value,
    pub occurrence: OffsetDateTime,
    pub next: OffsetDateTime,
}

pub(crate) fn complete(
    data: &Value,
    zone: &TimeZone,
    now: OffsetDateTime,
) -> Result<Option<Completion>, CoreError> {
    let mut reminder: ReminderData =
        serde_json::from_value(data.clone()).map_err(|error| DbErr::Json(error.to_string()))?;
    let Some(repeat) = reminder.repeat else {
        return Ok(None);
    };
    let occurrence = reminder.at;
    let anchor = match reminder.anchor {
        Some(anchor) => anchor,
        None => zone.anchor_of(occurrence)?,
    };
    let next = schedule::next(anchor, repeat, zone, now.max(occurrence))?;
    reminder.at = next;
    let data = serde_json::to_value(&reminder).map_err(|error| DbErr::Json(error.to_string()))?;
    Ok(Some(Completion {
        data,
        occurrence,
        next,
    }))
}

pub async fn due<C: ConnectionTrait>(
    db: &C,
    project: Option<RecordId>,
    now: OffsetDateTime,
) -> Result<Vec<DueReminder>, CoreError> {
    let statement = format!(
        "SELECT r.id, p.title AS project, COALESCE(c.title, c.name, '(untitled)') AS title,
                {AT} AS at, v.data->>'who' AS who, v.data->>'repeat' AS repeat
         FROM record_current c
         JOIN records r ON r.id = c.record_id
         JOIN record_versions v ON v.id = r.current_version_id
         LEFT JOIN record_current p ON p.record_id = r.project
         WHERE c.kind = 'reminder' AND c.category = 'open'
           AND {AT} <= $1 AND ($2::uuid IS NULL OR r.project = $2)
         ORDER BY at, r.id"
    );
    let rows = DueRow::find_by_statement(sql(
        &statement,
        vec![now.into(), project.map(Uuid::from).into()],
    ))
    .all(db)
    .await?;
    rows.into_iter()
        .map(|row| {
            Ok(DueReminder {
                id: row.id.into(),
                project: row.project,
                title: row.title,
                at: row.at,
                who: decode(&row.who)?,
                repeat: row.repeat.as_deref().map(decode).transpose()?,
            })
        })
        .collect()
}

pub async fn schedule<C: ConnectionTrait>(
    db: &C,
    until: OffsetDateTime,
) -> Result<Vec<Occurrence>, CoreError> {
    let statement = format!(
        "SELECT q.id, q.project_id, q.project_name, q.title, q.at, q.who,
                ARRAY(SELECT d.channel FROM reminder_deliveries d
                      WHERE d.reminder_id = q.id AND d.occurrence = q.at
                      ORDER BY d.channel) AS delivered
         FROM (
           SELECT r.id, p.record_id AS project_id, p.title AS project_name,
                  COALESCE(c.title, c.name, '(untitled)') AS title,
                  {AT} AS at, v.data->>'who' AS who
           FROM record_current c
           JOIN records r ON r.id = c.record_id
           JOIN record_versions v ON v.id = r.current_version_id
           LEFT JOIN record_current p ON p.record_id = r.project
           WHERE c.kind = 'reminder' AND c.category = 'open'
         ) q
         WHERE q.at <= $1
         ORDER BY q.at, q.id"
    );
    let rows = OccurrenceRow::find_by_statement(sql(&statement, vec![until.into()]))
        .all(db)
        .await?;
    let mut occurrences = Vec::with_capacity(rows.len());
    for row in rows {
        let delivered: Vec<Channel> = row
            .delivered
            .iter()
            .filter_map(|name| Channel::named(name))
            .collect();
        if Channel::ALL
            .iter()
            .all(|channel| delivered.contains(channel))
        {
            continue;
        }
        let project = match (row.project_id, row.project_name) {
            (Some(id), Some(name)) => Some(OccurrenceProject {
                id: id.into(),
                name,
            }),
            _ => None,
        };
        occurrences.push(Occurrence {
            reminder: row.id.into(),
            occurrence: row.at,
            project,
            title: row.title,
            who: decode(&row.who)?,
            delivered,
        });
    }
    Ok(occurrences)
}

pub async fn delivered<C: ConnectionTrait>(
    db: &C,
    reminder: RecordId,
    occurrence: OffsetDateTime,
    channel: Channel,
    now: OffsetDateTime,
) -> Result<bool, CoreError> {
    let exists = db
        .query_one_raw(sql(
            "SELECT 1 FROM records WHERE id = $1 AND kind = 'reminder'",
            vec![Uuid::from(reminder).into()],
        ))
        .await?;
    if exists.is_none() {
        return Err(CoreError::NotFound(reminder));
    }
    let row = reminder_deliveries::ActiveModel {
        reminder_id: Set(reminder.into()),
        occurrence: Set(occurrence),
        channel: Set(channel.name().to_string()),
        delivered_at: Set(now),
    };
    let inserted = reminder_deliveries::Entity::insert(row)
        .on_conflict_do_nothing()
        .exec(db)
        .await?;
    Ok(matches!(inserted, TryInsertResult::Inserted(_)))
}
