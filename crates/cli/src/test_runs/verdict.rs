mod summary;

use super::command::{Found, file_name};
use serde::Serialize;
use std::iter::Peekable;
use std::str::Chars;
use summary::Summary;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Success,
    Failure(i32),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Verdict {
    pub failed: bool,
    pub counts: Option<Counts>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Counts {
    pub passed: u32,
    pub failed: u32,
    pub skipped: u32,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Judgement {
    Settled(Verdict),
    Unsettled,
    NoResult,
}

impl Counts {
    fn are_empty(&self) -> bool {
        self.passed == 0 && self.failed == 0
    }
}

pub fn judge(found: &Found, exit: Exit, output: &str, already_there: bool) -> Judgement {
    if says_nothing(found, exit) {
        return Judgement::NoResult;
    }
    let summary = summary::read(&without_colours(output), found);
    let has_no_result = match exit {
        Exit::Success if found.certainty.success && !summary.direct => {
            summary.failed || summary.compile_error
        }
        Exit::Success => summary.empty,
        Exit::Failure(_) => never_ran(&summary, already_there),
    };
    if has_no_result {
        return Judgement::NoResult;
    }
    let failed = match exit {
        Exit::Success if found.certainty.success => false,
        Exit::Failure(_) if found.certainty.failure => true,
        _ if summary.failed => true,
        Exit::Success if summary.direct && summary.compile_error => true,
        _ if summary.passed => false,
        _ => return Judgement::Unsettled,
    };
    let counts = summary
        .counts
        .filter(|counts| found.tests == 1 && (counts.failed > 0) == failed);
    Judgement::Settled(Verdict { failed, counts })
}

fn says_nothing(found: &Found, exit: Exit) -> bool {
    let Exit::Failure(code) = exit else {
        return false;
    };
    let runs = |name: &str| found.arguments.iter().any(|word| file_name(word) == name);
    matches!(code, 124 | 126 | 127 | 128..)
        || runs("pytest") && (2..=5).contains(&code)
        || runs("unittest") && code == 5
}

fn never_ran(summary: &Summary, already_there: bool) -> bool {
    if summary.direct && summary.visible {
        return !summary.traced;
    }
    let missed = !summary.direct && summary.misses_a_target;
    let stayed_out = already_there && summary.mentions_cd;
    !summary.failed && (missed || stayed_out)
}

fn without_colours(output: &str) -> String {
    let mut shown = String::with_capacity(output.len());
    let mut characters = output.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '\x1b' => skip_escape(&mut characters),
            '\x0f' => {}
            _ => shown.push(character),
        }
    }
    shown
}

fn skip_escape(characters: &mut Peekable<Chars>) {
    match characters.next() {
        Some('[') => {
            characters.find(|character| matches!(character, '@'..='~'));
        }
        Some(']') => {
            while let Some(character) = characters.next_if(|character| *character != '\n') {
                if matches!(character, '\x07' | '\\') {
                    break;
                }
            }
        }
        Some('(' | ')') => {
            characters.next();
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_runs::command::find;

    macro_rules! fixture {
        ($name:literal) => {
            include_str!(concat!("../../testdata/runners/", $name, ".txt"))
        };
    }

    fn judgement(line: &str, exit: Exit, output: &str, already_there: bool) -> Judgement {
        let found = find(line, &[]).unwrap_or_else(|| panic!("no test run in {line:?}"));
        judge(&found, exit, output, already_there)
    }

    fn judged(line: &str, exit: Exit, output: &str) -> Option<Verdict> {
        match judgement(line, exit, output, false) {
            Judgement::Settled(verdict) => Some(verdict),
            Judgement::Unsettled | Judgement::NoResult => None,
        }
    }

    fn last(output: &str, lines: usize) -> String {
        let all: Vec<&str> = output.lines().collect();
        all[all.len().saturating_sub(lines)..].join("\n")
    }

    fn passed(counts: Option<[u32; 3]>) -> Option<Verdict> {
        verdict(false, counts)
    }

    fn failed(counts: Option<[u32; 3]>) -> Option<Verdict> {
        verdict(true, counts)
    }

    fn verdict(failed: bool, counts: Option<[u32; 3]>) -> Option<Verdict> {
        let counts = counts.map(|[passed, failed, skipped]| Counts {
            passed,
            failed,
            skipped,
        });
        Some(Verdict { failed, counts })
    }

    #[test]
    fn every_runner_summary_is_read() {
        let cargo = "cargo test";
        let nextest = "cargo nextest run";
        let go = "go test ./...";
        let go_verbose = "go test -v ./...";
        let pytest = "pytest";
        let vitest = "vitest run";
        let jest = "jest";
        let playwright = "playwright test";
        let cases = [
            (cargo, fixture!("cargo-passed"), passed(Some([4, 0, 1]))),
            (
                cargo,
                fixture!("cargo-nocapture-passed"),
                passed(Some([4, 0, 1])),
            ),
            (
                cargo,
                fixture!("cargo-color-passed"),
                passed(Some([4, 0, 1])),
            ),
            (cargo, fixture!("cargo-failed"), failed(Some([1, 1, 1]))),
            (
                cargo,
                fixture!("cargo-no-fail-fast-failed"),
                failed(Some([3, 1, 1])),
            ),
            (cargo, fixture!("cargo-compile-failed"), failed(None)),
            (nextest, fixture!("nextest-passed"), passed(Some([3, 0, 1]))),
            (nextest, fixture!("nextest-failed"), failed(Some([2, 1, 1]))),
            (go, fixture!("go-passed"), passed(None)),
            (go, fixture!("go-failed"), failed(None)),
            (go, fixture!("go-build-failed"), failed(None)),
            (
                go_verbose,
                fixture!("go-verbose-passed"),
                passed(Some([5, 0, 1])),
            ),
            (
                go_verbose,
                fixture!("go-verbose-failed"),
                failed(Some([4, 1, 1])),
            ),
            (pytest, fixture!("pytest-passed"), passed(Some([2, 0, 2]))),
            (
                cargo,
                fixture!("cargo-doctest-failed"),
                failed(Some([1, 1, 0])),
            ),
            (cargo, fixture!("cargo-killed-failed"), None),
            (
                nextest,
                fixture!("nextest-timed-out-failed"),
                failed(Some([1, 1, 0])),
            ),
            (
                nextest,
                fixture!("nextest-exec-failed"),
                failed(Some([0, 2, 0])),
            ),
            (nextest, fixture!("nextest-partial-failed"), failed(None)),
            (nextest, fixture!("nextest-no-tests-failed"), None),
            (nextest, fixture!("nextest-setup-failed"), None),
            (
                go_verbose,
                fixture!("go-verbose-glued-passed"),
                passed(None),
            ),
            (
                go_verbose,
                fixture!("go-verbose-printing-passed"),
                passed(Some([1, 0, 0])),
            ),
            (
                pytest,
                fixture!("pytest-errors-failed"),
                failed(Some([1, 2, 0])),
            ),
            (
                pytest,
                fixture!("pytest-clock-passed"),
                passed(Some([1, 0, 0])),
            ),
            (pytest, fixture!("pytest-coverage-failed"), None),
            (pytest, fixture!("pytest-exit-failed"), None),
            (vitest, fixture!("vitest-load-failed"), failed(None)),
            (vitest, fixture!("vitest-teardown-failed"), None),
            (jest, fixture!("jest-coverage-failed"), None),
            (jest, fixture!("jest-teardown-failed"), None),
            (
                jest,
                fixture!("jest-written-passed"),
                passed(Some([1, 0, 0])),
            ),
            (
                jest,
                fixture!("jest-updated-passed"),
                passed(Some([1, 0, 0])),
            ),
            (
                jest,
                fixture!("jest-removed-passed"),
                passed(Some([1, 0, 0])),
            ),
            (
                jest,
                fixture!("jest-file-removed-passed"),
                passed(Some([1, 0, 0])),
            ),
            (
                jest,
                fixture!("jest-files-removed-passed"),
                passed(Some([1, 0, 0])),
            ),
            (jest, fixture!("jest-obsolete-failed"), None),
            (jest, fixture!("jest-obsolete-file-failed"), None),
            (jest, fixture!("jest-coverage-data-failed"), None),
            (jest, fixture!("jest-skipped-suite-failed"), failed(None)),
            (pytest, fixture!("pytest-warnings-failed"), None),
            (go, fixture!("go-untested-passed"), passed(None)),
            (
                playwright,
                fixture!("playwright-words-failed"),
                failed(Some([1, 1, 1])),
            ),
            (
                playwright,
                fixture!("playwright-interrupted-failed"),
                failed(Some([0, 2, 0])),
            ),
            (pytest, fixture!("pytest-failed"), failed(Some([2, 2, 2]))),
            (
                pytest,
                fixture!("pytest-quiet-passed"),
                passed(Some([2, 0, 2])),
            ),
            (
                pytest,
                fixture!("pytest-quiet-failed"),
                failed(Some([2, 2, 2])),
            ),
            (vitest, fixture!("vitest-passed"), passed(Some([3, 0, 2]))),
            (vitest, fixture!("vitest-failed"), failed(Some([2, 1, 2]))),
            (
                vitest,
                fixture!("vitest-color-failed"),
                failed(Some([2, 1, 2])),
            ),
            (vitest, fixture!("vitest-errors-failed"), failed(None)),
            (jest, fixture!("jest-passed"), passed(Some([3, 0, 2]))),
            (jest, fixture!("jest-failed"), failed(Some([2, 1, 2]))),
            (jest, fixture!("jest-load-failed"), failed(None)),
            (
                playwright,
                fixture!("playwright-passed"),
                passed(Some([2, 0, 1])),
            ),
            (
                playwright,
                fixture!("playwright-failed"),
                failed(Some([1, 1, 1])),
            ),
            (
                playwright,
                fixture!("playwright-teardown-failed"),
                failed(None),
            ),
            ("npm test", fixture!("npm-workspaces-failed"), None),
            ("npm test", fixture!("npm-chained-failed"), None),
            ("make test", fixture!("make-failed"), None),
        ];
        for (at, (command, output, expected)) in cases.into_iter().enumerate() {
            let line = format!("{command} | tee run.log");
            assert_eq!(
                judged(&line, Exit::Success, output),
                expected,
                "case {at}: {line}"
            );
        }
    }

    #[test]
    fn failure_behind_a_pipe_is_failed() {
        let cases = [
            ("cargo test", fixture!("cargo-failed"), 5),
            (
                "cargo test --no-fail-fast",
                fixture!("cargo-no-fail-fast-failed"),
                5,
            ),
            (
                "cargo test --no-fail-fast",
                fixture!("cargo-no-fail-fast-failed"),
                2,
            ),
            ("cargo test", fixture!("cargo-compile-failed"), 5),
            ("cargo test", fixture!("cargo-startup-failed"), 20),
            ("cargo nextest run", fixture!("nextest-failed"), 4),
            ("go test ./...", fixture!("go-failed"), 3),
            ("go test ./...", fixture!("go-failed"), 1),
            ("pytest", fixture!("pytest-failed"), 1),
            ("vitest run", fixture!("vitest-failed"), 5),
            ("vitest run", fixture!("vitest-errors-failed"), 5),
            ("jest", fixture!("jest-failed"), 5),
            ("playwright test", fixture!("playwright-failed"), 6),
            ("cargo test", fixture!("cargo-doctest-failed"), 1),
            ("cargo nextest run", fixture!("nextest-failed"), 1),
            ("cargo nextest run", fixture!("nextest-partial-failed"), 1),
            ("npm test", fixture!("pytest-failed"), 1),
            ("timeout 60 cargo test", fixture!("cargo-failed"), 5),
            ("playwright test", fixture!("playwright-teardown-failed"), 3),
        ];
        for (command, output, lines) in cases {
            let line = format!("{command} 2>&1 | tail -{lines}");
            let verdict = judged(&line, Exit::Success, &last(output, lines));
            assert_eq!(verdict.map(|verdict| verdict.failed), Some(true), "{line}");
        }
    }

    #[test]
    fn pass_behind_tail_is_passed() {
        let cargo = fixture!("cargo-passed");
        let pytest = fixture!("pytest-passed");
        let cases = [
            ("cargo test", cargo, 20, None),
            ("cargo test", cargo, 3, None),
            ("cargo +nightly test", cargo, 20, None),
            ("go test ./...", fixture!("go-passed"), 20, None),
            (
                "cargo nextest run",
                fixture!("nextest-passed"),
                20,
                Some([3, 0, 1]),
            ),
            ("pytest", pytest, 20, Some([2, 0, 2])),
            ("python -m pytest", pytest, 1, Some([2, 0, 2])),
            (
                "pytest",
                fixture!("pytest-clock-passed"),
                1,
                Some([1, 0, 0]),
            ),
            ("vitest run", fixture!("vitest-passed"), 20, Some([3, 0, 2])),
            ("jest", fixture!("jest-passed"), 20, Some([3, 0, 2])),
            (
                "playwright test",
                fixture!("playwright-passed"),
                20,
                Some([2, 0, 1]),
            ),
            (
                "playwright test",
                fixture!("playwright-passed"),
                3,
                Some([2, 0, 1]),
            ),
        ];
        for (command, output, lines, counts) in cases {
            let line = format!("{command} 2>&1 | tail -{lines}");
            let verdict = judged(&line, Exit::Success, &last(output, lines));
            assert_eq!(verdict, passed(counts), "{line}");
        }
    }

    #[test]
    fn output_that_goes_on_after_a_passed_summary_is_unknown() {
        let cases = [
            ("cargo test", fixture!("cargo-killed-failed"), 20),
            ("cargo nextest run", fixture!("nextest-no-tests-failed"), 5),
            ("cargo nextest run", fixture!("nextest-setup-failed"), 6),
            ("pytest", fixture!("pytest-coverage-failed"), 5),
            ("pytest", fixture!("pytest-exit-failed"), 5),
            ("jest", fixture!("jest-coverage-failed"), 8),
            ("jest", fixture!("jest-teardown-failed"), 20),
            ("jest", fixture!("jest-obsolete-failed"), 20),
            ("jest", fixture!("jest-obsolete-file-failed"), 20),
            ("jest", fixture!("jest-coverage-data-failed"), 20),
            ("pytest", fixture!("pytest-warnings-failed"), 5),
            ("vitest run", fixture!("vitest-teardown-failed"), 15),
        ];
        for (command, output, lines) in cases {
            let line = format!("{command} 2>&1 | tail -{lines}");
            let verdict = judged(&line, Exit::Success, &last(output, lines));
            assert_eq!(verdict, None, "{line}");
        }
        let errors_first = fixture!("cargo-startup-behind-tail-failed");
        assert_eq!(
            judged("cargo test | tail -5", Exit::Success, errors_first),
            None
        );
        let passing = format!("{}done\n", fixture!("cargo-passed"));
        assert_eq!(
            judged("cargo test | tail -5; echo done", Exit::Success, &passing),
            None
        );
    }

    #[test]
    fn nextest_that_did_not_run_every_test_is_not_passed() {
        let cases = [
            (fixture!("nextest-partial-failed"), "warning: 1/3"),
            (fixture!("nextest-no-tests-failed"), "error: no tests"),
        ];
        for (output, after) in cases {
            let upto = &output[..output.find(after).unwrap()];
            let verdict = judged("cargo nextest run | tee log", Exit::Success, upto);
            assert_eq!(verdict, None, "{after}");
        }
    }

    #[test]
    fn wrapper_never_passes_without_certainty() {
        let cases = [
            ("npm test | tee log", fixture!("npm-chained-failed")),
            ("npm test; echo done", fixture!("npm-chained-failed")),
            ("just test | tee log", fixture!("jest-passed")),
            ("make test; make lint; echo x", fixture!("make-failed")),
            ("make test | tee log", fixture!("cargo-passed")),
        ];
        for (line, output) in cases {
            assert_eq!(judged(line, Exit::Success, output), None, "{line}");
        }
    }

    #[test]
    fn passing_wrapper_that_shows_a_failure_is_no_result() {
        let cases = [
            ("npm test", fixture!("vitest-failed")),
            ("npm test", fixture!("jest-load-failed")),
            ("make test", fixture!("cargo-failed")),
            ("make test", fixture!("cargo-compile-failed")),
            ("make test", fixture!("cargo-harness-usage-failed")),
            ("just test", fixture!("go-build-failed")),
            ("cargo test && npm test", fixture!("pytest-failed")),
        ];
        for (line, output) in cases {
            let nothing = judgement(line, Exit::Success, output, false);
            assert_eq!(nothing, Judgement::NoResult, "{line}");
        }
    }

    #[test]
    fn another_command_of_the_line_does_not_fail_the_tests() {
        let clippy = fixture!("cargo-clippy-failed");
        let tests_then_clippy = format!("{}\n{clippy}", last(fixture!("cargo-passed"), 3));
        let cases = [
            ("cargo clippy -- -D warnings && cargo test", 101, clippy),
            (
                "cargo test 2>&1 | tail -3 && cargo clippy",
                101,
                tests_then_clippy.as_str(),
            ),
            ("cargo test > /dev/null 2>&1 && cargo clippy", 101, clippy),
            ("make lint && make test", 2, fixture!("make-failed")),
            ("make test && make lint", 2, fixture!("make-failed")),
        ];
        for (line, code, output) in cases {
            assert_eq!(judged(line, Exit::Failure(code), output), None, "{line}");
        }
    }

    #[test]
    fn pass_under_timeout_must_be_certain() {
        let killed = fixture!("go-killed-failed");
        assert_eq!(
            judged(
                "timeout 15 go test ./... 2>&1 | tail -20",
                Exit::Success,
                killed
            ),
            None
        );
        assert_eq!(
            judged(
                "timeout 5 cargo test 2>&1 | tail -20",
                Exit::Success,
                fixture!("cargo-killed-failed")
            ),
            None
        );
        let output = fixture!("cargo-passed");
        assert_eq!(
            judged("timeout 60 cargo test | tail -20", Exit::Success, output),
            None
        );
        assert_eq!(
            judged("timeout 60 cargo test", Exit::Success, output),
            passed(Some([4, 0, 1]))
        );
    }

    #[test]
    fn pass_with_a_coverage_option_must_be_certain() {
        let output = last(fixture!("pytest-coverage-failed"), 1);
        assert_eq!(
            judged("pytest --cov=mod 2>&1 | tail -1", Exit::Success, &output),
            None
        );
        let jest = fixture!("jest-passed");
        assert_eq!(
            judged("jest --coverage | tee log", Exit::Success, jest),
            None
        );
        assert_eq!(
            judged("jest --coverage", Exit::Success, jest),
            passed(Some([3, 0, 2]))
        );
    }

    #[test]
    fn truncated_output_has_no_end() {
        let truncated = |output: &str| format!("{output}... [120 characters truncated] ...\n");
        let line = "cargo test | tee log";
        let passing = truncated(fixture!("cargo-passed"));
        assert_eq!(judged(line, Exit::Success, &passing), None);
        let failing = truncated(fixture!("cargo-failed"));
        assert_eq!(judged(line, Exit::Success, &failing), failed(None));
    }

    #[test]
    fn go_counts_are_left_out_when_a_case_is_missing() {
        let output = fixture!("go-verbose-glued-passed");
        assert_eq!(judged("go test -v .", Exit::Success, output), passed(None));
    }

    #[test]
    fn unterminated_escape_ends_with_its_line() {
        let output = format!(
            "{}\x1b]raw\n{}",
            fixture!("cargo-passed"),
            fixture!("cargo-failed")
        );
        assert_eq!(
            judged("cargo test | tee log", Exit::Success, &output),
            failed(Some([5, 1, 2]))
        );
    }

    #[test]
    fn counts_need_one_command_and_one_runner() {
        assert_eq!(
            judged(
                "cargo test && npm test",
                Exit::Success,
                fixture!("jest-passed")
            ),
            passed(None)
        );
        let two = format!("{}{}", fixture!("pytest-failed"), fixture!("jest-passed"));
        assert_eq!(judged("make test", Exit::Failure(2), &two), failed(None));
    }

    #[test]
    fn end_that_cannot_show_every_failure_is_unknown() {
        let cases = [
            (
                "cargo test --no-fail-fast",
                fixture!("cargo-no-fail-fast-failed"),
                1,
            ),
            ("vitest run", fixture!("vitest-failed"), 3),
            ("jest", fixture!("jest-load-failed"), 4),
            ("vitest run", fixture!("vitest-load-failed"), 4),
            ("playwright test", fixture!("playwright-failed"), 3),
            ("playwright test", fixture!("playwright-passed"), 2),
            ("npm test", fixture!("npm-workspaces-failed"), 3),
            ("npm test", fixture!("vitest-passed"), 5),
            ("make test", fixture!("go-passed"), 3),
        ];
        for (command, output, lines) in cases {
            let line = format!("{command} 2>&1 | tail -{lines}");
            assert_eq!(
                judged(&line, Exit::Success, &last(output, lines)),
                None,
                "{line}"
            );
        }
    }

    #[test]
    fn pass_behind_grep_is_unknown() {
        let output = fixture!("cargo-passed");
        assert_eq!(
            judged("cargo test | grep result", Exit::Success, output),
            None
        );
        assert_eq!(
            judged(
                "pytest 2>/dev/null | cat",
                Exit::Success,
                fixture!("pytest-passed")
            ),
            None
        );
        assert_eq!(
            judged(
                "cargo test | grep result",
                Exit::Success,
                fixture!("cargo-failed")
            ),
            failed(None)
        );
    }

    #[test]
    fn exit_code_wins_when_it_is_certain() {
        assert_eq!(
            judged("cargo test", Exit::Success, fixture!("cargo-passed")),
            passed(Some([4, 0, 1]))
        );
        assert_eq!(
            judged("cargo test", Exit::Failure(101), fixture!("cargo-failed")),
            failed(Some([1, 1, 1]))
        );
        assert_eq!(judged("cargo test", Exit::Success, ""), passed(None));
        assert_eq!(judged("npm test", Exit::Failure(1), ""), failed(None));
    }

    #[test]
    fn summary_that_contradicts_the_exit_code_gives_no_counts() {
        assert_eq!(
            judged("cargo test", Exit::Success, fixture!("cargo-failed")),
            passed(None)
        );
        assert_eq!(
            judged("pytest", Exit::Failure(1), fixture!("pytest-passed")),
            failed(None)
        );
    }

    #[test]
    fn killed_or_missing_commands_are_no_result() {
        for code in [124, 126, 127, 128, 130, 137] {
            assert_eq!(
                judged("cargo test", Exit::Failure(code), fixture!("cargo-failed")),
                None,
                "{code}"
            );
        }
    }

    #[test]
    fn pytest_without_tests_is_no_result() {
        for line in [
            "pytest",
            "python -m pytest",
            "uv run pytest",
            ".venv/bin/pytest -q",
        ] {
            for code in 2..=5 {
                assert_eq!(judged(line, Exit::Failure(code), ""), None, "{line} {code}");
            }
        }
        assert_eq!(judged("npm test", Exit::Failure(2), ""), failed(None));
    }

    #[test]
    fn unittest_without_tests_is_no_result() {
        let output = fixture!("unittest-none-failed");
        for line in ["python3 -m unittest", "uv run python -m unittest -v"] {
            let nothing = judgement(line, Exit::Failure(5), output, false);
            assert_eq!(nothing, Judgement::NoResult, "{line}");
            assert_eq!(judged(line, Exit::Failure(1), output), failed(None));
        }
        assert_eq!(judged("npm test", Exit::Failure(5), ""), failed(None));
    }

    #[test]
    fn failing_command_that_left_no_trace_of_the_tests_is_no_result() {
        let cases = [
            (
                "cargo test -p nope",
                101,
                fixture!("cargo-no-package-failed"),
            ),
            (
                "cargo test --test nope",
                101,
                fixture!("cargo-no-target-failed"),
            ),
            ("cargo test", 101, fixture!("cargo-outside-failed")),
            ("cargo test --bogus", 1, fixture!("cargo-usage-failed")),
            (
                "cargo test -- --bogus",
                101,
                fixture!("cargo-harness-usage-failed"),
            ),
            (
                "cargo nextest run typo",
                4,
                fixture!("nextest-no-tests-failed"),
            ),
            (
                "cargo nextest run -p nope",
                101,
                fixture!("nextest-no-package-failed"),
            ),
            ("go test ./nope", 1, fixture!("go-missing-failed")),
            (
                "go test ./math ./nope",
                1,
                fixture!("go-missing-beside-passed-failed"),
            ),
            ("python3 -m pytest", 1, fixture!("pytest-missing-failed")),
            ("pytest", 1, "running 2 tests\n"),
            ("uv run pytest", 1, fixture!("pytest-no-solution-failed")),
            ("npx jest nope", 1, fixture!("jest-none-failed")),
            ("npx vitest run nope", 1, fixture!("vitest-none-failed")),
            ("vitest run", 1, fixture!("vitest-config-failed")),
            (
                "playwright test nope",
                1,
                fixture!("playwright-none-failed"),
            ),
            ("playwright test", 1, fixture!("playwright-setup-failed")),
            ("cd sub 2>/dev/null && cargo test", 1, ""),
            (
                "cargo fmt --check && cargo test -p nope",
                101,
                fixture!("cargo-no-package-failed"),
            ),
        ];
        for (line, code, output) in cases {
            let nothing = judgement(line, Exit::Failure(code), output, false);
            assert_eq!(nothing, Judgement::NoResult, "{line}");
        }
    }

    #[test]
    fn failing_command_that_left_a_trace_of_the_tests_is_failed() {
        let cases = [
            ("cargo test", 101, fixture!("cargo-failed")),
            ("cargo test", 101, fixture!("cargo-doctest-failed")),
            ("cargo test", 101, fixture!("cargo-compile-failed")),
            (
                "cargo test -- --test-threads=1",
                101,
                fixture!("cargo-aborted-failed"),
            ),
            ("cargo nextest run", 100, fixture!("nextest-failed")),
            ("cargo nextest run", 101, fixture!("nextest-compile-failed")),
            ("cargo nextest run", 105, fixture!("nextest-setup-failed")),
            ("go test ./...", 1, fixture!("go-failed")),
            ("go test ./...", 1, fixture!("go-build-failed")),
            ("go test ./broken", 1, fixture!("go-setup-failed")),
            ("pytest", 1, fixture!("pytest-failed")),
            ("pytest -qq", 1, fixture!("pytest-silent-failed")),
            ("pytest --cov=mod", 1, fixture!("pytest-coverage-failed")),
            (
                "pytest --max-warnings=0",
                6,
                fixture!("pytest-warnings-failed"),
            ),
            ("vitest run", 1, fixture!("vitest-failed")),
            ("vitest run", 1, fixture!("vitest-load-failed")),
            ("vitest run", 1, fixture!("vitest-teardown-failed")),
            ("jest", 1, fixture!("jest-failed")),
            ("jest", 1, fixture!("jest-load-failed")),
            ("jest --coverage", 1, fixture!("jest-coverage-failed")),
            ("jest", 1, fixture!("jest-obsolete-failed")),
            ("playwright test", 1, fixture!("playwright-failed")),
            ("playwright test", 1, fixture!("playwright-load-failed")),
            ("playwright test", 1, fixture!("playwright-teardown-failed")),
        ];
        for (line, code, output) in cases {
            let verdict = judged(line, Exit::Failure(code), output);
            assert_eq!(verdict.map(|verdict| verdict.failed), Some(true), "{line}");
        }
    }

    #[test]
    fn passing_command_that_ran_no_test_is_no_result() {
        let cases = [
            ("cargo test tyop", fixture!("cargo-none-passed")),
            (
                "cargo test tyop 2>&1 | tail -5",
                &last(fixture!("cargo-none-passed"), 5),
            ),
            (
                "cargo test 2>&1 | tail -4",
                &last(fixture!("cargo-no-doctests-passed"), 4),
            ),
            (
                "cargo nextest run --no-tests=pass tyop",
                fixture!("nextest-none-passed"),
            ),
            (
                "cargo nextest run --no-tests=pass tyop | tail -3",
                &last(fixture!("nextest-none-passed"), 3),
            ),
            ("go test -run Tyop ./...", fixture!("go-none-passed")),
            (
                "go test -run Tyop ./... | tail -1",
                &last(fixture!("go-none-passed"), 1),
            ),
            (
                "go test -cover -run Tyop ./...",
                fixture!("go-cover-none-passed"),
            ),
            ("go test ./plain", fixture!("go-untested-only-passed")),
            (
                "go test -cover ./plain",
                fixture!("go-cover-untested-only-passed"),
            ),
            ("pytest", fixture!("pytest-skipped-passed")),
            ("jest --passWithNoTests nope", fixture!("jest-none-passed")),
            ("jest --onlyChanged", fixture!("jest-unchanged-passed")),
            ("jest -t tyop", fixture!("jest-skipped-passed")),
            (
                "vitest run --passWithNoTests nope",
                fixture!("vitest-none-passed"),
            ),
            ("vitest run nope", fixture!("vitest-none-passed")),
            ("vitest run -t tyop", fixture!("vitest-skipped-passed")),
            (
                "playwright test --pass-with-no-tests nope",
                fixture!("playwright-none-passed"),
            ),
            ("playwright test", fixture!("playwright-skipped-passed")),
        ];
        for (line, output) in cases {
            let nothing = judgement(line, Exit::Success, output, false);
            assert_eq!(nothing, Judgement::NoResult, "{line}");
        }
    }

    #[test]
    fn pass_with_some_test_in_it_is_passed() {
        let cases = [
            (
                "cargo test",
                fixture!("cargo-no-doctests-passed"),
                Some([3, 0, 0]),
            ),
            (
                "cargo test 2>&1 | tail -20",
                fixture!("cargo-no-doctests-passed"),
                None,
            ),
            ("go test ./...", fixture!("go-untested-passed"), None),
            ("go test -cover ./...", fixture!("go-cover-passed"), None),
            (
                "go test ./...",
                &format!("no newline{}", fixture!("go-untested-passed")),
                None,
            ),
            ("pytest", fixture!("pytest-xfailed-passed"), Some([0, 0, 1])),
            (
                "jest --passWithNoTests",
                fixture!("jest-passed"),
                Some([3, 0, 2]),
            ),
            (
                "vitest run --passWithNoTests",
                fixture!("vitest-passed"),
                Some([3, 0, 2]),
            ),
            (
                "playwright test --pass-with-no-tests",
                fixture!("playwright-passed"),
                Some([2, 0, 1]),
            ),
            ("playwright test", "\n", None),
            (
                "jest",
                &format!("No tests found\n{}", fixture!("jest-passed")),
                Some([3, 0, 2]),
            ),
            (
                "vitest run",
                &format!("No test files found\n{}", fixture!("vitest-passed")),
                Some([3, 0, 2]),
            ),
            (
                "cargo nextest run",
                &format!(
                    "Summary [ 0s] 0 tests run: 0 passed\n{}",
                    fixture!("nextest-passed")
                ),
                Some([3, 0, 1]),
            ),
            ("cargo test > log", fixture!("cargo-none-passed"), None),
            ("npm test", fixture!("jest-none-passed"), None),
        ];
        for (line, output, counts) in cases {
            assert_eq!(
                judged(line, Exit::Success, output),
                passed(counts),
                "{line}"
            );
        }
    }

    #[test]
    fn exit_code_decides_a_failure_whose_output_is_not_visible() {
        for line in ["cargo test > log 2>&1", "pytest -q 2>/dev/null"] {
            assert_eq!(judged(line, Exit::Failure(1), ""), failed(None), "{line}");
        }
        let cut = "   Compiling a\n... [120 characters truncated] ...\n   Compiling b\n";
        assert_eq!(judged("cargo test", Exit::Failure(101), cut), failed(None));
        let printed = format!("{cut}{}", fixture!("npm-missing-failed"));
        let still_failed = judged("cargo test", Exit::Failure(101), &printed);
        assert_eq!(still_failed, failed(None));
    }

    #[test]
    fn mistyped_name_behind_a_pipe_is_not_a_failure() {
        let cases = [
            (
                "cargo test -- --bogus 2>&1 | tail -20",
                fixture!("cargo-harness-usage-failed"),
            ),
            (
                "cargo test -q -- --bogus 2>&1 | cat",
                fixture!("cargo-quiet-harness-usage-failed"),
            ),
            (
                "go test ./nope 2>&1 | tail -20",
                fixture!("go-missing-failed"),
            ),
            (
                "go test ./math ./nope 2>&1 | tail -20",
                fixture!("go-missing-beside-passed-failed"),
            ),
        ];
        for (line, output) in cases {
            assert_eq!(judged(line, Exit::Success, output), None, "{line}");
        }
    }

    #[test]
    fn missing_script_or_target_is_no_result() {
        let cases = [
            ("npm test", fixture!("npm-missing-failed")),
            ("npm test", fixture!("npm-9-missing-failed")),
            ("pnpm test", fixture!("pnpm-missing-failed")),
            ("pnpm test", fixture!("pnpm-9-missing-failed")),
            ("pnpm test", fixture!("pnpm-no-package-failed")),
            ("yarn test", fixture!("yarn-missing-failed")),
            ("yarn test", fixture!("yarn-classic-missing-failed")),
            ("yarn test", fixture!("yarn-classic-no-package-failed")),
            ("bun run test", fixture!("bun-missing-failed")),
            ("bun run test:e2e", fixture!("bun-missing-suffixed-failed")),
            ("make test", fixture!("make-missing-failed")),
            ("make test", fixture!("make-nested-missing-failed")),
            ("just test", fixture!("just-missing-failed")),
            ("just test", fixture!("just-no-file-failed")),
        ];
        for (line, output) in cases {
            let nothing = judgement(line, Exit::Failure(1), output, false);
            assert_eq!(nothing, Judgement::NoResult, "{line}: {output}");
            let after_a_failure = format!("{}{output}", fixture!("jest-failed"));
            let verdict = judged(line, Exit::Failure(1), &after_a_failure);
            assert_eq!(verdict.map(|verdict| verdict.failed), Some(true), "{line}");
        }
        let printed = format!(
            "{}{}",
            fixture!("pytest-warnings-failed"),
            fixture!("make-missing-failed")
        );
        assert_eq!(judged("pytest", Exit::Failure(6), &printed), failed(None));
    }

    #[test]
    fn cd_that_failed_before_the_tests_is_no_result() {
        let complaint = "bash: line 1: cd: sub: No such file or directory";
        let fail = Exit::Failure(1);
        for line in ["cd sub && npm test", "cd sub && cargo test > log 2>&1"] {
            let nothing = judgement(line, fail, complaint, true);
            assert_eq!(nothing, Judgement::NoResult, "{line}");
        }
        let failed_run = |line: &str, exit, output: &str, already_there| match judgement(
            line,
            exit,
            output,
            already_there,
        ) {
            Judgement::Settled(verdict) => Some(verdict.failed),
            Judgement::Unsettled | Judgement::NoResult => None,
        };
        let printed = |output: &str| format!("{output}{complaint}\n");
        let warned = printed(fixture!("pytest-warnings-failed"));
        let passed = printed(fixture!("cargo-passed"));
        let cases = [
            (
                "cd sub && npm test",
                fail,
                complaint.to_owned(),
                false,
                true,
            ),
            (
                "cd sub && npm test",
                Exit::Success,
                complaint.to_owned(),
                true,
                false,
            ),
            ("cd sub; cargo test", Exit::Success, passed, true, false),
            ("cd sub && npm test", fail, "boom".to_owned(), true, true),
            (
                "cd sub && npm test",
                fail,
                printed(fixture!("jest-failed")),
                true,
                true,
            ),
            ("cd sub && pytest", Exit::Failure(6), warned, true, true),
        ];
        for (line, exit, output, already_there, expected) in cases {
            let result = failed_run(line, exit, &output, already_there);
            assert_eq!(result, Some(expected), "{line}: {output}");
        }
    }

    #[test]
    fn counts_of_a_cut_cargo_output_are_left_out() {
        let output = fixture!("cargo-passed");
        assert_eq!(
            judged("cargo test | tail -20", Exit::Success, output),
            passed(None)
        );
        let truncated = format!("... [120 characters truncated] ...\n{output}");
        assert_eq!(
            judged("cargo test", Exit::Success, &truncated),
            passed(None)
        );
        let verbose = format!(
            "... [120 characters truncated] ...\n{}",
            fixture!("go-verbose-passed")
        );
        assert_eq!(
            judged("go test -v ./...", Exit::Success, &verbose),
            passed(None)
        );
    }

    #[test]
    fn compile_error_is_failed_without_counts() {
        let output = fixture!("cargo-compile-failed");
        assert_eq!(
            judged("cargo test", Exit::Failure(101), output),
            failed(None)
        );
        assert_eq!(
            judged("cargo test | tee log", Exit::Success, output),
            failed(None)
        );
        assert_eq!(judged("make test | tee log", Exit::Success, output), None);
        let later_build = format!("{}{output}", fixture!("cargo-passed"));
        assert_eq!(
            judged("cargo test | tee log", Exit::Success, &later_build),
            None
        );
    }

    #[test]
    fn output_of_a_later_command_does_not_fail_a_direct_one() {
        let output = format!(
            "{}{}",
            fixture!("cargo-passed"),
            fixture!("playwright-failed")
        );
        assert_eq!(
            judged("cargo test | tee log && ./e2e.sh", Exit::Success, &output),
            None
        );
    }

    #[test]
    fn line_of_one_package_fails_a_go_run_cut_at_the_head() {
        let output = fixture!("go-build-failed");
        let head: Vec<&str> = output.lines().take(3).collect();
        assert_eq!(
            judged("go test ./... | head -3", Exit::Success, &head.join("\n")),
            failed(None)
        );
    }

    #[test]
    fn total_that_may_not_be_the_only_one_gives_no_counts() {
        let output = last(fixture!("pytest-failed"), 1);
        for line in ["npm test | tail -1", "pytest | grep passed"] {
            assert_eq!(judged(line, Exit::Success, &output), failed(None), "{line}");
        }
    }

    #[test]
    fn last_fail_word_of_a_filtered_go_output_decides_nothing() {
        let output = fixture!("go-verbose-printing-passed");
        let head: Vec<&str> = output.lines().take(6).collect();
        assert_eq!(head.last(), Some(&"FAIL"));
        let verdict = judged("go test -v . | head -6", Exit::Success, &head.join("\n"));
        assert_eq!(verdict, None);
    }

    #[test]
    fn jest_pass_needs_every_line_of_its_closing_block() {
        let cases = [
            ("Test Suites: 2 passed", "Test Suites: 2 pending"),
            ("1 todo, 3 passed", "1 pending, 3 passed"),
            ("Time:", "Took:"),
            ("Ran all test suites.", "done"),
        ];
        for (from, to) in cases {
            let output = fixture!("jest-passed").replace(from, to);
            let verdict = judged("jest | tee log", Exit::Success, &output);
            assert_eq!(verdict, None, "{to}");
        }
    }

    #[test]
    fn two_suites_behind_a_pipe_are_unknown() {
        let line = "cargo test | tee a && pytest | tee b";
        let passing = format!("{}{}", fixture!("cargo-passed"), fixture!("pytest-passed"));
        assert_eq!(judged(line, Exit::Success, &passing), None);
        let failing = format!("{}{}", fixture!("pytest-failed"), fixture!("pytest-passed"));
        assert_eq!(
            judged(
                "pytest a | tee a && pytest b | tee b",
                Exit::Success,
                &failing
            ),
            failed(None)
        );
    }

    #[test]
    fn test_that_prints_a_summary_does_not_decide() {
        let printing = last(fixture!("cargo-nocapture-printing-passed"), 30);
        assert_eq!(
            judged(
                "cargo test -- --nocapture 2>&1 | tail -30",
                Exit::Success,
                &printing
            ),
            passed(None)
        );
        let go = fixture!("go-verbose-printing-passed");
        assert_eq!(
            judged("go test -v . | tee log", Exit::Success, go),
            passed(Some([1, 0, 0]))
        );
        let block = format!("  1 failed\n\n{}", fixture!("playwright-passed"));
        assert_eq!(
            judged("playwright test | tee log", Exit::Success, &block),
            passed(Some([2, 0, 1]))
        );
        assert_eq!(
            judged(
                "cargo test | tail -30",
                Exit::Success,
                fixture!("cargo-nocapture-passed")
            ),
            passed(None)
        );
        assert_eq!(
            judged(
                "playwright test | tee log",
                Exit::Success,
                fixture!("playwright-passed")
            ),
            passed(Some([2, 0, 1]))
        );
        let early = format!("1 failed in 0.01s\n{}", fixture!("pytest-passed"));
        assert_eq!(
            judged("pytest -s | tee log", Exit::Success, &early),
            passed(Some([2, 0, 2]))
        );
    }
}
