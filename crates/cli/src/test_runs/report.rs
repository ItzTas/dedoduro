use super::command::Found;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const SIZE_LIMIT: u64 = 4 * 1024 * 1024;

struct Span {
    from: SystemTime,
    to: SystemTime,
}

pub fn fresh(
    found: &Found,
    folder: &Path,
    extra: &[String],
    started: SystemTime,
    finished: SystemTime,
) -> Option<PathBuf> {
    let slack = Duration::from_secs(1);
    let span = Span {
        from: started - slack,
        to: finished + slack,
    };
    newest(named(&found.arguments, folder), &span).or_else(|| newest(usual(folder, extra), &span))
}

fn named(arguments: &[String], folder: &Path) -> Vec<PathBuf> {
    let options = [
        "--junitxml",
        "--junit-xml",
        "--outputFile",
        "--outputFile.junit",
        "--output-junit",
        "--log-junit",
    ];
    let mut paths = Vec::new();
    let mut words = arguments.iter();
    while let Some(word) = words.next() {
        let (option, value) = match word.split_once('=') {
            Some((option, value)) => (option, Some(value)),
            None => (word.as_str(), None),
        };
        if !options.contains(&option) {
            continue;
        }
        let value = value.or_else(|| words.next().map(String::as_str));
        paths.extend(value.map(|path| folder.join(path)));
    }
    paths
}

fn usual(folder: &Path, extra: &[String]) -> Vec<PathBuf> {
    let root = folder
        .ancestors()
        .find(|parent| parent.join(".git").exists())
        .unwrap_or(folder);
    let fixed = ["junit.xml", "test-results/junit.xml", "reports/junit.xml"];
    let mut paths = Vec::new();
    for parent in folder.ancestors().take_while(|it| it.starts_with(root)) {
        paths.extend(nextest_reports(parent));
        let relative = fixed.into_iter().chain(extra.iter().map(String::as_str));
        paths.extend(relative.map(|path| parent.join(path)));
    }
    paths
}

fn nextest_reports(folder: &Path) -> Vec<PathBuf> {
    let Ok(profiles) = fs::read_dir(folder.join("target/nextest")) else {
        return Vec::new();
    };
    profiles
        .flatten()
        .map(|profile| profile.path().join("junit.xml"))
        .collect()
}

fn newest(paths: Vec<PathBuf>, span: &Span) -> Option<PathBuf> {
    paths
        .into_iter()
        .filter_map(|path| Some((written(&path, span)?, path)))
        .max()
        .map(|(_, path)| path)
}

fn written(path: &Path, span: &Span) -> Option<SystemTime> {
    if path.extension()? != "xml" {
        return None;
    }
    let metadata = fs::symlink_metadata(path).ok()?;
    let modified = metadata.modified().ok()?;
    let usable = metadata.is_file()
        && metadata.len() <= SIZE_LIMIT
        && (span.from..=span.to).contains(&modified);
    usable.then_some(modified)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_runs::command::find;
    use std::fs::File;
    use std::time::{Duration, UNIX_EPOCH};
    use tempfile::TempDir;

    const STARTED: u64 = 1_800_000_000;
    const FINISHED: u64 = STARTED + 60;

    fn at(seconds: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(seconds)
    }

    fn repository() -> TempDir {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join(".git")).unwrap();
        root
    }

    fn write(root: &Path, relative: &str, modified: u64) -> PathBuf {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let file = File::create(&path).unwrap();
        file.set_modified(at(modified)).unwrap();
        path
    }

    fn report(line: &str, folder: &Path, extra: &[&str]) -> Option<PathBuf> {
        let found = find(line, &[]).unwrap_or_else(|| panic!("no test run in {line:?}"));
        let extra: Vec<String> = extra.iter().map(|path| (*path).to_owned()).collect();
        fresh(&found, folder, &extra, at(STARTED), at(FINISHED))
    }

    #[test]
    fn report_named_in_the_arguments_wins() {
        let root = repository();
        write(root.path(), "junit.xml", STARTED + 30);
        let named = write(root.path(), "out/r.xml", STARTED + 10);
        let lines = [
            "pytest --junitxml=out/r.xml",
            "pytest --junit-xml out/r.xml",
            "vitest run --outputFile=out/r.xml",
            "vitest run --outputFile.junit out/r.xml",
            "node --test --output-junit=out/r.xml",
            "phpunit --log-junit out/r.xml",
        ];
        for line in lines {
            assert_eq!(
                report(line, root.path(), &[]),
                Some(named.clone()),
                "{line}"
            );
        }
        let absolute = format!("pytest --junitxml={}", named.display());
        assert_eq!(report(&absolute, root.path(), &[]), Some(named));
    }

    #[test]
    fn newest_report_of_the_usual_places_is_found() {
        let root = repository();
        write(root.path(), "junit.xml", STARTED + 10);
        write(root.path(), "test-results/junit.xml", STARTED + 20);
        let newest = write(root.path(), "reports/junit.xml", STARTED + 30);
        assert_eq!(report("jest", root.path(), &[]), Some(newest));
        let configured = write(root.path(), "build/tests.xml", STARTED + 40);
        assert_eq!(
            report("jest", root.path(), &["build/tests.xml"]),
            Some(configured)
        );
    }

    #[test]
    fn report_older_than_the_run_is_ignored() {
        let root = repository();
        for (modified, found) in [
            (STARTED - 2, false),
            (STARTED - 1, true),
            (FINISHED + 1, true),
            (FINISHED + 2, false),
        ] {
            let path = write(root.path(), "junit.xml", modified);
            let expected = found.then_some(path);
            assert_eq!(report("jest", root.path(), &[]), expected, "{modified}");
        }
    }

    #[test]
    fn nextest_report_of_the_workspace_is_found_from_a_member() {
        let root = repository();
        let path = write(root.path(), "target/nextest/ci/junit.xml", STARTED + 5);
        let member = root.path().join("crates/cli");
        fs::create_dir_all(&member).unwrap();
        assert_eq!(report("cargo nextest run", &member, &[]), Some(path));
    }

    #[test]
    fn report_above_the_limit_is_ignored() {
        let root = repository();
        let path = write(root.path(), "junit.xml", STARTED + 5);
        let file = File::options().write(true).open(&path).unwrap();
        for (size, found) in [(4 * 1024 * 1024, true), (4 * 1024 * 1024 + 1, false)] {
            file.set_len(size).unwrap();
            file.set_modified(at(STARTED + 5)).unwrap();
            let expected = found.then(|| path.clone());
            assert_eq!(report("jest", root.path(), &[]), expected, "{size}");
        }
    }

    #[test]
    fn only_xml_files_are_reports() {
        let root = repository();
        write(root.path(), "out/r.txt", STARTED + 5);
        fs::create_dir_all(root.path().join("out/folder.xml")).unwrap();
        for name in ["out/r.txt", "out/folder.xml", "out/missing.xml"] {
            let line = format!("pytest --junitxml={name}");
            assert_eq!(report(&line, root.path(), &[]), None, "{name}");
        }
    }

    #[test]
    fn symbolic_link_is_not_a_report() {
        let root = repository();
        let target = write(root.path(), "out/real.xml", STARTED + 5);
        std::os::unix::fs::symlink(&target, root.path().join("junit.xml")).unwrap();
        assert_eq!(report("jest", root.path(), &[]), None);
    }

    #[test]
    fn search_stops_at_the_repository_root() {
        let outer = tempfile::tempdir().unwrap();
        write(outer.path(), "junit.xml", STARTED + 5);
        let inside = outer.path().join("repository/member");
        fs::create_dir_all(&inside).unwrap();
        assert_eq!(report("jest", &inside, &[]), None);
        fs::create_dir(outer.path().join("repository/.git")).unwrap();
        assert_eq!(report("jest", &inside, &[]), None);
    }
}
