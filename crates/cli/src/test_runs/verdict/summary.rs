use super::Counts;
use crate::test_runs::command::{Found, Output, file_name};

pub(super) struct Summary {
    pub(super) direct: bool,
    pub(super) visible: bool,
    pub(super) failed: bool,
    pub(super) passed: bool,
    pub(super) compile_error: bool,
    pub(super) traced: bool,
    pub(super) empty: bool,
    pub(super) misses_a_target: bool,
    pub(super) mentions_cd: bool,
    pub(super) counts: Option<Counts>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Runner {
    Cargo,
    Nextest,
    Go,
    Pytest,
    Vitest,
    Jest,
    Playwright,
}

#[derive(Clone, Copy)]
struct View {
    visible: Output,
    direct: bool,
}

#[derive(Default)]
struct Report {
    seen: bool,
    failed: bool,
    empty: bool,
    counts: Option<Counts>,
}

pub(super) fn read(output: &str, found: &Found) -> Summary {
    let mut lines: Vec<&str> = output.lines().map(str::trim_end).collect();
    while lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    let truncated = lines
        .iter()
        .any(|line| line.contains("characters truncated"));
    let direct = direct(found);
    let view = View {
        visible: if truncated {
            Output::Filtered
        } else {
            found.output
        },
        direct: direct.is_some(),
    };
    let every = [
        Runner::Cargo,
        Runner::Nextest,
        Runner::Go,
        Runner::Pytest,
        Runner::Vitest,
        Runner::Jest,
        Runner::Playwright,
    ];
    let reports: Vec<Report> = every
        .into_iter()
        .filter(|runner| direct.is_none_or(|only| only == *runner))
        .map(|runner| report(runner, &lines, view))
        .collect();
    let failed = reports.iter().any(|report| report.failed);
    let limited = found.under_timeout
        || found
            .arguments
            .iter()
            .any(|argument| argument.starts_with("--cov"));
    let passed = !failed
        && !limited
        && view.visible != Output::Filtered
        && direct.is_some_and(|runner| closes_a_passed_run(runner, &lines));
    let builds = |runner| matches!(runner, Runner::Cargo | Runner::Nextest);
    let compile_error = direct.is_none_or(builds) && does_not_compile(&lines);
    let traced = compile_error
        || direct.is_some_and(|runner| stopped_at_the_tests(runner, &lines))
        || reports
            .iter()
            .any(|report| report.failed || report.seen && !report.empty);
    let empty = view.visible != Output::Filtered
        && !traced
        && (reports.iter().any(|report| report.empty) || may_run_nothing(found));
    let started = direct == Some(Runner::Cargo) && lines.iter().any(|line| starts_tests(line));
    let mut seen = reports.iter().filter(|report| report.seen);
    let counts = match (seen.next(), seen.next()) {
        (Some(only), None) => only.counts,
        _ => None,
    };
    Summary {
        direct: view.direct,
        visible: view.visible != Output::Filtered,
        failed,
        passed,
        compile_error,
        traced: traced || started,
        empty,
        misses_a_target: misses_a_target(&lines),
        mentions_cd: lines.iter().any(|line| line.contains("cd:")),
        counts,
    }
}

fn direct(found: &Found) -> Option<Runner> {
    if found.tests != 1 {
        return None;
    }
    let words: Vec<&str> = found.arguments.iter().map(String::as_str).collect();
    let (first, rest) = words.split_first()?;
    match (file_name(first), rest) {
        ("pytest", _) | ("python" | "python3", ["-m", "pytest", ..]) => Some(Runner::Pytest),
        ("vitest", _) => Some(Runner::Vitest),
        ("jest", _) => Some(Runner::Jest),
        ("playwright", ["test", ..]) => Some(Runner::Playwright),
        ("go", ["test", ..]) => Some(Runner::Go),
        ("cargo", _) => {
            let toolchain = rest.first().is_some_and(|word| word.starts_with('+'));
            match rest.get(usize::from(toolchain)) {
                Some(&("test" | "t")) => Some(Runner::Cargo),
                Some(&"nextest") => Some(Runner::Nextest),
                _ => None,
            }
        }
        _ => None,
    }
}

fn report(runner: Runner, lines: &[&str], view: View) -> Report {
    match runner {
        Runner::Cargo => cargo(lines, view),
        Runner::Nextest => nextest(lines, view),
        Runner::Go => go(lines, view),
        Runner::Pytest => pytest(lines, view),
        Runner::Vitest => vitest(lines, view),
        Runner::Jest => jest(lines, view),
        Runner::Playwright => playwright(lines, view),
    }
}

fn closes_a_passed_run(runner: Runner, lines: &[&str]) -> bool {
    let Some((last, earlier)) = lines.split_last() else {
        return false;
    };
    let any = |matches: fn(&str) -> bool| lines.iter().any(|line| matches(line));
    match runner {
        Runner::Cargo => {
            let result = if last.starts_with("all doctests ran in ") {
                earlier.iter().rev().find(|line| !line.is_empty())
            } else {
                Some(last)
            };
            result.is_some_and(|line| cargo_result(line).is_some_and(|(ok, _)| ok))
                && !any(cargo_error)
        }
        Runner::Nextest => {
            nextest_total(last).is_some_and(|(every, counts)| every && counts.failed == 0)
        }
        Runner::Go => last.starts_with("ok  \t") || last.starts_with("?   \t"),
        Runner::Pytest => {
            pytest_total(last).is_some_and(|counts| counts.failed == 0)
                && !any(|line| {
                    line.starts_with("!!!!")
                        || line.starts_with("FAIL Required test coverage")
                        || line.starts_with("Tests pass, but ")
                })
        }
        Runner::Vitest => {
            last.starts_with("   Duration  ")
                && any(|line| line.starts_with("      Tests  "))
                && any(|line| line.starts_with(" Test Files  "))
        }
        Runner::Jest => jest_closes_a_passed_run(lines) && !any(|line| line.starts_with("Jest: ")),
        Runner::Playwright => {
            let before = lines
                .iter()
                .rev()
                .find(|line| playwright_line(line).is_none());
            playwright_line(last).is_some_and(|(_, word)| word == "passed")
                && before.is_some_and(|line| line.is_empty())
        }
    }
}

fn jest_closes_a_passed_run(lines: &[&str]) -> bool {
    let [.., suites, tests, snapshots, time, ran] = lines else {
        return false;
    };
    let snapshot_news = [
        "passed",
        "written",
        "updated",
        "removed",
        "file removed",
        "files removed",
    ];
    holds_only(suites, "Test Suites: ", &["passed", "skipped"])
        && holds_only(tests, "Tests: ", &["passed", "skipped", "todo"])
        && holds_only(snapshots, "Snapshots: ", &snapshot_news)
        && time.starts_with("Time: ")
        && ran.starts_with("Ran all test suites")
}

fn holds_only(line: &str, label: &str, allowed: &[&str]) -> bool {
    jest_items(line, label)
        .is_some_and(|items| items.iter().all(|(_, word)| allowed.contains(word)))
}

fn jest_items<'a>(line: &'a str, label: &str) -> Option<Vec<(u32, &'a str)>> {
    let rest = line.strip_prefix(label)?.trim_start();
    let (items, total) = rest.rsplit_once(", ").unwrap_or(("", rest));
    total.strip_suffix(" total")?;
    items
        .split(", ")
        .filter(|text| !text.is_empty())
        .map(item)
        .collect()
}

fn does_not_compile(lines: &[&str]) -> bool {
    let ran = lines
        .iter()
        .any(|line| cargo_result(line).is_some() || nextest_total(line).is_some());
    !ran && lines
        .iter()
        .any(|line| line.starts_with("error: could not compile `"))
}

fn may_run_nothing(found: &Found) -> bool {
    let options = ["--passWithNoTests", "--pass-with-no-tests"];
    found
        .arguments
        .iter()
        .any(|argument| options.contains(&argument.as_str()))
}

fn stopped_at_the_tests(runner: Runner, lines: &[&str]) -> bool {
    match runner {
        Runner::Pytest => lines
            .iter()
            .any(|line| line.starts_with('=') && line.contains(" short test summary info ")),
        Runner::Playwright => lines.iter().any(|line| {
            line.trim_start().starts_with("at ")
                && [".spec.", ".test."].iter().any(|name| line.contains(name))
        }),
        _ => false,
    }
}

fn misses_a_target(lines: &[&str]) -> bool {
    let messages = [
        "npm error Missing script: ",
        "npm ERR! Missing script: ",
        "ERR_PNPM_NO_SCRIPT",
        "ERR_PNPM_NO_IMPORTER_MANIFEST_FOUND",
        "Usage Error: Couldn't find a script named ",
        "error Command \"",
        "error Couldn't find a package.json file in ",
        "error: Script not found ",
        "note: a package.json script ",
        ": *** No rule to make target ",
        "error: justfile does not contain recipe",
        "error: no justfile found",
    ];
    lines
        .iter()
        .any(|line| messages.iter().any(|message| line.contains(message)))
}

fn cargo(lines: &[&str], view: View) -> Report {
    let results: Vec<(bool, Counts)> = lines.iter().filter_map(|line| cargo_result(line)).collect();
    let stopped = lines.iter().any(|line| cargo_error(line)) && !refused_to_run(lines, view);
    let failed = stopped || results.iter().any(|(ok, _)| !ok);
    let whole = view.visible == Output::Whole && !results.is_empty();
    Report {
        seen: failed || !results.is_empty(),
        failed,
        empty: !results.is_empty() && results.iter().all(|(_, counts)| counts.are_empty()),
        counts: whole.then(|| sum(results.iter().map(|(_, counts)| *counts))),
    }
}

fn cargo_result(line: &str) -> Option<(bool, Counts)> {
    let rest = line.strip_prefix("test result: ")?;
    let (ok, rest) = match rest.split_once(". ")? {
        ("ok", rest) => (true, rest),
        ("FAILED", rest) => (false, rest),
        _ => return None,
    };
    let items: Vec<(u32, &str)> = rest.split("; ").map_while(item).collect();
    let words: Vec<&str> = items.iter().map(|(_, word)| *word).collect();
    let expected = ["passed", "failed", "ignored", "measured", "filtered out"];
    (words == expected).then(|| (ok, counted(&items)))
}

fn refused_to_run(lines: &[&str], view: View) -> bool {
    let launched = |line: &&str| line.starts_with("     Running ");
    view.direct
        && (view.visible == Output::Whole || lines.iter().any(launched))
        && !lines.iter().any(|line| starts_tests(line))
}

fn starts_tests(line: &str) -> bool {
    line.strip_prefix("running ")
        .and_then(item)
        .is_some_and(|(_, word)| matches!(word, "test" | "tests"))
}

fn cargo_error(line: &str) -> bool {
    let Some(error) = line.strip_prefix("error: ") else {
        return false;
    };
    error.starts_with("test failed, to rerun pass ")
        || error.starts_with("doctest failed, to rerun pass ")
        || item(error).is_some_and(|(_, rest)| matches!(rest, "target failed:" | "targets failed:"))
}

fn go(lines: &[&str], view: View) -> Report {
    let misnamed = lines.iter().any(|line| names_no_package(line));
    let failed =
        lines.iter().any(|line| {
            line.starts_with("FAIL\t") && !names_no_package(line)
                || matches!(go_case(line), Some(("FAIL", _)))
        }) || view.visible != Output::Filtered && lines.last() == Some(&"FAIL") && !misnamed;
    let passed = lines.iter().any(|line| line.starts_with("ok  \t"));
    let tested = lines
        .iter()
        .any(|line| line.contains("ok  \t") && !go_found_no_test(line));
    let cases: Vec<Counts> = lines
        .iter()
        .filter_map(|line| go_case(line))
        .map(|(_, counts)| counts)
        .collect();
    let started = lines
        .iter()
        .filter(|line| line.starts_with("=== RUN "))
        .count();
    let whole = view.visible == Output::Whole && started > 0 && cases.len() == started;
    Report {
        seen: failed || passed,
        failed,
        empty: misnamed || !tested && lines.iter().any(|line| go_found_no_test(line)),
        counts: whole.then(|| sum(cases.into_iter())),
    }
}

fn go_found_no_test(line: &str) -> bool {
    line.ends_with(" [no tests to run]")
        || line.starts_with("?   \t")
        || line.starts_with('\t') && !line.contains("ok  \t")
}

fn names_no_package(line: &str) -> bool {
    line.strip_prefix("FAIL\t")
        .is_some_and(|rest| rest.starts_with('.') && rest.ends_with(" [setup failed]"))
}

fn go_case(line: &str) -> Option<(&str, Counts)> {
    let (status, rest) = line.trim_start().strip_prefix("--- ")?.split_once(": ")?;
    if !rest.ends_with("s)") {
        return None;
    }
    let word = match status {
        "PASS" => "passed",
        "FAIL" => "failed",
        "SKIP" => "skipped",
        _ => return None,
    };
    Some((status, counted(&[(1, word)])))
}

fn nextest(lines: &[&str], view: View) -> Report {
    let totals = lines.iter().filter_map(|line| nextest_total(line));
    let mut report = totalled(totals.map(|(_, counts)| counts).collect(), view);
    report.empty &= lines.iter().any(|line| line.contains("] 0 tests run: "));
    report.failed |= lines.contains(&"error: test run failed");
    report.seen |= report.failed;
    report
}

fn nextest_total(line: &str) -> Option<(bool, Counts)> {
    let (_, rest) = line
        .trim_start()
        .strip_prefix("Summary [")?
        .split_once("] ")?;
    let (run, items) = rest.split_once(" run: ")?;
    let (number, noun) = run.split_once(' ')?;
    let numbered = number.chars().all(|c| c.is_ascii_digit() || c == '/');
    if !numbered || !matches!(noun, "test" | "tests") {
        return None;
    }
    let items: Vec<(u32, &str)> = items
        .split(", ")
        .filter_map(item)
        .map(|(number, word)| (number, word.split(" (").next().unwrap_or(word)))
        .collect();
    let every = number != "0" && !number.contains('/');
    Some((every, counted(&items)))
}

fn pytest(lines: &[&str], view: View) -> Report {
    let totals = lines.iter().filter_map(|line| pytest_total(line));
    let mut report = totalled(totals.collect(), view);
    report.empty &= !lines
        .iter()
        .any(|line| line.contains(" xfailed") && pytest_total(line).is_some());
    report
}

fn pytest_total(line: &str) -> Option<Counts> {
    let body = line
        .strip_prefix('=')
        .and_then(|rest| rest.strip_suffix('='))
        .map_or(line, |rest| rest.trim_matches('=').trim());
    let (items, duration) = body.split_once(" in ")?;
    let (seconds, clock) = duration.split_once(' ').unwrap_or((duration, ""));
    seconds.strip_suffix('s')?.parse::<f64>().ok()?;
    if !clock.is_empty() && !clock.starts_with('(') {
        return None;
    }
    let outcomes = [
        "passed", "failed", "error", "errors", "skipped", "xfailed", "xpassed",
    ];
    let remarks = [
        "deselected",
        "warning",
        "warnings",
        "rerun",
        "subtests passed",
    ];
    let items: Vec<(u32, &str)> = items.split(", ").map(item).collect::<Option<_>>()?;
    let known = items
        .iter()
        .all(|(_, word)| outcomes.contains(word) || remarks.contains(word));
    let ran = items.iter().any(|(_, word)| outcomes.contains(word));
    (known && ran).then(|| counted(&items))
}

fn vitest(lines: &[&str], view: View) -> Report {
    let tally = |line: &str, label: &str| {
        let (items, _) = line.strip_prefix(label)?.rsplit_once(" (")?;
        let items: Vec<(u32, &str)> = items.split(" | ").map(item).collect::<Option<_>>()?;
        Some(counted(&items))
    };
    let tests = lines.iter().filter_map(|line| tally(line, "      Tests  "));
    let files = lines.iter().filter_map(|line| tally(line, " Test Files  "));
    let errors = lines.iter().any(|line| {
        line.strip_prefix("     Errors  ")
            .and_then(item)
            .is_some_and(|(_, word)| matches!(word, "error" | "errors"))
    });
    let mut report = totalled(tests.collect(), view);
    report.failed |= errors || totalled(files.collect(), view).failed;
    report.seen |= report.failed;
    report.empty |= !report.seen
        && lines
            .iter()
            .any(|line| line.starts_with("No test files found"));
    report
}

fn jest(lines: &[&str], view: View) -> Report {
    let tally = |line: &str, label: &str| Some(counted(&jest_items(line, label)?));
    let tests = lines.iter().filter_map(|line| tally(line, "Tests: "));
    let suites = lines.iter().filter_map(|line| tally(line, "Test Suites: "));
    let mut report = totalled(tests.collect(), view);
    report.failed |= totalled(suites.collect(), view).failed;
    report.seen |= report.failed;
    report.empty |= !report.seen && lines.iter().any(|line| line.starts_with("No tests found"));
    report
}

struct Block {
    complete: bool,
    broken: bool,
    counts: Counts,
}

fn playwright(lines: &[&str], view: View) -> Report {
    let mut blocks = Vec::new();
    let mut open: Option<Block> = None;
    let mut after_blank = false;
    for line in lines.iter().copied().chain([""]) {
        if let Some((number, word)) = playwright_line(line) {
            let block = open.get_or_insert(Block {
                complete: after_blank,
                broken: false,
                counts: Counts::default(),
            });
            block.broken |= word == "error";
            add(&mut block.counts, number, word);
        } else if !line.starts_with("    ") {
            blocks.extend(open.take());
        }
        after_blank = line.is_empty();
    }
    let considered = considered(&blocks, view);
    let failed = considered
        .iter()
        .any(|block| block.broken || block.counts.failed > 0);
    Report {
        seen: !considered.is_empty(),
        failed,
        empty: !considered.is_empty() && considered.iter().all(|block| block.counts.are_empty()),
        counts: match considered {
            [only] if only.complete && is_whole(view) => Some(only.counts),
            _ => None,
        },
    }
}

fn playwright_line(line: &str) -> Option<(u32, &str)> {
    let (number, word) = item(line.strip_prefix("  ")?)?;
    if matches!(
        word,
        "failed" | "flaky" | "interrupted" | "skipped" | "did not run"
    ) {
        return Some((number, word));
    }
    if word.starts_with("passed (") && word.ends_with(')') {
        return Some((number, "passed"));
    }
    let outside = word.starts_with("error") && word.contains(" not a part of any test");
    outside.then_some((0, "error"))
}

fn considered<T>(all: &[T], view: View) -> &[T] {
    if view.direct {
        &all[all.len().saturating_sub(1)..]
    } else {
        all
    }
}

fn is_whole(view: View) -> bool {
    view.visible == Output::Whole || view.visible == Output::End && view.direct
}

fn totalled(totals: Vec<Counts>, view: View) -> Report {
    let considered = considered(&totals, view);
    Report {
        seen: !considered.is_empty(),
        failed: considered.iter().any(|counts| counts.failed > 0),
        empty: !considered.is_empty() && considered.iter().all(Counts::are_empty),
        counts: match considered {
            [only] if is_whole(view) => Some(*only),
            _ => None,
        },
    }
}

fn item(text: &str) -> Option<(u32, &str)> {
    let (number, word) = text.split_once(' ')?;
    Some((number.parse().ok()?, word))
}

fn counted(items: &[(u32, &str)]) -> Counts {
    let mut counts = Counts::default();
    for (number, word) in items {
        add(&mut counts, *number, word);
    }
    counts
}

fn add(counts: &mut Counts, number: u32, word: &str) {
    let bucket = match word {
        "passed" | "xpassed" | "flaky" => &mut counts.passed,
        "failed" | "error" | "errors" | "interrupted" | "exec failed" | "timed out" => {
            &mut counts.failed
        }
        "ignored" | "skipped" | "todo" | "xfailed" | "did not run" => &mut counts.skipped,
        _ => return,
    };
    *bucket = bucket.saturating_add(number);
}

fn sum(counts: impl Iterator<Item = Counts>) -> Counts {
    counts.fold(Counts::default(), |total, counts| Counts {
        passed: total.passed.saturating_add(counts.passed),
        failed: total.failed.saturating_add(counts.failed),
        skipped: total.skipped.saturating_add(counts.skipped),
    })
}
