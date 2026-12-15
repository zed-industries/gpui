//! Splitting long messages for logcat, which truncates each entry at about 4 KB.

/// The longest entry written to logcat, in bytes, under its ~4 KB limit with room
/// for the tag and header.
pub(crate) const MAX_ENTRY: usize = 4000;

/// Splits `message` into lines, and lines longer than `max` bytes into pieces of at
/// most `max` bytes cut at character boundaries, so no part is lost to truncation.
pub(crate) fn chunks(message: &str, max: usize) -> impl Iterator<Item = &str> {
    assert!(max >= 4, "a chunk must fit any UTF-8 character");
    message.lines().flat_map(move |mut line| {
        std::iter::from_fn(move || {
            if line.is_empty() {
                return None;
            }
            let mut end = line.len().min(max);
            while !line.is_char_boundary(end) {
                end -= 1;
            }
            let (chunk, rest) = line.split_at(end);
            line = rest;
            Some(chunk)
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_backtrace_is_written_line_by_line() {
        let message = "panic: boom\n   0: gpui::frame\n   1: main";
        let parts: Vec<_> = chunks(message, MAX_ENTRY).collect();
        assert_eq!(parts, ["panic: boom", "   0: gpui::frame", "   1: main"]);
    }

    #[test]
    fn nothing_is_lost_from_a_message_far_over_the_limit() {
        let message: String = (0..2000).map(|i| format!("   {i}: frame\n")).collect();
        assert!(message.len() > 4 * MAX_ENTRY);
        let parts: Vec<_> = chunks(&message, MAX_ENTRY).collect();
        assert!(parts.iter().all(|part| part.len() <= MAX_ENTRY));
        assert_eq!(parts.join("\n") + "\n", message);
    }

    #[test]
    fn a_line_over_the_limit_is_split_without_breaking_characters() {
        let line = "é".repeat(10); // 2 bytes each
        let parts: Vec<_> = chunks(&line, 5).collect();
        assert!(parts.iter().all(|part| part.len() <= 5));
        assert_eq!(parts.concat(), line);
    }

    #[test]
    fn blank_lines_are_skipped() {
        let parts: Vec<_> = chunks("a\n\n\nb", MAX_ENTRY).collect();
        assert_eq!(parts, ["a", "b"]);
    }
}
