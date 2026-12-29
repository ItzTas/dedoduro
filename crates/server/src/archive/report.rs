use super::Pushed;
use super::export::Exported;
use dedoduro_core::archive::ArchiveState;
use dedoduro_core::schedule::TimeZone;
use std::fmt;
use std::time::Duration;
use time::OffsetDateTime;

const QUIET_LIMIT: Duration = Duration::from_secs(48 * 60 * 60);

pub fn warning(state: Option<&ArchiveState>, now: OffsetDateTime) -> Option<String> {
    let state = state?;
    let since = state.succeeded_at.unwrap_or(state.watched_since);
    if now - since <= QUIET_LIMIT {
        return None;
    }
    let reason = state.last_error.as_deref().unwrap_or("no run finished");
    Some(format!(
        "archive: nothing pushed to GitHub since {} ({reason})",
        in_utc(since)
    ))
}

pub fn status(state: Option<&ArchiveState>, next: OffsetDateTime) -> String {
    let success = state
        .and_then(|state| state.succeeded_at)
        .map_or_else(|| "never".to_owned(), in_utc);
    let commit = state
        .and_then(|state| state.last_commit.as_deref())
        .unwrap_or("none");
    let failure = state.and_then(|state| {
        let since = in_utc(state.failed_at?);
        let error = state.last_error.as_deref()?;
        Some(format!("failing since: {since} ({error})"))
    });
    let leftovers = state.map(|state| state.leftovers).unwrap_or_default();
    let left = |label: &str, count: u64| (count > 0).then(|| format!("{label}: {count}"));
    [
        Some(format!("last success: {success}")),
        Some(format!("last commit: {commit}")),
        left("skipped attachments", leftovers.skipped_attachments),
        left("unknown files", leftovers.unknown_files),
        failure,
        Some(format!("next run: {}", in_utc(next))),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join("\n")
}

fn in_utc(at: OffsetDateTime) -> String {
    TimeZone::default().format_local(at).map_or_else(
        |_| "an unknown time".to_owned(),
        |text| format!("{text} UTC"),
    )
}

fn counted(count: usize, noun: &str) -> String {
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {noun}{plural}")
}

impl Pushed {
    fn write_changes(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.files == 0 && self.removed == 0 && self.skipped == 0 {
            return formatter.write_str("nothing changed");
        }
        write!(
            formatter,
            "pushed {} in {}, removed {}, skipped {}",
            counted(self.files, "file"),
            counted(self.commits, "commit"),
            self.removed,
            self.skipped
        )
    }
}

impl fmt::Display for Pushed {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.write_changes(formatter)?;
        if self.unknown == 0 {
            return Ok(());
        }
        write!(
            formatter,
            ", {} unknown to the server",
            counted(self.unknown, "file")
        )
    }
}

impl fmt::Display for Exported {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "wrote {} in {} and {}, {} missing",
            counted(self.records, "record"),
            counted(self.months, "file"),
            counted(self.attachments, "attachment"),
            counted(self.missing, "attachment")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dedoduro_core::archive::Leftovers;
    use time::macros::datetime;

    const WATCHED: OffsetDateTime = datetime!(2026-12-20 03:00 UTC);
    const SUCCEEDED: OffsetDateTime = datetime!(2026-12-25 03:00 UTC);

    fn state() -> ArchiveState {
        ArchiveState {
            watched_since: WATCHED,
            succeeded_at: Some(SUCCEEDED),
            last_commit: Some("0a1b".to_owned()),
            failed_at: None,
            last_error: None,
            leftovers: Leftovers::default(),
        }
    }

    fn failing() -> ArchiveState {
        ArchiveState {
            failed_at: Some(datetime!(2026-12-26 03:00 UTC)),
            last_error: Some("cannot talk to GitHub".to_owned()),
            ..state()
        }
    }

    #[test]
    fn warning_comes_after_more_than_two_days_without_a_success() {
        let limit = SUCCEEDED + Duration::from_secs(48 * 60 * 60);
        let second = Duration::from_secs(1);

        assert_eq!(warning(None, limit), None);
        assert_eq!(warning(Some(&failing()), limit), None);
        assert_eq!(
            warning(Some(&failing()), limit + second).unwrap(),
            "archive: nothing pushed to GitHub since 2026-12-25 03:00 UTC (cannot talk to GitHub)"
        );
        let never = ArchiveState {
            succeeded_at: None,
            ..state()
        };
        assert_eq!(
            warning(Some(&never), limit).unwrap(),
            "archive: nothing pushed to GitHub since 2026-12-20 03:00 UTC (no run finished)"
        );
    }

    #[test]
    fn status_shows_the_failure_only_while_there_is_one() {
        let next = datetime!(2026-12-29 03:00 UTC);

        assert_eq!(
            status(None, next),
            "last success: never\nlast commit: none\nnext run: 2026-12-29 03:00 UTC"
        );
        assert_eq!(
            status(Some(&failing()), next),
            "last success: 2026-12-25 03:00 UTC\nlast commit: 0a1b\nfailing since: 2026-12-26 03:00 UTC (cannot talk to GitHub)\nnext run: 2026-12-29 03:00 UTC"
        );
    }

    #[test]
    fn status_counts_what_the_last_good_run_left() {
        let next = datetime!(2026-12-29 03:00 UTC);
        let left = |skipped_attachments, unknown_files| {
            let state = ArchiveState {
                leftovers: Leftovers {
                    skipped_attachments,
                    unknown_files,
                },
                ..state()
            };
            status(Some(&state), next)
        };
        let before = "last success: 2026-12-25 03:00 UTC\nlast commit: 0a1b\n";
        let after = "next run: 2026-12-29 03:00 UTC";

        assert_eq!(left(0, 0), format!("{before}{after}"));
        assert_eq!(
            left(2, 0),
            format!("{before}skipped attachments: 2\n{after}")
        );
        assert_eq!(left(0, 1), format!("{before}unknown files: 1\n{after}"));
        assert_eq!(
            left(2, 1),
            format!("{before}skipped attachments: 2\nunknown files: 1\n{after}")
        );
    }

    #[test]
    fn a_run_is_summed_up_in_one_line() {
        let pushed = |files, removed, commits, skipped, unknown| {
            Pushed {
                files,
                removed,
                commits,
                skipped,
                unknown,
                wait: None,
            }
            .to_string()
        };

        assert_eq!(pushed(0, 0, 0, 0, 0), "nothing changed");
        assert_eq!(
            pushed(0, 0, 0, 0, 2),
            "nothing changed, 2 files unknown to the server"
        );
        assert_eq!(
            pushed(12, 0, 1, 0, 0),
            "pushed 12 files in 1 commit, removed 0, skipped 0"
        );
        assert_eq!(
            pushed(1, 2, 2, 3, 0),
            "pushed 1 file in 2 commits, removed 2, skipped 3"
        );
        assert_eq!(
            pushed(1, 0, 1, 0, 1),
            "pushed 1 file in 1 commit, removed 0, skipped 0, 1 file unknown to the server"
        );
    }
}
