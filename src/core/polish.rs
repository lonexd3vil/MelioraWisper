//! Polish: turn a raw transcript into text worth pasting.
//!
//! The desktop's Brain does the rewriting (`POST /v1/inference/chat`,
//! `target: brain`). This module only builds the instruction and applies the
//! deterministic parts — dictionary fixes and snippet expansion — so a unit
//! test can assert them without a server.
//!
//! Pipeline: raw final → dictionary → snippet → Brain cleanup → insert.
//! If the Brain is unreachable, the deterministic result is still inserted and
//! the pill says so; losing the sentence is worse than pasting it unpolished.

use unicode_normalization::UnicodeNormalization;

/// What Wispr asks the Brain to do to every dictation.
pub const POLISH_SYSTEM: &str =
    "You clean up dictated text. Remove filler words (um, uh, like, you know), \
false starts and repetitions. Apply the speaker's corrections literally: if they say \
\"actually X\" or restate a phrase, keep only the final version. Add punctuation, \
casing and paragraph breaks. Format numbers, dates and code identifiers plainly. \
Preserve the speaker's words and meaning; do not answer, summarise or continue \
the text. Return only the cleaned text, no quotes, no commentary.";

/// Per-app tone appended to the polish instruction.
pub fn style_line(app: &str, style: &str) -> String {
    let app = app.trim();
    let style = style.trim();
    if style.is_empty() {
        return String::new();
    }
    if app.is_empty() {
        format!("Style for this dictation: {style}.")
    } else {
        format!("Style for {app}: {style}.")
    }
}

/// Build the full `system` field for the polish call.
pub fn polish_system(dictionary_hint: &str, app: &str, style: &str) -> String {
    let mut out = POLISH_SYSTEM.to_string();
    let hint = dictionary_hint.trim();
    if !hint.is_empty() {
        out.push_str(&format!(" Exact spellings the speaker uses: {hint}."));
    }
    let line = style_line(app, style);
    if !line.is_empty() {
        out.push(' ');
        out.push_str(&line);
    }
    out
}

/// Normalize for dictionary matching: lowercase, accent-folded, trimmed.
pub fn normalize_word(word: &str) -> String {
    word.nfkd()
        .filter(|c| !unicode_normalization::char::is_combining_mark(*c))
        .collect::<String>()
        .to_lowercase()
}

/// Apply `dictionary` (each entry: `wrong -> right`, case-insensitive) to the
/// raw transcript. Word-boundary aware over whitespace; punctuation attached
/// to a word keeps its mark.
pub fn apply_dictionary(text: &str, dictionary: &[(String, String)]) -> String {
    if dictionary.is_empty() || text.is_empty() {
        return text.to_string();
    }
    let table: Vec<(String, String)> = dictionary
        .iter()
        .map(|(from, to)| (normalize_word(from), to.clone()))
        .collect();
    text.split_whitespace()
        .map(|token| {
            let (lead, core, trail) = split_affixes(token);
            let key = normalize_word(&core);
            if key.is_empty() {
                return token.to_string();
            }
            if let Some((_, right)) = table.iter().find(|(from, _)| *from == key) {
                let fixed = match_case(&core, right);
                format!("{lead}{fixed}{trail}")
            } else {
                token.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn split_affixes(token: &str) -> (String, String, String) {
    let chars: Vec<char> = token.chars().collect();
    let mut start = 0;
    while start < chars.len() && !chars[start].is_alphanumeric() {
        start += 1;
    }
    let mut end = chars.len();
    while end > start && !chars[end - 1].is_alphanumeric() {
        end -= 1;
    }
    (
        chars[..start].iter().collect(),
        chars[start..end].iter().collect(),
        chars[end..].iter().collect(),
    )
}

fn match_case(source: &str, replacement: &str) -> String {
    if source.chars().all(|c| c.is_uppercase()) && source.chars().any(|c| c.is_alphabetic()) {
        replacement.to_uppercase()
    } else if source.chars().next().is_some_and(|c| c.is_uppercase()) {
        let mut out = replacement.to_string();
        if let Some(first) = out.get_mut(..1) {
            first.make_ascii_uppercase();
        }
        out
    } else {
        replacement.to_string()
    }
}

/// Expand one snippet trigger at the start of the text (`snip` → full text).
/// Returns the expanded text and whether a snippet fired.
pub fn expand_snippet(text: &str, snippets: &[(String, String)]) -> (String, bool) {
    let trimmed = text.trim_start();
    for (trigger, body) in snippets {
        if trimmed == trigger || trimmed.starts_with(&format!("{trigger} ")) {
            let rest = trimmed[trigger.len()..].trim_start();
            let expanded = if rest.is_empty() {
                body.clone()
            } else {
                format!("{body} {rest}")
            };
            return (expanded, true);
        }
    }
    (text.to_string(), false)
}

/// Render the dictionary as one hint line for the polish system prompt.
pub fn dictionary_hint(dictionary: &[(String, String)], max_words: usize) -> String {
    dictionary
        .iter()
        .take(max_words)
        .map(|(_, right)| right.clone())
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dictionary_fixes_a_name_without_touching_punctuation() {
        let dict = vec![("liora".to_string(), "Liora".to_string())];
        assert_eq!(apply_dictionary("hello liora,", &dict), "hello Liora,");
    }

    #[test]
    fn dictionary_matching_ignores_case_and_accents() {
        let dict = vec![("cafe".to_string(), "café".to_string())];
        assert_eq!(apply_dictionary("CAFÉ", &dict), "CAFÉ");
        assert_eq!(normalize_word("Café"), "cafe");
    }

    #[test]
    fn snippet_expands_only_at_the_start() {
        let snippets = vec![("addr".to_string(), "1 Infinite Loop".to_string())];
        let (text, fired) = expand_snippet("addr", &snippets);
        assert!(fired);
        assert_eq!(text, "1 Infinite Loop");
        let (_, fired) = expand_snippet("my addr", &snippets);
        assert!(!fired);
    }

    #[test]
    fn polish_system_carries_dictionary_and_style() {
        let system = polish_system("Liora, Meliora", "Mail", "formal, terse");
        assert!(system.contains("Liora"));
        assert!(system.contains("Mail"));
        assert!(system.contains("Return only the cleaned text"));
    }
}
