use super::shell::{List, Stage, Word, program};

pub(super) struct Run<'a> {
    pub(super) list: usize,
    pub(super) step: usize,
    pub(super) words: &'a [Word],
}

pub(super) fn unwrapped(words: &[Word]) -> Option<&[Word]> {
    let Some((first, rest)) = words.split_first() else {
        return Some(words);
    };
    let second = rest.first().map(|word| word.text.as_str());
    let inner = match (program(first), second) {
        ("uv" | "poetry", Some("run"))
        | ("pnpm", Some("exec" | "dlx"))
        | ("yarn", Some("exec"))
        | ("bun", Some("x"))
        | ("xvfb-run", Some("-a")) => &rest[1..],
        ("command" | "time" | "npx" | "bunx" | "uvx" | "xvfb-run", _) => rest,
        ("nice", Some("-n")) => rest.get(2..)?,
        ("nice", _) => rest,
        ("timeout", _) => after_timeout(rest)?,
        ("env", _) => {
            let assignments = rest
                .iter()
                .take_while(|word| !word.text.starts_with('-') && word.text.contains('='))
                .count();
            &rest[assignments..]
        }
        _ => return Some(words),
    };
    if inner.first().is_some_and(|word| word.text.starts_with('-')) {
        return None;
    }
    unwrapped(inner)
}

fn after_timeout(words: &[Word]) -> Option<&[Word]> {
    let (first, rest) = words.split_first()?;
    match first.text.as_str() {
        "-k" | "-s" | "--kill-after" | "--signal" => after_timeout(rest.get(1..)?),
        "--preserve-status" | "--foreground" | "-v" | "--verbose" => after_timeout(rest),
        option if option.starts_with("--kill-after=") || option.starts_with("--signal=") => {
            after_timeout(rest)
        }
        option if option.starts_with('-') => None,
        _ => Some(rest),
    }
}

pub(super) fn runs<'a>(lists: &'a [List], extra: &[String]) -> Vec<Run<'a>> {
    let extra: Vec<Vec<Word>> = extra.iter().map(|entry| split(entry)).collect();
    let mut runs = Vec::new();
    for (list, entry) in lists.iter().enumerate() {
        for (step, entry) in entry.steps.iter().enumerate() {
            let Some(Stage::Simple { words, .. }) = entry.stages.first() else {
                continue;
            };
            let Some(words) = unwrapped(words).filter(|words| is_test(words, &extra)) else {
                continue;
            };
            runs.push(Run { list, step, words });
        }
    }
    runs
}

fn split(entry: &str) -> Vec<Word> {
    let words = entry.split_whitespace().map(|word| Word {
        raw: word.to_owned(),
        text: word.to_owned(),
    });
    let mut words: Vec<Word> = words.collect();
    let kept = unwrapped(&words).map_or(0, <[Word]>::len);
    words.split_off(words.len() - kept)
}

fn is_test(words: &[Word], extra: &[Vec<Word>]) -> bool {
    let Some((first, rest)) = words.split_first() else {
        return false;
    };
    let name = program(first);
    let arguments: Vec<&str> = rest.iter().map(|word| word.text.as_str()).collect();
    let never_runs = [
        "--help",
        "-h",
        "--version",
        "--no-run",
        "--list",
        "-list",
        "--collect-only",
        "--co",
        "--listTests",
        "--watch",
        "-w",
    ];
    if arguments.iter().any(|word| never_runs.contains(word))
        || (name == "vitest" && matches!(arguments.first(), Some(&("watch" | "list"))))
    {
        return false;
    }
    is_runner(name, &arguments) || extra.iter().any(|entry| starts_as(name, &arguments, entry))
}

fn is_runner(name: &str, arguments: &[&str]) -> bool {
    match name {
        "pytest" | "vitest" | "jest" | "rspec" | "phpunit" | "ctest" => true,
        "cargo" => {
            let toolchain = arguments.first().is_some_and(|word| word.starts_with('+'));
            matches!(
                arguments[usize::from(toolchain)..],
                ["test" | "t", ..] | ["nextest", "run", ..]
            )
        }
        "python" | "python3" => matches!(arguments, ["-m", "pytest" | "unittest", ..]),
        "playwright" | "go" | "deno" | "just" | "mix" | "dotnet" | "gradle" | "gradlew" | "mvn"
        | "mvnw" => matches!(arguments, ["test", ..]),
        "make" => matches!(arguments, ["test" | "check", ..]),
        "node" => matches!(arguments, ["--test", ..]),
        "npm" | "pnpm" | "yarn" | "bun" => match arguments {
            ["test", ..] => true,
            ["run", script, ..] => *script == "test" || script.starts_with("test:"),
            _ => false,
        },
        _ => false,
    }
}

fn starts_as(name: &str, arguments: &[&str], entry: &[Word]) -> bool {
    let Some((first, rest)) = entry.split_first() else {
        return false;
    };
    program(first) == name
        && arguments.len() >= rest.len()
        && rest.iter().zip(arguments).all(|(a, b)| a.text == *b)
}
