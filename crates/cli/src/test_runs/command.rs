use brush_parser::ast::{
    self, CommandPrefixOrSuffixItem, CompoundCommand, IoFileRedirectKind, IoFileRedirectTarget,
    IoRedirect, SeparatorOperator,
};
use brush_parser::word::{TildeExpr, WordPiece};
use brush_parser::{Parser, ParserOptions, unquote_str};

const COMMAND_LIMIT: usize = 300;

#[derive(Debug, PartialEq, Eq)]
pub struct Found {
    pub command: String,
    pub folder: Folder,
    pub certainty: Certainty,
    pub output: Output,
    pub tests: usize,
    pub arguments: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Folder {
    Unchanged,
    Literal(String),
    Unknown,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Certainty {
    pub success: bool,
    pub failure: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Output {
    Whole,
    End,
    Filtered,
}

struct List {
    background: bool,
    steps: Vec<Step>,
}

struct Step {
    or: bool,
    negated: bool,
    stages: Vec<Stage>,
}

enum Stage {
    Simple {
        words: Vec<Word>,
        hides_output: bool,
    },
    Compound {
        subshell: bool,
        text: String,
    },
}

struct Word {
    raw: String,
    text: String,
}

struct Run<'a> {
    list: usize,
    step: usize,
    words: &'a [Word],
}

pub fn find(line: &str, extra: &[String]) -> Option<Found> {
    let lists = read(line)?;
    let mut steps = lists.iter().flat_map(|list| &list.steps);
    if steps.any(|step| step.negated || step.stages.iter().any(imports_a_report)) {
        return None;
    }
    let runs = runs(&lists, extra);
    if runs.is_empty() || runs.iter().any(|run| lists[run.list].background) {
        return None;
    }
    let words = || runs.iter().flat_map(|run| run.words);
    let commands: Vec<String> = runs.iter().map(|run| written(run.words)).collect();
    Some(Found {
        command: cut(commands.join(" && ")),
        folder: folder(&lists, &runs),
        certainty: certainty(&lists, &runs),
        output: runs
            .iter()
            .map(|run| output(&lists[run.list].steps[run.step].stages[1..]))
            .max()?,
        tests: runs.len(),
        arguments: words().map(|word| word.text.clone()).collect(),
    })
}

fn read(line: &str) -> Option<Vec<List>> {
    let program = Parser::new(line.as_bytes(), &ParserOptions::default())
        .parse_program()
        .ok()?;
    let items = program.complete_commands.iter().flat_map(|list| &list.0);
    Some(items.map(list).collect())
}

fn list(item: &ast::CompoundListItem) -> List {
    let ast::CompoundListItem(and_or, separator) = item;
    let rest = and_or.additional.iter().map(|next| match next {
        ast::AndOr::And(pipeline) => step(pipeline, false),
        ast::AndOr::Or(pipeline) => step(pipeline, true),
    });
    List {
        background: matches!(separator, SeparatorOperator::Async),
        steps: std::iter::once(step(&and_or.first, false))
            .chain(rest)
            .collect(),
    }
}

fn step(pipeline: &ast::Pipeline, or: bool) -> Step {
    Step {
        or,
        negated: pipeline.bang,
        stages: pipeline.seq.iter().map(stage).collect(),
    }
}

fn stage(command: &ast::Command) -> Stage {
    let ast::Command::Simple(simple) = command else {
        return Stage::Compound {
            subshell: matches!(
                command,
                ast::Command::Compound(CompoundCommand::Subshell(_), _)
            ),
            text: command.to_string(),
        };
    };
    let prefix = simple.prefix.iter().flat_map(|prefix| &prefix.0);
    let suffix = simple.suffix.iter().flat_map(|suffix| &suffix.0);
    let arguments = suffix.clone().filter_map(|item| match item {
        CommandPrefixOrSuffixItem::Word(word) => Some(word),
        _ => None,
    });
    let words = simple
        .word_or_name
        .iter()
        .chain(arguments)
        .map(|word| Word {
            raw: word.value.clone(),
            text: unquote_str(&word.value),
        });
    Stage::Simple {
        words: words.collect(),
        hides_output: prefix.chain(suffix).any(redirects_stdout_to_a_file),
    }
}

fn redirects_stdout_to_a_file(item: &CommandPrefixOrSuffixItem) -> bool {
    let CommandPrefixOrSuffixItem::IoRedirect(redirect) = item else {
        return false;
    };
    match redirect {
        IoRedirect::OutputAndError(..) => true,
        IoRedirect::File(descriptor, kind, IoFileRedirectTarget::Filename(_)) => {
            matches!(descriptor, None | Some(1))
                && matches!(
                    kind,
                    IoFileRedirectKind::Write
                        | IoFileRedirectKind::Append
                        | IoFileRedirectKind::Clobber
                )
        }
        _ => false,
    }
}

fn program(word: &Word) -> &str {
    file_name(&word.text)
}

fn file_name(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, name)| name)
}

fn mentions(text: &str, names: &[&str]) -> bool {
    text.split(|c: char| c.is_whitespace() || matches!(c, ';' | '(' | ')' | '&' | '|'))
        .any(|token| names.contains(&token))
}

fn imports_a_report(stage: &Stage) -> bool {
    let tokens: Vec<&str> = match stage {
        Stage::Simple { words, .. } => words.iter().map(|word| word.text.as_str()).collect(),
        Stage::Compound { text, .. } => text.split_whitespace().collect(),
    };
    tokens.windows(3).any(|window| {
        file_name(window[0]) == "dedo" && window[1] == "test" && window[2] == "import"
    })
}

fn unwrapped(words: &[Word]) -> Option<&[Word]> {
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

fn runs<'a>(lists: &'a [List], extra: &[String]) -> Vec<Run<'a>> {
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

fn written(words: &[Word]) -> String {
    let raw: Vec<&str> = words.iter().map(|word| word.raw.as_str()).collect();
    raw.join(" ")
}

fn cut(command: String) -> String {
    if command.chars().count() <= COMMAND_LIMIT {
        return command;
    }
    let kept: String = command.chars().take(COMMAND_LIMIT - 1).collect();
    format!("{kept}…")
}

fn folder(lists: &[List], runs: &[Run]) -> Folder {
    let (Some(first), Some(last)) = (runs.first(), runs.last()) else {
        return Folder::Unknown;
    };
    let mut folder = Folder::Unchanged;
    for (list_index, list) in lists.iter().enumerate().take(last.list + 1) {
        for (step_index, step) in list.steps.iter().enumerate() {
            let position = (list_index, step_index);
            if position >= (last.list, last.step) {
                break;
            }
            let Some(target) = step.stages.iter().find_map(folder_change) else {
                continue;
            };
            let guard = if list_index == first.list {
                &list.steps[..=first.step]
            } else {
                &list.steps[..]
            };
            let certain = position < (first.list, first.step)
                && (list_index == first.list || step_index == 0)
                && step.stages.len() == 1
                && !list.background
                && !guard.iter().any(|step| step.or);
            let Some(path) = target.filter(|_| certain) else {
                return Folder::Unknown;
            };
            folder = entered(folder, path);
        }
    }
    folder
}

fn folder_change(stage: &Stage) -> Option<Option<String>> {
    let words = match stage {
        Stage::Compound { subshell, text } => {
            let moves = !subshell && mentions(text, &["cd", "pushd", "popd"]);
            return moves.then_some(None);
        }
        Stage::Simple { words, .. } => words,
    };
    let words = unwrapped(words)?;
    let words = match words.split_first() {
        Some((first, rest)) if first.text == "builtin" => rest,
        _ => words,
    };
    let (first, rest) = words.split_first()?;
    match first.text.as_str() {
        "cd" => Some(match rest {
            [target] => literal(&target.raw),
            _ => None,
        }),
        "pushd" | "popd" | "eval" => Some(None),
        _ => None,
    }
}

fn literal(raw: &str) -> Option<String> {
    let pieces = brush_parser::word::parse(raw, &ParserOptions::default()).ok()?;
    let plain = pieces.iter().all(|piece| match &piece.piece {
        WordPiece::Text(text) => !text.contains(['*', '?', '[', '{']),
        WordPiece::SingleQuotedText(_)
        | WordPiece::EscapeSequence(_)
        | WordPiece::TildeExpansion(TildeExpr::Home) => true,
        WordPiece::DoubleQuotedSequence(inner) => inner.iter().all(|piece| {
            matches!(
                piece.piece,
                WordPiece::Text(_) | WordPiece::EscapeSequence(_)
            )
        }),
        _ => false,
    });
    let path = unquote_str(raw);
    let quoted_tilde = path.starts_with('~') && raw != "~" && !raw.starts_with("~/");
    let usable = plain && !quoted_tilde && !path.is_empty() && !path.starts_with('-');
    usable.then_some(path)
}

fn entered(folder: Folder, path: String) -> Folder {
    match folder {
        Folder::Literal(base) if !path.starts_with(['/', '~']) => {
            Folder::Literal(format!("{}/{path}", base.trim_end_matches('/')))
        }
        _ => Folder::Literal(path),
    }
}

fn certainty(lists: &[List], runs: &[Run]) -> Certainty {
    let unprovable = Certainty {
        success: false,
        failure: false,
    };
    let mut stages = lists
        .iter()
        .flat_map(|list| &list.steps)
        .flat_map(|step| &step.stages);
    if stages.any(takes_over_the_exit) {
        return unprovable;
    }
    Certainty {
        success: proves_success(lists, runs),
        failure: proves_failure(lists, runs),
    }
}

fn takes_over_the_exit(stage: &Stage) -> bool {
    let names = ["exit", "exec", "trap"];
    match stage {
        Stage::Compound { text, .. } => mentions(text, &names),
        Stage::Simple { words, .. } => unwrapped(words)
            .and_then(<[Word]>::first)
            .is_some_and(|word| names.contains(&word.text.as_str())),
    }
}

fn proves_success(lists: &[List], runs: &[Run]) -> bool {
    let no_or = lists
        .iter()
        .flat_map(|list| &list.steps)
        .all(|step| !step.or);
    no_or
        && runs.first().is_some_and(|run| run.list + 1 == lists.len())
        && runs
            .iter()
            .all(|run| lists[run.list].steps[run.step].stages.len() == 1)
}

fn proves_failure(lists: &[List], runs: &[Run]) -> bool {
    let Some((last, earlier)) = lists.split_last() else {
        return false;
    };
    let is_run =
        |list: usize, step: usize| runs.iter().any(|run| run.list == list && run.step == step);
    let errexit = lists
        .iter()
        .flat_map(|list| &list.steps)
        .flat_map(|step| &step.stages)
        .any(stops_at_the_first_error);
    let from = if errexit { 0 } else { earlier.len() };
    let mut can_end_the_line = lists
        .iter()
        .enumerate()
        .skip(from)
        .flat_map(|(list, entry)| {
            entry
                .steps
                .iter()
                .enumerate()
                .map(move |(step, entry)| (list, step, entry))
        });
    is_run(earlier.len(), last.steps.len() - 1)
        && last.steps.iter().all(|step| !step.or)
        && can_end_the_line.all(|(list, step, entry)| {
            entry.stages.len() == 1 && (is_run(list, step) || is_harmless(&entry.stages[0]))
        })
}

fn stops_at_the_first_error(stage: &Stage) -> bool {
    let Stage::Simple { words, .. } = stage else {
        return false;
    };
    let Some((first, rest)) = words.split_first() else {
        return false;
    };
    first.text == "set"
        && rest.iter().any(|word| {
            let flags = word.text.starts_with('-') && !word.text.starts_with("--");
            (flags && word.text.contains(['e', 'u']))
                || matches!(word.text.as_str(), "errexit" | "nounset")
        })
}

fn is_harmless(stage: &Stage) -> bool {
    let Stage::Simple { words, .. } = stage else {
        return false;
    };
    let names = [
        "cd", "export", "set", "source", ".", "mkdir", "true", "echo",
    ];
    words
        .first()
        .is_some_and(|word| names.contains(&word.text.as_str()))
}

fn output(later: &[Stage]) -> Output {
    later.iter().map(passed_on).max().unwrap_or(Output::Whole)
}

fn passed_on(stage: &Stage) -> Output {
    let Stage::Simple {
        words,
        hides_output: false,
    } = stage
    else {
        return Output::Filtered;
    };
    let Some((first, rest)) = words.split_first() else {
        return Output::Filtered;
    };
    let only_options = rest.iter().all(|word| word.text.starts_with('-'));
    let only_counts = rest.iter().all(|word| {
        !word.text.contains('+')
            && (word.text.starts_with('-') || word.text.chars().all(|c| c.is_ascii_digit()))
    });
    match program(first) {
        "tee" => Output::Whole,
        "cat" if only_options => Output::Whole,
        "tail" if only_counts => Output::End,
        _ => Output::Filtered,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(line: &str) -> Found {
        find(line, &[]).unwrap_or_else(|| panic!("no test run in {line:?}"))
    }

    fn assert_commands(cases: &[(&str, &str)]) {
        for (line, command) in cases {
            assert_eq!(found(line).command, *command, "{line:?}");
        }
    }

    fn assert_no_run(lines: &[&str]) {
        for line in lines {
            assert_eq!(find(line, &[]), None, "{line:?}");
        }
    }

    #[test]
    fn runners_are_recognised() {
        let lines = [
            "cargo test",
            "cargo +nightly test -p x",
            "cargo t",
            "cargo nextest run",
            "cargo +1.90 nextest run",
            "pytest",
            "python -m pytest tests",
            "python3 -m unittest",
            "vitest run",
            "./node_modules/.bin/vitest",
            "jest",
            "playwright test",
            "go test ./...",
            "npm test",
            "pnpm test",
            "yarn test",
            "bun test",
            "npm run test",
            "pnpm run test:unit",
            "yarn run test:e2e",
            "bun run test",
            "deno test",
            "node --test",
            "make test",
            "make check",
            "just test",
            "mix test",
            "rspec",
            "vendor/bin/phpunit",
            "dotnet test",
            "gradle test",
            "./gradlew test",
            "mvn test",
            "./mvnw test",
            "ctest",
        ];
        for line in lines {
            assert_eq!(found(line).command, line);
            assert_eq!(found(line).tests, 1, "{line:?}");
        }
        assert_eq!(
            found("pytest -q 'a b' --junitxml=\"out/r.xml\"").arguments,
            ["pytest", "-q", "a b", "--junitxml=out/r.xml"]
        );
        assert_eq!(
            found("cargo test && npm test").command,
            "cargo test && npm test"
        );
        assert_eq!(found("cargo test && npm test").tests, 2);
    }

    #[test]
    fn wrappers_are_stripped() {
        assert_commands(&[
            ("env pytest", "pytest"),
            ("env A=b 'C=d e' pytest", "pytest"),
            ("command cargo test", "cargo test"),
            ("time cargo test", "cargo test"),
            ("time -p cargo test", "cargo test"),
            ("/usr/bin/time cargo test", "cargo test"),
            ("nice cargo test", "cargo test"),
            ("nice -n 10 cargo test", "cargo test"),
            ("timeout 60 cargo test", "cargo test"),
            ("timeout -k 5 -s KILL 10m cargo test", "cargo test"),
            (
                "timeout --signal=INT --kill-after 5 --preserve-status --foreground -v 60 pytest",
                "pytest",
            ),
            ("xvfb-run playwright test", "playwright test"),
            ("xvfb-run -a npx playwright test", "playwright test"),
            ("npx vitest run", "vitest run"),
            ("bunx jest", "jest"),
            ("uvx pytest", "pytest"),
            ("uv run pytest", "pytest"),
            ("poetry run pytest", "pytest"),
            ("pnpm exec vitest", "vitest"),
            ("pnpm dlx vitest", "vitest"),
            ("yarn exec jest", "jest"),
            ("bun x vitest", "vitest"),
            (
                "timeout 60 env A=b uv run python -m pytest",
                "python -m pytest",
            ),
        ]);
        assert_no_run(&[
            "env -i pytest",
            "command -v pytest",
            "nice -5 cargo test",
            "xvfb-run --auto-servernum pytest",
            "npx --yes vitest",
            "uv run --with x pytest",
            "timeout --bogus 60 cargo test",
            "timeout 60",
        ]);
    }

    #[test]
    fn mentions_are_not_runs() {
        assert_no_run(&[
            "git commit -m \"run cargo test\"",
            "git commit -m \"$(cat <<'EOF'\ncargo test\nEOF\n)\"",
            "grep 'cargo test' Makefile",
            "echo cargo test",
            "echo $(cargo test)",
            "cargo build",
            "npm run testing",
            "cargo test --no-run",
            "cargo test -- --list",
            "cargo test --help",
            "cargo test -h",
            "pytest --version",
            "pytest --collect-only",
            "pytest --co",
            "go test -list .",
            "jest --listTests",
            "vitest --watch",
            "jest -w",
            "vitest watch",
            "vitest list",
            "echo x | cargo test",
            "true # cargo test",
            "# cargo test",
            "",
        ]);
    }

    #[test]
    fn assignments_and_redirections_are_left_out() {
        assert_commands(&[
            (
                "TOKEN=abc cargo test -p x > out.txt 2>&1",
                "cargo test -p x",
            ),
            ("env A=b pytest -q", "pytest -q"),
            ("DATABASE_URL=postgres://u:p@h/d pytest", "pytest"),
            ("cargo test &> out.log", "cargo test"),
            ("cargo test <<< input", "cargo test"),
            ("make test TOKEN=abc", "make test"),
            ("export TOKEN=abc && cargo test", "cargo test"),
            ("TOKEN=abc; cargo test", "cargo test"),
        ]);
        assert_eq!(
            found("TOKEN=abc make test KEY=def > out.txt").arguments,
            ["make", "test"]
        );
    }

    #[test]
    fn expansions_stay_unexpanded() {
        assert_commands(&[
            ("cargo test \"$NAME\"", "cargo test \"$NAME\""),
            ("pytest $(ls tests) ${A:-b}", "pytest $(ls tests) ${A:-b}"),
        ]);
    }

    #[test]
    fn folder_comes_from_cd() {
        let literal = |path: &str| Folder::Literal(path.to_owned());
        let cases = [
            ("cargo test", Folder::Unchanged),
            ("cd a && cargo test", literal("a")),
            ("cd a; cargo test", literal("a")),
            ("cd a\ncargo test", literal("a")),
            ("cd /srv/a && cargo test", literal("/srv/a")),
            ("cd ~/x && cargo test", literal("~/x")),
            ("cd 'a b' && cargo test", literal("a b")),
            ("cd a && cd b && cargo test", literal("a/b")),
            ("cd a && cd /b && cargo test", literal("/b")),
            ("cd a && cd ~/b && cargo test", literal("~/b")),
            ("make && cd a && cargo test", literal("a")),
            ("cd a && cargo test || true", literal("a")),
            ("command cd a && cargo test", literal("a")),
            ("(cd a && make) && cargo test", Folder::Unchanged),
            ("cargo test && cd a", Folder::Unchanged),
            ("cd && cargo test", Folder::Unknown),
            ("cd - && cargo test", Folder::Unknown),
            ("cd -P a && cargo test", Folder::Unknown),
            ("cd a b && cargo test", Folder::Unknown),
            ("cd \"$DIR\" && cargo test", Folder::Unknown),
            ("cd $(git root) && cargo test", Folder::Unknown),
            ("cd a* && cargo test", Folder::Unknown),
            ("cd {a,b} && cargo test", Folder::Unknown),
            ("cd ~other && cargo test", Folder::Unknown),
            ("cd '~/x' && cargo test", Folder::Unknown),
            ("cd '' && cargo test", Folder::Unknown),
            ("pushd a && cargo test", Folder::Unknown),
            ("popd; cargo test", Folder::Unknown),
            ("cd - && cd a && cargo test", Folder::Unknown),
            ("cd a | cat; cargo test", Folder::Unknown),
            ("cd a & cargo test", Folder::Unknown),
            ("make && cd a; cargo test", Folder::Unknown),
            ("cd a || true; cargo test", Folder::Unknown),
            ("true || cd a && cargo test", Folder::Unknown),
            ("{ cd a; }; cargo test", Folder::Unknown),
            ("if true; then cd a; fi; cargo test", Folder::Unknown),
            ("eval 'cd a' && cargo test", Folder::Unknown),
            ("cargo test && cd web && npm test", Folder::Unknown),
        ];
        for (line, folder) in cases {
            assert_eq!(found(line).folder, folder, "{line:?}");
        }
    }

    #[test]
    fn certainty_follows_the_operators() {
        let cases = [
            ("cargo test", true, true),
            ("cargo test;", true, true),
            ("cd a && cargo test", true, true),
            ("make build && cargo test", true, false),
            ("cargo test; echo $?", false, false),
            ("cargo test\necho done", false, false),
            ("cargo test || true", false, false),
            ("make || true; cargo test", false, true),
            ("true || make && cargo test", false, false),
            ("cargo test | tail", false, false),
            ("cargo test |& tail", false, false),
            ("cargo fmt --check && cargo test && git add .", true, false),
            ("cargo test && npm test", true, true),
            ("cargo test; npm test", false, true),
            ("cargo test | grep x && npm test", false, false),
            ("git pull; cargo test", true, true),
            ("git pull\ncargo test", true, true),
            (
                "cd a && export A=1 && set -x && source env && . ./env && mkdir -p o && true && echo x && cargo test",
                true,
                true,
            ),
            ("A=$(make) && cargo test", true, false),
            ("echo x | grep y && cargo test", true, false),
            ("set -e; cargo test", true, true),
            ("set -e; git pull; cargo test", true, false),
            ("set -euo pipefail\nmake\ncargo test", true, false),
            ("set -o errexit; make; cargo test", true, false),
            ("set -o pipefail; make; cargo test", true, true),
            ("trap 'exit 0' EXIT; cargo test", false, false),
            ("exit 0; cargo test", false, false),
            ("if true; then exit 0; fi; cargo test", false, false),
        ];
        for (line, success, failure) in cases {
            assert_eq!(
                found(line).certainty,
                Certainty { success, failure },
                "{line:?}"
            );
        }
    }

    #[test]
    fn output_follows_the_later_stages() {
        let cases = [
            ("cargo test", Output::Whole),
            ("cargo test > out.txt", Output::Whole),
            ("cargo test 2>&1 | cat", Output::Whole),
            ("cargo test | tee out.log", Output::Whole),
            ("cargo test | tail", Output::End),
            ("cargo test | tail -20", Output::End),
            ("cargo test 2>&1 | tee out.log | tail -n 20", Output::End),
            ("cargo test | tail -n +20", Output::Filtered),
            ("cargo test | tail +20", Output::Filtered),
            ("cargo test | tail -5 other.log", Output::Filtered),
            ("cargo test | cat other.log", Output::Filtered),
            ("cargo test | cat > out.txt", Output::Filtered),
            ("cargo test | tee out.log >/dev/null", Output::Filtered),
            ("cargo test | head", Output::Filtered),
            ("cargo test | grep FAIL | tail", Output::Filtered),
            ("cargo test | (cat)", Output::Filtered),
            ("cargo test | tail && npm test", Output::End),
            ("cargo test | grep x; npm test", Output::Filtered),
        ];
        for (line, output) in cases {
            assert_eq!(found(line).output, output, "{line:?}");
        }
    }

    #[test]
    fn imports_are_left_to_the_agent() {
        assert_no_run(&[
            "cargo test && dedo test import junit.xml",
            "pytest --junitxml=r.xml; ~/.cargo/bin/dedo test import r.xml",
            "pytest; env A=b dedo test import r.xml | cat",
            "cargo test; { dedo test import r.xml; }",
            "cargo test && (dedo test import r.xml)",
        ]);
        assert_eq!(found("cargo test && dedo status").tests, 1);
    }

    #[test]
    fn broken_line_is_no_run() {
        assert_no_run(&[
            "cargo test \"a",
            "cargo test (",
            "cargo test )",
            "cargo test &&",
            "cargo test \\",
            "cargo test;; echo",
            "cargo test; if true; then echo",
            "cargo test; cat <<EOF\nx",
        ]);
    }

    #[test]
    fn subshells_loops_and_background_are_no_run() {
        assert_no_run(&[
            "(cargo test)",
            "{ cargo test; }",
            "for i in 1 2; do cargo test; done",
            "while true; do cargo test; done",
            "if true; then cargo test; fi",
            "f() { cargo test; }",
            "bash -c 'cargo test'",
            "ssh host cargo test",
            "docker compose run app cargo test",
            "cargo test &",
            "cargo test & wait",
            "cargo test && echo ok &",
            "cargo test; npm test &",
            "! cargo test",
            "cargo test && ! grep x log",
        ]);
        assert_eq!(found("sleep 1 & cargo test").command, "cargo test");
    }

    #[test]
    fn extra_commands_are_matched() {
        let extra = [
            "make e2e".to_owned(),
            "./scripts/check.sh".to_owned(),
            "uv run tox".to_owned(),
            String::new(),
        ];
        let cases = [
            ("make e2e -j2", "make e2e -j2"),
            ("scripts/check.sh", "scripts/check.sh"),
            ("uv run tox -q", "tox -q"),
        ];
        for (line, command) in cases {
            let found = find(line, &extra).map(|found| found.command);
            assert_eq!(found.as_deref(), Some(command), "{line:?}");
        }
        assert_eq!(find("make build", &extra), None);
        assert_eq!(find("make e2e --help", &extra), None);
    }

    #[test]
    fn long_command_is_cut() {
        let line = format!("cargo test {}", "é".repeat(400));
        let command = found(&line).command;
        assert_eq!(command.chars().count(), 300);
        assert_eq!(command, format!("cargo test {}…", "é".repeat(288)));
        let exact = format!("cargo test {}", "a".repeat(289));
        assert_eq!(found(&exact).command, exact);
    }

    #[test]
    fn multiline_command_is_read() {
        assert_commands(&[
            ("cargo \\\n  test \\\n  -p x", "cargo test -p x"),
            ("cat > notes <<EOF\ncargo test\nEOF\npytest -q", "pytest -q"),
            ("cargo test &&\n\n  echo ok", "cargo test"),
        ]);
        assert_no_run(&["cat > notes <<'EOF'\ncargo test\nEOF"]);
    }
}
