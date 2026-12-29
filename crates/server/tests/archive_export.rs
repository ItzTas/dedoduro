mod diary;

use dedoduro_core::archive::{self, Group};
use dedoduro_core::ids::{RecordId, VersionId};
use dedodurod::archive::Archive;
use dedodurod::archive::export::{CommitId, ExportError, Exported};
use dedodurod::archive::github::GitHubError;
use dedodurod::archive::markdown;
use dedodurod_test_support::github::{REPOSITORY, TOKEN};
use diary::*;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const UNKNOWN_COMMIT: &str = "0123456789012345678901234567890123456789";

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("dedoduro-export-{}", RecordId::new()));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Outcome {
    result: Result<Exported, ExportError>,
    refused: BTreeMap<String, String>,
}

impl Outcome {
    fn written(&self) -> Exported {
        *self.result.as_ref().unwrap()
    }
}

async fn export(archive: &Archive, folder: &Path, commit: Option<&str>) -> Outcome {
    let commit: Option<CommitId> = commit.map(|commit| commit.parse().unwrap());
    let mut refused = BTreeMap::new();
    let result = archive
        .export(folder, commit.as_ref(), |file| {
            refused.insert(file.path.clone(), file.reason.to_string());
        })
        .await;
    Outcome { result, refused }
}

fn exported(records: usize, months: usize, attachments: usize, refused: usize) -> Exported {
    Exported {
        records,
        months,
        attachments,
        missing: 0,
        refused,
    }
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn walk(root: &Path, at: &Path, found: &mut BTreeMap<String, u32>) {
    for entry in fs::read_dir(at).unwrap() {
        let path = entry.unwrap().path();
        let name = path.strip_prefix(root).unwrap().to_str().unwrap();
        if path.is_dir() {
            found.insert(format!("{name}/"), mode(&path));
            walk(root, &path, found);
            continue;
        }
        found.insert(name.to_owned(), mode(&path));
    }
}

fn tree(root: &Path) -> BTreeMap<String, u32> {
    let mut found = BTreeMap::new();
    walk(root, root, &mut found);
    found
}

fn files_of(root: &Path) -> BTreeSet<String> {
    tree(root)
        .into_keys()
        .filter(|name| !name.ends_with('/'))
        .collect()
}

fn private(root: &Path) -> bool {
    mode(root) == 0o700
        && tree(root)
            .into_iter()
            .all(|(name, mode)| mode == if name.ends_with('/') { 0o700 } else { 0o600 })
}

fn month_file(group: Group) -> String {
    let project = group
        .project
        .map_or_else(|| "no-project".to_owned(), |project| project.to_string());
    format!("{project}/{}.md", group.month)
}

fn attachment_file(version: VersionId, name: &str) -> String {
    format!("files/{version}/{name}")
}

#[tokio::test]
async fn export_writes_records_and_attachments_back() {
    let Some(fixture) = setup().await else {
        return;
    };
    let (project, _) = add(&fixture.store, json!({"kind": "project", "title": "alpha"})).await;
    add(
        &fixture.store,
        json!({"kind": "note", "project": project.to_string(), "title": "inside", "body": "```\nfenced\n```"}),
    )
    .await;
    let file = fixture.file("photo.png", 300, true).await;
    fixture.at(LATER);
    fixture.note("december").await;
    let archive = fixture.archive();
    fixture.pushed(&archive).await;
    let scratch = Scratch::new();
    let folder = scratch.path("diary");

    let outcome = export(&archive, &folder, None).await;

    assert_eq!(outcome.written(), exported(4, 3, 1, 0));
    assert!(outcome.refused.is_empty(), "{:?}", outcome.refused);
    let groups = archive::groups(fixture.db.connection()).await.unwrap();
    let mut expected: BTreeSet<String> = groups.iter().copied().map(month_file).collect();
    expected.insert(attachment_file(file.version, "photo.png"));
    assert_eq!(files_of(&folder), expected);
    for group in groups {
        let text = fs::read_to_string(folder.join(month_file(group))).unwrap();
        let held = archive::records(fixture.db.connection(), group)
            .await
            .unwrap();
        assert_eq!(markdown::parse(&text).unwrap(), (group, held));
    }
    assert_eq!(
        fs::read(folder.join(attachment_file(file.version, "photo.png"))).unwrap(),
        contents("photo.png", 300)
    );
    assert!(private(&folder), "{:o} {:?}", mode(&folder), tree(&folder));
}

#[tokio::test]
async fn export_reads_an_older_commit() {
    let Some(fixture) = setup().await else {
        return;
    };
    fixture.note("kept").await;
    fixture.at(LATER);
    let file = fixture.file("gone", 100, true).await;
    let archive = fixture.archive();
    fixture.pushed(&archive).await;
    let before = archive::state(fixture.db.connection())
        .await
        .unwrap()
        .and_then(|state| state.last_commit)
        .unwrap();
    fixture.delete(file.record).await;
    fixture.pushed(&archive).await;
    let scratch = Scratch::new();

    let now = export(&archive, &scratch.path("now"), None).await;
    let then = export(&archive, &scratch.path("then"), Some(&before)).await;

    assert_eq!(now.written(), exported(1, 1, 0, 0));
    assert_eq!(then.written(), exported(2, 2, 1, 0));
    let attachment = scratch
        .path("then")
        .join(attachment_file(file.version, "gone"));
    assert_eq!(fs::read(attachment).unwrap(), contents("gone", 100));
    let text = fs::read_to_string(scratch.path("then").join("no-project/2026-12.md")).unwrap();
    let (_, records) = markdown::parse(&text).unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].id, file.record);
}

#[tokio::test]
async fn export_refuses_a_folder_with_files() {
    let Some(fixture) = setup().await else {
        return;
    };
    fixture.note("november").await;
    let archive = fixture.archive();
    fixture.pushed(&archive).await;
    let requests = fixture.fake.requests();
    let scratch = Scratch::new();
    let folder = scratch.path("used");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("mine.txt"), "mine").unwrap();

    let into_folder = export(&archive, &folder, None).await;
    let onto_file = export(&archive, &folder.join("mine.txt"), None).await;

    assert!(matches!(into_folder.result, Err(ExportError::Occupied)));
    assert!(matches!(onto_file.result, Err(ExportError::Folder { .. })));
    assert_eq!(files_of(&folder), BTreeSet::from(["mine.txt".to_owned()]));
    assert_eq!(fs::read_to_string(folder.join("mine.txt")).unwrap(), "mine");
    assert_eq!(fixture.fake.requests(), requests);
}

#[tokio::test]
async fn empty_folder_is_used_and_made_private() {
    let Some(fixture) = setup().await else {
        return;
    };
    fixture.note("november").await;
    let archive = fixture.archive();
    fixture.pushed(&archive).await;
    let scratch = Scratch::new();
    let folder = scratch.path("empty");
    fs::create_dir(&folder).unwrap();
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();

    let outcome = export(&archive, &folder, None).await;

    assert_eq!(outcome.written(), exported(1, 1, 0, 0));
    assert!(private(&folder), "{:o} {:?}", mode(&folder), tree(&folder));
}

#[tokio::test]
async fn swapped_file_is_refused_and_the_others_are_written() {
    let Some(fixture) = setup().await else {
        return;
    };
    fixture.note("november").await;
    fixture.at(LATER);
    fixture.note("december").await;
    fixture.at(LATER + time::Duration::days(31));
    fixture.note("january").await;
    let archive = fixture.archive();
    fixture.pushed(&archive).await;
    let keys = fixture.secrets.keys();
    let paths: BTreeMap<String, String> = fixture
        .record_paths(&keys)
        .await
        .into_iter()
        .map(|(path, group)| (group.month.to_string(), path))
        .collect();
    let files = fixture.fake.files();
    let (november, december) = (&paths["2026-11"], &paths["2026-12"]);
    fixture.fake.add_file(november, &files[december]);
    fixture.fake.add_file(december, &files[november]);
    let scratch = Scratch::new();
    let folder = scratch.path("diary");

    let outcome = export(&archive, &folder, None).await;

    assert_eq!(outcome.written(), exported(1, 1, 0, 2));
    let moved = "its name does not match the records it holds".to_owned();
    assert_eq!(
        outcome.refused,
        BTreeMap::from([(november.clone(), moved.clone()), (december.clone(), moved)])
    );
    assert_eq!(
        files_of(&folder),
        BTreeSet::from(["no-project/2027-01.md".to_owned()])
    );
}

#[tokio::test]
async fn damaged_file_is_reported_and_the_others_are_written() {
    let Some(fixture) = setup().await else {
        return;
    };
    fixture.note("november").await;
    let lost = fixture.file("lost", 100, true).await;
    fixture.at(LATER);
    let kept = fixture.file("kept", 100, true).await;
    let bent = fixture.file("bent", 100, true).await;
    let torn = fixture.file("torn", 100, true).await;
    let archive = fixture.archive();
    fixture.pushed(&archive).await;
    let keys = fixture.secrets.keys();
    let months: BTreeMap<String, String> = fixture
        .record_paths(&keys)
        .await
        .into_iter()
        .map(|(path, group)| (group.month.to_string(), path))
        .collect();
    let files = fixture.fake.files();
    let mut damaged = files[&months["2026-11"]].clone();
    *damaged.last_mut().unwrap() ^= 1;
    fixture.fake.add_file(&months["2026-11"], &damaged);
    let torn_path = keys.file_path(torn.version);
    fixture.fake.add_file(
        &torn_path,
        &files[&torn_path][..files[&torn_path].len() - 1],
    );
    let bent_path = keys.file_path(bent.version);
    fixture
        .fake
        .add_file(&bent_path, &keys.seal(&contents("bent", 99)).unwrap());
    fixture
        .fake
        .add_file("records/notes.md", &keys.seal(b"not a diary").unwrap());
    fixture
        .fake
        .add_file("records/binary.md", &keys.seal(&[0xff, 0xfe]).unwrap());
    let scratch = Scratch::new();
    let folder = scratch.path("diary");

    let outcome = export(&archive, &folder, None).await;

    assert_eq!(outcome.written(), exported(3, 1, 1, 6));
    let damaged_payload = "cannot compress or read the archive file";
    let expected = [
        (months["2026-11"].clone(), damaged_payload),
        (keys.file_path(lost.version), "no record read names it"),
        (torn_path, damaged_payload),
        (bent_path, "its content is not the one its record gives"),
        (
            "records/notes.md".to_owned(),
            "the file has no header block",
        ),
        ("records/binary.md".to_owned(), "it is not UTF-8 text"),
    ];
    assert_eq!(
        outcome.refused,
        expected
            .into_iter()
            .map(|(path, reason)| (path, reason.to_owned()))
            .collect()
    );
    assert_eq!(
        files_of(&folder),
        BTreeSet::from([
            "no-project/2026-12.md".to_owned(),
            attachment_file(kept.version, "kept")
        ])
    );
}

#[tokio::test]
async fn attachment_name_cannot_leave_the_folder() {
    let Some(fixture) = setup().await else {
        return;
    };
    let long = "n".repeat(256);
    let names = [
        "../../x", "/etc/x", "..", ".", "", "a/b", "x/", "./x", &long,
    ];
    let mut expected = BTreeSet::from(["no-project/2026-11.md".to_owned()]);
    for (index, name) in names.iter().enumerate() {
        let file = fixture.file(&format!("file {index}"), 10, true).await;
        fixture
            .sql(format!(
                "UPDATE record_versions SET name = '{name}' WHERE id = '{}'",
                file.version
            ))
            .await;
        expected.insert(attachment_file(file.version, "file"));
    }
    let plain = fixture.file("two words.txt", 10, true).await;
    expected.insert(attachment_file(plain.version, "two words.txt"));
    let archive = fixture.archive();
    fixture.pushed(&archive).await;
    let scratch = Scratch::new();
    let folder = scratch.path("a/diary");
    fs::create_dir(scratch.path("a")).unwrap();

    let outcome = export(&archive, &folder, None).await;

    assert_eq!(outcome.written(), exported(10, 1, 10, 0));
    assert_eq!(files_of(&folder), expected);
    assert_eq!(
        tree(&scratch.0)
            .keys()
            .filter(|name| !name.starts_with("a/diary/"))
            .count(),
        1
    );
}

#[tokio::test]
async fn failure_of_github_or_of_the_disk_ends_the_export() {
    let Some(fixture) = setup().await else {
        return;
    };
    fixture.note("november").await;
    let archive = fixture.archive();
    fixture.pushed(&archive).await;
    let scratch = Scratch::new();

    let unknown = export(&archive, &scratch.path("unknown"), Some(UNKNOWN_COMMIT)).await;
    let nowhere = export(&archive, &scratch.path("missing/diary"), None).await;
    fixture.fake.refuse_token();
    let refused = export(&archive, &scratch.path("refused"), None).await;

    assert!(matches!(
        unknown.result,
        Err(ExportError::GitHub(GitHubError::UnknownCommit))
    ));
    assert!(matches!(nowhere.result, Err(ExportError::Folder { .. })));
    assert!(matches!(
        refused.result,
        Err(ExportError::GitHub(GitHubError::Refused { status: 401 }))
    ));
    assert!(tree(&scratch.0).is_empty());
}

#[tokio::test]
async fn swapped_attachments_of_the_same_size_are_refused() {
    let Some(fixture) = setup().await else {
        return;
    };
    let first = fixture.file("first", 100, true).await;
    let second = fixture.file("other", 100, true).await;
    let third = fixture.file("third", 100, true).await;
    let archive = fixture.archive();
    fixture.pushed(&archive).await;
    let keys = fixture.secrets.keys();
    let paths = [first.version, second.version].map(|version| keys.file_path(version));
    let files = fixture.fake.files();
    fixture.fake.add_file(&paths[0], &files[&paths[1]]);
    fixture.fake.add_file(&paths[1], &files[&paths[0]]);
    let scratch = Scratch::new();
    let folder = scratch.path("diary");

    let outcome = export(&archive, &folder, None).await;

    assert_eq!(outcome.written(), exported(3, 1, 1, 2));
    let changed = "its content is not the one its record gives";
    assert_eq!(
        outcome.refused,
        paths.map(|path| (path, changed.to_owned())).into()
    );
    assert_eq!(
        files_of(&folder),
        BTreeSet::from([
            "no-project/2026-11.md".to_owned(),
            attachment_file(third.version, "third")
        ])
    );
}

#[tokio::test]
async fn attachment_the_archive_does_not_hold_is_counted() {
    let Some(fixture) = setup().await else {
        return;
    };
    fixture.file("small", 100, true).await;
    fixture.file("large", 400, true).await;
    let renamed = fixture.file("before", 100, true).await;
    let patch = serde_json::from_value(json!({"name": "after"})).unwrap();
    fixture
        .store
        .edit(&ctx(), renamed.record, renamed.version, patch)
        .await
        .unwrap();
    let archive = archive_with(&fixture.fake, &fixture.secrets, 300);
    fixture.pushed(&archive).await;
    let scratch = Scratch::new();

    let outcome = export(&archive, &scratch.path("diary"), None).await;

    assert_eq!(
        outcome.written(),
        Exported {
            missing: 1,
            ..exported(3, 1, 2, 0)
        }
    );
    assert!(outcome.refused.is_empty(), "{:?}", outcome.refused);
}

#[tokio::test]
async fn blob_that_cannot_be_read_ends_the_export() {
    let Some(fixture) = setup().await else {
        return;
    };
    fixture.note("november").await;
    fixture.file("photo", 100, true).await;
    fixture.at(LATER);
    fixture.note("december").await;
    let archive = fixture.archive();
    fixture.pushed(&archive).await;
    fixture.fake.fail_blob_reads_after(1);
    let scratch = Scratch::new();
    let folder = scratch.path("diary");

    let outcome = export(&archive, &folder, None).await;

    assert!(matches!(
        outcome.result,
        Err(ExportError::GitHub(GitHubError::Status(500)))
    ));
    assert!(outcome.refused.is_empty(), "{:?}", outcome.refused);
    assert_eq!(files_of(&folder).len(), 1);
}

#[tokio::test]
async fn file_that_cannot_be_written_ends_the_export() {
    let Some(fixture) = setup().await else {
        return;
    };
    fixture.note("november").await;
    let archive = fixture.archive();
    fixture.pushed(&archive).await;
    fixture.fake.add_file("records/!first", b"not sealed");
    let scratch = Scratch::new();
    let folder = scratch.path("diary");
    let mut reported = 0;

    let result = archive
        .export(&folder, None, |_| {
            reported += 1;
            fs::write(folder.join("no-project"), "in the way").unwrap();
        })
        .await;

    assert!(matches!(result, Err(ExportError::Write { .. })));
    assert_eq!(reported, 1);
}

#[test]
fn commit_is_a_full_hexadecimal_id() {
    for id in [UNKNOWN_COMMIT.to_owned(), "aB".repeat(32)] {
        assert!(id.parse::<CommitId>().is_ok(), "{id}");
    }
    for odd in [
        "",
        "main",
        "0123abc",
        &"a".repeat(39),
        &"a".repeat(41),
        &"g".repeat(40),
    ] {
        let error = odd.parse::<CommitId>().unwrap_err();

        assert_eq!(
            error.to_string(),
            "a commit is given by its full id, 40 or 64 hexadecimal digits"
        );
    }
}

struct Server {
    scratch: Scratch,
    identity: String,
}

impl Server {
    fn new(fixture: &Fixture) -> Self {
        let scratch = Scratch::new();
        fs::write(scratch.path("token"), TOKEN).unwrap();
        fs::write(scratch.path("identity"), &fixture.secrets.identity).unwrap();
        fs::write(
            scratch.path("dedodurod.toml"),
            format!(
                "public_url = \"https://diary.example\"\n[archive]\napi_url = \"{}\"\nrepository = \"{REPOSITORY}\"\ntoken_file = \"{}\"\nidentity_file = \"{}\"\nrecovery_recipient = \"{}\"\n",
                fixture.fake.url(),
                scratch.path("token").display(),
                scratch.path("identity").display(),
                fixture.secrets.recovery,
            ),
        )
        .unwrap();
        Self {
            scratch,
            identity: fixture.secrets.identity.clone(),
        }
    }

    async fn export(&self, arguments: &[&str]) -> Output {
        let mut command = Command::new("sh");
        command
            .args(["-c", "umask 0777; exec \"$0\" \"$@\""])
            .arg(env!("CARGO_BIN_EXE_dedodurod"))
            .args(["archive", "export"])
            .arg(self.scratch.path("diary"))
            .args(arguments)
            .env("DEDODUROD_CONFIG", self.scratch.path("dedodurod.toml"))
            .env("DATABASE_URL", "postgres://nobody:none@127.0.0.1:1/none")
            .env_remove("ARCHIVE_GITHUB_TOKEN")
            .env_remove("ARCHIVE_IDENTITY");
        let output = tokio::task::spawn_blocking(move || command.output())
            .await
            .unwrap()
            .unwrap();
        let shown = [&output.stdout[..], &output.stderr].concat();
        let shown = String::from_utf8(shown).unwrap();
        let secret = self.identity.lines().last().unwrap();
        assert!(!shown.contains(TOKEN) && !shown.contains(secret), "{shown}");
        output
    }
}

#[tokio::test]
async fn command_exports_without_the_database_whatever_the_umask() {
    let Some(fixture) = setup().await else {
        return;
    };
    fixture.note("november").await;
    let file = fixture.file("photo", 300, true).await;
    fixture.at(LATER);
    fixture.note("december").await;
    fixture.pushed(&fixture.archive()).await;
    let server = Server::new(&fixture);

    let output = server.export(&[]).await;

    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{stderr}");
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "wrote 3 records in 2 files and 1 attachment, 0 attachments missing\n"
    );
    let folder = server.scratch.path("diary");
    assert!(
        folder
            .join(attachment_file(file.version, "photo"))
            .is_file()
    );
    assert!(private(&folder), "{:o} {:?}", mode(&folder), tree(&folder));
}

#[tokio::test]
async fn command_reports_each_refused_file_and_exits_with_one() {
    let Some(fixture) = setup().await else {
        return;
    };
    fixture.note("november").await;
    fixture.pushed(&fixture.archive()).await;
    fixture.fake.add_file("records/stray.md", b"not sealed");
    let server = Server::new(&fixture);

    let output = server.export(&[]).await;

    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "wrote 1 record in 1 file and 0 attachments, 0 attachments missing\n"
    );
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("records/stray.md: cannot decrypt the archive file: "),
        "{stderr}"
    );
    assert!(
        stderr.contains("fatal: 1 file of the repository was refused"),
        "{stderr}"
    );
}

#[tokio::test]
async fn command_takes_only_a_full_commit_id() {
    let Some(fixture) = setup().await else {
        return;
    };
    let server = Server::new(&fixture);

    let short = server.export(&["--commit", "0123abc"]).await;
    let asked = fixture.fake.requests();
    let unknown = server.export(&["--commit", UNKNOWN_COMMIT]).await;

    assert!(!short.status.success());
    assert_eq!(asked, 0);
    let stderr = String::from_utf8(short.stderr).unwrap();
    assert!(stderr.contains("40 or 64 hexadecimal digits"), "{stderr}");
    assert_eq!(unknown.status.code(), Some(1));
    let stderr = String::from_utf8(unknown.stderr).unwrap();
    assert!(
        stderr.contains("the repository has no commit with that id"),
        "{stderr}"
    );
    assert!(!server.scratch.path("diary").exists());
}
