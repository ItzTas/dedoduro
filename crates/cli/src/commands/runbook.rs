use super::connect;
use crate::client::{Client, ClientError};
use crate::render::visible;
use crate::runbook::{Step, steps};
use crate::{Context, Streams};
use anyhow::{Context as _, anyhow, bail};
use serde::Deserialize;
use serde_json::json;
use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const SCHEME: &str = "dedoduro://";
const KEPT_BYTES: usize = 1024 * 1024;
const TAIL_BYTES: usize = 20 * 1024;
const STORAGE_OFF: u16 = 503;

#[derive(Deserialize)]
struct Record {
    id: String,
    kind: String,
    project: Option<String>,
    version: Version,
}

#[derive(Deserialize)]
struct Version {
    id: String,
    title: Option<String>,
    #[serde(rename = "type")]
    type_name: Option<String>,
    body: String,
}

#[derive(Deserialize)]
struct Written {
    id: String,
    version: String,
}

#[derive(Deserialize)]
struct Offer {
    url: String,
}

struct Ran {
    code: i32,
    took: Duration,
    output: Vec<u8>,
    shown: io::Result<()>,
}

pub fn run(
    context: &Context,
    streams: &mut Streams,
    id: &str,
    names: &[String],
    list: bool,
) -> anyhow::Result<()> {
    if !list && context.terminal.is_none() {
        bail!("runbook steps ask before they run; start dedo runbook from a terminal");
    }
    let id = id.strip_prefix(SCHEME).unwrap_or(id);
    let connection = connect(context)?;
    let record: Record = connection
        .client
        .post(&["api", "v1", "get"], &json!({"id": id}))?
        .json()?;
    let type_name = record.version.type_name.as_deref();
    if record.kind != "document" || type_name != Some("runbook") {
        bail!(
            "{id} is not a runbook (type: {})",
            visible(type_name.unwrap_or("none"))
        );
    }
    let steps =
        steps(&record.version.body).map_err(|error| anyhow!(visible(&error.to_string())))?;
    let steps = chosen(steps, names)?;
    let Some(terminal) = context.terminal.filter(|_| !list) else {
        return print_list(streams, &steps);
    };
    for step in &steps {
        show(streams, step)?;
        terminal
            .discard_input()
            .context("cannot discard what was typed before the question")?;
        ask(streams, step)?;
        let mut answer = String::new();
        if streams.stdin.read_line(&mut answer)? == 0 {
            writeln!(streams.stdout)?;
            break;
        }
        match answer.trim() {
            "y" => {}
            "q" => break,
            _ => continue,
        }
        let ran = execute(step, &context.cwd, streams.stdout)?;
        record_run(&connection.client, streams.stderr, &record, step, &ran)?;
        if ran.code != 0 {
            bail!("step {} exited {}", step.name, ran.code);
        }
        ran.shown?;
    }
    Ok(())
}

fn chosen(steps: Vec<Step>, names: &[String]) -> anyhow::Result<Vec<Step>> {
    if names.is_empty() {
        return Ok(steps);
    }
    let unknown = names
        .iter()
        .find(|name| steps.iter().all(|step| &step.name != *name));
    if let Some(name) = unknown {
        bail!("the runbook has no step named {name}");
    }
    Ok(steps
        .into_iter()
        .filter(|step| names.contains(&step.name))
        .collect())
}

fn print_list(streams: &mut Streams, steps: &[Step]) -> anyhow::Result<()> {
    for step in steps {
        let line = format!(
            "{}  {}  {}",
            step.name,
            step.shell.program(),
            visible(step.heading.as_deref().unwrap_or_default())
        );
        writeln!(streams.stdout, "{}", line.trim_end())?;
    }
    Ok(())
}

fn show(streams: &mut Streams, step: &Step) -> io::Result<()> {
    if let Some(heading) = &step.heading {
        writeln!(streams.stdout, "{}", visible(heading))?;
    }
    let script = visible(&step.script);
    write!(streams.stdout, "{script}")?;
    if !script.ends_with('\n') {
        writeln!(streams.stdout)?;
    }
    Ok(())
}

fn ask(streams: &mut Streams, step: &Step) -> io::Result<()> {
    write!(streams.stdout, "run step {}? [y/N/q] ", step.name)?;
    streams.stdout.flush()
}

fn execute(step: &Step, cwd: &Path, out: &mut dyn Write) -> anyhow::Result<Ran> {
    let (mut reader, writer) = io::pipe()?;
    let mut command = Command::new(step.shell.program());
    command
        .arg("-c")
        .arg(&step.script)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(writer.try_clone()?)
        .stderr(writer);
    let started = Instant::now();
    let mut child = command
        .spawn()
        .with_context(|| format!("cannot run step {}", step.name))?;
    drop(command);
    let mut output = VecDeque::new();
    let mut cut = false;
    let mut shown = Ok(());
    let mut buffer = [0; 8 * 1024];
    loop {
        let read = match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("step {} started, but its output cannot be read", step.name)
                });
            }
        };
        let chunk = &buffer[..read];
        shown = shown
            .and_then(|()| out.write_all(chunk))
            .and_then(|()| out.flush());
        output.extend(chunk);
        let excess = output.len().saturating_sub(KEPT_BYTES);
        output.drain(..excess);
        cut |= excess > 0;
    }
    if output.back().is_some_and(|byte| *byte != b'\n') {
        shown = shown.and_then(|()| writeln!(out));
    }
    let status = child.wait().with_context(|| {
        format!(
            "step {} started, but its exit status cannot be read",
            step.name
        )
    })?;
    Ok(Ran {
        code: status.code().unwrap_or(-1),
        took: started.elapsed(),
        output: from_boundary(output.into(), cut),
        shown,
    })
}

fn from_boundary(mut output: Vec<u8>, cut: bool) -> Vec<u8> {
    if cut {
        let split = output
            .iter()
            .take_while(|byte| **byte & 0xc0 == 0x80)
            .count();
        output.drain(..split);
    }
    output
}

fn record_run(
    client: &Client,
    stderr: &mut dyn Write,
    runbook: &Record,
    step: &Step,
    ran: &Ran,
) -> anyhow::Result<()> {
    let project = runbook.project.as_deref().unwrap_or("none");
    let title = runbook.version.title.as_deref().unwrap_or("runbook");
    let level = if ran.code == 0 { "info" } else { "error" };
    let body = format!(
        "Runbook {SCHEME}{}@{}, step `{}`, exit code {}, took {} s.",
        runbook.id,
        runbook.version.id,
        step.name,
        ran.code,
        ran.took.as_secs()
    );
    let outcome = format!("step {} ran and exited {}", step.name, ran.code);
    let log: Written = client
        .post(
            &["api", "v1", "add"],
            &json!({
                "kind": "log",
                "project": project,
                "title": format!("{title}: step {} exited {}", step.name, ran.code),
                "body": body,
                "data": {"level": level},
                "links": [{"kind": "relates_to", "to": runbook.id}],
            }),
        )
        .and_then(|reply| reply.json())
        .map_err(|error| {
            let log = if may_have_arrived(&error) {
                "may not have been saved"
            } else {
                "cannot be saved"
            };
            anyhow!(error).context(format!("{outcome}, but its log {log}"))
        })?;
    let output = String::from_utf8_lossy(&ran.output);
    let Err(error) = attach(client, project, step, &log.id, &output) else {
        return Ok(());
    };
    let warned = warn(stderr, step, &error);
    let end = tail(&output).replace('\0', "\u{fffd}");
    client
        .post(
            &["api", "v1", "edit"],
            &json!({
                "id": log.id,
                "base_version": log.version,
                "body": format!("{body}\n\nOutput (last 20 KB):\n{}", fenced(&end)),
            }),
        )
        .with_context(|| {
            format!("{outcome} and its log was saved, but its output cannot be added to it")
        })?;
    Ok(warned?)
}

fn may_have_arrived(error: &ClientError) -> bool {
    match error {
        ClientError::Unreadable(_) => true,
        ClientError::Unreachable(error) => !error.is_connect(),
        _ => false,
    }
}

fn warn(stderr: &mut dyn Write, step: &Step, error: &ClientError) -> io::Result<()> {
    if matches!(
        error,
        ClientError::Refused {
            status: STORAGE_OFF,
            ..
        }
    ) {
        return Ok(());
    }
    writeln!(
        stderr,
        "dedo: warning: cannot upload the output of step {}: {error}; keeping its end in the log",
        step.name
    )
}

fn attach(
    client: &Client,
    project: &str,
    step: &Step,
    log: &str,
    output: &str,
) -> Result<(), ClientError> {
    let offer: Offer = client
        .post(
            &["api", "v1", "request_upload"],
            &json!({
                "project": project,
                "path": "runbook-runs/",
                "name": format!("{}-{log}.txt", step.name),
                "mime": "text/plain",
                "attach_to": log,
            }),
        )?
        .json()?;
    client.put_to(&offer.url, output.as_bytes().to_vec())?;
    Ok(())
}

fn tail(output: &str) -> &str {
    &output[output.ceil_char_boundary(output.len().saturating_sub(TAIL_BYTES))..]
}

fn fenced(text: &str) -> String {
    let longest = text
        .split(|character| character != '`')
        .map(str::len)
        .max()
        .unwrap_or_default();
    let fence = "`".repeat(longest.max(2) + 1);
    let end = if text.is_empty() || text.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    format!("{fence}\n{text}{end}{fence}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keyring::Token;
    use crate::runbook::Shell;
    use axum::http::StatusCode;
    use axum::routing::post;
    use axum::{Json, Router};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::runtime::Runtime;

    struct Closed;

    impl Write for Closed {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::ErrorKind::BrokenPipe.into())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn output_is_added_to_the_log_when_the_warning_cannot_be_written() {
        let edited = Arc::new(AtomicBool::new(false));
        let seen = edited.clone();
        let runtime = Runtime::new().unwrap();
        let url = runtime.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let app = Router::new()
                .route(
                    "/api/v1/add",
                    post(|| async { Json(json!({"id": "l1", "version": "v2"})) }),
                )
                .route(
                    "/api/v1/request_upload",
                    post(|| async { StatusCode::INTERNAL_SERVER_ERROR }),
                )
                .route(
                    "/api/v1/edit",
                    post(move || async move {
                        seen.store(true, Ordering::SeqCst);
                        Json(json!({}))
                    }),
                );
            tokio::spawn(async move { axum::serve(listener, app).await });
            url
        });
        let client = Client::new(
            &url,
            Token::new("ddr_token".to_owned()),
            Duration::from_secs(30),
        )
        .unwrap();
        let runbook = Record {
            id: "r1".to_owned(),
            kind: "document".to_owned(),
            project: None,
            version: Version {
                id: "v1".to_owned(),
                title: None,
                type_name: None,
                body: String::new(),
            },
        };
        let step = Step {
            name: "greet".to_owned(),
            shell: Shell::Sh,
            script: String::new(),
            heading: None,
        };
        let ran = Ran {
            code: 0,
            took: Duration::ZERO,
            output: b"hello\n".to_vec(),
            shown: Ok(()),
        };

        let outcome = record_run(&client, &mut Closed, &runbook, &step, &ran);

        assert!(edited.load(Ordering::SeqCst));
        let error = outcome.unwrap_err();
        assert_eq!(
            error.downcast_ref::<io::Error>().unwrap().kind(),
            io::ErrorKind::BrokenPipe
        );
    }
}
