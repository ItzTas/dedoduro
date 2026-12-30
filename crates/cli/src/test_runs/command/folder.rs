use super::Folder;
use super::runners::Run;
use super::shell::{List, Stage, Word, builtin_words, mentions, program};
use brush_parser::word::{TildeExpr, WordPiece};
use brush_parser::{ParserOptions, unquote_str};

pub(super) fn folder(lists: &[List], runs: &[Run]) -> Folder {
    let (Some(first), Some(last)) = (runs.first(), runs.last()) else {
        return Folder::Unknown;
    };
    if runs.iter().any(|run| {
        points_elsewhere(run.words)
            || takes_folders_from_variables(run.words) && is_moved(run, lists)
    }) {
        return Folder::Unknown;
    }
    let mut folder = Folder::Unchanged;
    for (list_index, list) in lists.iter().enumerate() {
        for (step_index, step) in list.steps.iter().enumerate() {
            let position = (list_index, step_index);
            let Some(target) = step.stages.iter().find_map(folder_change) else {
                continue;
            };
            if position >= (last.list, last.step) {
                if is_anchored(&folder) {
                    continue;
                }
                return Folder::Unknown;
            }
            let guard = if list_index == first.list {
                &list.steps[..=first.step]
            } else {
                &list.steps[..]
            };
            let certain = position < (first.list, first.step)
                && (list_index == first.list || step_index == 0)
                && step.stages.len() == 1
                && !list.background
                && !guard.iter().any(|step| step.or);
            let Some(path) = target.filter(|_| certain) else {
                return Folder::Unknown;
            };
            folder = entered(folder, path);
        }
    }
    folder
}

fn folder_change(stage: &Stage) -> Option<Option<String>> {
    let words = match stage {
        Stage::Compound { subshell, text } => {
            let moves = !subshell && mentions(text, &["cd", "pushd", "popd"]);
            return moves.then_some(None);
        }
        Stage::Simple { words, .. } => words,
    };
    let builtin = builtin_words(words);
    let optioned = words[..words.len() - builtin.len()]
        .iter()
        .any(|word| word.text.starts_with('-'));
    let (first, rest) = builtin.split_first()?;
    match first.text.as_str() {
        "cd" => Some(match rest {
            [target] if !optioned => literal(&target.raw),
            _ => None,
        }),
        "pushd" | "popd" | "eval" => Some(None),
        _ => None,
    }
}

fn is_anchored(folder: &Folder) -> bool {
    matches!(folder, Folder::Literal(path) if path.starts_with('/') || path.starts_with("~/"))
}

fn points_elsewhere(words: &[Word]) -> bool {
    let report_options = [
        "--junitxml",
        "--junit-xml",
        "--outputFile",
        "--outputFile.junit",
        "--output-junit",
        "--log-junit",
    ];
    let folder_options = [
        "--manifest-path",
        "--prefix",
        "-C",
        "--directory",
        "--cwd",
        "--dir",
    ];
    let mut arguments = words.iter().skip(1);
    while let Some(word) = arguments.next() {
        let (option, value) = match word.text.split_once('=') {
            Some((option, value)) => (option, Some(value)),
            None => (word.text.as_str(), None),
        };
        if report_options.contains(&option) {
            if value.is_none() {
                arguments.next();
            }
            continue;
        }
        if is_elsewhere(&word.text) {
            return true;
        }
        let target = if value.is_some() || option.starts_with("-C") && option != "-C" {
            Some(word)
        } else {
            arguments.clone().next()
        };
        let names_a_folder = folder_options.contains(&option) || option.starts_with("-C");
        if names_a_folder && target.is_some_and(|target| expands(&target.raw)) {
            return true;
        }
    }
    false
}

fn takes_folders_from_variables(words: &[Word]) -> bool {
    words
        .first()
        .is_some_and(|word| matches!(program(word), "make" | "just"))
}

fn is_moved(run: &Run, lists: &[List]) -> bool {
    let stage = lists[run.list].steps[run.step].stages.first();
    let Some(Stage::Simple {
        words, assigned, ..
    }) = stage
    else {
        return true;
    };
    let mut assignments = assigned
        .iter()
        .chain(words.iter().filter(|word| word.is_assignment()));
    run.words
        .iter()
        .any(|word| names_a_folder_option(&word.text))
        || assignments.any(|word| expands(&word.raw) || is_elsewhere(&word.text))
}

fn names_a_folder_option(text: &str) -> bool {
    let long = [
        "--directory",
        "--file",
        "--makefile",
        "--justfile",
        "--working-directory",
    ];
    let option = text.split_once('=').map_or(text, |(option, _)| option);
    long.contains(&option)
        || text
            .strip_prefix('-')
            .is_some_and(|flags| !flags.starts_with('-') && flags.contains(['C', 'f']))
}

fn is_elsewhere(text: &str) -> bool {
    let climbs = text
        .split('/')
        .any(|part| part.ends_with("..") && !part.ends_with("..."));
    let value = text.split_once('=').map(|(_, value)| value);
    let glued = text
        .strip_prefix('-')
        .filter(|flags| !flags.starts_with('-'))
        .and_then(|flags| flags.get(1..));
    climbs
        || [Some(text), value, glued]
            .into_iter()
            .flatten()
            .any(|path| path.starts_with(['/', '~']))
}

fn expands(raw: &str) -> bool {
    brush_parser::word::parse(raw, &ParserOptions::default()).map_or(true, |pieces| {
        pieces.iter().any(|piece| is_expansion(&piece.piece))
    })
}

fn is_expansion(piece: &WordPiece) -> bool {
    match piece {
        WordPiece::ParameterExpansion(_)
        | WordPiece::CommandSubstitution(_)
        | WordPiece::BackquotedCommandSubstitution(_)
        | WordPiece::ArithmeticExpression(_) => true,
        WordPiece::DoubleQuotedSequence(inner) | WordPiece::GettextDoubleQuotedSequence(inner) => {
            inner.iter().any(|piece| is_expansion(&piece.piece))
        }
        _ => false,
    }
}

fn literal(raw: &str) -> Option<String> {
    let pieces = brush_parser::word::parse(raw, &ParserOptions::default()).ok()?;
    let plain = pieces.iter().all(|piece| match &piece.piece {
        WordPiece::Text(text) => !text.contains(['*', '?', '[', '{']),
        WordPiece::SingleQuotedText(_)
        | WordPiece::EscapeSequence(_)
        | WordPiece::TildeExpansion(TildeExpr::Home) => true,
        WordPiece::DoubleQuotedSequence(inner) => inner.iter().all(|piece| {
            matches!(
                piece.piece,
                WordPiece::Text(_) | WordPiece::EscapeSequence(_)
            )
        }),
        _ => false,
    });
    let path = unquote_str(raw);
    let quoted_tilde = path.starts_with('~') && raw != "~" && !raw.starts_with("~/");
    let usable = plain && !quoted_tilde && !path.is_empty() && !path.starts_with('-');
    usable.then_some(path)
}

fn entered(folder: Folder, path: String) -> Folder {
    match folder {
        Folder::Literal(base) if !path.starts_with(['/', '~']) => {
            Folder::Literal(format!("{}/{path}", base.trim_end_matches('/')))
        }
        _ => Folder::Literal(path),
    }
}
