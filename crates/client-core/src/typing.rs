//! Text from an on-screen keyboard, dictation or an emoji picker, for a host that types it
//! (TEXT_INPUT, DESK-11).

use streetlight_proto::control::MAX_TYPED_TEXT;

/// Text in pieces the host takes. Enter is `\n` and Backspace U+0008; other control characters go.
pub(crate) fn pieces(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for c in text.replace("\r\n", "\n").chars() {
        let c = if c == '\r' { '\n' } else { c };
        if c.is_control() && !matches!(c, '\u{8}' | '\t' | '\n') { continue; }
        match out.last_mut() {
            Some(piece) if piece.len() + c.len_utf8() <= MAX_TYPED_TEXT => piece.push(c),
            _ => out.push(c.into()),
        }
    }
    out
}

/// What to type so that `old`, typed just before, becomes `new`: Backspaces, then the rest. A
/// keyboard changes the word it is composing this way, or corrects it.
pub fn retype(old: &str, new: &str) -> String {
    let mut same = old.char_indices().zip(new.chars()).find(|((_, a), b)| a != b)
        .map_or(old.len().min(new.len()), |((at, _), _)| at);
    // A character's own marks and the parts of an emoji are deleted with it.
    while [old, new].iter().any(|text| text[same..].chars().next().is_some_and(joins) || text[..same].ends_with(JOINER)) {
        let Some(last) = old[..same].chars().next_back() else { break };
        same -= last.len_utf8();
    }
    let gone = &old[same..];
    let (mut count, mut joined, mut flag) = (0, false, false);
    for c in gone.chars() {
        let second = flag && is_flag(c);
        if !(joined || joins(c) || second) { count += 1; }
        flag = is_flag(c) && !second;
        joined = c == JOINER;
    }
    "\u{8}".repeat(count) + &new[same..]
}

const JOINER: char = '\u{200d}';

/// Belongs to the emoji before it: a joiner, a variation selector, a skin tone or a keycap
fn joins(c: char) -> bool {
    matches!(c, JOINER | '\u{fe00}'..='\u{fe0f}' | '\u{1f3fb}'..='\u{1f3ff}' | '\u{20e3}')
}

/// Two of these make a flag.
fn is_flag(c: char) -> bool {
    matches!(c, '\u{1f1e6}'..='\u{1f1ff}')
}

#[cfg(test)]
mod tests {
    use super::*;
    use streetlight_proto::control::valid_typed_text;

    #[test]
    fn long_text_goes_in_pieces_the_host_takes() {
        let text = "Grüße, 日本 👍🏽\t".repeat(20);
        let sent = pieces(&text);
        assert!(sent.len() > 1 && sent.iter().all(|piece| valid_typed_text(piece)));
        assert_eq!(sent.concat(), text);
        assert_eq!(pieces("a\r\nb\rc\u{1b}\0d"), ["a\nb\ncd"]);
        assert!(pieces("").is_empty() && pieces("\u{1b}").is_empty());
    }

    #[test]
    fn a_correction_deletes_only_what_changed() {
        for (old, new, typed) in [("", "h", "h"), ("h", "he", "e"), ("teh", "the ", "\u{8}\u{8}he "), ("same", "same", ""),
            ("abc", "", "\u{8}\u{8}\u{8}"), ("하", "한", "\u{8}한"), ("a👍", "a", "\u{8}"), ("a👍🏽", "a👍", "\u{8}👍"),
            ("👨‍👩‍👧", "", "\u{8}"), ("🇩🇪🇫🇷", "🇩🇪", "\u{8}"), ("👨", "👨‍👩", "\u{8}👨‍👩")] {
            assert_eq!(retype(old, new), typed, "{old:?} to {new:?}");
        }
    }
}
