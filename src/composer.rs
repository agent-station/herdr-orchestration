//! Recognize the rendered Claude Code and Codex input boxes in Herdr's ANSI snapshot.

#[derive(Default)]
struct Row<'a> {
    plain: String,
    strong: String,
    background: Option<&'a str>,
}

impl<'a> Row<'a> {
    fn parse(line: &'a str) -> Self {
        let mut row = Self::default();
        let mut faint = false;
        let mut spans = line.split('\x1b');
        let first = spans.next().unwrap_or_default();
        row.plain.push_str(first);
        row.strong.push_str(first);
        for span in spans {
            let Some((sgr, text)) = span.strip_prefix('[').and_then(|s| s.split_once('m')) else {
                // Unrecognized escape sequences cannot prove that the row is empty.
                row.strong.push('\x1b');
                continue;
            };
            let mut modes = sgr.split(';');
            while let Some(mode) = modes.next() {
                match mode {
                    "" | "0" | "22" => faint = false,
                    "2" => faint = true,
                    "38" | "48" | "58" => {
                        let color = match modes.next() {
                            Some("2") => modes.nth(2),
                            Some("5") => modes.next(),
                            _ => None,
                        };
                        if mode == "48" && color.is_some() {
                            row.background = Some(sgr);
                        }
                    }
                    "40" | "41" | "42" | "43" | "44" | "45" | "46" | "47" | "100" | "101"
                    | "102" | "103" | "104" | "105" | "106" | "107" => {
                        row.background = Some(sgr);
                    }
                    _ => {}
                }
            }
            row.plain.push_str(text);
            if !faint {
                row.strong.push_str(text);
            }
        }
        row
    }
}

pub(super) fn empty(kind: &str, screen: &str) -> bool {
    let rows: Vec<_> = screen.lines().map(Row::parse).collect();
    let is_rule = |row: &Row<'_>| {
        let line = row.plain.trim();
        line.starts_with("──") && line.chars().all(|ch| ch == '─')
    };
    match kind {
        "claude" => {
            // The last divider closes the composer. Wrapped and multiline drafts take extra rows.
            let Some(end) = rows.iter().rposition(is_rule) else {
                return false;
            };
            let Some(start) = end.checked_sub(2) else {
                return false;
            };
            is_rule(&rows[start]) && matches!(rows[start + 1].strong.trim(), "❯" | ">")
        }
        "codex" => {
            let Some(i) = rows
                .iter()
                .rposition(|row| row.plain.trim_start().starts_with('›'))
            else {
                return false;
            };
            let input = &rows[i];
            let blank_edge = |row: &Row<'_>| {
                row.plain.trim().is_empty()
                    && row.background.is_some()
                    && row.background == input.background
            };
            i > 0
                && blank_edge(&rows[i - 1])
                && rows.get(i + 1).is_some_and(blank_edge)
                && rows
                    .get(i + 2)
                    .is_none_or(|row| row.background != input.background)
                && input.strong.trim() == "›"
                && matches!(input.plain.trim(), "›" | "› Ask Codex to do anything")
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::empty;

    #[test]
    fn claude_accepts_empty_and_faint_suggestions() {
        assert!(empty(
            "claude",
            "────\n❯\u{a0}\x1b[2mTry \"fix lint\"\x1b[0m\n────"
        ));
        assert!(empty("claude", "────\n❯\n────\n  status"));
        assert!(!empty("claude", "────\n❯ Try \"fix lint\"\n────"));
        assert!(!empty("claude", "────\n❯\u{a0}문구가 더\n────"));
        assert!(!empty("claude", "────\n❯\n  text on the next row\n────"));
        assert!(!empty("claude", "❯ 1. Yes"));
        assert!(!empty(
            "claude",
            "────\n❯ \x1b[38;2;2;0;0mcolored draft\n────"
        ));
    }

    #[test]
    fn codex_requires_empty_styled_composer() {
        let edge = "\x1b[48;2;65;69;76m \x1b[0m";
        let painted = "\x1b[48;2;65;69;76m";
        let screen = |text: &str| format!("{edge}\n{painted}› {text}\n{edge}");
        assert!(empty(
            "codex",
            &screen("\x1b[2mAsk Codex to do anything\x1b[0m")
        ));
        assert!(empty("codex", &screen("")));
        assert!(!empty("codex", &screen("Ask Codex to do anything")));
        assert!(!empty("codex", &screen("문구가 더")));
        assert!(!empty("codex", &screen("\n continuation")));
        assert!(!empty("codex", "› 1. Trust and continue"));
        assert!(!empty("codex", "›\nAgent Command Center"));
        assert!(!empty("unknown", &screen("")));
    }
}
