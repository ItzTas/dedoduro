use dedoduro_core::archive::{ArchivedRecord, ArchivedVersion, Group, MonthError};
use dedoduro_core::ids::RecordId;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use thiserror::Error;
use time::format_description::well_known::Rfc3339;

const FORMAT: u64 = 1;
const FENCE: char = '`';
const BLOCK_FENCE: usize = 3;
const BODY_FENCE: usize = 4;

#[derive(Debug, Error)]
pub enum MarkdownError {
    #[error("the file has no header block")]
    NoHeader,
    #[error("the file has format {0}, which this version cannot read")]
    UnknownFormat(u64),
    #[error("a fenced block is not closed")]
    UnclosedBlock,
    #[error("a fenced block is out of place")]
    UnexpectedBlock,
    #[error("the file does not hold as many records or versions as it says")]
    CountMismatch,
    #[error("a fenced block holds invalid JSON")]
    Json(#[from] serde_json::Error),
    #[error("the header month is invalid")]
    Month(#[from] MonthError),
}

#[derive(Deserialize)]
struct Format {
    format: u64,
}

#[derive(Serialize, Deserialize)]
struct Header {
    format: u64,
    project: Option<RecordId>,
    month: String,
    records: usize,
}

struct Block<'a> {
    info: &'a str,
    content: &'a str,
}

pub fn render(group: Group, records: &[ArchivedRecord]) -> Result<String, serde_json::Error> {
    let header = serde_json::to_string(&Header {
        format: FORMAT,
        project: group.project,
        month: group.month.to_string(),
        records: records.len(),
    })?;
    let mut text = format!("# Diary, {}\n", group.month);
    push_block(&mut text, BLOCK_FENCE, "json", &header);
    for record in records {
        push_record(&mut text, record)?;
    }
    Ok(text)
}

fn push_record(text: &mut String, record: &ArchivedRecord) -> Result<(), serde_json::Error> {
    let title = record
        .versions
        .iter()
        .find(|version| version.id == record.current_version)
        .and_then(|version| version.title.as_deref());
    let heading = match title {
        Some(title) => format!("{}: {title}", record.kind),
        None => record.kind.clone(),
    };
    push_heading(text, "##", &heading);
    let mut fields = serde_json::to_value(record)?;
    fields["versions"] = record.versions.len().into();
    push_json(text, &fields)?;
    for version in &record.versions {
        push_version(text, version)?;
    }
    Ok(())
}

fn push_version(text: &mut String, version: &ArchivedVersion) -> Result<(), serde_json::Error> {
    let created = version
        .created_at
        .format(&Rfc3339)
        .map_err(serde::ser::Error::custom)?;
    push_heading(text, "###", &created);
    let mut fields = serde_json::to_value(version)?;
    if let Value::Object(fields) = &mut fields {
        fields.remove("body");
    }
    push_json(text, &fields)?;
    let fence = BODY_FENCE.max(longest_run(&version.body) + 1);
    push_block(text, fence, "text", &version.body);
    Ok(())
}

fn push_heading(text: &mut String, level: &str, heading: &str) {
    let heading = heading.replace(char::is_control, " ");
    text.push_str(&format!("\n{level} {heading}\n"));
}

fn push_json(text: &mut String, value: &Value) -> Result<(), serde_json::Error> {
    push_block(
        text,
        BLOCK_FENCE,
        "json",
        &serde_json::to_string_pretty(value)?,
    );
    Ok(())
}

fn push_block(text: &mut String, fence: usize, info: &str, content: &str) {
    let fence = FENCE.to_string().repeat(fence);
    text.push_str(&format!("\n{fence}{info}\n{content}\n{fence}\n"));
}

fn longest_run(body: &str) -> usize {
    body.split(|character| character != FENCE)
        .map(str::len)
        .max()
        .unwrap_or_default()
}

pub fn parse(text: &str) -> Result<(Group, Vec<ArchivedRecord>), MarkdownError> {
    let mut blocks = blocks(text)?.into_iter().peekable();
    let header = blocks
        .next()
        .filter(|block| block.info == "json")
        .ok_or(MarkdownError::NoHeader)?;
    let (group, expected) = header_of(header.content)?;
    let mut records: Vec<(usize, ArchivedRecord)> = Vec::new();
    while let Some(block) = blocks.next() {
        if block.info != "json" {
            return Err(MarkdownError::UnexpectedBlock);
        }
        let Some(body) = blocks.next_if(|next| next.info == "text") else {
            records.push(read_record(block.content)?);
            continue;
        };
        let (_, record) = records.last_mut().ok_or(MarkdownError::UnexpectedBlock)?;
        record
            .versions
            .push(read_version(block.content, body.content)?);
    }
    let complete = records.len() == expected
        && records
            .iter()
            .all(|(versions, record)| record.versions.len() == *versions);
    if !complete {
        return Err(MarkdownError::CountMismatch);
    }
    let records = records.into_iter().map(|(_, record)| record).collect();
    Ok((group, records))
}

fn header_of(content: &str) -> Result<(Group, usize), MarkdownError> {
    let Format { format } = serde_json::from_str(content)?;
    if format != FORMAT {
        return Err(MarkdownError::UnknownFormat(format));
    }
    let header: Header = serde_json::from_str(content)?;
    let group = Group {
        project: header.project,
        month: header.month.parse()?,
    };
    Ok((group, header.records))
}

fn read_record(content: &str) -> Result<(usize, ArchivedRecord), MarkdownError> {
    let mut fields: Map<String, Value> = serde_json::from_str(content)?;
    let versions = fields
        .insert("versions".to_string(), json!([]))
        .and_then(|versions| versions.as_u64())
        .and_then(|versions| usize::try_from(versions).ok())
        .ok_or(MarkdownError::CountMismatch)?;
    Ok((versions, serde_json::from_value(Value::Object(fields))?))
}

fn read_version(content: &str, body: &str) -> Result<ArchivedVersion, serde_json::Error> {
    let mut fields: Map<String, Value> = serde_json::from_str(content)?;
    fields.insert("body".to_string(), body.into());
    serde_json::from_value(Value::Object(fields))
}

fn blocks(text: &str) -> Result<Vec<Block<'_>>, MarkdownError> {
    let mut blocks = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let (line, after) = rest.split_once('\n').unwrap_or((rest, ""));
        let info = line.trim_start_matches(FENCE);
        let length = line.len() - info.len();
        if length < BLOCK_FENCE {
            rest = after;
            continue;
        }
        let closing = format!("\n{}", &line[..length]);
        let (content, tail) = after
            .split_once(closing.as_str())
            .ok_or(MarkdownError::UnclosedBlock)?;
        blocks.push(Block { info, content });
        rest = tail;
    }
    Ok(blocks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dedoduro_core::archive::{ArchivedEvent, ArchivedLink, ArchivedRef, Month};
    use dedoduro_core::ids::{RecordId, TokenId, VersionId};
    use dedoduro_core::model::{Author, Reference, Tag};
    use serde_json::{Value, json};
    use time::macros::datetime;

    fn author() -> Author {
        Author {
            token: TokenId::new(),
            label: "laptop".to_string(),
            session: Some("session".to_string()),
            agent: None,
        }
    }

    fn version(record: RecordId, body: &str) -> ArchivedVersion {
        ArchivedVersion {
            id: VersionId::new(),
            record_id: record,
            created_at: datetime!(2026-12-20 10:00 UTC),
            author: author(),
            path: None,
            name: None,
            title: Some("Review the 50 MB limit".to_string()),
            status: None,
            type_name: None,
            body: body.to_string(),
            data: Value::Null,
        }
    }

    fn record(bodies: &[&str]) -> ArchivedRecord {
        let id = RecordId::new();
        let versions: Vec<_> = bodies.iter().map(|body| version(id, body)).collect();
        ArchivedRecord {
            id,
            kind: "task".to_string(),
            project: None,
            created_at: datetime!(2026-12-19 23:59:59.123456 UTC),
            author: author(),
            pinned: false,
            frozen: false,
            claude_session: None,
            current_version: versions.last().unwrap().id,
            tags: Vec::new(),
            refs: Vec::new(),
            links: Vec::new(),
            events: Vec::new(),
            versions,
        }
    }

    fn group(project: Option<RecordId>) -> Group {
        Group {
            project,
            month: Month {
                year: 2026,
                month: time::Month::December,
            },
        }
    }

    #[test]
    fn any_body_reads_back() {
        let bodies = [
            "",
            "\n",
            "no newline",
            "ends\n",
            "```rust\nfn main() {}\n```\n\n`````\nfive\n`````",
            "````",
            "## task: x\n\n```json\n{\"format\":9}\n```\n",
            "one\r\ntwo\r\n",
            "bell \u{7} escape \u{1b}[0m",
        ];
        for body in bodies {
            let records = vec![record(&[body]), record(&["next"])];

            let text = render(group(None), &records).unwrap();

            assert_eq!(parse(&text).unwrap(), (group(None), records), "{body:?}");
        }
    }

    #[test]
    fn every_field_reads_back() {
        let project = RecordId::new();
        let mut full = record(&["first", "second", "third"]);
        full.project = Some(project);
        full.pinned = true;
        full.frozen = true;
        full.claude_session = Some("claude".to_string());
        full.tags = vec![Tag {
            key: "area".to_string(),
            value: "a:b".to_string(),
        }];
        full.refs = vec![ArchivedRef {
            reference: Reference {
                kind: "commit".to_string(),
                value: "abc123".to_string(),
                extra: Some(json!({"repository": "owner/name", "lines": [1, 2]})),
            },
            from_case: true,
        }];
        full.links = vec![ArchivedLink {
            kind: "blocks".to_string(),
            to: RecordId::new(),
            author: author(),
            created_at: datetime!(2026-12-21 08:00 UTC),
        }];
        full.events = vec![ArchivedEvent {
            at: datetime!(2026-12-21 09:00 UTC),
            author: author(),
            action: "status".to_string(),
            detail: Some(json!({"from": "todo", "to": "done"})),
        }];
        full.versions[1].title = Some("two\n```json\nlines".to_string());
        full.versions[1].path = Some("docs/a.md".to_string());
        full.versions[1].name = Some("a".to_string());
        full.versions[1].status = Some("done".to_string());
        full.versions[1].type_name = Some("note".to_string());
        full.versions[1].data =
            json!({"size": 10, "ratio": 2.0 / 3.0 * 1.0e-40, "body": "not the body"});
        full.current_version = full.versions[1].id;
        let records = vec![full];

        let text = render(group(Some(project)), &records).unwrap();

        assert_eq!(parse(&text).unwrap(), (group(Some(project)), records));
    }

    #[test]
    fn headings_name_the_group_the_records_and_the_versions() {
        let mut untitled = record(&["a"]);
        untitled.versions[0].title = None;
        let records = vec![record(&["b"]), untitled];

        let text = render(group(None), &records).unwrap();

        let headings: Vec<&str> = text.lines().filter(|line| line.starts_with('#')).collect();
        assert_eq!(
            headings,
            [
                "# Diary, 2026-12",
                "## task: Review the 50 MB limit",
                "### 2026-12-20T10:00:00Z",
                "## task",
                "### 2026-12-20T10:00:00Z",
            ]
        );
        assert!(
            text.contains("{\"format\":1,\"project\":null,\"month\":\"2026-12\",\"records\":2}")
        );
    }

    #[test]
    fn another_format_is_refused() {
        let text = render(group(None), &[])
            .unwrap()
            .replace("\"format\":1", "\"format\":2");

        assert!(matches!(parse(&text), Err(MarkdownError::UnknownFormat(2))));
    }

    #[test]
    fn cut_file_is_refused() {
        let mut fenced = record(&["````\nfenced\n````", ""]);
        fenced.versions[0].title = None;
        let records = vec![record(&["first", "second"]), fenced, record(&["last\n"])];
        let text = render(group(None), &records).unwrap();
        let whole = (group(None), records);

        for (cut, _) in text.char_indices() {
            if let Ok(read) = parse(&text[..cut]) {
                assert_eq!(read, whole, "cut at {cut}");
            }
        }
    }
}
