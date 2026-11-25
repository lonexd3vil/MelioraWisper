//! Insertion: get the polished words into the focused app.
//!
//! The Wispr-Flow-shaped answer is the clipboard dance: save what the user
//! had, copy the dictation, send Cmd/Ctrl+V. The dictation stays on the
//! clipboard afterwards so it can be pasted again anywhere, and the
//! displaced text is kept in the visible clipboard history — nothing is
//! silently lost, nothing is silently restored over the dictation.
//!
//! Nothing here reads the screen, injects into another process, or types
//! without a committed final transcript plus an explicit user gesture. The
//! actual keystroke lives in `host::send_paste`; this module only decides the
//! text and the order.

/// What the inserter will do, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InsertPlan {
    /// Clipboard dance with the exact text to copy.
    Paste(String),
    /// Nothing to insert (empty text, or the user cancelled).
    Skip,
}

/// The text a turn inserts.
///
/// `format_transcripts` is the Settings answer: with it off, the raw words go
/// in as spoken and only a cleaned copy is shaped for insertion when it is on.
/// The toggle is read per turn, so a change in Settings reaches the next
/// dictation without a relaunch, and the core never quietly reformats behind
/// the person's back.
pub fn insertion_text(format_transcripts: bool, raw: &str, cleaned: &str) -> String {
    if format_transcripts {
        cleaned.trim().to_string()
    } else {
        raw.trim().to_string()
    }
}

/// Combine the finished chunk transcripts of one turn into its final text.
///
/// Chunks are cut on fixed boundaries while the mic is open, so a long take
/// arrives as several answers and has to be stitched before it is polished.
/// Empty chunks (silence, an engine that answered nothing) drop out; the rest
/// join with a single space so two word-boundaries never fuse.
pub fn combine_chunks(chunks: &[String]) -> String {
    let mut out = String::new();
    for chunk in chunks {
        let trimmed = chunk.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(trimmed);
    }
    out.trim().to_string()
}

/// Decide the text: snippet expansion wins over the polished text only when
/// the raw dictation started with the trigger; otherwise the polished text.
pub fn plan_insert(raw: &str, polished: &str, snippets: &[(String, String)]) -> InsertPlan {
    let polished = polished.trim();
    if polished.is_empty() && raw.trim().is_empty() {
        return InsertPlan::Skip;
    }
    let (expanded, fired) = crate::core::polish::expand_snippet(
        if polished.is_empty() { raw } else { polished },
        snippets,
    );
    let text = if fired {
        expanded
    } else {
        polished.to_string()
    };
    if text.trim().is_empty() {
        InsertPlan::Skip
    } else {
        InsertPlan::Paste(text)
    }
}

/// The sentence the pill shows when insertion cannot run.
pub fn refusal_message(code: &str) -> String {
    match code {
        "sign_in_required" => "Sign in to Meliora Desktop to dictate.".to_string(),
        "entitlement_required" => {
            "Dictation is a paid extension. Upgrade Meliora Desktop to use Wisper.".to_string()
        }
        "build_not_entitled" => {
            "This Wisper build is not entitled. Reinstall Wisper from its release.".to_string()
        }
        "cloud_audio_not_enabled" => {
            "Wisper can only use on-device speech. Meliora Desktop is set to a cloud speech engine; choose a local model in Meliora Desktop settings, then try again.".to_string()
        }
        "lease_invalid"
        | "lease_revoked"
        | "machine_not_bound"
        | "entitlement_unverified"
        | "lease_unconfigured" => {
            format!(
                "Meliora Desktop refused dictation ({code}). Open Meliora Desktop and try again."
            )
        }
        _ => "Meliora Desktop could not take dictation right now. Try again.".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_text_is_a_skip_not_a_paste() {
        assert_eq!(plan_insert("", "  ", &[]), InsertPlan::Skip);
    }

    #[test]
    fn polished_text_becomes_the_paste() {
        assert_eq!(
            plan_insert("hello um world", "Hello, world.", &[]),
            InsertPlan::Paste("Hello, world.".to_string())
        );
    }

    #[test]
    fn the_toggle_off_keeps_the_words_as_spoken() {
        assert_eq!(
            insertion_text(false, "  hello um world ", "Hello, world."),
            "hello um world"
        );
    }

    #[test]
    fn the_toggle_on_shapes_the_cleaned_text() {
        assert_eq!(
            insertion_text(true, "hello um world", "Hello, world."),
            "Hello, world."
        );
    }

    #[test]
    fn gate_codes_become_sentences() {
        assert!(refusal_message("entitlement_required").contains("paid"));
        assert!(refusal_message("sign_in_required").contains("Sign in"));
        assert!(refusal_message("cloud_audio_not_enabled").contains("local model"));
    }

    #[test]
    fn chunk_answers_stitch_without_fusing_words() {
        assert_eq!(combine_chunks(&[]), "");
        assert_eq!(combine_chunks(&["  ".to_string()]), "");
        assert_eq!(
            combine_chunks(&["hello".to_string(), "world".to_string()]),
            "hello world"
        );
        // Empty chunks drop out; the rest keep their order.
        assert_eq!(
            combine_chunks(&["first".to_string(), "  ".to_string(), "second".to_string(),]),
            "first second"
        );
    }
}
