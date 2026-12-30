use brush_parser::ast::{
    self, CommandPrefixOrSuffixItem, CompoundCommand, IoFileRedirectKind, IoFileRedirectTarget,
    IoRedirect, SeparatorOperator,
};
use brush_parser::{Parser, ParserOptions, unquote_str};

pub(super) struct List {
    pub(super) background: bool,
    pub(super) steps: Vec<Step>,
}

pub(super) struct Step {
    pub(super) or: bool,
    pub(super) negated: bool,
    pub(super) stages: Vec<Stage>,
}

pub(super) enum Stage {
    Simple {
        words: Vec<Word>,
        assigned: Vec<String>,
        touches_files: bool,
        hides_stdout: bool,
        hides_stderr: bool,
    },
    Compound {
        subshell: bool,
        text: String,
    },
}

pub(super) struct Word {
    pub(super) raw: String,
    pub(super) text: String,
    pub(super) assigns: bool,
}

pub(super) fn read(line: &str) -> Option<Vec<List>> {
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
        CommandPrefixOrSuffixItem::Word(word)
        | CommandPrefixOrSuffixItem::AssignmentWord(_, word) => Some(word),
        _ => None,
    });
    let words = simple.word_or_name.iter().chain(arguments).enumerate();
    let assigned = prefix.clone().filter_map(|item| match item {
        CommandPrefixOrSuffixItem::AssignmentWord(_, word) => Some(unquoted(&word.value)),
        _ => None,
    });
    Stage::Simple {
        words: words
            .map(|(index, word)| {
                let text = unquoted(&word.value);
                Word {
                    raw: word.value.clone(),
                    assigns: index > 0 && carries_an_assignment(&text),
                    text,
                }
            })
            .collect(),
        assigned: assigned.collect(),
        touches_files: prefix.clone().chain(suffix.clone()).any(opens_a_file),
        hides_stdout: prefix
            .clone()
            .chain(suffix.clone())
            .any(|item| sends_away(item, 1)),
        hides_stderr: prefix.chain(suffix).any(|item| sends_away(item, 2)),
    }
}

fn unquoted(raw: &str) -> String {
    let dollar_quoted = raw.starts_with("$'") || raw.starts_with("$\"");
    unquote_str(
        raw.strip_prefix('$')
            .filter(|_| dollar_quoted)
            .unwrap_or(raw),
    )
}

fn carries_an_assignment(text: &str) -> bool {
    is_assignment(text) || option_value(text).is_some_and(is_assignment)
}

fn option_value(text: &str) -> Option<&str> {
    let option = text.strip_prefix('-')?;
    let value = option.split_once('=').map(|(_, value)| value);
    let mut flags = option.chars();
    let flag = flags.next().filter(|flag| *flag != '-');
    let glued = flags.as_str();
    let names_a_variable = glued.split_once('=').is_some_and(|(name, _)| {
        flag == Some('e')
            || name
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
    });
    if flag.is_some() && names_a_variable && is_assignment(glued) {
        return Some(glued);
    }
    value
}

fn is_assignment(text: &str) -> bool {
    let Some((target, value)) = text.split_once('=') else {
        return false;
    };
    let name = ["::", ":", "+", "?", "!"]
        .iter()
        .find_map(|operator| target.strip_suffix(operator))
        .unwrap_or(target)
        .trim_end();
    !value.starts_with('=')
        && name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

fn sends_away(item: &CommandPrefixOrSuffixItem, stream: i32) -> bool {
    let CommandPrefixOrSuffixItem::IoRedirect(redirect) = item else {
        return false;
    };
    match redirect {
        IoRedirect::OutputAndError(..) => true,
        IoRedirect::File(descriptor, kind, target) => {
            descriptor.unwrap_or(1) == stream
                && !matches!(
                    kind,
                    IoFileRedirectKind::Read | IoFileRedirectKind::DuplicateInput
                )
                && !stays_in_the_output(target)
        }
        _ => false,
    }
}

fn opens_a_file(item: &CommandPrefixOrSuffixItem) -> bool {
    let CommandPrefixOrSuffixItem::IoRedirect(redirect) = item else {
        return false;
    };
    match redirect {
        IoRedirect::OutputAndError(..) => true,
        IoRedirect::File(_, _, target) => match target {
            IoFileRedirectTarget::Fd(_) => false,
            IoFileRedirectTarget::Duplicate(word) => {
                !word.value.chars().all(|c| c.is_ascii_digit() || c == '-')
            }
            _ => true,
        },
        _ => false,
    }
}

fn stays_in_the_output(target: &IoFileRedirectTarget) -> bool {
    match target {
        IoFileRedirectTarget::Fd(descriptor) => matches!(descriptor, 1 | 2),
        IoFileRedirectTarget::Duplicate(word) => matches!(word.value.as_str(), "1" | "2"),
        _ => false,
    }
}

pub(super) fn program(word: &Word) -> &str {
    file_name(&word.text)
}

pub(super) fn file_name(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, name)| name)
}

pub(super) fn builtin_words(words: &[Word]) -> &[Word] {
    let Some((first, rest)) = words.split_first() else {
        return words;
    };
    if !["command", "builtin", "time"].contains(&first.text.as_str()) {
        return words;
    }
    let options = rest
        .iter()
        .take_while(|word| word.text.starts_with('-'))
        .count();
    builtin_words(&rest[options..])
}

pub(super) fn mentions(text: &str, names: &[&str]) -> bool {
    text.split(|c: char| c.is_whitespace() || matches!(c, ';' | '(' | ')' | '&' | '|'))
        .any(|token| names.contains(&token))
}
