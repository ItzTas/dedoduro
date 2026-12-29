use dedoduro_core::archive::{
    ArchivedEvent, ArchivedLink, ArchivedRecord, ArchivedRef, ArchivedVersion, Group, Month,
};
use dedoduro_core::files::lower_hex;
use dedoduro_core::ids::{RecordId, TokenId, VersionId};
use dedoduro_core::model::{Author, Reference, Tag};
use dedoduro_core::secret::Secret;
use dedodurod::archive::markdown;
use dedodurod::archive::seal::Keys;
use serde_json::{Value, json};
use time::macros::datetime;

const FORMAT_1: &str = include_str!("fixtures/format1.md");
const SERVER_IDENTITY: &str = concat!(
    "AGE-SECRET-KEY-",
    "PQ-18H4APYN042QMCC6ATHRMS5SE6M5S3V27KR20F6WVTSY9EN4DU9ZQ0GNCAS"
);
const RECOVERY_IDENTITY: &str = concat!(
    "AGE-SECRET-KEY-",
    "PQ-13FYH33SULNT9EFFY3MJMLWZJHMMTR9FPKCVA3H67H4TW7LC3MGHQXXCXMU"
);

fn id<T: std::str::FromStr<Err: std::fmt::Debug>>(last: &str) -> T {
    format!("01939a4e-0000-7000-8000-0000000000{last}")
        .parse()
        .unwrap()
}

fn author() -> Author {
    Author {
        token: id::<TokenId>("01"),
        label: "laptop".to_owned(),
        session: Some("session-1".to_owned()),
        agent: Some("reviewer".to_owned()),
    }
}

fn record() -> ArchivedRecord {
    let first = ArchivedVersion {
        id: id::<VersionId>("c1"),
        record_id: id::<RecordId>("b1"),
        created_at: datetime!(2026-12-19 23:59:59.123456 UTC),
        author: author(),
        path: None,
        name: None,
        title: Some("First title".to_owned()),
        status: None,
        type_name: None,
        body: "first body".to_owned(),
        data: Value::Null,
    };
    let second = ArchivedVersion {
        id: id::<VersionId>("c2"),
        created_at: datetime!(2026-12-21 09:30 UTC),
        path: Some("docs/notes.md".to_owned()),
        name: Some("notes.md".to_owned()),
        title: Some("Second title".to_owned()),
        status: Some("done".to_owned()),
        type_name: Some("note".to_owned()),
        body: "```rust\nfn main() {}\n```".to_owned(),
        data: json!({"size": 10}),
        ..first.clone()
    };
    ArchivedRecord {
        id: id("b1"),
        kind: "task".to_owned(),
        project: Some(id("a0")),
        created_at: datetime!(2026-12-19 23:59:59.123456 UTC),
        author: author(),
        pinned: true,
        frozen: true,
        claude_session: Some("claude-1".to_owned()),
        current_version: second.id,
        tags: vec![Tag {
            key: "area".to_owned(),
            value: "a:b".to_owned(),
        }],
        refs: vec![ArchivedRef {
            reference: Reference {
                kind: "commit".to_owned(),
                value: "abc123".to_owned(),
                extra: Some(json!({"repository": "owner/name"})),
            },
            from_case: true,
        }],
        links: vec![ArchivedLink {
            kind: "blocks".to_owned(),
            to: id("b2"),
            author: author(),
            created_at: datetime!(2026-12-21 08:00 UTC),
        }],
        events: vec![ArchivedEvent {
            at: datetime!(2026-12-21 09:00 UTC),
            author: author(),
            action: "status".to_owned(),
            detail: Some(json!({"from": "todo", "to": "done"})),
        }],
        versions: vec![first, second],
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

fn keys() -> Keys {
    let recovery: age::pq::Identity = RECOVERY_IDENTITY.parse().unwrap();
    Keys::new(
        &Secret::new(SERVER_IDENTITY.to_owned()),
        &recovery.to_public().to_string(),
    )
    .unwrap()
}

#[test]
fn a_format_1_file_reads_and_writes_back_byte_for_byte() {
    let group = group(Some(id("a0")));

    assert_eq!(markdown::parse(FORMAT_1).unwrap(), (group, vec![record()]));
    assert_eq!(markdown::render(group, &[record()]).unwrap(), FORMAT_1);
}

#[test]
fn files_keep_their_names_and_hashes() {
    let keys = keys();

    assert_eq!(
        keys.records_path(group(Some(id("a0")))),
        "records/d4416302f0d4fd81c874b24d152d84d7b07ddd7b4477a9f3afcbca5eac601e13.md.zst.age"
    );
    assert_eq!(
        keys.records_path(group(None)),
        "records/764f0fb1d52fb6d63fbf4d835a74f4f65f320378a6c1b70dc1c778cc7984e6b5.md.zst.age"
    );
    assert_eq!(
        keys.file_path(id("c1")),
        "files/47b3dccface34a68cc2b134ab28526f5980d150ac6116b087ea8d2677917cdbd.zst.age"
    );
    assert_eq!(
        lower_hex(keys.content_hash(b"a file")),
        "aaa374efed56984779430121752197db345ae594cf14a3d7a7829db107faec99"
    );
}
