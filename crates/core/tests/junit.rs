mod support;

use dedoduro_core::clock::Clock;
use dedoduro_core::ids::TokenId;
use dedoduro_core::junit::{self, JunitError};
use dedoduro_core::kinds::{CaseResult, Counts, Mode, RunResult, TestRunData};
use dedoduro_core::migration::migrate;
use dedoduro_core::model::{Author, CallContext, NewRecord, ProjectArg};
use dedoduro_core::store::{Store, StoreConfig};
use serde_json::json;
use std::sync::Arc;
use time::macros::datetime;
use time::{Duration, OffsetDateTime};

const NOW: OffsetDateTime = datetime!(2026-12-20 12:00 UTC);
const NEXTEST: &str = include_str!("../testdata/junit/nextest.xml");
const PYTEST: &str = include_str!("../testdata/junit/pytest.xml");
const VITEST: &str = include_str!("../testdata/junit/vitest.xml");
const PLAYWRIGHT: &str = include_str!("../testdata/junit/playwright.xml");

fn counts(passed: u32, failed: u32, skipped: u32) -> Counts {
    Counts {
        passed,
        failed,
        skipped,
    }
}

fn names(data: &TestRunData) -> Vec<&str> {
    data.cases.iter().map(|case| case.name.as_str()).collect()
}

#[test]
fn imports_nextest() {
    let data = junit::import(NEXTEST, NOW).unwrap();

    assert_eq!(data.mode, Mode::Automated);
    assert_eq!(data.result, Some(RunResult::Failed));
    assert_eq!(data.counts, counts(3, 1, 1));
    assert_eq!(data.started_at, datetime!(2026-12-14 09:30 UTC));
    assert_eq!(
        data.finished_at,
        Some(datetime!(2026-12-14 09:30 UTC) + Duration::milliseconds(2500))
    );
    assert_eq!(names(&data), ["orchard-core::harvest::weighs_baskets"]);
    assert_eq!(data.cases[0].result, CaseResult::Failed);
    assert_eq!(
        data.cases[0].message.as_deref(),
        Some("assertion `left == right` failed: basket weight\n  left: 12\n  right: 14")
    );
}

#[test]
fn imports_pytest_without_offset_as_utc() {
    let data = junit::import(PYTEST, NOW).unwrap();

    assert_eq!(data.started_at, datetime!(2026-12-14 09:30:00.123456 UTC));
    assert_eq!(
        data.finished_at,
        Some(datetime!(2026-12-14 09:30:00.123456 UTC) + Duration::milliseconds(842))
    );
    assert_eq!(data.counts, counts(2, 1, 1));
    assert_eq!(names(&data), ["tests.test_kitchen::test_burns_toast"]);
    assert_eq!(
        data.cases[0].message.as_deref(),
        Some("AssertionError: assert 'burnt' == 'golden'")
    );
}

#[test]
fn imports_vitest() {
    let data = junit::import(VITEST, NOW).unwrap();

    assert_eq!(data.started_at, datetime!(2026-12-14 09:30 UTC));
    assert_eq!(
        data.finished_at,
        Some(datetime!(2026-12-14 09:30 UTC) + Duration::milliseconds(731))
    );
    assert_eq!(data.counts, counts(2, 1, 1));
    assert_eq!(
        names(&data),
        ["src/cart.test.ts::cart > applies the coupon"]
    );
    assert_eq!(
        data.cases[0].message.as_deref(),
        Some("expected 90 to be 85 // Object.is equality")
    );
}

#[test]
fn imports_playwright_text_only_failure() {
    let data = junit::import(PLAYWRIGHT, NOW).unwrap();

    assert_eq!(data.counts, counts(2, 1, 1));
    assert_eq!(
        names(&data),
        ["login.spec.ts::login.spec.ts › shows an error for a wrong password"]
    );
    let message = data.cases[0].message.as_deref().unwrap();
    assert!(
        message.starts_with("[chromium] › login.spec.ts:14:5"),
        "{message}"
    );
    assert!(!message.contains('\n'));
}

#[test]
fn counts_errors_as_failures() {
    let xml = r#"<testsuite name="s" timestamp="2026-12-14T09:30:00Z" time="1">
        <testcase classname="a" name="boom"><error message="panic" type="E"/></testcase>
        <testcase classname="a" name="bad"><failure message="no"/></testcase>
        <testcase name="plain"/>
    </testsuite>"#;

    let data = junit::import(xml, NOW).unwrap();

    assert_eq!(data.counts, counts(1, 2, 0));
    assert_eq!(names(&data), ["a::boom", "a::bad"]);
    assert_eq!(data.result, Some(RunResult::Failed));
}

#[test]
fn keeps_only_failed_cases() {
    let data = junit::import(PYTEST, NOW).unwrap();

    assert_eq!(data.cases.len(), 1);
    assert!(
        data.cases
            .iter()
            .all(|case| case.result == CaseResult::Failed)
    );
}

#[test]
fn passing_report_is_passed_without_cases() {
    let xml = r#"<testsuite name="s"><testcase name="one"/><testcase name="two"><skipped/></testcase></testsuite>"#;

    let data = junit::import(xml, NOW).unwrap();

    assert_eq!(data.result, Some(RunResult::Passed));
    assert_eq!(data.counts, counts(1, 0, 1));
    assert!(data.cases.is_empty());
    assert_eq!(data.started_at, NOW);
    assert_eq!(data.finished_at, Some(NOW));
}

#[test]
fn long_message_is_cut_at_500_characters() {
    let long = "é".repeat(700);
    let xml = format!(
        r#"<testsuite name="s"><testcase name="t"><failure>{long}
second line</failure></testcase></testsuite>"#
    );

    let data = junit::import(&xml, NOW).unwrap();

    assert_eq!(
        data.cases[0].message.as_deref().unwrap().chars().count(),
        500
    );
}

#[test]
fn malformed_xml_names_the_element() {
    let xml = r#"<testsuites><testsuite name="s"><testcase name="t"><failure message="x">"#;

    let error = junit::import(xml, NOW).unwrap_err();

    assert!(matches!(error, JunitError::Malformed(_)));
    assert!(error.to_string().contains("failure"), "{error}");
}

#[test]
fn bad_timestamp_is_malformed() {
    let xml = r#"<testsuite name="s" timestamp="yesterday"><testcase name="t"/></testsuite>"#;

    let error = junit::import(xml, NOW).unwrap_err();

    assert!(matches!(error, JunitError::Malformed(_)));
}

fn author() -> CallContext {
    CallContext {
        author: Author {
            token: "01939a4e-0000-7000-8000-000000000001"
                .parse::<TokenId>()
                .unwrap(),
            label: "laptop".to_string(),
            session: None,
            agent: None,
        },
        cwd: None,
        git_remote: None,
        project: ProjectArg::None,
    }
}

#[tokio::test]
async fn failure_message_is_redacted() {
    let Some(db) = support::database().await else {
        return;
    };
    migrate(db.connection()).await.unwrap();
    let clock: Clock = Arc::new(|| NOW);
    let store = Store::new(db.connection().clone(), clock, StoreConfig::default());
    let secret = concat!("ghp_", "abcdefghijklmnopqrstuvwxyz0123456789");
    let xml = format!(
        r#"<testsuite name="s"><testcase classname="a" name="leaks"><failure message="token {secret} rejected"/></testcase></testsuite>"#
    );
    let data = junit::import(&xml, NOW).unwrap();
    let record: NewRecord = serde_json::from_value(json!({
        "kind": "test_run", "project": "none", "title": "leaky",
        "data": serde_json::to_value(&data).unwrap()
    }))
    .unwrap();

    let written = store.add(&author(), record).await.unwrap();

    let stored = store.get(written.id).await.unwrap().version.data;
    let message = stored["cases"][0]["message"].as_str().unwrap();
    assert!(message.contains("[REDACTED:github-pat]"), "{message}");
    assert!(!message.contains(secret));
}

#[test]
fn huge_duration_is_malformed() {
    let xml = r#"<testsuite name="s" timestamp="2026-12-14T09:30:00Z" time="1e300"><testcase name="t"/></testsuite>"#;

    let error = junit::import(xml, NOW).unwrap_err();

    assert!(matches!(error, JunitError::Malformed(_)));
    assert!(error.to_string().contains("out of range"), "{error}");
}

#[test]
fn timestamp_near_the_end_of_time_is_malformed() {
    let xml = r#"<testsuites time="5"><testsuite name="s" timestamp="9999-12-31T23:59:59Z"><testcase name="t"/></testsuite></testsuites>"#;

    let error = junit::import(xml, NOW).unwrap_err();

    assert!(matches!(error, JunitError::Malformed(_)));
}

#[test]
fn negative_nan_and_infinite_durations_are_zero() {
    for time in ["-5", "NaN", "inf"] {
        let xml = format!(r#"<testsuite name="s" time="{time}"><testcase name="t"/></testsuite>"#);

        let data = junit::import(&xml, NOW).unwrap();

        assert_eq!(data.finished_at, Some(NOW), "{time}");
    }
}
