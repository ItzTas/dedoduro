use dedoduro_core::archive::{self, ArchiveState, Group};
use dedoduro_core::clock::Clock;
use dedoduro_core::files::{UploadRequest, object_key};
use dedoduro_core::ids::{RecordId, TokenId, VersionId};
use dedoduro_core::migration::migrate;
use dedoduro_core::model::{Author, CallContext, NewRecord, ProjectArg, VersionPatch};
use dedoduro_core::pending::{Action, Approver};
use dedoduro_core::schedule::TimeZone;
use dedoduro_core::secret::Secret;
use dedoduro_core::store::{Store, StoreConfig};
use dedoduro_test_support::TestDb;
use dedodurod::archive::github::GitHubError;
use dedodurod::archive::markdown;
use dedodurod::archive::seal::{Keys, generate};
use dedodurod::archive::{Archive, Pushed, RunError};
use dedodurod::config::ArchiveConfig;
use dedodurod::storage::Storage;
use dedodurod_test_support::github::{FakeGitHub, REPOSITORY, TOKEN};
use dedodurod_test_support::{server_with_archive, storage_unreachable, storage_without_bucket};
use sea_orm::{ConnectionTrait, DbBackend, Statement};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use time::OffsetDateTime;
use time::macros::{datetime, time};

const START: OffsetDateTime = datetime!(2026-11-10 10:00 UTC);
const LATER: OffsetDateTime = datetime!(2026-12-15 10:00 UTC);
const LIMIT: u64 = 1_000_000;
const TOKEN_LABEL: &str = "owner-laptop-label";
const TOKEN_ID: &str = "01939a4e-0000-7000-8000-000000000001";

#[derive(Clone)]
struct Secrets {
    identity: String,
    recovery: String,
}

fn recipient() -> String {
    let file = generate();
    file.expose()
        .lines()
        .find_map(|line| line.strip_prefix("# public key: "))
        .unwrap()
        .to_owned()
}

fn secrets() -> Secrets {
    Secrets {
        identity: generate().expose().to_owned(),
        recovery: recipient(),
    }
}

impl Secrets {
    fn keys(&self) -> Keys {
        Keys::new(&Secret::new(self.identity.clone()), &self.recovery).unwrap()
    }
}

fn archive_with(fake: &FakeGitHub, secrets: &Secrets, max_attachment_bytes: u64) -> Archive {
    let config = ArchiveConfig {
        api: fake.url(),
        repository: REPOSITORY.to_owned(),
        token: Secret::new(TOKEN.to_owned()),
        keys: secrets.keys(),
        times: vec![time!(03:00)],
        time_zone: TimeZone::default(),
        max_attachment_bytes,
    };
    Archive::new(config, Duration::ZERO).unwrap()
}

struct Fixture {
    db: TestDb,
    store: Arc<Store>,
    now: Arc<AtomicI64>,
    clock: Clock,
    fake: FakeGitHub,
    storage: Storage,
    secrets: Secrets,
}

async fn setup() -> Option<Fixture> {
    let db = dedoduro_test_support::database().await?;
    migrate(db.connection()).await.unwrap();
    let now = Arc::new(AtomicI64::new(START.unix_timestamp()));
    let ticks = now.clone();
    let clock: Clock = Arc::new(move || {
        OffsetDateTime::from_unix_timestamp(ticks.load(Ordering::SeqCst)).unwrap()
    });
    let store = Arc::new(Store::new(
        db.connection().clone(),
        clock.clone(),
        StoreConfig::default(),
    ));
    Some(Fixture {
        db,
        store,
        now,
        clock,
        fake: FakeGitHub::start().await,
        storage: Storage::memory(),
        secrets: secrets(),
    })
}

fn ctx() -> CallContext {
    CallContext {
        author: Author {
            token: TOKEN_ID.parse::<TokenId>().unwrap(),
            label: TOKEN_LABEL.to_owned(),
            session: None,
            agent: None,
        },
        cwd: None,
        git_remote: None,
        project: ProjectArg::FromContext,
    }
}

async fn add(store: &Store, value: Value) -> (RecordId, VersionId) {
    let input: NewRecord = serde_json::from_value(value).unwrap();
    let written = store.add(&ctx(), input).await.unwrap();
    (written.id, written.version)
}

async fn edit(store: &Store, (id, base): (RecordId, VersionId), body: &str) {
    let patch: VersionPatch = serde_json::from_value(json!({"body": body})).unwrap();
    store.edit(&ctx(), id, base, patch).await.unwrap();
}

struct File {
    record: RecordId,
    version: VersionId,
}

impl Fixture {
    fn at(&self, moment: OffsetDateTime) {
        self.now.store(moment.unix_timestamp(), Ordering::SeqCst);
    }

    async fn note(&self, title: &str) -> (RecordId, VersionId) {
        add(
            &self.store,
            json!({"kind": "note", "project": "none", "title": title, "body": format!("body of {title}")}),
        )
        .await
    }

    async fn file(&self, name: &str, size: usize, in_bucket: bool) -> File {
        let request = UploadRequest::New {
            project: ProjectArg::None,
            path: None,
            name: name.to_owned(),
            mime: "application/octet-stream".to_owned(),
            attach_to: None,
        };
        let ticket = self
            .store
            .request_upload(&ctx(), request, u64::MAX)
            .await
            .unwrap();
        let claim = self
            .store
            .start_upload(ticket.id, ticket.token.expose())
            .await
            .unwrap();
        let written = self
            .store
            .finish_upload(claim, size as u64, u64::MAX, Vec::new())
            .await
            .unwrap();
        if in_bucket {
            let key = object_key(written.id, written.version);
            self.storage
                .put_bytes(&key, contents(name, size).into())
                .await
                .unwrap();
        }
        File {
            record: written.id,
            version: written.version,
        }
    }

    async fn sql(&self, statement: String) {
        self.db
            .connection()
            .execute_raw(Statement::from_string(DbBackend::Postgres, statement))
            .await
            .unwrap();
    }

    async fn delete(&self, record: RecordId) {
        self.sql(format!(
            "INSERT INTO tokens (id, label, hash, created_at) VALUES ('{TOKEN_ID}', '{TOKEN_LABEL}', '\\x00', now())"
        ))
        .await;
        let pending = self
            .store
            .request(&ctx(), Action::Delete { record })
            .await
            .unwrap();
        self.store
            .approve(pending.id, Approver::Container)
            .await
            .unwrap();
    }

    fn archive(&self) -> Archive {
        archive_with(&self.fake, &self.secrets, LIMIT)
    }

    async fn run_with(
        &self,
        archive: &Archive,
        storage: Option<&Storage>,
    ) -> Result<Pushed, RunError> {
        archive
            .run(self.db.connection(), storage, (self.clock)(), &self.clock)
            .await
    }

    async fn run(&self, archive: &Archive) -> Result<Pushed, RunError> {
        self.run_with(archive, Some(&self.storage)).await
    }

    async fn pushed(&self, archive: &Archive) -> Pushed {
        self.run(archive).await.unwrap()
    }

    async fn state(&self) -> ArchiveState {
        archive::state(self.db.connection()).await.unwrap().unwrap()
    }

    async fn saved_paths(&self) -> BTreeSet<String> {
        archive::pushed_files(self.db.connection())
            .await
            .unwrap()
            .into_keys()
            .collect()
    }

    async fn record_paths(&self, keys: &Keys) -> BTreeMap<String, Group> {
        archive::groups(self.db.connection())
            .await
            .unwrap()
            .into_iter()
            .map(|group| (keys.records_path(group), group))
            .collect()
    }

    fn paths(&self) -> BTreeSet<String> {
        self.fake.files().into_keys().collect()
    }

    async fn assert_month_at_head(&self, keys: &Keys, group: Group) {
        let sealed = &self.fake.files()[&keys.records_path(group)];
        let text = String::from_utf8(keys.open(sealed).unwrap()).unwrap();
        let (found, records) = markdown::parse(&text).unwrap();

        assert_eq!(found, group);
        assert_eq!(
            records,
            archive::records(self.db.connection(), group).await.unwrap()
        );
    }
}

fn contents(name: &str, size: usize) -> Vec<u8> {
    name.bytes().cycle().take(size).collect()
}

fn pushed(files: usize, removed: usize, commits: usize, skipped: usize) -> Pushed {
    Pushed {
        files,
        removed,
        commits,
        skipped,
        wait: None,
    }
}

async fn two_months(fixture: &Fixture) -> [(RecordId, VersionId); 2] {
    let november = fixture.note("november").await;
    fixture.at(LATER);
    let december = fixture.note("december").await;
    [november, december]
}

#[tokio::test]
async fn first_run_pushes_every_group_and_attachment() {
    let Some(fixture) = setup().await else {
        return;
    };
    let (project, _) = add(&fixture.store, json!({"kind": "project", "title": "alpha"})).await;
    add(
        &fixture.store,
        json!({"kind": "note", "project": project.to_string(), "title": "inside"}),
    )
    .await;
    let file = fixture.file("photo", 300, true).await;
    two_months(&fixture).await;
    let keys = fixture.secrets.keys();
    let months = fixture.record_paths(&keys).await;
    assert_eq!(months.len(), 3);

    let result = fixture.pushed(&fixture.archive()).await;

    assert_eq!(result, pushed(4, 0, 1, 0));
    let mut expected: BTreeSet<String> = months.keys().cloned().collect();
    expected.insert(keys.file_path(file.version));
    assert_eq!(fixture.paths(), expected);
    assert_eq!(fixture.saved_paths().await, expected);
    for group in months.into_values() {
        fixture.assert_month_at_head(&keys, group).await;
    }
    let attachment = &fixture.fake.files()[&keys.file_path(file.version)];
    assert_eq!(keys.open(attachment).unwrap(), contents("photo", 300));
    let commits = fixture.fake.commits();
    assert_eq!(commits.len(), 1);
    assert_eq!(commits[0].date, LATER);
    let state = fixture.state().await;
    assert!(state.last_commit.is_some());
}

#[tokio::test]
async fn second_run_without_changes_makes_no_commit() {
    let Some(fixture) = setup().await else {
        return;
    };
    two_months(&fixture).await;
    fixture.file("photo", 300, true).await;
    let archive = fixture.archive();
    fixture.pushed(&archive).await;
    fixture.fake.limit_after(0, 60);

    let result = fixture.pushed(&archive).await;

    assert_eq!(result, Pushed::default());
    assert_eq!(fixture.fake.commits().len(), 1);
}

#[tokio::test]
async fn changed_record_pushes_only_its_month() {
    let Some(fixture) = setup().await else {
        return;
    };
    let [november, _] = two_months(&fixture).await;
    let archive = fixture.archive();
    fixture.pushed(&archive).await;
    let before = fixture.fake.files();
    edit(&fixture.store, november, "rewritten").await;

    let result = fixture.pushed(&archive).await;

    assert_eq!(result, pushed(1, 0, 1, 0));
    let keys = fixture.secrets.keys();
    let after = fixture.fake.files();
    let changed: Vec<&String> = after
        .keys()
        .filter(|path| before.get(*path) != after.get(*path))
        .collect();
    let months = fixture.record_paths(&keys).await;
    let (path, group) = months
        .iter()
        .find(|(_, group)| group.month.to_string() == "2026-11")
        .unwrap();
    assert_eq!(changed, [path]);
    fixture.assert_month_at_head(&keys, *group).await;
}

#[tokio::test]
async fn deleted_record_leaves_the_head() {
    let Some(fixture) = setup().await else {
        return;
    };
    fixture.note("kept").await;
    fixture.at(LATER);
    let file = fixture.file("alone", 100, true).await;
    let keys = fixture.secrets.keys();
    let months = fixture.record_paths(&keys).await;
    let archive = fixture.archive();
    fixture.pushed(&archive).await;
    let gone: BTreeSet<String> = months
        .iter()
        .filter(|(_, group)| group.month.to_string() == "2026-12")
        .map(|(path, _)| path.clone())
        .chain([keys.file_path(file.version)])
        .collect();
    let all = fixture.paths();
    fixture.delete(file.record).await;

    let result = fixture.pushed(&archive).await;

    assert_eq!(result, pushed(0, 2, 1, 0));
    let left: BTreeSet<String> = all.difference(&gone).cloned().collect();
    assert_eq!(left.len(), 1);
    assert_eq!(fixture.paths(), left);
    assert_eq!(fixture.saved_paths().await, left);
}

#[tokio::test]
async fn nothing_readable_leaves_the_server() {
    let Some(fixture) = setup().await else {
        return;
    };
    let (project, project_version) = add(
        &fixture.store,
        json!({"kind": "project", "title": "Zanzibarproject"}),
    )
    .await;
    let (record, version) = add(
        &fixture.store,
        json!({"kind": "note", "project": project.to_string(), "title": "Quixoticrecord", "body": "Xylophonebody"}),
    )
    .await;
    let file = fixture.file("Marmaladefile", 200, true).await;

    fixture.pushed(&fixture.archive()).await;

    let mut readable: Vec<String> = [
        "Zanzibarproject",
        "Quixoticrecord",
        "Xylophonebody",
        "Marmaladefile",
        TOKEN_LABEL,
        TOKEN_ID,
    ]
    .map(str::to_owned)
    .into();
    let ids = [
        project.to_string(),
        project_version.to_string(),
        record.to_string(),
        version.to_string(),
        file.record.to_string(),
        file.version.to_string(),
    ];
    for id in ids {
        readable.push(id.replace('-', ""));
        readable.push(id);
    }
    let files = fixture.fake.files();
    assert!(!files.is_empty());
    let mut shown = Vec::new();
    for (path, content) in &files {
        assert!(content.starts_with(b"age-encryption.org/v1"), "{path}");
        shown.push(path.clone());
        shown.push(String::from_utf8_lossy(content).into_owned());
    }
    for commit in fixture.fake.commits() {
        shown.push(format!("{commit:?}"));
    }
    for hidden in &readable {
        assert!(
            shown.iter().all(|text| !text.contains(hidden.as_str())),
            "{hidden}"
        );
    }
}

#[tokio::test]
async fn empty_diary_deletes_nothing_it_did_not_push() {
    let Some(fixture) = setup().await else {
        return;
    };
    fixture.fake.add_file("README.md", b"the diary's archive");
    fixture.fake.add_file("records/other.md.zst.age", b"other");
    fixture.fake.add_file("files/other.zst.age", b"other");
    let before = fixture.fake.files();

    let result = fixture.pushed(&fixture.archive()).await;

    assert_eq!(result, Pushed::default());
    assert_eq!(fixture.fake.files(), before);
    assert!(fixture.fake.commits().is_empty());
}

#[tokio::test]
async fn record_changed_during_a_run_is_pushed_by_the_next_one() {
    let Some(fixture) = setup().await else {
        return;
    };
    let note = fixture.note("moving").await;
    let store = fixture.store.clone();
    fixture
        .fake
        .on_blob(move || async move { edit(&store, note, "written meanwhile").await });
    let archive = fixture.archive();
    fixture.pushed(&archive).await;

    let result = fixture.pushed(&archive).await;

    assert_eq!(result, pushed(1, 0, 1, 0));
    let keys = fixture.secrets.keys();
    for group in fixture.record_paths(&keys).await.into_values() {
        fixture.assert_month_at_head(&keys, group).await;
    }
}

#[tokio::test]
async fn run_cut_off_before_saving_its_state_recovers() {
    let Some(fixture) = setup().await else {
        return;
    };
    two_months(&fixture).await;
    fixture.file("photo", 100, true).await;
    let archive = fixture.archive();
    fixture.pushed(&archive).await;
    let paths = fixture.paths();
    fixture.sql("DELETE FROM archive_files".to_owned()).await;

    let result = fixture.pushed(&archive).await;

    assert_eq!(result, pushed(3, 0, 1, 0));
    assert_eq!(fixture.paths(), paths);
    assert_eq!(fixture.saved_paths().await, paths);
}

#[tokio::test]
async fn another_repository_gets_everything() {
    let Some(fixture) = setup().await else {
        return;
    };
    two_months(&fixture).await;
    fixture.file("photo", 100, true).await;
    fixture.pushed(&fixture.archive()).await;
    let other = FakeGitHub::start().await;

    let result = fixture
        .pushed(&archive_with(&other, &fixture.secrets, LIMIT))
        .await;

    assert_eq!(result, pushed(3, 0, 1, 0));
    let there: BTreeSet<String> = other.files().into_keys().collect();
    assert_eq!(there, fixture.paths());
}

#[tokio::test]
async fn returning_to_a_repository_brings_it_up_to_date() {
    let Some(fixture) = setup().await else {
        return;
    };
    let note = fixture.note("moving").await;
    let archive = fixture.archive();
    fixture.pushed(&archive).await;
    edit(&fixture.store, note, "written for the other repository").await;
    let other = FakeGitHub::start().await;
    fixture
        .pushed(&archive_with(&other, &fixture.secrets, LIMIT))
        .await;

    let result = fixture.pushed(&archive).await;

    assert_eq!(result, pushed(1, 0, 1, 0));
    let keys = fixture.secrets.keys();
    for group in fixture.record_paths(&keys).await.into_values() {
        fixture.assert_month_at_head(&keys, group).await;
    }
}

#[tokio::test]
async fn branch_reset_to_an_older_commit_is_brought_up_to_date() {
    let Some(fixture) = setup().await else {
        return;
    };
    let note = fixture.note("moving").await;
    let archive = fixture.archive();
    fixture.pushed(&archive).await;
    edit(&fixture.store, note, "written before the reset").await;
    fixture.pushed(&archive).await;
    fixture.fake.reset_branch();

    let result = fixture.pushed(&archive).await;

    assert_eq!(result, pushed(1, 0, 1, 0));
    let keys = fixture.secrets.keys();
    for group in fixture.record_paths(&keys).await.into_values() {
        fixture.assert_month_at_head(&keys, group).await;
    }
}

#[tokio::test]
async fn changed_recovery_key_pushes_everything_again() {
    let Some(fixture) = setup().await else {
        return;
    };
    two_months(&fixture).await;
    fixture.file("photo", 100, true).await;
    fixture.pushed(&fixture.archive()).await;
    let before = fixture.fake.files();
    let changed = Secrets {
        recovery: recipient(),
        ..fixture.secrets.clone()
    };

    let result = fixture
        .pushed(&archive_with(&fixture.fake, &changed, LIMIT))
        .await;

    assert_eq!(result, pushed(3, 0, 1, 0));
    let after = fixture.fake.files();
    assert!(after.keys().eq(before.keys()));
    assert!(after.iter().all(|(path, content)| before[path] != *content));
}

#[tokio::test]
async fn changed_identity_replaces_every_file() {
    let Some(fixture) = setup().await else {
        return;
    };
    two_months(&fixture).await;
    fixture.file("photo", 100, true).await;
    fixture.pushed(&fixture.archive()).await;
    let before = fixture.paths();
    let changed = secrets();

    let result = fixture
        .pushed(&archive_with(&fixture.fake, &changed, LIMIT))
        .await;

    assert_eq!(result, pushed(3, 3, 1, 0));
    let after = fixture.paths();
    assert_eq!(after.len(), 3);
    assert!(after.is_disjoint(&before));
    assert_eq!(fixture.saved_paths().await, after);
}

#[derive(Clone, Copy)]
enum Obstacle {
    UnreachableBucket,
    MonthTooLarge,
    AttachmentAboveTheLimit,
    ObjectMissing,
    NoStorage,
}

async fn identity_change_keeps_the_old_copy(obstacle: Obstacle) {
    let Some(fixture) = setup().await else {
        return;
    };
    fixture.note("kept").await;
    let file = fixture.file("photo", 100, true).await;
    let old = fixture.secrets.keys();
    fixture.pushed(&fixture.archive()).await;
    let months = fixture.record_paths(&old).await;
    let old_file = match obstacle {
        Obstacle::MonthTooLarge => months.keys().next().unwrap().clone(),
        _ => old.file_path(file.version),
    };
    let changed = secrets();
    let key = object_key(file.record, file.version);
    let limit = match obstacle {
        Obstacle::AttachmentAboveTheLimit => 10,
        _ => LIMIT,
    };
    let mut archive = archive_with(&fixture.fake, &changed, limit);
    if let Obstacle::MonthTooLarge = obstacle {
        archive = archive.with_seal_limit(150);
    }
    let unreachable = storage_unreachable();
    let storage = match obstacle {
        Obstacle::UnreachableBucket => Some(&unreachable),
        Obstacle::NoStorage => None,
        _ => Some(&fixture.storage),
    };
    if let Obstacle::ObjectMissing = obstacle {
        fixture.storage.delete_prefix(&key).await.unwrap();
    }

    let blocked = fixture.run_with(&archive, storage).await;

    match obstacle {
        Obstacle::UnreachableBucket => {
            assert!(matches!(blocked, Err(RunError::Storage(_))), "{blocked:?}");
        }
        Obstacle::MonthTooLarge => {
            assert!(
                matches!(blocked, Err(RunError::TooLarge { .. })),
                "{blocked:?}"
            );
        }
        _ => assert_eq!(blocked.unwrap().skipped, 1),
    }
    assert!(fixture.paths().contains(&old_file), "the old copy is gone");
    assert!(fixture.saved_paths().await.contains(&old_file));
    assert_eq!(fixture.paths().len(), 2);

    if let Obstacle::ObjectMissing = obstacle {
        fixture
            .storage
            .put_bytes(&key, contents("photo", 100).into())
            .await
            .unwrap();
    }
    let result = fixture
        .pushed(&archive_with(&fixture.fake, &changed, LIMIT))
        .await;

    assert_eq!(result, pushed(1, 1, 1, 0));
    let keys = changed.keys();
    let mut expected: BTreeSet<String> = fixture.record_paths(&keys).await.into_keys().collect();
    expected.insert(keys.file_path(file.version));
    assert_eq!(fixture.paths(), expected);
    assert_eq!(fixture.saved_paths().await, expected);
}

#[tokio::test]
async fn identity_change_with_an_unreachable_bucket_keeps_the_old_attachment() {
    identity_change_keeps_the_old_copy(Obstacle::UnreachableBucket).await;
}

#[tokio::test]
async fn identity_change_with_a_month_too_large_keeps_the_old_month() {
    identity_change_keeps_the_old_copy(Obstacle::MonthTooLarge).await;
}

#[tokio::test]
async fn identity_change_with_an_attachment_above_the_limit_keeps_the_old_one() {
    identity_change_keeps_the_old_copy(Obstacle::AttachmentAboveTheLimit).await;
}

#[tokio::test]
async fn identity_change_with_a_missing_object_keeps_the_old_attachment() {
    identity_change_keeps_the_old_copy(Obstacle::ObjectMissing).await;
}

#[tokio::test]
async fn identity_change_without_storage_keeps_the_old_attachment() {
    identity_change_keeps_the_old_copy(Obstacle::NoStorage).await;
}

#[tokio::test]
async fn large_missing_and_storageless_attachments_are_skipped() {
    let Some(fixture) = setup().await else {
        return;
    };
    let small = fixture.file("small", 100, true).await;
    fixture.file("large", 2000, true).await;
    fixture.file("missing", 100, false).await;
    let archive = archive_with(&fixture.fake, &fixture.secrets, 1000);
    let keys = fixture.secrets.keys();

    let without = fixture.run_with(&archive, None).await.unwrap();
    let records = fixture.paths();
    let with = fixture.pushed(&archive).await;

    assert_eq!(without, pushed(1, 0, 1, 3));
    assert_eq!(with, pushed(1, 0, 1, 2));
    let mut expected = records;
    expected.insert(keys.file_path(small.version));
    assert_eq!(fixture.paths(), expected);
}

#[tokio::test]
async fn unreachable_bucket_fails_the_run_after_pushing_the_records() {
    let Some(fixture) = setup().await else {
        return;
    };
    fixture.file("first", 100, true).await;
    fixture.file("second", 100, true).await;

    let error = fixture
        .run_with(&fixture.archive(), Some(&storage_unreachable()))
        .await
        .unwrap_err();

    assert!(matches!(error, RunError::Storage(_)), "{error:?}");
    assert_eq!(error.to_string(), "the object storage failed");
    assert_eq!(fixture.paths().len(), 1);
    assert_eq!(fixture.saved_paths().await, fixture.paths());
}

#[tokio::test]
async fn missing_bucket_is_an_error_and_not_a_skipped_attachment() {
    let Some(fixture) = setup().await else {
        return;
    };
    fixture.file("first", 100, true).await;
    fixture.file("second", 100, true).await;
    let archive = fixture.archive();

    let result = fixture
        .run_with(&archive, Some(&storage_without_bucket()))
        .await;
    archive
        .record(fixture.db.connection(), &result, (fixture.clock)())
        .await
        .unwrap();

    assert!(matches!(result, Err(RunError::Storage(_))), "{result:?}");
    assert_eq!(fixture.paths().len(), 1);
    assert_eq!(fixture.state().await.succeeded_at, None);
}

#[tokio::test]
async fn lowering_the_limit_does_not_delete_an_archived_attachment() {
    let Some(fixture) = setup().await else {
        return;
    };
    fixture.file("photo", 100, true).await;
    fixture.pushed(&fixture.archive()).await;
    let before = fixture.fake.files();

    let unchanged = fixture
        .pushed(&archive_with(&fixture.fake, &fixture.secrets, 10))
        .await;
    let changed = Secrets {
        recovery: recipient(),
        ..fixture.secrets.clone()
    };
    let resealed = fixture
        .pushed(&archive_with(&fixture.fake, &changed, 10))
        .await;

    assert_eq!(unchanged, Pushed::default());
    assert_eq!(resealed, pushed(1, 0, 1, 1));
    assert!(fixture.paths().into_iter().eq(before.into_keys()));
}

#[tokio::test]
async fn rate_limited_run_commits_what_it_has_and_says_when_to_go_on() {
    let Some(fixture) = setup().await else {
        return;
    };
    two_months(&fixture).await;
    fixture.file("first", 100, true).await;
    fixture.file("second", 100, true).await;
    let archive = fixture.archive();
    fixture.fake.limit_blobs_after(3, 90);

    let limited = fixture.run(&archive).await;
    archive
        .record(fixture.db.connection(), &limited, (fixture.clock)())
        .await
        .unwrap();

    assert_eq!(
        limited.unwrap(),
        Pushed {
            wait: Some(Duration::from_secs(90)),
            ..pushed(3, 0, 1, 0)
        }
    );
    assert_eq!(fixture.paths().len(), 3);
    assert_eq!(fixture.saved_paths().await, fixture.paths());
    let state = fixture.state().await;
    assert_eq!(state.succeeded_at, None);
    assert_eq!(state.failed_at, None);
    fixture.fake.lift_limit();
    assert_eq!(fixture.pushed(&archive).await, pushed(1, 0, 1, 0));
    assert_eq!(fixture.paths().len(), 4);
}

async fn five_months(fixture: &Fixture) {
    for month in 0..5 {
        fixture.at(START + time::Duration::days(31 * month));
        fixture.note("monthly").await;
    }
}

#[tokio::test]
async fn failed_upload_commits_what_was_uploaded_before_it() {
    let Some(fixture) = setup().await else {
        return;
    };
    five_months(&fixture).await;
    let archive = fixture.archive();
    fixture.fake.fail_blobs_after(2);

    let error = fixture.run(&archive).await.unwrap_err();

    assert_eq!(error.to_string(), "GitHub answered with status 500");
    assert_eq!(fixture.paths().len(), 2);
    assert_eq!(fixture.saved_paths().await, fixture.paths());
    fixture.fake.lift_limit();
    assert_eq!(fixture.pushed(&archive).await, pushed(3, 0, 1, 0));
}

#[tokio::test]
async fn failed_commit_after_a_failed_upload_keeps_the_first_error() {
    let Some(fixture) = setup().await else {
        return;
    };
    five_months(&fixture).await;
    fixture.fake.limit_after(3, 90);
    fixture.fake.fail_blobs_after(2);

    let error = fixture.run(&fixture.archive()).await.unwrap_err();

    assert_eq!(error.to_string(), "GitHub answered with status 500");
    assert!(fixture.fake.commits().is_empty());
    assert!(fixture.saved_paths().await.is_empty());
}

#[tokio::test]
async fn run_limited_before_any_upload_is_an_error() {
    let Some(fixture) = setup().await else {
        return;
    };
    fixture.note("only").await;
    let archive = fixture.archive();
    fixture.fake.limit_after(0, 90);

    let limited = fixture.run(&archive).await;
    archive
        .record(fixture.db.connection(), &limited, (fixture.clock)())
        .await
        .unwrap();

    assert_eq!(
        limited.unwrap_err().to_string(),
        "GitHub asked to wait 90 seconds"
    );
    let state = fixture.state().await;
    assert_eq!(state.failed_at, Some(START));
    assert_eq!(
        state.last_error.as_deref(),
        Some("GitHub asked to wait 90 seconds")
    );
}

#[tokio::test]
async fn run_limited_at_its_commit_uploads_again_later() {
    let Some(fixture) = setup().await else {
        return;
    };
    two_months(&fixture).await;
    let archive = fixture.archive();
    fixture.fake.limit_after(2, 120);

    let limited = fixture.pushed(&archive).await;

    assert_eq!(
        limited,
        Pushed {
            wait: Some(Duration::from_secs(120)),
            ..Pushed::default()
        }
    );
    assert!(fixture.fake.commits().is_empty());
    assert!(fixture.saved_paths().await.is_empty());
    fixture.fake.lift_limit();
    assert_eq!(fixture.pushed(&archive).await, pushed(2, 0, 1, 0));
}

#[tokio::test]
async fn upload_and_commit_both_limited_wait_the_longer_time() {
    let Some(fixture) = setup().await else {
        return;
    };
    two_months(&fixture).await;
    fixture.fake.limit_after(2, 120);
    fixture.fake.limit_blobs_after(1, 30);

    let limited = fixture.pushed(&fixture.archive()).await;

    assert_eq!(limited.wait, Some(Duration::from_secs(120)));
    assert_eq!(limited.files, 0);
}

#[tokio::test]
async fn waiting_run_goes_on_after_each_limit() {
    let Some(fixture) = setup().await else {
        return;
    };
    two_months(&fixture).await;
    let archive = fixture.archive();
    fixture.fake.limit_after(0, 90);
    let waits = Mutex::new(Vec::new());

    let total = archive
        .run_to_end(
            fixture.db.connection(),
            Some(&fixture.storage),
            &fixture.clock,
            async |wait| {
                let mut waits = waits.lock().unwrap();
                waits.push(wait.as_secs());
                fixture.fake.lift_limit();
                if waits.len() == 1 {
                    fixture.fake.limit_blobs_after(1, 30);
                }
            },
        )
        .await
        .unwrap();

    assert_eq!(total, pushed(2, 0, 2, 0));
    assert_eq!(*waits.lock().unwrap(), [90, 30]);
    assert_eq!(fixture.state().await.succeeded_at, Some(LATER));
}

#[tokio::test]
async fn more_than_a_hundred_files_make_two_commits() {
    let Some(fixture) = setup().await else {
        return;
    };
    for month in 0..101 {
        fixture.at(START + time::Duration::days(31 * month));
        fixture.note("monthly").await;
    }

    let result = fixture.pushed(&fixture.archive()).await;

    assert_eq!(result, pushed(101, 0, 2, 0));
    assert_eq!(fixture.fake.commits().len(), 2);
    assert_eq!(fixture.paths().len(), 101);
    assert_eq!(fixture.saved_paths().await, fixture.paths());
}

#[tokio::test]
async fn month_too_large_to_seal_does_not_stop_the_others() {
    let Some(fixture) = setup().await else {
        return;
    };
    fixture.note("small").await;
    fixture.at(LATER);
    add(
        &fixture.store,
        json!({"kind": "note", "project": "none", "title": "big", "body": "word ".repeat(2000)}),
    )
    .await;
    fixture.at(datetime!(2027-01-05 10:00 UTC));
    fixture.note("after").await;
    fixture.file("photo", 100, true).await;
    let archive = fixture.archive().with_seal_limit(5000);

    let error = fixture.run(&archive).await.unwrap_err();

    assert_eq!(
        error.to_string(),
        "the records of 2026-12 are too large to encrypt"
    );
    assert_eq!(fixture.paths().len(), 3);
    assert_eq!(fixture.saved_paths().await, fixture.paths());
}

#[tokio::test]
async fn two_runs_do_not_overlap() {
    let Some(fixture) = setup().await else {
        return;
    };
    fixture.note("only").await;
    let other = fixture.archive();
    let database = fixture.db.connection().clone();
    let clock = fixture.clock.clone();
    let second = Arc::new(Mutex::new(None));
    let seen = second.clone();
    fixture.fake.on_blob(move || async move {
        let result = other.run(&database, None, clock(), &clock).await;
        other.record(&database, &result, clock()).await.unwrap();
        *seen.lock().unwrap() = Some(result);
    });
    let archive = fixture.archive();

    let first = fixture.pushed(&archive).await;

    assert_eq!(first, pushed(1, 0, 1, 0));
    let second = second.lock().unwrap().take().unwrap();
    assert!(matches!(second, Err(RunError::Busy)), "{second:?}");
    assert_eq!(fixture.state().await.failed_at, None);
    assert_eq!(fixture.pushed(&archive).await, Pushed::default());
}

#[tokio::test]
async fn panel_warns_after_two_days_without_a_push() {
    let fake = FakeGitHub::start().await;
    let secrets = secrets();
    let archive = Arc::new(archive_with(&fake, &secrets, LIMIT));
    let Some(server) = server_with_archive(archive.clone()).await else {
        return;
    };
    let token = server.token("laptop").await;
    let bearer = format!("Bearer {}", token.expose());
    let added = server
        .post_json(
            "/api/v1/add",
            &json!({"kind": "project", "title": "alpha", "refs": [{"kind": "path", "value": "~/alpha"}]}),
            &[&format!("Authorization: {bearer}")],
        )
        .await;
    assert_eq!(added.status, 200, "{}", added.body);
    let db = server.db.connection();
    let clock = server.clock();
    let run = async || {
        let result = archive.run(db, None, clock(), &clock).await;
        archive.record(db, &result, clock()).await.unwrap();
    };
    let panel = async |level: &str| {
        let answer = server
            .get(
                &format!("/api/v1/panel?cwd=~/alpha&level={level}"),
                Some(&bearer),
            )
            .await;
        assert_eq!(answer.status, 200, "{}", answer.body);
        dedodurod_test_support::json(&answer)["panel"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let since = server.now();
    run().await;
    let warning = format!(
        "archive: nothing pushed to GitHub since {} {:02}:{:02} UTC (no run finished)",
        since.date(),
        since.hour(),
        since.minute()
    );

    server.advance(47 * 60 * 60);
    for level in ["minimal", "short", "full"] {
        assert!(!panel(level).await.contains("archive:"), "{level}");
    }
    server.advance(2 * 60 * 60);
    for level in ["minimal", "short", "full"] {
        assert_eq!(
            panel(level).await.lines().last(),
            Some(warning.as_str()),
            "{level}"
        );
    }
    assert_eq!(panel("off").await, "");
    run().await;
    assert!(!panel("full").await.contains("archive:"));
}

#[tokio::test]
async fn forgotten_path_leaves_the_state_without_a_deletion() {
    let Some(fixture) = setup().await else {
        return;
    };
    fixture
        .sql("INSERT INTO archive_files (path, subject, content_hash, blob, pushed_at) VALUES ('records/gone.md.zst.age', 'records/none/2020-01', '\\x00', 'none', now())".to_owned())
        .await;
    fixture.fake.limit_after(0, 60);

    let result = fixture.pushed(&fixture.archive()).await;

    assert_eq!(result, Pushed::default());
    assert!(fixture.saved_paths().await.is_empty());
    assert!(fixture.fake.commits().is_empty());
}

#[tokio::test]
async fn branch_that_moves_during_a_run_loses_nothing() {
    let Some(fixture) = setup().await else {
        return;
    };
    let note = fixture.note("moving").await;
    let archive = fixture.archive();
    fixture.pushed(&archive).await;
    let files = fixture.fake.files();
    edit(&fixture.store, note, "written before the branch moved").await;
    fixture.fake.move_ref_once();

    let error = fixture.run(&archive).await.unwrap_err();

    assert!(
        matches!(error, RunError::GitHub(GitHubError::Moved)),
        "{error:?}"
    );
    assert_eq!(fixture.fake.files(), files);
    assert_eq!(fixture.pushed(&archive).await, pushed(1, 0, 1, 0));
    let keys = fixture.secrets.keys();
    for group in fixture.record_paths(&keys).await.into_values() {
        fixture.assert_month_at_head(&keys, group).await;
    }
}
