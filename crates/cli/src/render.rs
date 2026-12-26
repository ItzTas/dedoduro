use serde::Deserialize;
use std::fmt::Write as _;

#[derive(Deserialize)]
pub struct Hit {
    id: String,
    kind: String,
    project: Option<String>,
    title: Option<String>,
    status: Option<String>,
    snippet: String,
    working_solution: Option<String>,
}

#[derive(Deserialize)]
pub struct Folder {
    pub path: String,
    count: u64,
}

#[derive(Deserialize)]
pub struct Item {
    id: String,
    kind: String,
    name: Option<String>,
    title: Option<String>,
    status: Option<String>,
}

#[derive(Deserialize)]
pub struct Listing {
    pub folders: Vec<Folder>,
    pub items: Vec<Item>,
}

#[derive(Deserialize)]
pub struct TokenInfo {
    label: String,
    client: Option<String>,
    created_at: String,
    last_used_at: Option<String>,
    revoked_at: Option<String>,
}

pub fn hits(hits: &[Hit]) -> String {
    if hits.is_empty() {
        return "No results.\n".to_owned();
    }
    let mut text = String::new();
    for hit in hits {
        let _ = writeln!(
            text,
            "{}  {}  {}  {}{}",
            hit.id,
            hit.kind,
            hit.project.as_deref().unwrap_or("-"),
            hit.title.as_deref().unwrap_or("(untitled)"),
            suffix(hit.status.as_deref()),
        );
        let _ = writeln!(text, "    {}", one_line(&hit.snippet));
        if let Some(solution) = &hit.working_solution {
            let _ = writeln!(text, "    solved by {solution}");
        }
    }
    text
}

pub fn listing(listing: &Listing, indent: usize) -> String {
    let folders = listing.folders.iter().map(|entry| folder(entry, indent));
    let items = listing.items.iter().map(|entry| item(entry, indent));
    folders.chain(items).collect()
}

pub fn folder(folder: &Folder, indent: usize) -> String {
    format!(
        "{}{}  ({})\n",
        "  ".repeat(indent),
        folder.path,
        folder.count
    )
}

pub fn item(item: &Item, indent: usize) -> String {
    let label = item
        .name
        .as_deref()
        .or(item.title.as_deref())
        .unwrap_or("(untitled)");
    format!(
        "{}{label}  {}  {}{}\n",
        "  ".repeat(indent),
        item.kind,
        item.id,
        suffix(item.status.as_deref()),
    )
}

pub fn tokens(tokens: &[TokenInfo]) -> String {
    let mut text = String::new();
    for token in tokens {
        let state = match &token.revoked_at {
            Some(at) => format!("revoked {at}"),
            None => "active".to_owned(),
        };
        let _ = writeln!(
            text,
            "{}  {}  created {}  last used {}  {state}",
            token.label,
            token.client.as_deref().unwrap_or("-"),
            token.created_at,
            token.last_used_at.as_deref().unwrap_or("never"),
        );
    }
    text
}

fn suffix(status: Option<&str>) -> String {
    status
        .map(|status| format!("  [{status}]"))
        .unwrap_or_default()
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn flatten(text: &str) -> String {
    text.split(|character: char| character.is_control() || character.is_whitespace())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn visible(text: &str) -> String {
    text.chars()
        .map(|character| {
            if !hides(character) {
                return character.to_string();
            }
            character.escape_unicode().to_string()
        })
        .collect()
}

fn hides(character: char) -> bool {
    matches!(character, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        || (character.is_control() && !matches!(character, '\n' | '\t'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flatten_drops_control_characters_and_joins_lines() {
        let text = "Rotate\u{1b}[31m key\u{7}\n- fake\r\n\tline  end";

        assert_eq!(flatten(text), "Rotate [31m key - fake line end");
    }
}
