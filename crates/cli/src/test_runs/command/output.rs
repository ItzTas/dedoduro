use super::Output;
use super::shell::{Stage, program};

pub(super) fn output(later: &[Stage]) -> Output {
    later.iter().map(passed_on).max().unwrap_or(Output::Whole)
}

fn passed_on(stage: &Stage) -> Output {
    let Stage::Simple {
        words,
        hides_output: false,
    } = stage
    else {
        return Output::Filtered;
    };
    let Some((first, rest)) = words.split_first() else {
        return Output::Filtered;
    };
    let only_options = rest.iter().all(|word| word.text.starts_with('-'));
    let only_counts = rest.iter().all(|word| {
        !word.text.contains('+')
            && (word.text.starts_with('-') || word.text.chars().all(|c| c.is_ascii_digit()))
    });
    match program(first) {
        "tee" => Output::Whole,
        "cat" if only_options => Output::Whole,
        "tail" if only_counts => Output::End,
        _ => Output::Filtered,
    }
}
