mod certainty;
mod folder;
mod output;
mod redaction;
mod runners;
mod shell;

use crate::hook::without_credentials;
use certainty::certainty;
use folder::folder;
use output::output;
use redaction::without_substitutions;
use runners::runs;
pub(super) use shell::file_name;
use shell::{Word, read, unquoted};

const COMMAND_LIMIT: usize = 300;

pub(super) const REPORT_OPTIONS: [&str; 6] = [
    "--junitxml",
    "--junit-xml",
    "--outputFile",
    "--outputFile.junit",
    "--output-junit",
    "--log-junit",
];

#[derive(Debug, PartialEq, Eq)]
pub struct Found {
    pub command: String,
    pub folder: Folder,
    pub certainty: Certainty,
    pub output: Output,
    pub tests: usize,
    pub under_timeout: bool,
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

pub fn find(line: &str, extra: &[String]) -> Option<Found> {
    let lists = read(line)?;
    let mut steps = lists.iter().flat_map(|list| &list.steps);
    if imports_a_report(line) || steps.any(|step| step.negated) {
        return None;
    }
    let runs = runs(&lists, extra);
    if runs.is_empty() || runs.iter().any(|run| lists[run.list].background) {
        return None;
    }
    let words = runs.iter().flat_map(|run| run.words);
    let commands: Vec<String> = runs.iter().map(|run| written(run.words)).collect();
    Some(Found {
        command: cut(commands.join(" && ")),
        folder: folder(&lists, &runs),
        certainty: certainty(&lists, &runs),
        output: runs
            .iter()
            .map(|run| output(&lists[run.list].steps[run.step].stages))
            .max()?,
        tests: runs.len(),
        under_timeout: runs.iter().any(|run| run.under_timeout),
        arguments: words.map(|word| word.text.clone()).collect(),
    })
}

fn imports_a_report(line: &str) -> bool {
    let line = line.replace("\\\n", "").replace(['"', '\'', '\\'], "");
    let tokens: Vec<&str> = line
        .split(|c: char| c.is_whitespace() || ";()&|`$=<>{}".contains(c))
        .filter(|token| !token.is_empty())
        .collect();
    tokens.windows(3).any(|window| {
        file_name(window[0]) == "dedo" && window[1] == "test" && window[2] == "import"
    })
}

fn written(words: &[Word]) -> String {
    let shown: Vec<String> = words.iter().map(|word| shown(&word.raw)).collect();
    shown.join(" ")
}

fn shown(raw: &str) -> String {
    let masked = without_credentials(&without_substitutions(raw));
    match unquoted(&masked).split_once('=') {
        Some((name, _)) => format!("{name}=…"),
        None => masked,
    }
}

fn cut(command: String) -> String {
    if command.chars().count() <= COMMAND_LIMIT {
        return command;
    }
    let kept: String = command.chars().take(COMMAND_LIMIT - 1).collect();
    format!("{kept}…")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(line: &str) -> Found {
        let found = find(line, &[]).unwrap_or_else(|| panic!("no test run in {line:?}"));
        assert_no_value(&found.command);
        found
    }

    fn assert_no_value(command: &str) {
        for (at, _) in command.match_indices('=') {
            assert!(command[at + 1..].starts_with('…'), "{command:?}");
        }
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
    fn timeout_around_a_test_command_is_noted() {
        for line in [
            "timeout 60 cargo test",
            "/usr/bin/timeout 60 cargo test",
            "env A=b timeout -k 5 60 pytest | tail -5",
            "cargo test && timeout 9 npm test",
        ] {
            assert!(found(line).under_timeout, "{line:?}");
        }
        for line in ["cargo test", "timeout 60 cargo build && cargo test"] {
            assert!(!found(line).under_timeout, "{line:?}");
        }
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
            "vitest watch",
            "vitest list",
            "echo x | cargo test",
            "true # cargo test",
            "# cargo test",
            "",
        ]);
    }

    #[test]
    fn options_that_run_nothing_or_hide_failures_are_not_runs() {
        assert_no_run(&[
            "make test -i",
            "make test -n",
            "make -k test",
            "make test -ni",
            "make test -q",
            "make test -t",
            "make test --ignore-errors",
            "make test --keep-going",
            "make check --dry-run",
            "npm test --if-present",
            "just test --dry-run",
            "gradle test -m",
            "./gradlew test --continue",
            "go test -n",
            "go test -c ./x",
            "rspec --dry-run",
            "pytest --setup-plan",
            "pytest --setup-only",
            "pytest --fixtures",
            "pytest --markers",
            "pytest -V",
            "python -m pytest -V",
            "mvn test -DskipTests",
            "./mvnw test -DskipTests=true",
            "mvn test -Dmaven.test.skip=true",
            "mvn test -Dmaven.test.failure.ignore=true",
            "ctest -N",
            "ctest --show-only=json-v1",
            "dotnet test --list-tests",
            "dotnet test -t",
            "phpunit --list-tests",
            "jest --showConfig",
            "jest --clearCache",
            "jest --watchAll",
            "jest --init",
            "vitest --watch=true",
            "vitest -w",
            "vitest init",
            "vitest bench",
            "playwright test --ui",
            "make test --just-print",
            "make test --recon",
            "make test --touch",
            "make test --question",
            "mvn test -fn",
            "mvn test --fail-never",
            "mvn test -fae",
            "mvn test --fail-at-end",
            "pytest --collectonly",
        ]);
    }

    #[test]
    fn options_that_mean_something_else_for_a_runner_are_runs() {
        assert_commands(&[
            ("npm test -w web", "npm test -w web"),
            ("jest -w 4", "jest -w 4"),
            ("pytest -n 4 -k x -q -m slow", "pytest -n 4 -k x -q -m slow"),
            ("go test -count=1 -v ./...", "go test -count=… -v ./..."),
            ("make test -j4 -s", "make test -j4 -s"),
            ("cargo test -q", "cargo test -q"),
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
            ("export TOKEN=abc && cargo test", "cargo test"),
            ("TOKEN=abc; cargo test", "cargo test"),
        ]);
    }

    #[test]
    fn credentials_in_a_url_are_left_out() {
        assert_commands(&[
            (
                "pytest --db-url postgres://user:pass@host:5432/db",
                "pytest --db-url postgres://host:5432/db",
            ),
            ("pytest 'redis://:p@ss@host'", "pytest 'redis://host'"),
            (
                "pytest --db-url postgres://user:pass@host/db?sslmode=disable",
                "pytest --db-url postgres://host/db?sslmode=…",
            ),
            (
                "pytest postgres://user:pa=ss@host/db",
                "pytest postgres://host/db",
            ),
            (
                "npm test https://token@host/a@b ws://u:p@other/x",
                "npm test https://host/a@b ws://other/x",
            ),
            (
                "pytest \"amqp://a:b@one/x,amqp://c:d@two/x\"",
                "pytest \"amqp://one/x,amqp://two/x\"",
            ),
            (
                "pytest postgres://$U:$(cat pass)@host/d",
                "pytest postgres://host/d",
            ),
            (
                "pytest http://host/x user@host",
                "pytest http://host/x user@host",
            ),
        ]);
    }

    #[test]
    fn whatever_follows_an_equals_sign_is_hidden() {
        assert_commands(&[
            ("make test TOKEN=abc", "make test TOKEN=…"),
            ("make test \"TOKEN=abc\"", "make test TOKEN=…"),
            ("make V=abc test", "make V=… test"),
            (
                "make test 'DB_URL=postgres://u:p@h/d'",
                "make test DB_URL=…",
            ),
            ("make test TOKEN:=abc", "make test TOKEN:=…"),
            ("make test TOKEN::=abc", "make test TOKEN::=…"),
            ("make test TOKEN?=abc", "make test TOKEN?=…"),
            ("make test TOKEN+=abc", "make test TOKEN+=…"),
            ("make test TOKEN!=abc", "make test TOKEN!=…"),
            ("make test TOKEN==abc", "make test TOKEN=…"),
            ("make test \"PASSWORD==s3cret\"", "make test PASSWORD=…"),
            ("make test $'TOKEN=abc'", "make test TOKEN=…"),
            ("make test \"TOKEN = abc\"", "make test TOKEN =…"),
            ("make test my-token=abc", "make test my-token=…"),
            ("make test my.token=abc", "make test my.token=…"),
            ("make test TOKEN=", "make test TOKEN=…"),
            ("dotnet test -eTOKEN=abc", "dotnet test -eTOKEN=…"),
            ("dotnet test -ehttp_proxy=abc", "dotnet test -ehttp_proxy=…"),
            (
                "dotnet test --environment=TOKEN=abc",
                "dotnet test --environment=…",
            ),
            (
                "dotnet test --environment=TOKEN==abc",
                "dotnet test --environment=…",
            ),
            ("dotnet test -p:ApiKey=abc", "dotnet test -p:ApiKey=…"),
            ("pytest --env=TOKEN=abc", "pytest --env=…"),
            ("mvn test -Dsonar.token=abc", "mvn test -Dsonar.token=…"),
            ("mvn test -Ddb.password=abc", "mvn test -Ddb.password=…"),
            (
                "gradle test -PsigningPassword=abc",
                "gradle test -PsigningPassword=…",
            ),
            ("pytest -k \"a==b\"", "pytest -k a=…"),
            (
                "cargo test --config build.jobs=2",
                "cargo test --config build.jobs=…",
            ),
            ("go test -run=TestX ./...", "go test -run=… ./..."),
            ("pytest --cov=src -k 'a == abc'", "pytest --cov=… -k a =…"),
            ("pytest \"--env=$(cat token)\"", "pytest --env=…"),
        ]);
        assert_eq!(
            found("pytest --junitxml=out/r.xml").arguments,
            ["pytest", "--junitxml=out/r.xml"]
        );
        assert_eq!(
            found("TOKEN=abc make test KEY=def > out.txt").arguments,
            ["make", "test", "KEY=def"]
        );
    }

    #[test]
    fn expansions_stay_unexpanded() {
        assert_commands(&[
            ("cargo test \"$NAME\"", "cargo test \"$NAME\""),
            (
                "cargo test ${NAME} \"${A[0]}\"",
                "cargo test ${NAME} \"${A[0]}\"",
            ),
            ("pytest $(ls tests) $1", "pytest $(…) $1"),
            ("pytest $(TOKEN=abc ./list.sh)", "pytest $(…)"),
            ("pytest \"$(TOKEN=abc ./list.sh)\"", "pytest \"$(…)\""),
            ("pytest `TOKEN=abc ./list.sh`", "pytest $(…)"),
            ("pytest \"`TOKEN=abc ./list.sh`\"", "pytest \"$(…)\""),
            ("pytest é$(TOKEN=abc x)/é$(y)z", "pytest é$(…)/é$(…)z"),
            ("pytest \"é $(TOKEN=abc x) é\"", "pytest \"é $(…) é\""),
            ("pytest ${A:-b}", "pytest ${A}"),
            ("pytest ${TOKEN:=abc}", "pytest ${TOKEN}"),
            ("pytest \"${TOKEN=abc}\"", "pytest \"${TOKEN}\""),
            ("pytest ${A:-$(TOKEN=abc x)}", "pytest ${A}"),
            ("pytest ${A:-${TOKEN:=abc}}", "pytest ${A}"),
            ("pytest ${TOKEN#abc}", "pytest ${TOKEN}"),
            ("pytest $(($(TOKEN=abc x) + 1))", "pytest $(…)"),
            ("cargo test $((1+1))", "cargo test $((1+1))"),
            ("pytest '$(literal)'", "pytest '$(literal)'"),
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
            ("cargo test && cd a", Folder::Unknown),
            ("cargo test && cd ../other", Folder::Unknown),
            ("cargo test; cd ../other && cargo build", Folder::Unknown),
            ("cd web && npm test; cd ../../other", Folder::Unknown),
            ("cargo test && (cd ../other && make)", Folder::Unchanged),
            ("cd /srv/app && cargo test; cd ..", literal("/srv/app")),
            ("cd ~/app && cargo test; cd ..", literal("~/app")),
            ("command -p cd a && cargo test", Folder::Unknown),
            ("builtin cd a && cargo test", literal("a")),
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
    fn test_pointed_at_another_folder_has_an_unknown_folder() {
        let unknown = [
            "pytest ../other/tests",
            "pytest /srv/other/tests",
            "vitest --root ../other",
            "jest --rootDir=../other",
            "ctest --test-dir ../other/build",
            "mvn test -f ../other/pom.xml",
            "gradle test -p ../other",
            "dotnet test ../other/x.sln",
            "phpunit -c ../other/phpunit.xml",
            "cargo test --manifest-path ../o/Cargo.toml",
            "cd /srv/app && pytest ../other",
            "pytest ~/other",
            "pytest a/../../b",
            "cargo test --manifest-path \"$DIR/Cargo.toml\"",
            "cargo test --manifest-path=$MANIFEST",
            "npm test --prefix $DIR",
            "go test -C \"$(pwd)\" ./...",
            "go test -C$DIR ./...",
            "npm test --directory=$DIR",
            "bun test --cwd $DIR",
            "dotnet test --dir ${DIR}",
            "cargo test && pytest ../other",
            "pytest $HOME/other/tests",
            "pytest \"$HOME/other/tests\"",
            "pytest \"$HOME\"/other/tests",
            "pytest \"${X}/y\"",
            "pytest $(pwd)/tests",
            "pytest $A$B/tests",
            "pytest --rootdir=$HOME/other",
            "pytest \"--rootdir=$HOME/other\"",
            "pytest --rootdir $HOME/other",
            "phpunit -c$HOME/other/phpunit.xml",
        ];
        for line in unknown {
            assert_eq!(found(line).folder, Folder::Unknown, "{line:?}");
        }
        let unchanged = [
            "go test ./...",
            "pytest tests/a.py::test_x",
            "cargo test --manifest-path crates/a/Cargo.toml",
            "pytest --junitxml=/tmp/r.xml",
            "pytest --junit-xml /tmp/r.xml",
            "vitest --outputFile=../r.xml",
            "vitest --outputFile.junit ~/r.xml",
            "playwright test --output-junit /tmp/r.xml",
            "phpunit --log-junit ../r.xml",
            "pytest \"$DIR\"",
            "pytest tests/$NAME/unit",
            "pytest --rootdir=$DIR",
            "pytest '$HOME/other'",
            "pytest --junitxml=$HOME/r.xml",
            "pytest --junit-xml \"$HOME/r.xml\"",
        ];
        for line in unchanged {
            assert_eq!(found(line).folder, Folder::Unchanged, "{line:?}");
        }
    }

    #[test]
    fn word_that_may_point_elsewhere_gives_an_unknown_folder() {
        let unknown = [
            "make test -C../app",
            "make test -C/srv/app",
            "make test -sC../app",
            "make test -wC/srv/app",
            "make test -C sub",
            "make test -Csub",
            "make test -f other.mk",
            "make test --directory=sub",
            "make test --file sub/Makefile",
            "make test --makefile=other.mk",
            "just test --justfile other",
            "just test --working-directory sub",
            "mvn test -f../x",
            "gradle test -p../app",
            "phpunit -c../other/phpunit.xml",
            "pytest -c../other/pytest.ini",
            "pytest -c~/pytest.ini",
            "pytest tests/..",
            "go test -C../x ./...",
            "make test DIR=../other",
            "make test DIR=/srv/other",
            "make test DIR=~/other",
            "make test DIR=$HOME/other",
            "make test \"DIR=../other\"",
            "DIR=../other make test",
            "DIR=\"$HOME/other\" make test",
            "env DIR=../other make test",
            "DIR=$OTHER just test",
            "make test ARGS=\"--rootdir=/srv/other\"",
            "make test \"DIR = /srv/other\"",
            "DIR=\" ~/other\" make test",
            "just test 'args= --rootdir=~/other'",
        ];
        for line in unknown {
            assert_eq!(found(line).folder, Folder::Unknown, "{line:?}");
        }
        let unchanged = [
            "make test -j4",
            "make test V=1",
            "make test FILTER=a/b",
            "pytest -q",
            "go test -run=TestX ./...",
            "CARGO_TARGET_DIR=/tmp/t cargo test",
            "TMPDIR=/tmp/x cargo test",
            "GOCACHE=/tmp/x go test ./...",
            "PATH=\"/usr/local/bin:$PATH\" cargo test",
            "HOME=/tmp/h pytest",
            "env DIR=../other pytest",
        ];
        for line in unchanged {
            assert_eq!(found(line).folder, Folder::Unchanged, "{line:?}");
        }
        assert_eq!(find("make -C sub test", &[]), None);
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
                "cd a && export A=1 && set -x && true && echo x && cargo test",
                true,
                true,
            ),
            ("mkdir out && cargo test", true, false),
            ("echo x > missing/file && cargo test", true, false),
            ("echo x > f && cargo test", true, false),
            ("cd a 2>/dev/null && cargo test", true, true),
            ("cd dir >/dev/null && cargo test", true, true),
            ("cd dir &>/dev/null && cargo test", true, true),
            ("cd dir >& \"/dev/null\" && cargo test", true, true),
            ("cd a 2>log && cargo test", true, false),
            ("set -x &>log && cargo test", true, false),
            ("true < missing && cargo test", true, false),
            ("export A=1 >&log && cargo test", true, false),
            ("echo x >&2 && cargo test", true, true),
            ("echo x 2>&1 && cargo test", true, true),
            ("source venv/bin/activate && pytest", true, false),
            (". ./env && cargo test", true, false),
            ("command set -e; make; cargo test", true, false),
            ("builtin set -e; make; cargo test", true, false),
            ("{ set -e; }; make; cargo test", true, false),
            ("builtin exit 0; cargo test", false, false),
            ("command exit 0; cargo test", false, false),
            ("eval \"exit 0\"; cargo test", false, false),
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
            ("cargo test > out.txt", Output::Filtered),
            (
                "cargo test > out.txt 2>&1; grep ok out.txt",
                Output::Filtered,
            ),
            ("cargo test > >(tail -3); echo done", Output::Filtered),
            ("cargo test 2>/dev/null | tail -3", Output::Filtered),
            ("cargo test &> log", Output::Filtered),
            ("cargo test >> log", Output::Filtered),
            ("cargo test >& log", Output::Filtered),
            ("cargo test 2> errors", Output::Filtered),
            ("cargo test >/dev/null", Output::Filtered),
            ("cargo test 3>log >&3", Output::Filtered),
            ("cargo test && npm test > log", Output::Filtered),
            ("cargo test 2>&1", Output::Whole),
            ("cargo test >&2", Output::Whole),
            ("cargo test < input", Output::Whole),
            ("cargo test |& tail -3", Output::End),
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
            "x=$(dedo test import r.xml); cargo test",
            "bash -c \"dedo test import r.xml\"; cargo test",
            "echo `dedo test import r.xml`; cargo test",
            "cargo test; dedo test \\\n import r.xml",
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
            found.iter().for_each(|command| assert_no_value(command));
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
