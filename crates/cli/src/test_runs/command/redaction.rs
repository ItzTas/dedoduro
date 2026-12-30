use brush_parser::ParserOptions;
use brush_parser::word::{WordPiece, WordPieceWithSource};
use std::ops::Range;

const HIDDEN: &str = "$(…)";

pub(super) fn without_substitutions(raw: &str) -> String {
    if !expands_inside(raw) {
        return raw.to_owned();
    }
    let Ok(pieces) = brush_parser::word::parse(raw, &ParserOptions::default()) else {
        return HIDDEN.to_owned();
    };
    let mut replacements = Vec::new();
    if !locate(&pieces, raw, &mut replacements) {
        return HIDDEN.to_owned();
    }
    let mut shown = raw.to_owned();
    for (span, replacement) in replacements.into_iter().rev() {
        shown.replace_range(span, &replacement);
    }
    shown
}

fn expands_inside(text: &str) -> bool {
    text.contains("$(") || text.contains('`') || text.contains("${")
}

fn locate(
    pieces: &[WordPieceWithSource],
    raw: &str,
    replacements: &mut Vec<(Range<usize>, String)>,
) -> bool {
    pieces.iter().all(|piece| {
        let span = piece.start_index..piece.end_index;
        match &piece.piece {
            WordPiece::CommandSubstitution(_) | WordPiece::BackquotedCommandSubstitution(_) => {
                replacements.push((span, HIDDEN.to_owned()));
                true
            }
            WordPiece::ParameterExpansion(_) => {
                let text = &raw[span.clone()];
                let Some(inside) = text.strip_prefix("${").and_then(|it| it.strip_suffix('}'))
                else {
                    return true;
                };
                let Some(name) = name_of(inside) else {
                    return false;
                };
                if name != inside {
                    replacements.push((span, format!("${{{name}}}")));
                }
                true
            }
            WordPiece::DoubleQuotedSequence(inner)
            | WordPiece::GettextDoubleQuotedSequence(inner) => locate(inner, raw, replacements),
            WordPiece::SingleQuotedText(_)
            | WordPiece::AnsiCQuotedText(_)
            | WordPiece::EscapeSequence(_) => true,
            WordPiece::ArithmeticExpression(expression) => !expands_inside(&expression.value),
            _ => raw.get(span).is_some_and(|slice| !expands_inside(slice)),
        }
    })
}

fn name_of(inside: &str) -> Option<&str> {
    let start = usize::from(inside.starts_with(['#', '!']));
    let length = inside[start..]
        .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .unwrap_or(inside.len() - start);
    let end = start + length;
    let index = inside[end..]
        .strip_prefix('[')
        .and_then(|rest| rest.find(']'))
        .map_or(0, |close| close + 2);
    let name = &inside[..end + index];
    (length > 0 && !expands_inside(name)).then_some(name)
}
