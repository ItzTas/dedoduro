mod desktop;
pub(crate) mod inbox;
mod systemd;

pub use desktop::{Desktop, DesktopError, NotifySend, SystemClock, WallClock};
pub use systemd::{Scheduled, SystemSystemctl, Systemctl, SystemdTimers, TimerError, Timers};

use crate::args::NotifyCommand;
use crate::atomic;
use crate::client::{ClientError, Connection};
use crate::config::{Config, NotifyConfig, Who};
use crate::{Context, Streams};
use anyhow::{Context as _, anyhow, bail};
use inbox::InboxLine;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::time::Duration;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

const REFRESH_TIMEOUT: Duration = Duration::from_secs(30);
const FIRE_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_WINDOW_SECONDS: u32 = 86_400;
const NO_PROJECT_BODY: &str = "Reminder";

pub struct Services<'a> {
    pub timers: &'a dyn Timers,
    pub desktop: &'a dyn Desktop,
    pub systemctl: &'a dyn Systemctl,
    pub clock: &'a dyn WallClock,
    pub executable: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Channel {
    Inbox,
    Desktop,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Project {
    id: String,
    name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Occurrence {
    reminder: String,
    #[serde(with = "time::serde::rfc3339")]
    occurrence: OffsetDateTime,
    project: Option<Project>,
    title: String,
    who: Who,
    delivered: Vec<Channel>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Schedule {
    #[serde(with = "time::serde::rfc3339")]
    now: OffsetDateTime,
    occurrences: Vec<Occurrence>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Queued {
    reminder: String,
    #[serde(with = "time::serde::rfc3339")]
    occurrence: OffsetDateTime,
    channel: Channel,
}

#[derive(Deserialize)]
struct Fetched {
    version: FetchedVersion,
}

#[derive(Deserialize)]
struct FetchedVersion {
    status: Option<String>,
    data: FetchedData,
}

#[derive(Deserialize)]
struct FetchedData {
    #[serde(with = "time::serde::rfc3339")]
    at: OffsetDateTime,
}

#[derive(Deserialize)]
struct Recorded {
    new: bool,
}

enum Recording {
    First,
    Repeat,
    Offline,
    Gone,
}

pub fn run(
    context: &Context,
    streams: &mut Streams,
    command: Option<NotifyCommand>,
) -> anyhow::Result<()> {
    match command {
        None => refresh(context, streams),
        Some(NotifyCommand::Fire {
            reminder,
            occurrence,
        }) => fire(context, streams, &reminder, occurrence),
        Some(NotifyCommand::Install) => install(context, streams),
        Some(NotifyCommand::Uninstall) => {
            systemd::uninstall(context.dirs, context.notify.systemctl, streams.stdout)?;
            Ok(())
        }
    }
}

fn install(context: &Context, streams: &mut Streams) -> anyhow::Result<()> {
    let settings = Config::load(context.dirs)?
        .map(|config| config.notify)
        .unwrap_or_default();
    systemd::install(
        context.dirs,
        &context.notify.executable,
        settings.interval_minutes,
        context.notify.systemctl,
        streams.stdout,
    )?;
    Ok(())
}

fn not_logged_in() -> anyhow::Error {
    anyhow!("not logged in; run dedo login")
}

fn load_config(context: &Context) -> anyhow::Result<Config> {
    Config::load(context.dirs)?.ok_or_else(not_logged_in)
}

fn read_cache(context: &Context) -> anyhow::Result<Option<Schedule>> {
    let path = context.dirs.schedule_cache();
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("cannot read {}", path.display())),
    };
    serde_json::from_str(&text)
        .map(Some)
        .with_context(|| format!("cannot parse {}", path.display()))
}

fn write_cache(context: &Context, schedule: &Schedule) -> anyhow::Result<()> {
    let path = context.dirs.schedule_cache();
    atomic::write(&path, serde_json::to_string(schedule)?)
        .with_context(|| format!("cannot write {}", path.display()))
}

fn read_queue(context: &Context) -> anyhow::Result<Vec<Queued>> {
    inbox::read(&context.dirs.deliveries_file()).context("cannot read the queued deliveries")
}

fn wanted_channels(settings: &NotifyConfig, who: Who) -> Vec<Channel> {
    let mut channels = Vec::new();
    if settings.inbox {
        channels.push(Channel::Inbox);
    }
    if settings.desktop && settings.desktop_who.contains(&who) {
        channels.push(Channel::Desktop);
    }
    channels
}

fn pending_channels(
    settings: &NotifyConfig,
    occurrence: &Occurrence,
    queue: &[Queued],
) -> Vec<Channel> {
    let queued = |channel: Channel| {
        queue.iter().any(|entry| {
            entry.reminder == occurrence.reminder
                && entry.occurrence == occurrence.occurrence
                && entry.channel == channel
        })
    };
    wanted_channels(settings, occurrence.who)
        .into_iter()
        .filter(|channel| !occurrence.delivered.contains(channel) && !queued(*channel))
        .collect()
}

fn refresh(context: &Context, streams: &mut Streams) -> anyhow::Result<()> {
    let config = load_config(context)?;
    let connection = Connection::with_config(config.clone(), &context.store, REFRESH_TIMEOUT)?
        .ok_or_else(not_logged_in)?;
    flush_queue(context, &connection)?;
    let within = config
        .notify
        .interval_minutes
        .saturating_mul(120)
        .clamp(1, MAX_WINDOW_SECONDS)
        .to_string();
    let schedule: Schedule = connection
        .client
        .get(&["api", "v1", "notify", "schedule"], &[("within", &within)])?
        .json()?;
    write_cache(context, &schedule)?;
    let queue = read_queue(context)?;
    let (mut scheduled, mut fired) = (0, 0);
    let mut failures = Vec::new();
    for occurrence in &schedule.occurrences {
        let channels = pending_channels(&config.notify, occurrence, &queue);
        if channels.is_empty() {
            continue;
        }
        if occurrence.occurrence <= schedule.now {
            match deliver(context, &config, Some(&connection), occurrence, &channels) {
                Ok(()) => fired += 1,
                Err(error) => failures.push(format!("{}: {error:#}", occurrence.reminder)),
            }
            continue;
        }
        match schedule_timer(context, occurrence) {
            Ok(Scheduled::Created) => scheduled += 1,
            Ok(Scheduled::AlreadyThere) => {}
            Err(error) => failures.push(format!("{}: {error}", occurrence.reminder)),
        }
    }
    writeln!(
        streams.stdout,
        "scheduled {scheduled} timers, fired {fired} missed reminders"
    )?;
    if failures.is_empty() {
        return Ok(());
    }
    bail!("{}", failures.join("; "))
}

fn schedule_timer(context: &Context, occurrence: &Occurrence) -> Result<Scheduled, TimerError> {
    let args = [
        "notify".to_owned(),
        "fire".to_owned(),
        occurrence.reminder.clone(),
        occurrence.occurrence.unix_timestamp().to_string(),
    ];
    context.notify.timers.schedule(
        &systemd::unit_name(&occurrence.reminder, occurrence.occurrence),
        occurrence.occurrence,
        &args,
    )
}

fn flush_queue(context: &Context, connection: &Connection) -> anyhow::Result<()> {
    let queue = read_queue(context)?;
    if queue.is_empty() {
        return Ok(());
    }
    let mut kept = Vec::new();
    let mut unreachable = false;
    for entry in queue {
        if unreachable {
            kept.push(entry);
            continue;
        }
        match record(connection, &entry.reminder, entry.occurrence, entry.channel) {
            Ok(_)
            | Err(ClientError::Refused {
                status: 400 | 404, ..
            }) => {}
            Err(_) => {
                unreachable = true;
                kept.push(entry);
            }
        }
    }
    inbox::replace(&context.dirs.deliveries_file(), &kept)
        .context("cannot rewrite the queued deliveries")
}

fn record(
    connection: &Connection,
    reminder: &str,
    occurrence: OffsetDateTime,
    channel: Channel,
) -> Result<bool, ClientError> {
    let when = occurrence
        .format(&Rfc3339)
        .map_err(|error| ClientError::Unreadable(error.to_string()))?;
    let recorded: Recorded = connection
        .client
        .post(
            &["api", "v1", "notify", "delivered"],
            &json!({"reminder": reminder, "occurrence": when, "channel": channel}),
        )?
        .json()?;
    Ok(recorded.new)
}

fn recording(
    connection: Option<&Connection>,
    occurrence: &Occurrence,
    channel: Channel,
) -> anyhow::Result<Recording> {
    let Some(connection) = connection else {
        return Ok(Recording::Offline);
    };
    match record(
        connection,
        &occurrence.reminder,
        occurrence.occurrence,
        channel,
    ) {
        Ok(true) => Ok(Recording::First),
        Ok(false) => Ok(Recording::Repeat),
        Err(ClientError::Refused { status: 404, .. }) => Ok(Recording::Gone),
        Err(error @ ClientError::Refused { status: 400, .. }) => Err(error.into()),
        Err(_) => Ok(Recording::Offline),
    }
}

fn in_quiet_hours(context: &Context, settings: &NotifyConfig) -> bool {
    settings
        .quiet_hours
        .is_some_and(|hours| hours.contains(context.notify.clock.local_time()))
}

fn deliver(
    context: &Context,
    config: &Config,
    connection: Option<&Connection>,
    occurrence: &Occurrence,
    channels: &[Channel],
) -> anyhow::Result<()> {
    for channel in channels {
        if *channel == Channel::Desktop && in_quiet_hours(context, &config.notify) {
            continue;
        }
        let recording = recording(connection, occurrence, *channel)?;
        if matches!(recording, Recording::Repeat | Recording::Gone) {
            continue;
        }
        show(context, &config.notify, occurrence, *channel)?;
        if matches!(recording, Recording::Offline) {
            inbox::append(
                &context.dirs.deliveries_file(),
                &Queued {
                    reminder: occurrence.reminder.clone(),
                    occurrence: occurrence.occurrence,
                    channel: *channel,
                },
            )
            .context("cannot queue the delivery")?;
        }
    }
    Ok(())
}

fn show(
    context: &Context,
    settings: &NotifyConfig,
    occurrence: &Occurrence,
    channel: Channel,
) -> anyhow::Result<()> {
    match channel {
        Channel::Inbox => {
            let line = InboxLine {
                reminder: occurrence.reminder.clone(),
                occurrence: occurrence.occurrence,
                project: occurrence
                    .project
                    .as_ref()
                    .map(|project| project.id.clone()),
                project_name: occurrence
                    .project
                    .as_ref()
                    .map(|project| project.name.clone()),
                title: occurrence.title.clone(),
                who: serde_json::to_value(occurrence.who)?
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                fired_at: context.notify.clock.utc(),
            };
            inbox::append(&context.dirs.inbox_file(), &line).context("cannot write the inbox")
        }
        Channel::Desktop => {
            let body = occurrence
                .project
                .as_ref()
                .map_or(NO_PROJECT_BODY, |project| project.name.as_str());
            context
                .notify
                .desktop
                .show(&occurrence.title, body, settings.urgency)?;
            Ok(())
        }
    }
}

fn is_stale(connection: &Connection, occurrence: &Occurrence) -> bool {
    let answer = connection
        .client
        .post(&["api", "v1", "get"], &json!({"id": occurrence.reminder}));
    match answer {
        Err(ClientError::Refused { status: 404, .. }) => true,
        Err(_) => false,
        Ok(reply) => match reply.json::<Fetched>() {
            Ok(fetched) => {
                fetched.version.status.as_deref() != Some("waiting")
                    || fetched.version.data.at.unix_timestamp()
                        != occurrence.occurrence.unix_timestamp()
            }
            Err(_) => false,
        },
    }
}

fn fire(
    context: &Context,
    streams: &mut Streams,
    reminder: &str,
    occurrence_seconds: i64,
) -> anyhow::Result<()> {
    let config = load_config(context)?;
    let cached = read_cache(context)?.and_then(|schedule| {
        schedule.occurrences.into_iter().find(|candidate| {
            candidate.reminder == reminder
                && candidate.occurrence.unix_timestamp() == occurrence_seconds
        })
    });
    let Some(occurrence) = cached else {
        writeln!(
            streams.stdout,
            "{reminder} is not in the schedule; nothing to show"
        )?;
        return Ok(());
    };
    let connection = Connection::with_config(config.clone(), &context.store, FIRE_TIMEOUT)
        .ok()
        .flatten();
    if connection
        .as_ref()
        .is_some_and(|connection| is_stale(connection, &occurrence))
    {
        writeln!(
            streams.stdout,
            "{reminder} changed since it was scheduled; nothing to show"
        )?;
        return Ok(());
    }
    let channels = pending_channels(&config.notify, &occurrence, &read_queue(context)?);
    deliver(
        context,
        &config,
        connection.as_ref(),
        &occurrence,
        &channels,
    )
}
