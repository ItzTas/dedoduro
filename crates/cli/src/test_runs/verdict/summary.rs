use super::Counts;
use crate::test_runs::command::{Found, Output, file_name};

pub(super) struct Summary {
    pub(super) failed: bool,
    pub(super) passed: bool,
    pub(super) counts: Option<Counts>,
}

#[derive(Clone, Copy)]
struct View {
    visible: Output,
    direct: bool,
}

pub(super) fn read(output: &str, found: &Found) -> Summary {
    let lines: Vec<&str> = output.lines().map(str::trim_end).collect();
    let truncated = lines
        .iter()
        .any(|line| line.contains("characters truncated"));
    let view = View {
        visible: if truncated {
            found.output.max(Output::End)
        } else {
            found.output
        },
        direct: found.tests == 1 && runs_the_suite_itself(&found.arguments),
    };
    let runners = [
        cargo(&lines, view),
        go(&lines, view),
        nextest(&lines, view),
        pytest(&lines, view),
        vitest(&lines, view),
        jest(&lines, view),
        playwright(&lines, view),
    ];
    let failed = runners.iter().any(|runner| runner.failed)
        || !view.direct && lines.iter().any(|line| wrapper_failed(line));
    let end_shows_every_suite = view.visible == Output::End && view.direct;
    let passed = !failed
        && found.tests == 1
        && (view.visible == Output::Whole || end_shows_every_suite)
        && runners.iter().any(|runner| runner.passed);
    let mut seen = runners
        .iter()
        .filter(|runner| runner.failed || runner.passed || runner.counts.is_some());
    let counts = match (seen.next(), seen.next()) {
        (Some(only), None) => only.counts,
        _ => None,
    };
    Summary {
        failed,
        passed,
        counts,
    }
}

fn runs_the_suite_itself(arguments: &[String]) -> bool {
    let words: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let Some((first, rest)) = words.split_first() else {
        return false;
    };
    match file_name(first) {
        "pytest" | "py.test" | "vitest" | "jest" => true,
        "playwright" | "go" => rest.first() == Some(&"test"),
        "python" | "python3" => rest.starts_with(&["-m", "pytest"]),
        "cargo" => {
            let toolchain = rest.first().is_some_and(|word| word.starts_with('+'));
            matches!(
                rest.get(usize::from(toolchain)),
                Some(&("test" | "t" | "nextest"))
            )
        }
        _ => false,
    }
}

fn wrapper_failed(line: &str) -> bool {
    let make = (line.starts_with("make: *** [") || line.starts_with("make["))
        && line.contains(": *** [")
        && !line.ends_with("(ignored)");
    make || line.starts_with("npm error Lifecycle script ")
}

fn cargo(lines: &[&str], view: View) -> Summary {
    let results: Vec<(bool, Counts)> = lines.iter().filter_map(|line| cargo_result(line)).collect();
    let failed = results.iter().any(|(ok, _)| !ok)
        || lines.iter().any(|line| cargo_error(line))
        || results.is_empty()
            && lines
                .iter()
                .any(|line| line.starts_with("error: could not compile `"));
    let whole = view.visible == Output::Whole && !results.is_empty();
    Summary {
        failed,
        passed: results.iter().any(|(ok, _)| *ok),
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

fn cargo_error(line: &str) -> bool {
    let Some(error) = line.strip_prefix("error: ") else {
        return false;
    };
    error.starts_with("test failed, to rerun pass ")
        || error.starts_with("doctest failed, to rerun pass ")
        || item(error).is_some_and(|(_, rest)| matches!(rest, "target failed:" | "targets failed:"))
}

fn go(lines: &[&str], view: View) -> Summary {
    let passed = lines.iter().any(|line| line.starts_with("ok  \t"));
    let packaged = passed
        || lines
            .iter()
            .any(|line| line.starts_with("FAIL\t") || go_case(line).is_some());
    let last = lines.iter().rev().find(|line| !line.is_empty());
    let failed = lines
        .iter()
        .any(|line| line.starts_with("FAIL\t") || matches!(go_case(line), Some(("FAIL", _))))
        || lines.contains(&"FAIL") && (packaged || last == Some(&"FAIL"));
    let verbose = lines.iter().any(|line| line.starts_with("=== RUN "));
    let counts = (verbose && view.visible == Output::Whole).then(|| {
        sum(lines
            .iter()
            .filter_map(|line| go_case(line))
            .map(|(_, counts)| counts))
    });
    Summary {
        failed,
        passed,
        counts,
    }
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

fn nextest(lines: &[&str], view: View) -> Summary {
    let totals = lines.iter().filter_map(|line| nextest_total(line));
    let mut summary = totalled(totals.collect(), view);
    summary.failed |= lines.contains(&"error: test run failed");
    summary
}

fn nextest_total(line: &str) -> Option<Counts> {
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
    let items = items.split(", ").filter_map(item);
    let items: Vec<(u32, &str)> = items
        .map(|(number, word)| (number, word.split(" (").next().unwrap_or(word)))
        .collect();
    Some(counted(&items))
}

fn pytest(lines: &[&str], view: View) -> Summary {
    let totals = lines.iter().filter_map(|line| pytest_total(line));
    totalled(totals.collect(), view)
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

fn vitest(lines: &[&str], view: View) -> Summary {
    let tally = |line: &str, label: &str| {
        let (items, _) = line.strip_prefix(label)?.rsplit_once(" (")?;
        let items: Vec<(u32, &str)> = items.split(" | ").map(item).collect::<Option<_>>()?;
        Some(counted(&items))
    };
    let tests = lines.iter().filter_map(|line| tally(line, "      Tests  "));
    let mut summary = totalled(tests.collect(), view);
    let files: Vec<Counts> = lines
        .iter()
        .filter_map(|line| tally(line, " Test Files  "))
        .collect();
    let errors = lines.iter().any(|line| {
        line.strip_prefix("     Errors  ")
            .and_then(item)
            .is_some_and(|(_, word)| matches!(word, "error" | "errors"))
    });
    summary.failed |= errors || files.iter().any(|files| files.failed > 0);
    summary.passed &= !files.is_empty();
    summary
}

fn jest(lines: &[&str], view: View) -> Summary {
    let tally = |line: &str, label: &str| {
        let (items, total) = line.strip_prefix(label)?.trim_start().rsplit_once(", ")?;
        item(total).filter(|(_, word)| *word == "total")?;
        let items: Vec<(u32, &str)> = items.split(", ").map(item).collect::<Option<_>>()?;
        Some(counted(&items))
    };
    let tests = lines.iter().filter_map(|line| tally(line, "Tests: "));
    let mut summary = totalled(tests.collect(), view);
    let suites: Vec<Counts> = lines
        .iter()
        .filter_map(|line| tally(line, "Test Suites: "))
        .collect();
    summary.failed |= suites.iter().any(|suites| suites.failed > 0);
    summary.passed &= !suites.is_empty();
    summary
}

fn playwright(lines: &[&str], view: View) -> Summary {
    let mut failed = false;
    let mut passed = false;
    let mut totals = Vec::new();
    let mut block: Option<(bool, Counts)> = None;
    let mut after_blank = false;
    for line in lines.iter().copied().chain([""]) {
        if let Some((number, word)) = playwright_line(line) {
            let (complete, counts) = block.get_or_insert((after_blank, Counts::default()));
            failed |= matches!(word, "failed" | "interrupted" | "error");
            passed |= *complete && word == "passed";
            add(counts, number, word);
        } else if !line.starts_with("    ") {
            totals.extend(block.take().filter(|(complete, _)| *complete));
        }
        after_blank = line.is_empty();
    }
    let totals = totals.into_iter().map(|(_, counts)| counts).collect();
    let mut summary = totalled(totals, view);
    summary.failed |= failed;
    summary.passed = passed;
    summary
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

fn totalled(totals: Vec<Counts>, view: View) -> Summary {
    let considered = if view.direct {
        &totals[totals.len().saturating_sub(1)..]
    } else {
        &totals[..]
    };
    let alone = view.visible == Output::Whole || view.visible == Output::End && view.direct;
    Summary {
        failed: considered.iter().any(|counts| counts.failed > 0),
        passed: !considered.is_empty(),
        counts: match considered {
            [only] if alone => Some(*only),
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
