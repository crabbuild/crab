pub(super) fn lines(text: &str, start: usize, end: usize) -> (String, usize, bool) {
    const LIMIT: usize = 4096;
    let mut out = String::new();
    let mut last = start - 1;
    for (index, line) in text.lines().enumerate().skip(start - 1) {
        // A full result is complete until there is another line to omit.
        if index >= end || out.len() == LIMIT {
            return (out, last, true);
        }
        if last >= start {
            out.push('\n');
        }
        let available = LIMIT - out.len();
        let take = line.floor_char_boundary(available.min(line.len()));
        out.push_str(&line[..take]);
        last = index + 1;
        if take < line.len() {
            return (out, last, true);
        }
    }
    (out, last, start > 1)
}

#[cfg(test)]
mod tests {
    use super::lines;

    #[test]
    fn an_exact_fit_only_clips_when_more_content_follows() {
        let full = "🦀".repeat(1024);
        assert_eq!(lines(&full, 1, 100), (full.clone(), 1, false));
        assert_eq!(lines(&format!("{full}\nnext"), 1, 100), (full, 1, true));
    }

    #[test]
    fn a_separator_counts_toward_the_byte_limit() {
        let full = format!("{}\nx", "y".repeat(4094));
        assert_eq!(lines(&full, 1, 2), (full.clone(), 2, false));
        assert_eq!(lines(&format!("{full}🦀"), 1, 2), (full, 2, true));
    }

    #[test]
    fn a_selected_line_range_reports_omitted_lines_on_either_side() {
        assert_eq!(lines("a\nb", 1, 1), ("a".into(), 1, true));
        assert_eq!(lines("a\nb", 2, 2), ("b".into(), 2, true));
    }
}
