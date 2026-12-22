use crate::config::Dirs;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use time::{OffsetDateTime, UtcOffset};

const FORWARDED_DIRS: [&str; 3] = ["XDG_CONFIG_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME"];
const SERVICE_FILE: &str = "dedoduro-notify.service";
const TIMER_FILE: &str = "dedoduro-notify.timer";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scheduled {
    Created,
    AlreadyThere,
}

#[derive(Debug, thiserror::Error)]
pub enum TimerError {
    #[error("cannot run systemd-run: {0}")]
    Spawn(#[from] io::Error),
    #[error("systemd-run failed: {0}")]
    Failed(String),
}

pub trait Timers {
    fn schedule(
        &self,
        unit: &str,
        at: OffsetDateTime,
        args: &[String],
    ) -> Result<Scheduled, TimerError>;
}

pub trait Systemctl {
    fn run(&self, args: &[&str]) -> io::Result<()>;
}

pub struct SystemSystemctl;

impl Systemctl for SystemSystemctl {
    fn run(&self, args: &[&str]) -> io::Result<()> {
        let output = Command::new("systemctl")
            .args(args)
            .stdin(Stdio::null())
            .output()?;
        if output.status.success() {
            return Ok(());
        }
        Err(io::Error::other(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ))
    }
}

pub fn unit_name(reminder: &str, occurrence: OffsetDateTime) -> String {
    let prefix: String = reminder
        .chars()
        .filter(char::is_ascii_hexdigit)
        .take(12)
        .collect();
    format!("dedoduro-reminder-{prefix}-{}", occurrence.unix_timestamp())
}

fn on_calendar(at: OffsetDateTime) -> String {
    let at = at.to_offset(UtcOffset::UTC);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} UTC",
        at.year(),
        u8::from(at.month()),
        at.day(),
        at.hour(),
        at.minute(),
        at.second()
    )
}

pub struct SystemdTimers {
    executable: PathBuf,
    forwarded: Vec<(String, String)>,
}

impl SystemdTimers {
    pub fn from_environment(executable: PathBuf) -> Self {
        let forwarded = FORWARDED_DIRS
            .iter()
            .filter_map(|name| {
                let value = std::env::var(name).ok()?;
                Some(((*name).to_owned(), value))
            })
            .collect();
        Self {
            executable,
            forwarded,
        }
    }

    fn command_line(&self, unit: &str, at: OffsetDateTime, args: &[String]) -> Vec<String> {
        let mut line = vec![
            "--user".to_owned(),
            format!("--unit={unit}"),
            format!("--on-calendar={}", on_calendar(at)),
            "--timer-property=AccuracySec=1s".to_owned(),
            "--collect".to_owned(),
        ];
        line.extend(
            self.forwarded
                .iter()
                .map(|(name, value)| format!("--setenv={name}={value}")),
        );
        line.push(self.executable.display().to_string());
        line.extend(args.iter().cloned());
        line
    }
}

impl Timers for SystemdTimers {
    fn schedule(
        &self,
        unit: &str,
        at: OffsetDateTime,
        args: &[String],
    ) -> Result<Scheduled, TimerError> {
        let output = Command::new("systemd-run")
            .args(self.command_line(unit, at, args))
            .stdin(Stdio::null())
            .output()?;
        if output.status.success() {
            return Ok(Scheduled::Created);
        }
        let message = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        let lowered = message.to_lowercase();
        if lowered.contains("already exists") || lowered.contains("already loaded") {
            return Ok(Scheduled::AlreadyThere);
        }
        Err(TimerError::Failed(message))
    }
}

fn service_unit(executable: &Path) -> String {
    format!(
        "[Unit]\nDescription=Refresh the dedoduro reminder timers\n\n[Service]\nType=oneshot\nExecStart={} notify\n",
        executable.display()
    )
}

fn timer_unit(interval_minutes: u32) -> String {
    format!(
        "[Unit]\nDescription=Refresh the dedoduro reminder timers every {interval_minutes} minutes\n\n[Timer]\nOnBootSec=1min\nOnUnitActiveSec={interval_minutes}min\nPersistent=true\n\n[Install]\nWantedBy=timers.target\n"
    )
}

fn write_unit(out: &mut dyn Write, path: &Path, text: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, text)?;
    writeln!(out, "wrote {}", path.display())
}

fn run_systemctl(out: &mut dyn Write, systemctl: &dyn Systemctl, args: &[&str]) -> io::Result<()> {
    systemctl.run(args)?;
    writeln!(out, "ran systemctl {}", args.join(" "))
}

pub fn install(
    dirs: &Dirs,
    executable: &Path,
    interval_minutes: u32,
    systemctl: &dyn Systemctl,
    out: &mut dyn Write,
) -> io::Result<()> {
    write_unit(
        out,
        &dirs.systemd_user.join(SERVICE_FILE),
        &service_unit(executable),
    )?;
    write_unit(
        out,
        &dirs.systemd_user.join(TIMER_FILE),
        &timer_unit(interval_minutes),
    )?;
    run_systemctl(out, systemctl, &["--user", "daemon-reload"])?;
    run_systemctl(out, systemctl, &["--user", "enable", "--now", TIMER_FILE])
}

pub fn uninstall(dirs: &Dirs, systemctl: &dyn Systemctl, out: &mut dyn Write) -> io::Result<()> {
    run_systemctl(out, systemctl, &["--user", "disable", "--now", TIMER_FILE])?;
    for file in [TIMER_FILE, SERVICE_FILE] {
        let path = dirs.systemd_user.join(file);
        match fs::remove_file(&path) {
            Ok(()) => writeln!(out, "removed {}", path.display())?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    run_systemctl(out, systemctl, &["--user", "daemon-reload"])
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    fn timers(forwarded: &[(&str, &str)]) -> SystemdTimers {
        SystemdTimers {
            executable: PathBuf::from("/usr/bin/dedo"),
            forwarded: forwarded
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect(),
        }
    }

    #[test]
    fn unit_name_is_stable() {
        let at = datetime!(2026-12-15 10:05 UTC);

        let first = unit_name("01939a4e-7b2c-7000-8000-0000000000aa", at);
        let again = unit_name("01939a4e-7b2c-7000-8000-0000000000aa", at);
        let later = unit_name(
            "01939a4e-7b2c-7000-8000-0000000000aa",
            at + time::Duration::MINUTE,
        );

        assert_eq!(first, "dedoduro-reminder-01939a4e7b2c-1797329100");
        assert_eq!(first, again);
        assert_ne!(first, later);
    }

    #[test]
    fn on_calendar_is_utc() {
        let at = datetime!(2026-12-15 07:05:09 -3);

        assert_eq!(on_calendar(at), "2026-12-15 10:05:09 UTC");
    }

    #[test]
    fn command_line_follows_the_systemd_run_shape() {
        let at = datetime!(2026-12-15 10:05 UTC);

        let line = timers(&[]).command_line(
            "dedoduro-reminder-x-1",
            at,
            &[
                "notify".to_owned(),
                "fire".to_owned(),
                "abc".to_owned(),
                "1".to_owned(),
            ],
        );

        assert_eq!(
            line,
            [
                "--user",
                "--unit=dedoduro-reminder-x-1",
                "--on-calendar=2026-12-15 10:05:00 UTC",
                "--timer-property=AccuracySec=1s",
                "--collect",
                "/usr/bin/dedo",
                "notify",
                "fire",
                "abc",
                "1",
            ]
        );
    }

    #[test]
    fn fired_command_keeps_xdg_dirs() {
        let at = datetime!(2026-12-15 10:05 UTC);

        let line = timers(&[
            ("XDG_CONFIG_HOME", "/scratch/config"),
            ("XDG_STATE_HOME", "/scratch/state"),
        ])
        .command_line("unit", at, &["notify".to_owned()]);

        let executable = line
            .iter()
            .position(|part| part == "/usr/bin/dedo")
            .unwrap();
        assert_eq!(
            line[executable - 2..executable],
            [
                "--setenv=XDG_CONFIG_HOME=/scratch/config",
                "--setenv=XDG_STATE_HOME=/scratch/state"
            ]
        );
        assert!(!line.iter().any(|part| part.contains("XDG_CACHE_HOME")));
    }
}
