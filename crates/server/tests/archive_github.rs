use dedoduro_core::secret::Secret;
use dedodurod::archive::github::{Change, GitHub, GitHubError, Head};
use dedodurod_test_support::github::{BRANCH, FakeGitHub, REPOSITORY, TOKEN};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use time::macros::datetime;

fn client_of(fake: &FakeGitHub, repository: &str, token: &str) -> GitHub {
    GitHub::new(
        fake.url(),
        repository.to_owned(),
        Secret::new(token.to_owned()),
        Duration::ZERO,
    )
    .unwrap()
}

fn client(fake: &FakeGitHub) -> GitHub {
    client_of(fake, REPOSITORY, TOKEN)
}

async fn write(github: &GitHub, head: &Head, files: &[(&str, Option<&[u8]>)]) -> Head {
    let mut changes = Vec::new();
    for (path, content) in files {
        let blob = match content {
            Some(content) => Some(github.put(content).await.unwrap()),
            None => None,
        };
        changes.push(Change {
            path: (*path).to_owned(),
            blob,
        });
    }
    github
        .commit(head, &changes, datetime!(2026-12-28 03:00:00.5 -03:00))
        .await
        .unwrap()
}

fn contents(files: &[(&str, &[u8])]) -> BTreeMap<String, Vec<u8>> {
    files
        .iter()
        .map(|(path, content)| ((*path).to_owned(), content.to_vec()))
        .collect()
}

async fn listed(github: &GitHub, head: &Head) -> BTreeMap<String, Vec<u8>> {
    let mut found = BTreeMap::new();
    for (path, sha) in github.files(head).await.unwrap() {
        found.insert(path, github.read(&sha).await.unwrap());
    }
    found
}

#[tokio::test]
async fn commit_adds_changes_and_deletes_files() {
    let fake = FakeGitHub::start().await;
    let github = client(&fake);
    let start = github.head().await.unwrap();
    assert_eq!(start.branch, BRANCH);

    let first_files = contents(&[("files/a", b"one"), ("records/b", b"two")]);
    let first = write(
        &github,
        &start,
        &[("records/b", Some(b"two")), ("files/a", Some(b"one"))],
    )
    .await;
    assert_eq!(fake.files(), first_files);
    assert_eq!(listed(&github, &first).await, first_files);

    let second = write(
        &github,
        &first,
        &[("records/b", Some(b"changed")), ("records/c", Some(b"new"))],
    )
    .await;
    let second_files = contents(&[
        ("files/a", b"one"),
        ("records/b", b"changed"),
        ("records/c", b"new"),
    ]);
    assert_eq!(fake.files(), second_files);
    assert_eq!(listed(&github, &second).await, second_files);

    let third = write(&github, &second, &[("files/a", None)]).await;
    let third_files = contents(&[("records/b", b"changed"), ("records/c", b"new")]);
    assert_eq!(fake.files(), third_files);
    assert_eq!(listed(&github, &third).await, third_files);

    assert_eq!(github.head().await.unwrap(), third);
    assert_eq!(github.at(&first.commit).await.unwrap(), first);
    assert_eq!(listed(&github, &first).await, first_files);
    let commits = fake.commits();
    let parents: Vec<&str> = commits
        .iter()
        .map(|commit| commit.parent.as_str())
        .collect();
    assert_eq!(parents, [&start.commit, &first.commit, &second.commit]);
    for commit in commits {
        assert_eq!(commit.message, "sync");
        assert_eq!(commit.author_name, "dedoduro");
        assert_eq!(commit.author_email, "dedoduro@localhost");
        assert_eq!(commit.committer_name, "dedoduro");
        assert_eq!(commit.committer_email, "dedoduro@localhost");
        assert_eq!(commit.date, datetime!(2026-12-28 06:00:00 UTC));
    }
}

#[tokio::test]
async fn files_outside_the_archive_survive_a_commit() {
    let fake = FakeGitHub::start().await;
    fake.add_file("README.md", b"the diary's archive");
    fake.add_file("notes/records/x", b"not the archive");
    let github = client(&fake);
    let head = github.head().await.unwrap();

    let written = write(&github, &head, &[("records/a", Some(b"one"))]).await;

    let listed: Vec<String> = github.files(&written).await.unwrap().into_keys().collect();
    assert_eq!(listed, ["records/a"]);
    assert_eq!(
        fake.files(),
        contents(&[
            ("README.md", b"the diary's archive"),
            ("notes/records/x", b"not the archive"),
            ("records/a", b"one"),
        ])
    );
}

#[tokio::test]
async fn truncated_listing_is_an_error() {
    let fake = FakeGitHub::start().await;
    let github = client(&fake);
    let head = github.head().await.unwrap();
    fake.truncate_listings();

    let error = github.files(&head).await.unwrap_err();

    assert!(matches!(error, GitHubError::TooManyFiles), "{error:?}");
}

#[tokio::test]
async fn public_repository_is_refused() {
    let fake = FakeGitHub::start().await;
    fake.make_public();

    let error = client(&fake).head().await.unwrap_err();

    assert!(matches!(error, GitHubError::NotPrivate), "{error:?}");
    assert_eq!(fake.requests(), 1);
}

#[tokio::test]
async fn empty_repository_is_explained() {
    let fake = FakeGitHub::start().await;
    fake.make_empty();

    let error = client(&fake).head().await.unwrap_err();

    assert!(matches!(error, GitHubError::Empty), "{error:?}");
    assert_eq!(
        error.to_string(),
        "the repository has no commit yet; create it with a README"
    );
}

#[tokio::test]
async fn wrong_token_is_refused_without_showing_it() {
    let fake = FakeGitHub::start().await;

    let error = client_of(&fake, REPOSITORY, "github_pat_wrong")
        .head()
        .await
        .unwrap_err();

    assert!(
        matches!(error, GitHubError::Refused { status: 401 }),
        "{error:?}"
    );
    assert_eq!(
        error.to_string(),
        "GitHub refused the token or the repository (401)"
    );
    assert!(!format!("{error} {error:?}").contains("github_pat"));
    fake.refuse_token();
    let revoked = client(&fake).head().await.unwrap_err();
    assert!(
        matches!(revoked, GitHubError::Refused { status: 401 }),
        "{revoked:?}"
    );
}

#[tokio::test]
async fn unknown_or_forbidden_repository_is_refused() {
    let fake = FakeGitHub::start().await;

    let unknown = client_of(&fake, "owner/other", TOKEN)
        .head()
        .await
        .unwrap_err();
    fake.forbid();
    let forbidden = client(&fake).head().await.unwrap_err();

    assert!(
        matches!(unknown, GitHubError::Refused { status: 404 }),
        "{unknown:?}"
    );
    assert!(
        matches!(forbidden, GitHubError::Refused { status: 403 }),
        "{forbidden:?}"
    );
}

#[tokio::test]
async fn unreachable_server_is_reported_without_its_address() {
    let github = GitHub::new(
        "http://127.0.0.1:1/private-path".parse().unwrap(),
        REPOSITORY.to_owned(),
        Secret::new(TOKEN.to_owned()),
        Duration::ZERO,
    )
    .unwrap();

    let error = github.head().await.unwrap_err();

    assert!(matches!(error, GitHubError::Http(_)), "{error:?}");
    let shown = format!("{:?}", anyhow::Error::new(error));
    for hidden in [TOKEN, "private-path", REPOSITORY] {
        assert!(!shown.contains(hidden), "{shown}");
    }
}

async fn wait_asked(limit: impl FnOnce(&FakeGitHub)) -> Duration {
    let fake = FakeGitHub::start().await;
    let github = client(&fake);
    limit(&fake);
    github.put(b"allowed").await.unwrap();
    match github.put(b"limited").await.unwrap_err() {
        GitHubError::RateLimited { wait } => wait,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn rate_limit_says_how_long_to_wait() {
    let retry_after = wait_asked(|fake| fake.limit_after(1, 120)).await;
    let exhausted = wait_asked(|fake| fake.exhaust_after(1, 300)).await;
    let secondary = wait_asked(|fake| fake.secondary_limit_after(1)).await;

    assert_eq!(retry_after, Duration::from_secs(120));
    assert_eq!(exhausted, Duration::from_secs(300));
    assert_eq!(secondary, Duration::from_secs(60));
}

#[tokio::test]
async fn wait_asked_for_stays_between_a_second_and_an_hour() {
    let none = wait_asked(|fake| fake.limit_after(1, 0)).await;
    let endless = wait_asked(|fake| fake.limit_after(1, u64::MAX)).await;

    assert_eq!(none, Duration::from_secs(1));
    assert_eq!(endless, Duration::from_secs(60 * 60));
}

#[tokio::test]
async fn moved_branch_is_told_apart() {
    let fake = FakeGitHub::start().await;
    let github = client(&fake);
    let head = github.head().await.unwrap();
    let changes = [Change {
        path: "records/a".to_owned(),
        blob: Some(github.put(b"one").await.unwrap()),
    }];
    let at = datetime!(2026-12-28 03:00 UTC);
    fake.move_ref_once();

    let error = github.commit(&head, &changes, at).await.unwrap_err();

    assert!(matches!(error, GitHubError::Moved), "{error:?}");
    assert!(fake.files().is_empty());
    let moved = github.head().await.unwrap();
    assert_ne!(moved.commit, head.commit);
    github.commit(&moved, &changes, at).await.unwrap();
    assert_eq!(fake.files(), contents(&[("records/a", b"one")]));
}

#[tokio::test]
async fn blob_reads_back() {
    let fake = FakeGitHub::start().await;
    let github = client(&fake);
    let mut content = vec![0; 1024 * 1024];
    getrandom::fill(&mut content).unwrap();

    let sha = github.put(&content).await.unwrap();

    assert_eq!(github.read(&sha).await.unwrap(), content);
    assert_eq!(
        github.put(b"hello\n").await.unwrap(),
        "ce013625030ba8dba906f756967f9e9ca394464a"
    );
}

#[tokio::test]
async fn changes_github_cannot_apply_are_refused() {
    let fake = FakeGitHub::start().await;
    let github = client(&fake);
    let head = github.head().await.unwrap();
    let unknown = "0".repeat(40);
    let blob = github.put(b"one").await.unwrap();
    let unknown_tree = Head {
        tree: unknown.clone(),
        ..head.clone()
    };

    for (head, blob) in [
        (&head, None),
        (&head, Some(unknown)),
        (&unknown_tree, Some(blob)),
    ] {
        let changes = [Change {
            path: "records/a".to_owned(),
            blob,
        }];
        let error = github
            .commit(head, &changes, datetime!(2026-12-28 03:00 UTC))
            .await
            .unwrap_err();

        assert!(matches!(error, GitHubError::Status(422)), "{error:?}");
    }
    assert!(fake.commits().is_empty());
}

#[tokio::test]
async fn on_blob_runs_once_before_the_blob_is_answered() {
    let fake = FakeGitHub::start().await;
    let github = client(&fake);
    let runs = Arc::new(AtomicUsize::new(0));
    let seen = runs.clone();
    fake.on_blob(move || async move {
        tokio::task::yield_now().await;
        seen.fetch_add(1, Ordering::SeqCst);
    });

    github.put(b"one").await.unwrap();
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    github.put(b"two").await.unwrap();
    assert_eq!(runs.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn blob_limit_lets_other_writes_through_until_lifted() {
    let fake = FakeGitHub::start().await;
    let github = client(&fake);
    let head = github.head().await.unwrap();
    fake.limit_blobs_after(1, 90);

    let changes = [Change {
        path: "records/a".to_owned(),
        blob: Some(github.put(b"one").await.unwrap()),
    }];
    let limited = github.put(b"two").await.unwrap_err();
    github
        .commit(&head, &changes, datetime!(2026-12-28 03:00 UTC))
        .await
        .unwrap();
    fake.lift_limit();

    assert!(
        matches!(limited, GitHubError::RateLimited { wait } if wait == Duration::from_secs(90)),
        "{limited:?}"
    );
    github.put(b"two").await.unwrap();
}

#[tokio::test]
async fn lifting_the_limit_allows_every_write_again() {
    let fake = FakeGitHub::start().await;
    let github = client(&fake);
    fake.limit_after(0, 90);
    github.put(b"one").await.unwrap_err();

    fake.lift_limit();

    github.put(b"one").await.unwrap();
}
