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
        hides_output: bool,
    },
    Compound {
        subshell: bool,
        text: String,
    },
}

pub(super) struct Word {
    pub(super) raw: String,
    pub(super) text: String,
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
        CommandPrefixOrSuffixItem::Word(word) => Some(word),
        _ => None,
    });
    let words = simple
        .word_or_name
        .iter()
        .chain(arguments)
        .map(|word| Word {
            raw: word.value.clone(),
            text: unquote_str(&word.value),
        });
    Stage::Simple {
        words: words.collect(),
        hides_output: prefix.chain(suffix).any(redirects_stdout_to_a_file),
    }
}

fn redirects_stdout_to_a_file(item: &CommandPrefixOrSuffixItem) -> bool {
    let CommandPrefixOrSuffixItem::IoRedirect(redirect) = item else {
        return false;
    };
    match redirect {
        IoRedirect::OutputAndError(..) => true,
        IoRedirect::File(descriptor, kind, IoFileRedirectTarget::Filename(_)) => {
            matches!(descriptor, None | Some(1))
                && matches!(
                    kind,
                    IoFileRedirectKind::Write
                        | IoFileRedirectKind::Append
                        | IoFileRedirectKind::Clobber
                )
        }
        _ => false,
    }
}

pub(super) fn program(word: &Word) -> &str {
    file_name(&word.text)
}

pub(super) fn file_name(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, name)| name)
}

pub(super) fn mentions(text: &str, names: &[&str]) -> bool {
    text.split(|c: char| c.is_whitespace() || matches!(c, ';' | '(' | ')' | '&' | '|'))
        .any(|token| names.contains(&token))
}
