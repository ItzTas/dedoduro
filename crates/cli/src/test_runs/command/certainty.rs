use super::Certainty;
use super::runners::Run;
use super::shell::{List, Stage, builtin_words, mentions};

pub(super) fn certainty(lists: &[List], runs: &[Run]) -> Certainty {
    let unprovable = Certainty {
        success: false,
        failure: false,
    };
    let mut stages = lists
        .iter()
        .flat_map(|list| &list.steps)
        .flat_map(|step| &step.stages);
    if stages.any(takes_over_the_exit) {
        return unprovable;
    }
    Certainty {
        success: proves_success(lists, runs),
        failure: proves_failure(lists, runs),
    }
}

fn takes_over_the_exit(stage: &Stage) -> bool {
    let names = ["exit", "exec", "trap", "eval"];
    match stage {
        Stage::Compound { text, .. } => mentions(text, &names),
        Stage::Simple { words, .. } => builtin_words(words)
            .first()
            .is_some_and(|word| names.contains(&word.text.as_str())),
    }
}

fn proves_success(lists: &[List], runs: &[Run]) -> bool {
    let no_or = lists
        .iter()
        .flat_map(|list| &list.steps)
        .all(|step| !step.or);
    no_or
        && runs.first().is_some_and(|run| run.list + 1 == lists.len())
        && runs
            .iter()
            .all(|run| lists[run.list].steps[run.step].stages.len() == 1)
}

fn proves_failure(lists: &[List], runs: &[Run]) -> bool {
    let Some((last, earlier)) = lists.split_last() else {
        return false;
    };
    let is_run =
        |list: usize, step: usize| runs.iter().any(|run| run.list == list && run.step == step);
    let errexit = lists
        .iter()
        .flat_map(|list| &list.steps)
        .flat_map(|step| &step.stages)
        .any(stops_at_the_first_error);
    let from = if errexit { 0 } else { earlier.len() };
    let mut can_end_the_line = lists
        .iter()
        .enumerate()
        .skip(from)
        .flat_map(|(list, entry)| {
            entry
                .steps
                .iter()
                .enumerate()
                .map(move |(step, entry)| (list, step, entry))
        });
    is_run(earlier.len(), last.steps.len() - 1)
        && last.steps.iter().all(|step| !step.or)
        && can_end_the_line.all(|(list, step, entry)| {
            entry.stages.len() == 1 && (is_run(list, step) || is_harmless(&entry.stages[0]))
        })
}

fn stops_at_the_first_error(stage: &Stage) -> bool {
    match stage {
        Stage::Compound { subshell, text } => {
            !subshell && sets_errexit(text.split([' ', '\n', ';']))
        }
        Stage::Simple { words, .. } => {
            sets_errexit(builtin_words(words).iter().map(|word| word.text.as_str()))
        }
    }
}

fn sets_errexit<'a>(mut words: impl Iterator<Item = &'a str>) -> bool {
    words.any(|word| word == "set")
        && words.any(|word| {
            let flags = word.starts_with('-') && !word.starts_with("--");
            (flags && word.contains(['e', 'u'])) || matches!(word, "errexit" | "nounset")
        })
}

fn is_harmless(stage: &Stage) -> bool {
    let Stage::Simple {
        words,
        touches_files: false,
        ..
    } = stage
    else {
        return false;
    };
    let names = ["cd", "export", "set", "true", "echo"];
    words
        .first()
        .is_some_and(|word| names.contains(&word.text.as_str()))
}
