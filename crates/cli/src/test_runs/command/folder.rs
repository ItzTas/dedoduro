use super::Folder;
use super::runners::{Run, unwrapped};
use super::shell::{List, Stage, mentions};
use brush_parser::word::{TildeExpr, WordPiece};
use brush_parser::{ParserOptions, unquote_str};

pub(super) fn folder(lists: &[List], runs: &[Run]) -> Folder {
    let (Some(first), Some(last)) = (runs.first(), runs.last()) else {
        return Folder::Unknown;
    };
    let mut folder = Folder::Unchanged;
    for (list_index, list) in lists.iter().enumerate().take(last.list + 1) {
        for (step_index, step) in list.steps.iter().enumerate() {
            let position = (list_index, step_index);
            if position >= (last.list, last.step) {
                break;
            }
            let Some(target) = step.stages.iter().find_map(folder_change) else {
                continue;
            };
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
    let words = unwrapped(words)?;
    let words = match words.split_first() {
        Some((first, rest)) if first.text == "builtin" => rest,
        _ => words,
    };
    let (first, rest) = words.split_first()?;
    match first.text.as_str() {
        "cd" => Some(match rest {
            [target] => literal(&target.raw),
            _ => None,
        }),
        "pushd" | "popd" | "eval" => Some(None),
        _ => None,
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
