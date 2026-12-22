use crate::config::Urgency;
use std::io;
use std::process::{Command, Stdio};
use time::{OffsetDateTime, Time};

#[derive(Debug, thiserror::Error)]
pub enum DesktopError {
    #[error("cannot run notify-send: {0}")]
    Spawn(#[from] io::Error),
    #[error("notify-send failed: {0}")]
    Failed(String),
}

pub trait Desktop {
    fn show(&self, title: &str, body: &str, urgency: Urgency) -> Result<(), DesktopError>;
}

fn notify_send_arguments(title: &str, body: &str, urgency: Urgency) -> Vec<String> {
    vec![
        "--app-name=dedoduro".to_owned(),
        format!("--urgency={}", urgency.name()),
        "--".to_owned(),
        title.to_owned(),
        body.to_owned(),
    ]
}

pub struct NotifySend;

impl Desktop for NotifySend {
    fn show(&self, title: &str, body: &str, urgency: Urgency) -> Result<(), DesktopError> {
        let output = Command::new("notify-send")
            .args(notify_send_arguments(title, body, urgency))
            .stdin(Stdio::null())
            .output()?;
        if output.status.success() {
            return Ok(());
        }
        Err(DesktopError::Failed(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ))
    }
}

pub trait WallClock {
    fn utc(&self) -> OffsetDateTime;
    fn local_time(&self) -> Time;
}

pub struct SystemClock;

impl WallClock for SystemClock {
    fn utc(&self) -> OffsetDateTime {
        OffsetDateTime::now_utc()
    }

    fn local_time(&self) -> Time {
        let now = jiff::ZonedDateTime::now();
        let hour = u8::try_from(now.hour()).unwrap_or_default();
        let minute = u8::try_from(now.minute()).unwrap_or_default();
        Time::from_hms(hour, minute, 0).unwrap_or(Time::MIDNIGHT)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notify_send_ends_options_before_title() {
        let arguments = notify_send_arguments("-h", "--hint=x", Urgency::Critical);

        assert_eq!(
            arguments,
            [
                "--app-name=dedoduro",
                "--urgency=critical",
                "--",
                "-h",
                "--hint=x"
            ]
        );
    }
}
