mod summary;

use super::command::{Found, file_name};
use serde::Serialize;
use std::iter::Peekable;
use std::str::Chars;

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

pub fn judge(found: &Found, exit: Exit, output: &str) -> Option<Verdict> {
    if says_nothing(found, exit) {
        return None;
    }
    let summary = summary::read(&without_colours(output), found);
    let failed = match exit {
        Exit::Success if found.certainty.success => false,
        Exit::Failure(_) if found.certainty.failure => true,
        _ if summary.failed => true,
        _ if summary.passed => false,
        _ => return None,
    };
    let counts = summary
        .counts
        .filter(|counts| found.tests == 1 && (counts.failed > 0) == failed);
    Some(Verdict { failed, counts })
}

fn says_nothing(found: &Found, exit: Exit) -> bool {
    let Exit::Failure(code) = exit else {
        return false;
    };
    let pytest = found
        .arguments
        .iter()
        .any(|word| matches!(file_name(word), "pytest" | "py.test"));
    matches!(code, 124 | 126 | 127 | 128..) || pytest && (2..=5).contains(&code)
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

    fn judged(line: &str, exit: Exit, output: &str) -> Option<Verdict> {
        let found = find(line, &[]).unwrap_or_else(|| panic!("no test run in {line:?}"));
        judge(&found, exit, output)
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
            ("npm test", fixture!("npm-workspaces-failed"), failed(None)),
            ("make test", fixture!("make-failed"), failed(None)),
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
            ("cargo nextest run", fixture!("nextest-failed"), 4),
            ("go test ./...", fixture!("go-failed"), 3),
            ("go test ./...", fixture!("go-failed"), 1),
            ("pytest", fixture!("pytest-failed"), 1),
            ("vitest run", fixture!("vitest-failed"), 5),
            ("vitest run", fixture!("vitest-errors-failed"), 5),
            ("jest", fixture!("jest-failed"), 5),
            ("playwright test", fixture!("playwright-failed"), 6),
        ];
        for (command, output, lines) in cases {
            let line = format!("{command} 2>&1 | tail -{lines}");
            let verdict = judged(&line, Exit::Success, &last(output, lines));
            assert_eq!(verdict.map(|verdict| verdict.failed), Some(true), "{line}");
        }
    }

    #[test]
    fn pass_behind_tail_is_passed() {
        let cases = [
            ("cargo test", fixture!("cargo-passed"), 5, None),
            ("go test ./...", fixture!("go-passed"), 3, None),
            (
                "cargo nextest run",
                fixture!("nextest-passed"),
                3,
                Some([3, 0, 1]),
            ),
            ("pytest", fixture!("pytest-passed"), 1, Some([2, 0, 2])),
            ("vitest run", fixture!("vitest-passed"), 5, Some([3, 0, 2])),
            ("jest", fixture!("jest-passed"), 5, Some([3, 0, 2])),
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
    fn end_that_cannot_show_every_failure_is_unknown() {
        let cases = [
            (
                "cargo test --no-fail-fast",
                fixture!("cargo-no-fail-fast-failed"),
                1,
            ),
            ("vitest run", fixture!("vitest-failed"), 3),
            ("jest", fixture!("jest-load-failed"), 4),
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
        assert_eq!(judged("cargo test", Exit::Failure(1), ""), failed(None));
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
        assert_eq!(judged("cargo test", Exit::Failure(2), ""), failed(None));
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
        let later_build = format!("{}{output}", fixture!("cargo-passed"));
        assert_eq!(
            judged("cargo test | tee log", Exit::Success, &later_build),
            passed(Some([4, 0, 1]))
        );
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
