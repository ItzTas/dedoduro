use brush_parser::ParserOptions;
use brush_parser::word::{WordPiece, WordPieceWithSource};
use std::ops::Range;

const HIDDEN: &str = "$(…)";

pub(super) fn without_substitutions(raw: &str) -> String {
    if !substitutes(raw) {
        return raw.to_owned();
    }
    let Ok(pieces) = brush_parser::word::parse(raw, &ParserOptions::default()) else {
        return HIDDEN.to_owned();
    };
    let mut spans = Vec::new();
    if !locate(&pieces, raw, &mut spans) {
        return HIDDEN.to_owned();
    }
    let mut shown = raw.to_owned();
    for span in spans.into_iter().rev() {
        shown.replace_range(span, HIDDEN);
    }
    shown
}

fn substitutes(text: &str) -> bool {
    text.contains("$(") || text.contains('`')
}

fn locate(pieces: &[WordPieceWithSource], raw: &str, spans: &mut Vec<Range<usize>>) -> bool {
    pieces.iter().all(|piece| {
        let span = piece.start_index..piece.end_index;
        match &piece.piece {
            WordPiece::CommandSubstitution(_) | WordPiece::BackquotedCommandSubstitution(_) => {
                spans.push(span);
                true
            }
            WordPiece::DoubleQuotedSequence(inner)
            | WordPiece::GettextDoubleQuotedSequence(inner) => locate(inner, raw, spans),
            WordPiece::SingleQuotedText(_)
            | WordPiece::AnsiCQuotedText(_)
            | WordPiece::EscapeSequence(_) => true,
            WordPiece::ArithmeticExpression(expression) => !substitutes(&expression.value),
            _ => raw.get(span).is_some_and(|slice| !substitutes(slice)),
        }
    })
}
