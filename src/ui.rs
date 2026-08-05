//! TUI rendering with ratatui.
//!
//! Two rules govern this file:
//!
//! 1. **Never index a `&str` by byte offset.** ClickUp task names contain
//!    non-ASCII characters, so byte-based truncation can panic mid-sequence.
//!    Every width decision goes through [`crate::text`], which counts display
//!    columns.
//! 2. **Never compute a scroll offset by hand.** Both lists render through
//!    `render_stateful_widget`; ratatui derives the offset from the selected
//!    index, and that *is* the scroll-into-view behaviour.

use crate::app::{App, FocusedPane, InputMode, Picker, PickerKind, PickerState};
use crate::models::{GroupSource, TaskGroup, WorkspaceMeta};
use crate::text;
use crate::theme;
use crate::view::Row;
use chrono::Utc;
use ratatui::{
    layout::{Alignment, Constraint, Direction, Layout, Margin, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{
        Block, Borders, Clear, List, ListItem, Paragraph, Scrollbar, ScrollbarOrientation,
        ScrollbarState, Tabs, Wrap,
    },
    Frame,
};

/// Below either dimension the app renders a single advisory line. Key handling
/// is untouched by the guard, so `q` and `Ctrl+C` still work.
const MIN_WIDTH: u16 = 60;
const MIN_HEIGHT: u16 = 16;

/// A row is worthless if the name is squeezed below this many columns, so
/// optional columns are dropped until the name fits.
const MIN_NAME: usize = 16;

const PIN_W: usize = 2;
const PRIO_W: usize = 2;
const STATUS_W: usize = 14;
const TYPE_W: usize = 10;
const CUSTOM_ID_W: usize = 10;

/// Columns one nesting level costs inside the name cell: a two-cell guide
/// (`├─`) plus a separating space.
const INDENT_W: usize = 3;

/// Render the entire UI.
///
/// Takes `&mut App` for two reasons: the lists render through
/// `render_stateful_widget`, and the scroll clamps are written back in the same
/// frame they are measured.
pub fn render(frame: &mut Frame, app: &mut App) {
    app.ensure_view();

    let full = frame.area();
    if full.width < MIN_WIDTH || full.height < MIN_HEIGHT {
        render_too_small(frame, full);
        return;
    }

    // Outer margin for breathing room.
    let outer_area = full.inner(Margin {
        horizontal: 1,
        vertical: 0,
    });

    if app.input_mode == InputMode::Search {
        render_search_mode(frame, app, outer_area);
    } else {
        let main_chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(3), // Tabs
                Constraint::Min(0),    // Task list + preview
                Constraint::Length(3), // Status bar
            ])
            .split(outer_area);

        render_tabs(frame, app, main_chunks[0]);

        let (list_area, preview_area) = split_content(main_chunks[1]);
        render_task_list(frame, app, list_area);
        render_preview_pane(frame, app, preview_area, false);

        render_status_bar(frame, app, main_chunks[2]);
    }

    // Overlays draw last so they sit above the panes.
    if app.show_help || app.input_mode == InputMode::Help {
        render_help_overlay(frame, app);
    }
    if app.input_mode == InputMode::StatusMap {
        render_status_map(frame, app);
    }
    if let Some(picker) = app.picker.as_mut() {
        render_picker(frame, picker);
    }
}

/// The too-small screen: no borders (they would waste two of the columns we do
/// not have) and no vertical centering (so no subtraction can underflow at 1x1).
fn render_too_small(frame: &mut Frame, area: Rect) {
    let lines = vec![
        Line::from(Span::styled(
            "Terminal too small",
            Style::default()
                .fg(theme::ORANGE)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::styled(
            format!(
                "Need {MIN_WIDTH}x{MIN_HEIGHT}, have {}x{}",
                area.width, area.height
            ),
            Style::default().fg(theme::FG),
        )),
        Line::from(Span::styled(
            "Resize, or press q to quit",
            Style::default().fg(theme::MUTED),
        )),
    ];
    frame.render_widget(Paragraph::new(lines).alignment(Alignment::Center), area);
}

/// Split a content area into (list, preview) with a one-column gap.
///
/// The preview gets a floor *and* a ceiling: 45% of a 200-column terminal would
/// hand it 90 columns of mostly whitespace.
fn split_content(area: Rect) -> (Rect, Rect) {
    let preview_w = ((area.width as u32 * 45 / 100) as u16).clamp(24, 60);
    let chunks = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Min(0),
            Constraint::Length(1), // gap
            Constraint::Length(preview_w),
        ])
        .split(area);
    (chunks[0], chunks[2])
}

/// Draw a vertical scrollbar over the block's right border, but only when the
/// content actually overflows — a short list shows no chrome.
fn render_scrollbar(
    frame: &mut Frame,
    area: Rect,
    content_len: usize,
    position: usize,
    viewport: usize,
) {
    if viewport == 0 || content_len <= viewport || area.height < 3 {
        return;
    }
    let mut state = ScrollbarState::new(content_len)
        .position(position.min(content_len.saturating_sub(1)))
        .viewport_content_length(viewport);
    frame.render_stateful_widget(
        Scrollbar::new(ScrollbarOrientation::VerticalRight),
        area.inner(Margin {
            horizontal: 0,
            vertical: 1,
        }),
        &mut state,
    );
}

/// Centre a popup of the given percentage inside `area`.
fn centered_rect(percent_x: u16, percent_y: u16, area: Rect) -> Rect {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(area);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vertical[1])[1]
}

/// Render the modal picker popup.
fn render_picker(frame: &mut Frame, picker: &mut Picker) {
    let area = centered_rect(60, 50, frame.area());
    frame.render_widget(Clear, area);

    let items: Vec<ListItem<'_>> = match &picker.state {
        PickerState::Loading => vec![ListItem::new(Line::from(Span::styled(
            "Loading...",
            Style::default().fg(theme::MUTED),
        )))],
        PickerState::Error(err) => vec![ListItem::new(Line::from(Span::styled(
            err.as_str(),
            Style::default().fg(theme::ORANGE),
        )))],
        PickerState::Ready => picker
            .rows
            .iter()
            .map(|row| {
                let marker = if row.is_current { "* " } else { "  " };
                let label_style = theme::color_from_hex(&row.color)
                    .map(theme::ensure_legible)
                    .map(|c| Style::default().fg(c))
                    .unwrap_or_else(|| Style::default().fg(theme::FG));
                ListItem::new(Line::from(vec![
                    Span::styled(marker, Style::default().fg(theme::GOLD)),
                    Span::styled(row.label.as_str(), label_style),
                ]))
            })
            .collect(),
    };

    let list = List::new(items)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(theme::VIOLET))
                .title(Span::styled(
                    format!(" {} ", picker.title),
                    Style::default()
                        .fg(theme::GOLD)
                        .add_modifier(Modifier::BOLD),
                ))
                .title_bottom(Span::styled(
                    picker_footer(picker.kind),
                    Style::default().fg(theme::MUTED),
                )),
        )
        .highlight_style(
            Style::default()
                .bg(theme::SELECTED_BG)
                .add_modifier(Modifier::BOLD),
        );

    let selected = if picker.rows.is_empty() {
        None
    } else {
        Some(picker.selected.min(picker.rows.len() - 1))
    };
    picker.list_state.select(selected);
    frame.render_stateful_widget(list, area, &mut picker.list_state);
    let offset = picker.list_state.offset();

    render_scrollbar(
        frame,
        area,
        picker.rows.len(),
        offset,
        area.height.saturating_sub(2) as usize,
    );
}

const STATUS_MAP_COUNT_WIDTH: usize = 6;
const STATUS_MAP_KIND_WIDTH: usize = 10;
const STATUS_MAP_GROUP_WIDTH: usize = 10;
const STATUS_MAP_SOURCE_WIDTH: usize = 11;
const STATUS_MAP_FIXED_WIDTH: usize = STATUS_MAP_COUNT_WIDTH
    + STATUS_MAP_KIND_WIDTH
    + STATUS_MAP_GROUP_WIDTH
    + STATUS_MAP_SOURCE_WIDTH;

fn status_map_line(row: &crate::app::StatusMapRow, inner_width: u16) -> Line<'static> {
    let source_color = match row.source {
        GroupSource::UserConfig => theme::GREEN,
        GroupSource::StatusType => theme::BLUE,
        GroupSource::Fallback => theme::ORANGE,
    };
    let status_width = usize::from(inner_width).saturating_sub(STATUS_MAP_FIXED_WIDTH);

    Line::from(vec![
        Span::styled(
            text::fit_to_width(&row.status, status_width),
            Style::default().fg(theme::FG),
        ),
        Span::styled(
            text::fit_to_width(&format!("{:>4}  ", row.count), STATUS_MAP_COUNT_WIDTH),
            Style::default().fg(theme::MUTED),
        ),
        Span::styled(
            text::fit_to_width(&row.kind, STATUS_MAP_KIND_WIDTH),
            Style::default().fg(theme::MUTED),
        ),
        Span::styled(
            text::fit_to_width(row.group.label(), STATUS_MAP_GROUP_WIDTH),
            Style::default().fg(theme::FG),
        ),
        Span::styled(
            text::fit_to_width(row.source.label(), STATUS_MAP_SOURCE_WIDTH),
            Style::default().fg(source_color),
        ),
    ])
}

/// Footer hints for the modal picker. Digits are advertised only where they do
/// something: the priority rows are fixed, a list's statuses are not.
fn picker_footer(kind: PickerKind) -> &'static str {
    match kind {
        PickerKind::Priority => " j/k move  0-4 apply  Enter select  Esc cancel ",
        PickerKind::Group | PickerKind::Status => " j/k move  Enter select  Esc cancel ",
    }
}

/// Search results are navigated with the arrows only: j and k are query text.
fn search_footer() -> [(&'static str, &'static str); 3] {
    [
        ("[↑/↓]", " select "),
        ("[Enter]", " open "),
        ("[Esc]", " cancel"),
    ]
}

fn footer_line(hints: &[(&'static str, &'static str)]) -> Line<'static> {
    Line::from(
        hints
            .iter()
            .flat_map(|(key, what)| {
                [
                    Span::styled(*key, Style::default().fg(theme::BLUE)),
                    Span::styled(*what, Style::default().fg(theme::MUTED)),
                ]
            })
            .collect::<Vec<_>>(),
    )
}

fn status_map_footer() -> &'static str {
    " j/k scroll  Esc, then m to remap selected task  Esc/q/M close "
}

/// Render the read-only status -> group overview (`M`).
fn render_status_map(frame: &mut Frame, app: &mut App) {
    let area = centered_rect(80, 80, frame.area());
    frame.render_widget(Clear, area);

    let rows = app.status_map_rows();
    let lines: Vec<Line<'static>> = if rows.is_empty() {
        vec![Line::from(Span::styled(
            "No statuses yet - press r to refresh.",
            Style::default().fg(theme::MUTED),
        ))]
    } else {
        let inner_width = area.width.saturating_sub(2);
        rows.iter()
            .map(|row| status_map_line(row, inner_width))
            .collect()
    };

    // Measured BEFORE the block is attached: `Paragraph::line_count` adds the
    // block's vertical space when one is present, which would inflate the clamp.
    let inner_width = area.width.saturating_sub(2);
    let inner_h = area.height.saturating_sub(2) as usize;
    app.status_map_viewport_height = area.height.saturating_sub(2);
    let paragraph = Paragraph::new(lines);
    let total = paragraph.line_count(inner_width);
    let max_scroll = u16::try_from(total.saturating_sub(inner_h)).unwrap_or(u16::MAX);
    if app.status_map_scroll > max_scroll {
        app.status_map_scroll = max_scroll;
    }
    let scroll = app.status_map_scroll;

    frame.render_widget(
        paragraph.scroll((scroll, 0)).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(theme::VIOLET))
                .title(Span::styled(
                    " Status mapping ",
                    Style::default()
                        .fg(theme::GOLD)
                        .add_modifier(Modifier::BOLD),
                ))
                .title_bottom(Span::styled(
                    status_map_footer(),
                    Style::default().fg(theme::MUTED),
                )),
        ),
        area,
    );

    render_scrollbar(frame, area, total, scroll as usize, inner_h);
}

fn help_status_color(workspace_meta: &WorkspaceMeta, status: &str) -> ratatui::style::Color {
    workspace_meta.status_color(status)
}

/// Render help overlay with a workspace-generated status legend.
fn render_help_overlay(frame: &mut Frame, app: &mut App) {
    let area = frame.area();

    // No `.min(35)` cap: the content is now longer than 35 rows and the cap
    // silently hid the tail.
    let popup_width = ((area.width as u32 * 70 / 100) as u16).min(80);
    let popup_height = area.height.saturating_sub(2);
    let popup_x = (area.width.saturating_sub(popup_width)) / 2;
    let popup_y = (area.height.saturating_sub(popup_height)) / 2;
    let popup_area = Rect::new(popup_x, popup_y, popup_width, popup_height);

    frame.render_widget(Clear, popup_area);

    fn heading(text: &'static str) -> Line<'static> {
        Line::from(Span::styled(
            text,
            Style::default()
                .fg(theme::GOLD)
                .add_modifier(Modifier::BOLD),
        ))
    }
    fn binding(keys: &'static str, what: &'static str) -> Line<'static> {
        Line::from(vec![
            Span::styled(
                format!("  {:<11}", keys),
                Style::default().fg(theme::VIOLET),
            ),
            Span::styled(what, Style::default().fg(theme::FG)),
        ])
    }

    let mut help_content: Vec<Line<'_>> = vec![
        heading("NAVIGATION"),
        binding("j/k, ↑/↓", "Move selection (or scroll the focused pane)"),
        binding("g / G", "First / last row"),
        binding("Ctrl+d/u", "Half page down / up"),
        binding("h/l, Tab", "Switch tabs / switch pane focus"),
        binding(
            "1-5",
            "Jump to tab (My Action, Waiting, Backlog, Done, Snoozed)",
        ),
        Line::from(""),
        heading("ACTIONS"),
        binding("o, Enter", "Open task in browser"),
        binding("y", "Copy task to clipboard"),
        binding("p", "Toggle pin"),
        binding("s / S", "Snooze / unsnooze task"),
        binding("/", "Global fuzzy search"),
        binding("r", "Refresh from ClickUp"),
        Line::from(""),
        heading("CHANGING TASKS"),
        binding("c", "Change status (statuses come from the task's list)"),
        binding("P", "Change priority (0-4 apply directly)"),
        binding("u", "Undo the last change"),
        Line::from(""),
        heading("GROUPING"),
        binding("m", "Map the selected task's status to a group"),
        binding("M", "Show every status and how it is grouped"),
        Line::from(""),
        heading("GENERAL"),
        binding("?", "Toggle this help"),
        binding("q, Ctrl+C", "Quit"),
        Line::from(""),
        heading("PRIORITY"),
        Line::from(vec![
            Span::styled("  !!  ", Style::default().fg(theme::ORANGE)),
            Span::styled("Urgent", Style::default().fg(theme::FG)),
        ]),
        Line::from(vec![
            Span::styled("  !   ", Style::default().fg(theme::GOLD)),
            Span::styled("High", Style::default().fg(theme::FG)),
        ]),
        Line::from(vec![
            Span::styled("  -   ", Style::default().fg(theme::LAVENDER)),
            Span::styled("Normal", Style::default().fg(theme::FG)),
        ]),
        Line::from(vec![
            Span::styled("  .   ", Style::default().fg(theme::MUTED)),
            Span::styled("Low", Style::default().fg(theme::FG)),
        ]),
        Line::from(""),
        heading("STATUS COLORS"),
    ];

    // Generated from the workspace, never hardcoded: a legend listing six
    // invented statuses while the workspace has thirty is worse than none.
    let mut statuses: Vec<_> = app.workspace_meta.statuses.values().collect();
    statuses.sort_by_cached_key(|status| status.name.to_lowercase());
    if statuses.is_empty() {
        help_content.push(Line::from(Span::styled(
            "  (none loaded yet - press r to refresh)",
            Style::default().fg(theme::MUTED),
        )));
    } else {
        for meta in statuses {
            let color = help_status_color(&app.workspace_meta, &meta.name);
            let kind_style = Style::default().fg(theme::MUTED);
            help_content.push(Line::from(vec![
                Span::styled("  ████  ", Style::default().fg(color)),
                Span::styled(meta.name.as_str(), Style::default().fg(theme::FG)),
                Span::styled("  (", kind_style),
                Span::styled(meta.kind.as_str(), kind_style),
                Span::styled(")", kind_style),
            ]));
        }
    }

    // Measured without the block attached — see `render_status_map`.
    let inner_w = popup_area.width.saturating_sub(2);
    let inner_h = popup_area.height.saturating_sub(2) as usize;
    app.help_viewport_height = popup_area.height.saturating_sub(2);
    let help = Paragraph::new(help_content).wrap(Wrap { trim: false });
    let total = help.line_count(inner_w);
    let max_scroll = u16::try_from(total.saturating_sub(inner_h)).unwrap_or(u16::MAX);
    let scroll = app.help_scroll.min(max_scroll);

    frame.render_widget(
        help.scroll((scroll, 0))
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(theme::BLUE))
                    .title(Span::styled(
                        " Help ",
                        Style::default()
                            .fg(theme::BLUE)
                            .add_modifier(Modifier::BOLD),
                    ))
                    // In the bottom border, so it stays visible at any scroll offset.
                    .title_bottom(Span::styled(
                        " j/k scroll  Esc/q/? close ",
                        Style::default().fg(theme::MUTED),
                    )),
            )
            .style(Style::default().bg(theme::SELECTED_BG)),
        popup_area,
    );
    app.help_scroll = scroll;

    render_scrollbar(frame, popup_area, total, scroll as usize, inner_h);
}

/// Render search mode with split pane (results left, preview right).
fn render_search_mode(frame: &mut Frame, app: &mut App, outer_area: Rect) {
    let main_chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3), // Search input
            Constraint::Min(0),    // Results + preview
            Constraint::Length(3), // Status bar
        ])
        .split(outer_area);

    // ASCII icon: an emoji occupies one or two cells depending on the terminal,
    // which desynchronises everything to its right.
    let search_input = Paragraph::new(Line::from(vec![
        Span::styled("/ ", Style::default().fg(theme::BLUE)),
        Span::styled(app.search_query.as_str(), Style::default().fg(theme::FG)),
        Span::styled("│", Style::default().fg(theme::BLUE)), // cursor
    ]))
    .block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(theme::BLUE))
            .title(Span::styled(
                " Global Search ",
                Style::default()
                    .fg(theme::BLUE)
                    .add_modifier(Modifier::BOLD),
            )),
    );
    frame.render_widget(search_input, main_chunks[0]);

    let (results_area, preview_area) = split_content(main_chunks[1]);
    render_search_results(frame, app, results_area);
    render_preview_pane(frame, app, preview_area, true);

    render_status_bar(frame, app, main_chunks[2]);
}

/// Which optional columns a task row shows, and how much room the name gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RowLayout {
    show_status: bool,
    show_type: bool,
    show_custom_id: bool,
    /// Columns available for indentation *plus* the name. Indentation is
    /// charged to the row's own budget, never reserved from every row.
    name_width: usize,
}

/// Plan the fixed-column layout for a list of rows.
///
/// Drop order when the name would fall below [`MIN_NAME`]: **type ->
/// custom_id -> status**. Status is the grouping signal the whole app exists to
/// show; custom_id is what gets pasted into Slack; type is decorative.
fn plan_row_layout(area_width: u16, rows: &[Row], app: &App) -> RowLayout {
    let inner = area_width.saturating_sub(2) as usize; // inside the block borders

    // A column with no data anywhere is pure waste: a workspace without task
    // types must not lose eleven columns to blanks.
    let mut show_status = false;
    let mut show_type = false;
    let mut show_custom_id = false;
    for row in rows {
        let task = app.row_task(row);
        show_status |= !task.status.is_empty();
        show_type |= app.workspace_meta.type_label(task.custom_item_id).is_some();
        show_custom_id |= task.custom_id.as_deref().is_some_and(|s| !s.is_empty());
        if show_status && show_type && show_custom_id {
            break;
        }
    }

    // pin + priority + one separating space, then each optional column plus its
    // own trailing space.
    let used = |status: bool, kind: bool, cid: bool| {
        PIN_W
            + PRIO_W
            + 1
            + if status { STATUS_W + 1 } else { 0 }
            + if kind { TYPE_W + 1 } else { 0 }
            + if cid { CUSTOM_ID_W + 1 } else { 0 }
    };
    // Optional-column visibility is shared across the list, so the deepest
    // visible row decides whether those columns fit. Rendering still charges
    // each row's own indent to its own name cell rather than reserving the
    // maximum on every row.
    let max_indent = rows
        .iter()
        .map(|row| row.depth.saturating_mul(INDENT_W))
        .max()
        .unwrap_or(0);
    let name_budget = |status: bool, kind: bool, cid: bool| {
        inner
            .saturating_sub(used(status, kind, cid))
            .saturating_sub(max_indent)
    };

    if name_budget(show_status, show_type, show_custom_id) < MIN_NAME {
        show_type = false;
    }
    if name_budget(show_status, show_type, show_custom_id) < MIN_NAME {
        show_custom_id = false;
    }
    if name_budget(show_status, show_type, show_custom_id) < MIN_NAME {
        show_status = false;
    }

    RowLayout {
        show_status,
        show_type,
        show_custom_id,
        name_width: inner.saturating_sub(used(show_status, show_type, show_custom_id)),
    }
}

/// Build one task row. Every cell goes through [`crate::text`]; there is no
/// byte slicing and no `len()`-versus-columns comparison anywhere here.
fn task_row_line(app: &App, row: &Row, layout: &RowLayout) -> Line<'static> {
    let task = app.row_task(row);
    let mut spans: Vec<Span<'static>> = Vec::with_capacity(10);

    // ASCII pin: the emoji version is one or two cells depending on terminal.
    spans.push(Span::styled(
        if row.pinned { "* " } else { "  " },
        Style::default().fg(theme::GOLD),
    ));

    let (priority, priority_style) = match task.priority {
        Some(1) => ("!!", Style::default().fg(theme::ORANGE)),
        Some(2) => ("! ", Style::default().fg(theme::GOLD)),
        Some(3) => ("- ", Style::default().fg(theme::LAVENDER)),
        Some(4) => (". ", Style::default().fg(theme::MUTED)),
        _ => ("  ", Style::default()),
    };
    spans.push(Span::styled(priority, priority_style));
    spans.push(Span::raw(" "));

    if layout.show_status {
        spans.push(Span::styled(
            text::fit_to_width(&task.status, STATUS_W),
            status_style(&app.workspace_meta, &task.status),
        ));
        spans.push(Span::raw(" "));
    }
    if layout.show_type {
        let label = app
            .workspace_meta
            .type_label(task.custom_item_id)
            .unwrap_or("");
        spans.push(Span::styled(
            text::fit_to_width(label, TYPE_W),
            Style::default().fg(theme::PINK),
        ));
        spans.push(Span::raw(" "));
    }
    if layout.show_custom_id {
        spans.push(Span::styled(
            text::fit_to_width(task.custom_id.as_deref().unwrap_or(""), CUSTOM_ID_W),
            Style::default().fg(theme::VIOLET),
        ));
        spans.push(Span::raw(" "));
    }

    // Hierarchy is drawn *inside* the name cell. Indenting the whole row is
    // what pushed every fixed column out of alignment on child rows.
    let levels = row.depth.min(layout.name_width / INDENT_W);
    let indent = levels * INDENT_W;
    if levels > 0 {
        let mut guides = String::with_capacity(indent);
        for depth in 0..levels - 1 {
            let continues = depth < 32 && (row.trunk >> depth) & 1 == 1;
            guides.push_str(if continues { "│  " } else { "   " });
        }
        guides.push_str(if row.last_child { "└─ " } else { "├─ " });
        spans.push(Span::styled(guides, Style::default().fg(theme::MUTED)));
    }

    // A context row is an ancestor pulled in for structure, not work assigned
    // to the user, so it is de-emphasised.
    let name_style = if row.is_context {
        Style::default().fg(theme::MUTED)
    } else {
        Style::default().fg(theme::FG)
    };
    spans.push(Span::styled(
        text::truncate_to_width(&task.name, layout.name_width - indent),
        name_style,
    ));

    Line::from(spans)
}

/// Render the task list. Scrolling is ratatui's, derived from the selection.
fn render_task_list(frame: &mut Frame, app: &mut App, area: Rect) {
    app.task_list_viewport_height = area.height.saturating_sub(2);
    let layout = plan_row_layout(area.width, app.rows(), app);
    let items: Vec<ListItem<'static>> = app
        .rows()
        .iter()
        .map(|row| ListItem::new(task_row_line(app, row, &layout)))
        .collect();

    let count = items.len();
    let selected = if count == 0 {
        None
    } else {
        Some(app.selected_index)
    };

    let title = if count == 0 {
        " No tasks ".to_string()
    } else {
        format!(" {count} tasks ")
    };
    let border_color = if app.focused_pane == FocusedPane::TaskList {
        theme::VIOLET
    } else {
        theme::MUTED
    };

    let list = List::new(items)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(border_color))
                .title(Span::styled(title, Style::default().fg(theme::FG))),
        )
        .highlight_style(
            Style::default()
                .bg(theme::SELECTED_BG)
                .add_modifier(Modifier::BOLD),
        );

    // One-directional sync: `selected_index` is authoritative, `ListState` is a
    // derived cache of it plus the offset ratatui recomputes during render.
    let offset = {
        let state = &mut app.list_state;
        state.select(selected);
        frame.render_stateful_widget(list, area, state);
        state.offset()
    };

    render_scrollbar(
        frame,
        area,
        count,
        offset,
        area.height.saturating_sub(2) as usize,
    );
}

/// Render the global search results list.
fn render_search_results(frame: &mut Frame, app: &mut App, area: Rect) {
    let layout = plan_row_layout(area.width, app.search_rows(), app);
    let items: Vec<ListItem<'static>> = app
        .search_rows()
        .iter()
        .map(|row| ListItem::new(task_row_line(app, row, &layout)))
        .collect();

    let count = items.len();
    let selected = if count == 0 {
        None
    } else {
        Some(app.search_selected_index)
    };

    let title = if count == 0 {
        if app.search_query.is_empty() {
            " Type to search... ".to_string()
        } else {
            " No matches ".to_string()
        }
    } else {
        format!(" {count} results ")
    };

    let list = List::new(items)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(theme::MUTED))
                .title(Span::styled(title, Style::default().fg(theme::FG))),
        )
        .highlight_style(
            Style::default()
                .bg(theme::SELECTED_BG)
                .add_modifier(Modifier::BOLD),
        );

    let offset = {
        let state = &mut app.search_list_state;
        state.select(selected);
        frame.render_stateful_widget(list, area, state);
        state.offset()
    };

    render_scrollbar(
        frame,
        area,
        count,
        offset,
        area.height.saturating_sub(2) as usize,
    );
}

/// Render the preview pane for whichever row is selected.
///
/// `search` picks the search selection rather than the group selection; the two
/// cannot be passed as a borrowed `Row` because `app` is already borrowed
/// mutably for the scroll clamp.
fn render_preview_pane(frame: &mut Frame, app: &mut App, area: Rect, search: bool) {
    app.preview_viewport_height = area.height.saturating_sub(2);
    let content = {
        let row = if search {
            app.selected_search_row()
        } else {
            app.selected_row()
        };
        match row {
            Some(row) => build_preview_content(app, row),
            None => vec![Line::from(Span::styled(
                "No task selected",
                Style::default().fg(theme::MUTED),
            ))],
        }
    };

    let (title, border_color) = if search {
        (" Preview ", theme::MUTED)
    } else if app.focused_pane == FocusedPane::Preview {
        (" Details ", theme::VIOLET)
    } else {
        (" Details ", theme::MUTED)
    };

    // Measured before the block is attached: with a block, `line_count` adds the
    // block's vertical space and the clamp would allow scrolling past the end.
    let inner_w = area.width.saturating_sub(2);
    let inner_h = area.height.saturating_sub(2) as usize;
    let preview = Paragraph::new(content).wrap(Wrap { trim: true });
    let total = preview.line_count(inner_w);
    let max_scroll = u16::try_from(total.saturating_sub(inner_h)).unwrap_or(u16::MAX);
    let scroll = app.preview_scroll.min(max_scroll);

    frame.render_widget(
        preview.scroll((scroll, 0)).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(border_color))
                .title(Span::styled(title, Style::default().fg(theme::VIOLET))),
        ),
        area,
    );
    app.preview_scroll = scroll;

    render_scrollbar(frame, area, total, scroll as usize, inner_h);
}

/// One `Label: value` preview line.
fn field<'a>(
    label: &'static str,
    value: impl Into<std::borrow::Cow<'a, str>>,
    style: Style,
) -> Line<'a> {
    let label_style = Style::default().fg(theme::MUTED);
    Line::from(vec![
        Span::styled(label, label_style),
        Span::styled(": ", label_style),
        Span::styled(value, style),
    ])
}

/// Build the preview body for one row.
fn build_preview_content<'a>(app: &'a App, row: &Row) -> Vec<Line<'a>> {
    let task = app.row_task(row);
    let meta = &app.workspace_meta;
    let now = Utc::now();
    let mut lines: Vec<Line<'a>> = Vec::new();

    // Custom ID if present (e.g. "PROJ-123").
    if let Some(custom_id) = task.custom_id.as_deref().filter(|s| !s.is_empty()) {
        lines.push(Line::from(Span::styled(
            custom_id,
            Style::default()
                .fg(theme::VIOLET)
                .add_modifier(Modifier::BOLD),
        )));
    }

    lines.push(Line::from(Span::styled(
        task.name.as_str(),
        Style::default().fg(theme::FG).add_modifier(Modifier::BOLD),
    )));
    lines.push(Line::from(""));

    if let Some(task_type) = meta.type_label(task.custom_item_id) {
        lines.push(field("Type", task_type, Style::default().fg(theme::PINK)));
    }

    // Status, with the API's own status kind: the kind is what the group
    // fallback is derived from, so seeing it explains the grouping.
    let status_label_style = Style::default().fg(theme::MUTED);
    let mut status_spans = vec![
        Span::styled("Status: ", status_label_style),
        Span::styled(task.status.as_str(), status_style(meta, &task.status)),
    ];
    if !task.status_kind.is_empty() {
        status_spans.push(Span::styled("  (", status_label_style));
        status_spans.push(Span::styled(task.status_kind.as_str(), status_label_style));
        status_spans.push(Span::styled(")", status_label_style));
    }
    lines.push(Line::from(status_spans));

    // Why is this task in this group? The line that teaches the mapping model.
    let group_value = match row.snoozed_until {
        Some(until) => format!(
            "Snoozed until {}",
            text::format_date(until.timestamp_millis())
        ),
        None => format!("{} ({})", task.group().label(), task.group_source().label()),
    };
    lines.push(field(
        "Group",
        group_value,
        Style::default().fg(theme::GREEN),
    ));

    lines.push(field(
        "List",
        task.list_name.as_str(),
        Style::default().fg(theme::FG),
    ));

    if let Some(priority) = task.priority_label() {
        let style = match task.priority {
            Some(1) => Style::default().fg(theme::ORANGE),
            Some(2) => Style::default().fg(theme::GOLD),
            Some(3) => Style::default().fg(theme::LAVENDER),
            _ => Style::default().fg(theme::MUTED),
        };
        lines.push(field("Priority", priority, style));
    }

    if let Some(due) = task.due_date {
        let (label, style) = text::format_due(due, now);
        if !label.is_empty() {
            lines.push(field("Due", label, style));
        }
    }

    if let Some(updated) = task.date_updated {
        let age = text::format_age(updated, now);
        if !age.is_empty() {
            lines.push(field("Updated", age, Style::default().fg(theme::MUTED)));
        }
    }

    if !task.assignee_names.is_empty() {
        lines.push(field(
            "Assignees",
            task.assignee_names.join(", "),
            Style::default().fg(theme::BLUE),
        ));
    }

    // The parent task, resolved by name so the hierarchy is readable.
    if let Some(parent_name) = task.parent_id.as_deref().and_then(|parent_id| {
        app.tasks
            .iter()
            .find(|candidate| candidate.id == parent_id)
            .map(|parent| parent.name.as_str())
    }) {
        lines.push(field(
            "Parent",
            parent_name,
            Style::default().fg(theme::LAVENDER),
        ));
    }

    if !task.tags.is_empty() {
        lines.push(field(
            "Tags",
            task.tags.join(", "),
            Style::default().fg(theme::VIOLET),
        ));
    }

    if row.pinned {
        lines.push(Line::from(Span::styled(
            "Pinned",
            Style::default().fg(theme::GOLD),
        )));
    }

    if let Some(desc) = task.description.as_deref().filter(|d| !d.trim().is_empty()) {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "Description:",
            Style::default()
                .fg(theme::MUTED)
                .add_modifier(Modifier::BOLD),
        )));
        for line in desc.lines() {
            lines.push(Line::from(Span::styled(
                line,
                Style::default().fg(theme::FG),
            )));
        }
    }

    lines
}

/// Render the tab bar. Counts come from the same pass that builds the rows, so
/// a tab count is literally the length of that tab's row vector.
fn render_tabs(frame: &mut Frame, app: &App, area: Rect) {
    let counts = app.counts();
    let titles: Vec<Line> = TaskGroup::all()
        .iter()
        .map(|group| {
            let count = counts[group.index()];
            let style = if *group == app.current_group {
                Style::default()
                    .fg(theme::TAB_ACTIVE)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme::TAB_INACTIVE)
            };
            Line::from(vec![
                Span::styled(group.label(), style),
                Span::styled(format!(" ({count})"), Style::default().fg(theme::MUTED)),
            ])
        })
        .collect();

    let tabs = Tabs::new(titles)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(theme::MUTED))
                .title(Span::styled(
                    " ClickUp Tasks ",
                    Style::default()
                        .fg(theme::BLUE)
                        .add_modifier(Modifier::BOLD),
                )),
        )
        .select(app.current_group.index())
        .style(Style::default().fg(theme::FG))
        .highlight_style(
            Style::default()
                .fg(theme::TAB_ACTIVE)
                .add_modifier(Modifier::BOLD),
        )
        .divider(Span::styled(" | ", Style::default().fg(theme::MUTED)));

    frame.render_widget(tabs, area);
}

/// Style a status using the colour the workspace itself assigns it.
///
/// The old hardcoded table guessed at six status names; this workspace has
/// thirty. `ensure_legible` exists because ClickUp ships `#000000` chips that
/// would be invisible on the spaceduck background. An unknown status renders
/// as normal text, never muted — it must not look de-emphasised.
fn status_style(meta: &WorkspaceMeta, status: &str) -> Style {
    Style::default().fg(meta.status_color(status))
}

/// Render the status bar.
///
/// Precedence: the loading spinner, then a transient status message, then the
/// sticky error banner, then the keybinding hints. A transient message outranks
/// the banner because the banner never clears itself: a write refused while
/// offline would otherwise look like a dead keybinding.
fn render_status_bar(frame: &mut Frame, app: &App, area: Rect) {
    let paragraph = Paragraph::new(status_bar_content(app)).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(theme::MUTED)),
    );

    frame.render_widget(paragraph, area);
}

/// The status bar's one line, split out so its precedence is unit-testable.
fn status_bar_content(app: &App) -> Line<'_> {
    match app.input_mode {
        InputMode::Normal => {
            if app.is_loading {
                let message = app.status_message.as_deref().unwrap_or("Loading...");
                Line::from(vec![
                    Span::styled(
                        format!("{} ", app.spinner()),
                        Style::default().fg(theme::GOLD),
                    ),
                    Span::styled(message, Style::default().fg(theme::LAVENDER)),
                ])
            } else if let Some(msg) = &app.status_message {
                Line::from(vec![Span::styled(
                    msg.as_str(),
                    Style::default().fg(theme::GREEN),
                )])
            } else if let Some(banner) = &app.error_banner {
                Line::from(vec![Span::styled(
                    banner.as_str(),
                    Style::default()
                        .fg(theme::ORANGE)
                        .add_modifier(Modifier::BOLD),
                )])
            } else {
                Line::from(vec![
                    Span::styled("[j/k]", Style::default().fg(theme::BLUE)),
                    Span::styled(" nav ", Style::default().fg(theme::MUTED)),
                    Span::styled("[h/l]", Style::default().fg(theme::BLUE)),
                    Span::styled(" tabs ", Style::default().fg(theme::MUTED)),
                    Span::styled("[p]", Style::default().fg(theme::BLUE)),
                    Span::styled("in ", Style::default().fg(theme::MUTED)),
                    Span::styled("[s]", Style::default().fg(theme::BLUE)),
                    Span::styled("nooze ", Style::default().fg(theme::MUTED)),
                    Span::styled("[o]", Style::default().fg(theme::BLUE)),
                    Span::styled("pen ", Style::default().fg(theme::MUTED)),
                    Span::styled("[y]", Style::default().fg(theme::BLUE)),
                    Span::styled("ank ", Style::default().fg(theme::MUTED)),
                    Span::styled("[/]", Style::default().fg(theme::BLUE)),
                    Span::styled("search ", Style::default().fg(theme::MUTED)),
                    Span::styled("[m]", Style::default().fg(theme::BLUE)),
                    Span::styled("ap ", Style::default().fg(theme::MUTED)),
                    Span::styled("[r]", Style::default().fg(theme::BLUE)),
                    Span::styled("efresh ", Style::default().fg(theme::MUTED)),
                    Span::styled("[?]", Style::default().fg(theme::BLUE)),
                    Span::styled("help ", Style::default().fg(theme::MUTED)),
                    Span::styled("[q]", Style::default().fg(theme::BLUE)),
                    Span::styled("uit", Style::default().fg(theme::MUTED)),
                ])
            }
        }
        InputMode::Search => footer_line(&search_footer()),
        InputMode::Snooze => Line::from(vec![
            Span::styled("Days: ", Style::default().fg(theme::GOLD)),
            Span::styled(app.snooze_input.as_str(), Style::default().fg(theme::FG)),
            Span::styled("  ", Style::default()),
            Span::styled("[Esc]", Style::default().fg(theme::BLUE)),
            Span::styled(" cancel  ", Style::default().fg(theme::MUTED)),
            Span::styled("[Enter]", Style::default().fg(theme::BLUE)),
            Span::styled(" confirm", Style::default().fg(theme::MUTED)),
        ]),
        InputMode::Help => Line::from(vec![
            Span::styled("[Esc/q/?]", Style::default().fg(theme::BLUE)),
            Span::styled(" close help", Style::default().fg(theme::MUTED)),
        ]),
        InputMode::Picker => Line::from(vec![
            Span::styled("[j/k]", Style::default().fg(theme::BLUE)),
            Span::styled(" move  ", Style::default().fg(theme::MUTED)),
            Span::styled("[Enter]", Style::default().fg(theme::BLUE)),
            Span::styled(" select  ", Style::default().fg(theme::MUTED)),
            Span::styled("[Esc]", Style::default().fg(theme::BLUE)),
            Span::styled(" cancel", Style::default().fg(theme::MUTED)),
        ]),
        InputMode::StatusMap => Line::from(vec![
            Span::styled("[j/k]", Style::default().fg(theme::BLUE)),
            Span::styled(" scroll  ", Style::default().fg(theme::MUTED)),
            Span::styled("[Esc/q/M]", Style::default().fg(theme::BLUE)),
            Span::styled(" close", Style::default().fg(theme::MUTED)),
        ]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Color;

    #[test]
    fn help_status_legend_uses_cached_workspace_color() {
        let mut meta = WorkspaceMeta::default();
        meta.observe_status("Active", "#ff0000", "custom");
        meta.status_colors
            .insert("active".to_string(), Color::Rgb(1, 2, 3));

        assert_eq!(help_status_color(&meta, "Active"), Color::Rgb(1, 2, 3));
    }

    #[test]
    fn narrow_status_map_line_keeps_group_and_source_in_bounds() {
        let row = crate::app::StatusMapRow {
            status: "A status name much wider than its column".to_string(),
            count: 123,
            kind: "custom".to_string(),
            group: TaskGroup::Waiting,
            source: GroupSource::Fallback,
        };
        let line = status_map_line(&row, 46);
        let rendered: String = line
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();

        assert!(line.width() <= 46);
        assert!(rendered.contains("Waiting"));
        assert!(rendered.trim_end().ends_with("fallback"));
    }

    #[test]
    fn status_map_footer_does_not_claim_m_works_inside_overlay() {
        assert_eq!(
            status_map_footer(),
            " j/k scroll  Esc, then m to remap selected task  Esc/q/M close "
        );
    }

    #[test]
    fn search_footer_advertises_arrow_navigation_only() {
        let keys: Vec<&str> = search_footer().iter().map(|(key, _)| *key).collect();
        assert_eq!(keys, ["[↑/↓]", "[Enter]", "[Esc]"]);
    }

    #[test]
    fn a_transient_message_outranks_the_sticky_banner() {
        // The banner describes the session and never clears itself, so without
        // this precedence a refused write would look like a dead keybinding.
        let mut app = App::new(&crate::config::Config::default(), true);
        app.error_banner = Some("OFFLINE - token rejected (401).".to_string());

        let rendered = |app: &App| -> String {
            status_bar_content(app)
                .spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect()
        };

        assert!(rendered(&app).contains("OFFLINE - token rejected"));

        app.status_message = Some("Not available offline - ClickUp is unreachable".to_string());
        assert!(rendered(&app).contains("Not available offline"));

        app.clear_status();
        assert!(
            rendered(&app).contains("OFFLINE - token rejected"),
            "the banner returns once the transient message is cleared"
        );
    }

    fn tree_task(id: &str, name: &str, parent: Option<&str>) -> crate::models::Task {
        crate::models::Task {
            id: id.to_string(),
            name: name.to_string(),
            status: "open".to_string(),
            status_color: String::new(),
            status_kind: "custom".to_string(),
            list_name: "L".to_string(),
            list_id: "1".to_string(),
            due_date: None,
            date_updated: None,
            priority: None,
            url: String::new(),
            tags: Vec::new(),
            description: None,
            custom_item_id: None,
            custom_id: Some("T-1".to_string()),
            parent_id: parent.map(str::to_string),
            top_level_parent: None,
            assignee_ids: vec![1],
            assignee_names: Vec::new(),
            resolved: None,
        }
    }

    fn rendered(line: &Line<'_>) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    /// Nesting used to indent the whole row, so a child's status, type and id
    /// landed two columns right of its parent's and the list stopped being
    /// scannable. Hierarchy belongs inside the name cell.
    #[test]
    fn a_child_row_does_not_shift_the_fixed_columns() {
        let mut app = App::new(&crate::config::Config::default(), false);
        app.user_id = Some(1);
        app.set_tasks(vec![
            tree_task("p", "Parent", None),
            tree_task("c", "Child", Some("p")),
        ]);
        app.ensure_view();

        let rows = app.rows().to_vec();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].depth, 1, "the child must actually be nested");

        let layout = plan_row_layout(120, &rows, &app);
        let parent = rendered(&task_row_line(&app, &rows[0], &layout));
        let child = rendered(&task_row_line(&app, &rows[1], &layout));

        // Display column at which each fixed cell's content begins.
        let column_of = |line: &str, needle: &str| {
            let at = line.find(needle).expect("column present");
            text::display_width(&line[..at])
        };
        assert_eq!(column_of(&parent, "open"), column_of(&child, "open"));
        assert_eq!(column_of(&parent, "T-1"), column_of(&child, "T-1"));

        assert!(child.contains("└─ Child"), "child draws a guide: {child:?}");
        assert!(!parent.contains('└'), "a root draws none: {parent:?}");
    }

    /// The indent is charged to the name cell, so it must never push the row
    /// past the pane — at any depth, including deeper than the cell can hold.
    #[test]
    fn indentation_never_overflows_the_pane() {
        let mut app = App::new(&crate::config::Config::default(), false);
        app.user_id = Some(1);
        app.set_tasks(vec![tree_task(
            "p",
            "A name long enough to need cutting",
            None,
        )]);
        app.ensure_view();

        for width in [MIN_WIDTH, 80, 200] {
            for depth in 0..12 {
                let row = Row {
                    task_index: 0,
                    depth,
                    trunk: u32::MAX,
                    last_child: depth % 2 == 0,
                    is_context: false,
                    pinned: false,
                    snoozed_until: None,
                };
                let rows = [row.clone()];
                let layout = plan_row_layout(width, &rows, &app);
                let line = task_row_line(&app, &row, &layout);
                assert!(
                    line.width() <= (width - 2) as usize,
                    "depth {depth} at width {width} overflowed: {}",
                    line.width()
                );
            }
        }
    }
}
