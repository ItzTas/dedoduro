use crate::render::one_line;
use pulldown_cmark::{CodeBlockKind, Event, Parser, Tag, TagEnd};

#[derive(Debug, PartialEq, Eq)]
pub struct Step {
    pub name: String,
    pub shell: Shell,
    pub script: String,
    pub heading: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shell {
    Bash,
    Sh,
}

impl Shell {
    pub fn program(self) -> &'static str {
        match self {
            Self::Bash => "bash",
            Self::Sh => "sh",
        }
    }
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum RunbookError {
    #[error("step {step} uses {language}; only bash and sh steps can run")]
    UnsupportedShell { step: String, language: String },
    #[error("two steps are named {0}")]
    DuplicateStep(String),
    #[error("\"{0}\" does not declare a step; write bash {{step=<name>}}")]
    InvalidStep(String),
}

pub fn steps(body: &str) -> Result<Vec<Step>, RunbookError> {
    let mut steps: Vec<Step> = Vec::new();
    let mut heading = None;
    let mut titling: Option<String> = None;
    let mut open: Option<Step> = None;
    for event in Parser::new(body) {
        match event {
            Event::Start(Tag::Heading { .. }) => titling = Some(String::new()),
            Event::End(TagEnd::Heading(_)) => {
                heading = titling.take().map(|title| one_line(&title));
            }
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info))) => {
                open = declared(&info)?.map(|(name, shell)| Step {
                    name,
                    shell,
                    script: String::new(),
                    heading: heading.clone(),
                });
            }
            Event::End(TagEnd::CodeBlock) => {
                let Some(step) = open.take() else { continue };
                if steps.iter().any(|known| known.name == step.name) {
                    return Err(RunbookError::DuplicateStep(step.name));
                }
                steps.push(step);
            }
            Event::Text(text) | Event::Code(text) | Event::InlineHtml(text) => {
                let target = open.as_mut().map(|step| &mut step.script);
                if let Some(target) = target.or(titling.as_mut()) {
                    target.push_str(&text);
                }
            }
            Event::SoftBreak | Event::HardBreak => {
                if let Some(title) = titling.as_mut() {
                    title.push(' ');
                }
            }
            _ => {}
        }
    }
    Ok(steps)
}

fn declared(info: &str) -> Result<Option<(String, Shell)>, RunbookError> {
    if !info.contains("{step") {
        return Ok(None);
    }
    let invalid = || RunbookError::InvalidStep(info.to_owned());
    let (language, attribute) = info.split_once(char::is_whitespace).ok_or_else(invalid)?;
    let name = attribute
        .trim()
        .strip_prefix("{step=")
        .and_then(|rest| rest.strip_suffix('}'))
        .filter(|name| is_name(name))
        .ok_or_else(invalid)?;
    let shell = match language {
        "bash" => Shell::Bash,
        "sh" => Shell::Sh,
        _ if language.contains('{') => return Err(invalid()),
        _ => {
            return Err(RunbookError::UnsupportedShell {
                step: name.to_owned(),
                language: language.to_owned(),
            });
        }
    };
    Ok(Some((name.to_owned(), shell)))
}

fn is_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '_' | '-'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(name: &str, shell: Shell, script: &str, heading: Option<&str>) -> Step {
        Step {
            name: name.to_owned(),
            shell,
            script: script.to_owned(),
            heading: heading.map(str::to_owned),
        }
    }

    #[test]
    fn steps_are_found_with_names_and_headings() {
        let body = "```sh {step=first}\necho 1\n```\n\n## Restart `app` now\n\nText.\n\n```bash {step=re-start_2}\necho 2\necho 3\n```\n\n```bash {step=again}\necho 4\n```\n";

        assert_eq!(
            steps(body),
            Ok(vec![
                step("first", Shell::Sh, "echo 1\n", None),
                step(
                    "re-start_2",
                    Shell::Bash,
                    "echo 2\necho 3\n",
                    Some("Restart app now")
                ),
                step("again", Shell::Bash, "echo 4\n", Some("Restart app now")),
            ])
        );
    }

    #[test]
    fn heading_is_kept_on_one_line() {
        let body = "## A&#10;run step x? [y/N/q]&#13;&#10;  b\n\n```sh {step=a}\n1\n```\n";

        assert_eq!(
            steps(body),
            Ok(vec![step(
                "a",
                Shell::Sh,
                "1\n",
                Some("A run step x? [y/N/q] b")
            )])
        );
    }

    #[test]
    fn code_without_step_is_ignored() {
        let body = "```bash\necho 1\n```\n\n```\necho 2\n```\n\n    ```bash {step=indented}\n    echo 3\n    ```\n\n`bash {step=inline}`\n";

        assert_eq!(steps(body), Ok(Vec::new()));
    }

    #[test]
    fn tilde_and_longer_fences_work() {
        let body = "~~~sh {step=tilde}\necho 1\n~~~\n\n````bash {step=long}\n```\necho 2\n````\n";

        assert_eq!(
            steps(body),
            Ok(vec![
                step("tilde", Shell::Sh, "echo 1\n", None),
                step("long", Shell::Bash, "```\necho 2\n", None),
            ])
        );
    }

    #[test]
    fn python_step_is_unsupported() {
        assert_eq!(
            steps("```python {step=report}\nprint(1)\n```\n"),
            Err(RunbookError::UnsupportedShell {
                step: "report".to_owned(),
                language: "python".to_owned()
            })
        );
    }

    #[test]
    fn duplicate_step_is_refused() {
        let body = "```sh {step=a}\n1\n```\n\n```bash {step=a}\n2\n```\n";

        assert_eq!(
            steps(body),
            Err(RunbookError::DuplicateStep("a".to_owned()))
        );
    }

    #[test]
    fn malformed_step_is_refused() {
        for info in [
            "bash {step=}",
            "bash {step=a b}",
            "bash {step=a.b}",
            "bash {step=a",
            "bash {step=a} extra",
            "bash{step=a}",
            "{step=a}",
            "bash title {step=a}",
        ] {
            assert_eq!(
                steps(&format!("```{info}\ntrue\n```\n")),
                Err(RunbookError::InvalidStep(info.to_owned())),
                "{info}"
            );
        }
    }
}
