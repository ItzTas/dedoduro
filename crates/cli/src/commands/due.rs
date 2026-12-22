use super::connect;
use crate::render::flatten;
use crate::{Context, Streams};
use serde::Deserialize;
use std::fmt::Write as _;
use time::OffsetDateTime;

const NO_PROJECT: &str = "No project";

#[derive(Deserialize)]
struct Due {
    #[serde(with = "time::serde::rfc3339")]
    now: OffsetDateTime,
    reminders: Vec<Reminder>,
}

#[derive(Deserialize)]
struct Reminder {
    project: Option<String>,
    title: String,
    #[serde(with = "time::serde::rfc3339")]
    at: OffsetDateTime,
    who: String,
}

pub fn run(
    context: &Context,
    streams: &mut Streams,
    project: Option<String>,
) -> anyhow::Result<()> {
    let connection = connect(context)?;
    let mut query = Vec::new();
    if let Some(project) = &project {
        query.push(("project", project.as_str()));
    }
    let due: Due = connection
        .client
        .get(&["api", "v1", "reminders", "due"], &query)?
        .json()?;
    write!(streams.stdout, "{}", render(due.reminders, due.now))?;
    Ok(())
}

fn lateness(late: time::Duration) -> String {
    match late {
        late if late < time::Duration::minutes(1) => "due now".to_owned(),
        late if late < time::Duration::hours(1) => format!("{}m late", late.whole_minutes()),
        late if late < time::Duration::days(1) => format!("{}h late", late.whole_hours()),
        late => format!("{}d late", late.whole_days()),
    }
}

fn render(mut reminders: Vec<Reminder>, now: OffsetDateTime) -> String {
    if reminders.is_empty() {
        return "Nothing is due.\n".to_owned();
    }
    reminders.sort_by(|left, right| {
        let project = |reminder: &Reminder| (reminder.project.is_none(), reminder.project.clone());
        let not_owner = |reminder: &Reminder| reminder.who != "owner";
        project(left)
            .cmp(&project(right))
            .then(not_owner(left).cmp(&not_owner(right)))
            .then(left.at.cmp(&right.at))
    });
    let mut text = String::new();
    let mut heading: Option<&Option<String>> = None;
    for reminder in &reminders {
        if heading != Some(&reminder.project) {
            if heading.is_some() {
                text.push('\n');
            }
            let _ = writeln!(
                text,
                "{}",
                flatten(reminder.project.as_deref().unwrap_or(NO_PROJECT))
            );
            heading = Some(&reminder.project);
        }
        let _ = writeln!(
            text,
            "  - {} ({}, {})",
            flatten(&reminder.title),
            reminder.who,
            lateness(now - reminder.at)
        );
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::Duration;
    use time::macros::datetime;

    const NOW: OffsetDateTime = datetime!(2026-12-15 10:00 UTC);

    fn reminder(project: Option<&str>, title: &str, who: &str, late: Duration) -> Reminder {
        Reminder {
            project: project.map(str::to_owned),
            title: title.to_owned(),
            at: NOW - late,
            who: who.to_owned(),
        }
    }

    #[test]
    fn lateness_rounds_down() {
        let cases = [
            (Duration::seconds(-30), "due now"),
            (Duration::seconds(59), "due now"),
            (Duration::seconds(60), "1m late"),
            (Duration::seconds(3599), "59m late"),
            (Duration::seconds(3600), "1h late"),
            (Duration::seconds(86_399), "23h late"),
            (Duration::seconds(86_400), "1d late"),
            (Duration::hours(50), "2d late"),
        ];

        for (late, expected) in cases {
            assert_eq!(lateness(late), expected, "{late}");
        }
    }

    #[test]
    fn render_orders_projects_by_name_with_no_project_last_and_owner_first() {
        let reminders = vec![
            reminder(None, "loose", "owner", Duration::minutes(5)),
            reminder(Some("beta"), "b agent", "agent", Duration::hours(3)),
            reminder(Some("alpha"), "a agent late", "agent", Duration::hours(5)),
            reminder(Some("alpha"), "a owner", "owner", Duration::hours(1)),
            reminder(Some("alpha"), "a anyone", "anyone", Duration::hours(2)),
        ];

        let text = render(reminders, NOW);

        assert_eq!(
            text,
            "alpha\n  - a owner (owner, 1h late)\n  - a agent late (agent, 5h late)\n  - a anyone (anyone, 2h late)\n\nbeta\n  - b agent (agent, 3h late)\n\nNo project\n  - loose (owner, 5m late)\n"
        );
    }

    #[test]
    fn render_flattens_titles_and_project_names() {
        let reminders = vec![reminder(
            Some("al\u{1b}[2Jpha"),
            "check\nCI\u{1b}]0;owned\u{7}\r\tnow",
            "agent",
            Duration::hours(1),
        )];

        let text = render(reminders, NOW);

        assert_eq!(
            text,
            "al [2Jpha\n  - check CI ]0;owned now (agent, 1h late)\n"
        );
    }

    #[test]
    fn render_says_when_nothing_is_due() {
        assert_eq!(render(Vec::new(), NOW), "Nothing is due.\n");
    }
}
