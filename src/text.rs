//! Pure, unit-testable string and time formatting.
//!
//! Kept out of `ui.rs` so the width arithmetic — the source of a real panic —
//! can be tested without a terminal.
//!
//! **Never slice a `&str` by byte index in the render layer.** ClickUp task
//! names contain non-ASCII characters, and `&s[..n]` panics when `n` lands
//! inside a multi-byte sequence. Everything here counts *display columns*.

use chrono::{DateTime, Utc};
use ratatui::style::{Modifier, Style};
use unicode_width::UnicodeWidthChar;

use crate::theme;

/// Replace control characters with a single space. ClickUp permits `\n` and
/// `\t` in task names, and both wreck a fixed-column layout.
fn sanitize(c: char) -> char {
    if c.is_control() {
        ' '
    } else {
        c
    }
}

/// Width of a string in terminal cells.
pub fn display_width(s: &str) -> usize {
    s.chars()
        .map(|c| UnicodeWidthChar::width(sanitize(c)).unwrap_or(0))
        .sum()
}

/// Truncate to at most `max_cols` display columns, appending `…` when the
/// string was cut. The cut is always on a character boundary and never splits
/// a double-width cell.
pub fn truncate_to_width(s: &str, max_cols: usize) -> String {
    if max_cols == 0 {
        return String::new();
    }
    if display_width(s) <= max_cols {
        return s.chars().map(sanitize).collect();
    }

    // Reserve one column for the ellipsis.
    let budget = max_cols - 1;
    let mut out = String::new();
    let mut used = 0usize;
    for c in s.chars().map(sanitize) {
        let w = UnicodeWidthChar::width(c).unwrap_or(0);
        if used + w > budget {
            break;
        }
        out.push(c);
        used += w;
    }
    out.push('…');
    out
}

/// Truncate, then right-pad with spaces to exactly `cols` display columns.
#[allow(dead_code)] // Phase 3 column layout consumes this.
pub fn fit_to_width(s: &str, cols: usize) -> String {
    let mut out = truncate_to_width(s, cols);
    let width = display_width(&out);
    for _ in width..cols {
        out.push(' ');
    }
    out
}

/// Format a due date relative to `now`, with emphasis when it is overdue.
///
/// `now` is a parameter so this is testable without mocking the clock.
#[allow(dead_code)] // Phase 3 preview consumes this.
pub fn format_due(ts_ms: i64, now: DateTime<Utc>) -> (String, Style) {
    let Some(due) = DateTime::from_timestamp_millis(ts_ms) else {
        return (String::new(), Style::default().fg(theme::MUTED));
    };
    let delta = due.signed_duration_since(now);
    let days = delta.num_days();

    if delta.num_seconds() < 0 {
        let overdue = -days;
        let label = match overdue {
            0 => "overdue today".to_string(),
            1 => "1 day overdue".to_string(),
            n => format!("{n} days overdue"),
        };
        (
            label,
            Style::default()
                .fg(theme::ORANGE)
                .add_modifier(Modifier::BOLD),
        )
    } else {
        let label = match days {
            0 => "due today".to_string(),
            1 => "due tomorrow".to_string(),
            n if n <= 7 => format!("due in {n} days"),
            _ => format!("due {}", due.format("%Y-%m-%d")),
        };
        let style = if days <= 1 {
            Style::default().fg(theme::GOLD)
        } else {
            Style::default().fg(theme::MUTED)
        };
        (label, style)
    }
}

/// How long ago a timestamp was, in coarse human units.
#[allow(dead_code)] // Phase 3 preview consumes this.
pub fn format_age(ts_ms: i64, now: DateTime<Utc>) -> String {
    let Some(then) = DateTime::from_timestamp_millis(ts_ms) else {
        return String::new();
    };
    let delta = now.signed_duration_since(then);
    let minutes = delta.num_minutes();
    if minutes < 1 {
        return "just now".to_string();
    }
    if minutes < 60 {
        return format!("{minutes}m ago");
    }
    let hours = delta.num_hours();
    if hours < 24 {
        return format!("{hours}h ago");
    }
    let days = delta.num_days();
    if days < 30 {
        return format!("{days}d ago");
    }
    format!("{}", then.format("%Y-%m-%d"))
}

/// Absolute date, for display where a relative age would be ambiguous.
#[allow(dead_code)] // Phase 3 preview consumes this.
pub fn format_date(ts_ms: i64) -> String {
    DateTime::from_timestamp_millis(ts_ms)
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_plain_ascii() {
        assert_eq!(truncate_to_width("hello world", 8), "hello w…");
        assert_eq!(display_width(&truncate_to_width("hello world", 8)), 8);
    }

    #[test]
    fn truncate_never_splits_a_multibyte_char() {
        // "café-au-lait" — the cut lands next to the multi-byte 'é'.
        for budget in 1..=14 {
            let out = truncate_to_width("café-au-lait", budget);
            assert!(
                display_width(&out) <= budget,
                "budget {budget} produced {out:?} of width {}",
                display_width(&out)
            );
        }
    }

    #[test]
    fn truncate_handles_double_width_chars() {
        // Each CJK glyph is 2 columns, so an odd budget must not half-write one.
        let s = "日本語テスト";
        for budget in 1..=12 {
            let out = truncate_to_width(s, budget);
            assert!(
                display_width(&out) <= budget,
                "budget {budget} produced {out:?} of width {}",
                display_width(&out)
            );
        }
    }

    #[test]
    fn truncate_zero_budget_is_empty_not_a_panic() {
        assert_eq!(truncate_to_width("anything", 0), "");
    }

    #[test]
    fn control_characters_become_spaces() {
        let out = truncate_to_width("a\nb\tc", 10);
        assert_eq!(out, "a b c");
        assert_eq!(display_width(&out), 5);
    }

    #[test]
    fn fit_pads_to_exact_width() {
        assert_eq!(display_width(&fit_to_width("ab", 6)), 6);
        assert_eq!(display_width(&fit_to_width("日本語テスト", 6)), 6);
    }

    #[test]
    fn due_dates_report_overdue_and_upcoming() {
        let now = DateTime::from_timestamp_millis(1_700_000_000_000).unwrap();
        let day = 86_400_000i64;
        assert_eq!(
            format_due(1_700_000_000_000 - 2 * day, now).0,
            "2 days overdue"
        );
        assert_eq!(format_due(1_700_000_000_000 + day, now).0, "due tomorrow");
        assert!(format_due(1_700_000_000_000 + 40 * day, now)
            .0
            .starts_with("due 20"));
    }
}
