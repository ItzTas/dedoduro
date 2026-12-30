use brush_parser::ParserOptions;
use brush_parser::word::{ParameterExpr, WordPiece, WordPieceWithSource};
use std::ops::Range;

const HIDDEN: &str = "$(…)";

pub(super) fn without_substitutions(raw: &str) -> String {
    if !substitutes(raw) && !raw.contains("${") {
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

fn substitutes(text: &str) -> bool {
    text.contains("$(") || text.contains('`')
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
            WordPiece::ParameterExpansion(ParameterExpr::AssignDefaultValues { .. }) => {
                let Some(name) = raw.get(span.clone()).and_then(assigned_name) else {
                    return false;
                };
                replacements.push((span, format!("${{{name}}}")));
                true
            }
            WordPiece::DoubleQuotedSequence(inner)
            | WordPiece::GettextDoubleQuotedSequence(inner) => locate(inner, raw, replacements),
            WordPiece::SingleQuotedText(_)
            | WordPiece::AnsiCQuotedText(_)
            | WordPiece::EscapeSequence(_) => true,
            WordPiece::ArithmeticExpression(expression) => {
                !substitutes(&expression.value) && !assigns_inside(&expression.value)
            }
            _ => raw
                .get(span)
                .is_some_and(|slice| !substitutes(slice) && !assigns_inside(slice)),
        }
    })
}

fn assigned_name(expansion: &str) -> Option<&str> {
    let (name, _) = expansion.strip_prefix("${")?.split_once('=')?;
    Some(name.strip_suffix(':').unwrap_or(name))
}

fn assigns_inside(text: &str) -> bool {
    text.match_indices("${")
        .any(|(at, _)| text[at..].contains('='))
}
