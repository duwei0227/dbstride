use crate::app::{
    App, CellEditor, Click, Confirmation, ConnectionStatus, Detail, Field, Focus, Form,
    MIN_QUERY_RESULTS_HEIGHT, Modal, QueryResult, ReceiptState, ScrollAxis, ScrollTrack,
    SidebarItem, View,
};
use dbstride::{
    config::{Driver, Profile, seed_address},
    db::{EditConflict, EditTarget, Object, Row, Structure},
    query,
};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    symbols::border,
    text::{Line, Span},
    widgets::{Block, Borders, Cell, Clear, Padding, Paragraph, Row as TableRow, Table, Wrap},
};
use unicode_width::UnicodeWidthStr;

const ACCENT: Color = Color::LightCyan;
const DIM: Color = Color::Gray;
const INPUT_BACKGROUND: Color = Color::Indexed(236);
const RESULT_HEADER: Style = Style::new()
    .fg(ACCENT)
    .bg(Color::Indexed(238))
    .add_modifier(Modifier::BOLD);
const RESULT_STRIPE: Style = Style::new().fg(Color::White).bg(Color::Indexed(235));
const RESULT_GRID_LINE: Style = Style::new().fg(Color::Indexed(244)).bg(Color::Reset);
// These marks occupy one cell even in terminals that treat box-drawing glyphs as wide.
const ASCII_BORDER: border::Set = border::Set {
    top_left: "+",
    top_right: "+",
    bottom_left: "+",
    bottom_right: "+",
    vertical_left: "|",
    vertical_right: "|",
    horizontal_top: "-",
    horizontal_bottom: "-",
};
const SELECTION_BACKGROUND: Color = Color::Indexed(18);
const SELECTED: Style = Style::new()
    .fg(Color::White)
    .bg(SELECTION_BACKGROUND)
    .add_modifier(Modifier::BOLD);
const BUTTON: Style = Style::new().fg(Color::White).bg(Color::Indexed(238));
const DISABLED_BUTTON: Style = Style::new().fg(DIM).bg(INPUT_BACKGROUND);
const ONLINE_STATUS: Style = Style::new().fg(Color::Indexed(232)).bg(Color::Indexed(255));
const AMBER: Color = Color::Indexed(214);
const PENDING_CELL: Style = Style::new().fg(AMBER).add_modifier(Modifier::BOLD);
const SELECTED_PENDING_CELL: Style = PENDING_CELL.fg(Color::Black).bg(AMBER);
type Hits = Vec<(Rect, Click)>;

pub fn draw(frame: &mut Frame, app: &mut App) {
    let area = frame.area();
    let mut hits = Vec::new();
    app.query_area = Rect::default();
    if area.width < 32 || area.height < 12 {
        frame.render_widget(
            Paragraph::new("请扩大终端窗口 | 退出 F10").wrap(Wrap { trim: true }),
            area,
        );
        app.hits.clear();
        return;
    }
    let [top, main, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(8),
        Constraint::Length(2),
    ])
    .areas(area);
    frame.render_widget(
        Line::styled(
            " dbstride",
            Style::new().fg(ACCENT).add_modifier(Modifier::BOLD),
        ),
        Rect { width: 9, ..top },
    );
    let top = button_right(frame, top, "侧栏", true, false, Click::Collapse, &mut hits);
    if let Some(view) = app.view() {
        let status = view.connection_status();
        if status != ConnectionStatus::Connected {
            let label = if status == ConnectionStatus::Disconnected {
                "连接"
            } else {
                "重连"
            };
            button_right(
                frame,
                right_of(top, 9),
                label,
                !app.busy(),
                false,
                Click::Connect,
                &mut hits,
            );
        }
    }
    let show_sidebar = app.sidebar && area.width >= 66;
    if show_sidebar {
        let [rail, query] = Layout::horizontal([
            Constraint::Length((area.width / 4).clamp(24, 30)),
            Constraint::Min(1),
        ])
        .areas(main);
        sidebar(frame, app, rail, &mut hits);
        draw_query(frame, app, query, &mut hits);
    } else if app.sidebar && app.focus == Focus::Sidebar {
        sidebar(frame, app, main, &mut hits);
    } else {
        draw_query(frame, app, main, &mut hits);
    }

    let [actions, message] =
        Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).areas(footer);
    let left = button_right(frame, actions, "退出", true, false, Click::Quit, &mut hits);
    button(frame, left, "快捷键", true, false, Click::Help, &mut hits);
    if !app.notice.is_empty() {
        frame.render_widget(
            Line::styled(
                query::cell_preview(&app.notice, usize::from(message.width)),
                Style::default().fg(Color::Yellow),
            ),
            message,
        );
    }

    if let Some(mut modal) = app.modal.take() {
        hits.clear();
        render_modal(frame, app, &mut modal, &mut hits);
        app.modal = Some(modal);
    }
    app.hits = hits;
}

fn panel(label: &str, focused: bool) -> Block<'_> {
    Block::default()
        .title(label)
        .borders(Borders::ALL)
        .border_set(ASCII_BORDER)
        .border_style(Style::default().fg(if focused { ACCENT } else { DIM }))
}

fn sidebar(frame: &mut Frame, app: &mut App, area: Rect, hits: &mut Hits) {
    let border = panel("连接与对象", app.focus == Focus::Sidebar);
    let inside = border.inner(area);
    frame.render_widget(border, area);
    let items = app.sidebar_items();
    if items.is_empty() {
        button(
            frame,
            line_area(inside, 0),
            "新建连接",
            true,
            false,
            Click::New,
            hits,
        );
        return;
    }
    let [list, actions] =
        Layout::vertical([Constraint::Min(1), Constraint::Length(3)]).areas(inside);
    let selected = app
        .selected
        .as_ref()
        .and_then(|selected| items.iter().position(|item| item.matches(selected)))
        .unwrap_or(0);
    let height = usize::from(list.height);
    app.sidebar_top = app
        .sidebar_top
        .min(selected)
        .max(selected.saturating_sub(height.saturating_sub(1)));
    let last_schema = items.iter().rev().find_map(|item| match item {
        SidebarItem::Schema(name) => Some(name),
        _ => None,
    });
    for (index, item) in items.iter().enumerate().skip(app.sidebar_top).take(height) {
        let row = line_area(list, (index - app.sidebar_top) as u16);
        let width = usize::from(row.width);
        let (line, active) = match item {
            SidebarItem::Profile(name) => {
                let address = app.profile_named(name).map_or("", |profile| {
                    profile
                        .seeds
                        .first()
                        .and_then(|node| seed_address(node).ok())
                        .map_or_else(|| profile.host(), |(host, _)| host)
                });
                let status = app.connection_status(name);
                let status_style = match status {
                    ConnectionStatus::Connected => ONLINE_STATUS,
                    ConnectionStatus::Disconnected => Style::new().fg(DIM),
                    _ => Style::new().fg(AMBER),
                }
                .add_modifier(Modifier::BOLD);
                let status_text = status.label();
                let name_width = width.saturating_sub(status_text.width() + 4);
                let name_label = query::cell_preview(name, name_width);
                let host_width = name_width.saturating_sub(name_label.width() + 3);
                let name_label = if !address.is_empty() && address.width() <= host_width {
                    format!(
                        "{name_label} ({})",
                        query::cell_preview(address, host_width)
                    )
                } else {
                    name_label
                };
                let gap = name_width.saturating_sub(name_label.width()) + 2;
                (
                    Line::from(vec![
                        Span::raw(format!(" {name_label}{}", " ".repeat(gap))),
                        Span::styled(status_text, status_style),
                    ]),
                    app.active.as_ref() == Some(name),
                )
            }
            SidebarItem::Schema(name) => {
                let expanded = app.view().is_some_and(|view| view.expanded.contains(name));
                let branch = if last_schema == Some(name) {
                    "`-"
                } else {
                    "+-"
                };
                let arrow = if expanded { "-" } else { "+" };
                (
                    Line::raw(query::cell_preview(
                        &format!("  {branch} {arrow} {name}"),
                        width,
                    )),
                    false,
                )
            }
            SidebarItem::Object(object) => {
                let active = app
                    .view()
                    .and_then(|view| view.preview.as_ref())
                    .is_some_and(|preview| preview.object == *object);
                let guide = if last_schema == Some(&object.schema) {
                    " "
                } else {
                    "|"
                };
                let branch = if matches!(items.get(index + 1), Some(SidebarItem::Object(next)) if next.schema == object.schema)
                {
                    "+-"
                } else {
                    "`-"
                };
                (
                    Line::raw(query::cell_preview(
                        &format!("  {guide}  {branch} {}", object.name),
                        width,
                    )),
                    active,
                )
            }
        };
        let style = if app.focus == Focus::Sidebar && index == selected {
            SELECTED
        } else if active {
            Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        frame.render_widget(line.style(style), row);
        hits.push((row, Click::Sidebar(item.clone())));
    }
    button(
        frame,
        line_area(actions, 0),
        "新建连接",
        true,
        false,
        Click::New,
        hits,
    );
    button(
        frame,
        line_area(actions, 1),
        "连接管理",
        app.active.is_some(),
        false,
        Click::Manage,
        hits,
    );
    let driver = app.profile().map(|profile| profile.driver);
    let connected = app.view().is_some_and(|view| view.browser_connected);
    match driver {
        Some(Driver::Mysql) => {
            button(
                frame,
                line_area(actions, 2),
                "刷新对象",
                connected,
                false,
                Click::Refresh,
                hits,
            );
        }
        Some(Driver::Redis) => {
            button(
                frame,
                line_area(actions, 2),
                "浏览键",
                connected,
                false,
                Click::Filter,
                hits,
            );
        }
        None => {}
    }
}

fn execution_database(profile: &Profile, view: &View) -> String {
    let database = view.database.as_deref().unwrap_or(&profile.database);
    match profile.driver {
        Driver::Redis if profile.cluster() || database.is_empty() => "DB 0".into(),
        Driver::Redis => format!("DB {database}"),
        Driver::Mysql if database.is_empty() => "未设默认库".into(),
        Driver::Mysql => format!("库 {database}"),
    }
}

fn editor_endpoint(app: &App, width: usize) -> String {
    let (Some(profile), Some(view)) = (app.profile(), app.view()) else {
        return "未选择连接".into();
    };
    let database = execution_database(profile, view);
    let mode = if view.transaction {
        " | 事务中"
    } else if !view.connected {
        " | 执行已断开"
    } else if profile.read_only {
        " | 只读"
    } else {
        ""
    };
    let available = width.saturating_sub(mode.width() + 3);
    let database_width = if database.width() + profile.name.width() <= available {
        database.width()
    } else {
        database.width().min(available.div_ceil(2))
    };
    let name_width = available.saturating_sub(database_width);
    let database = query::cell_preview(&database, database_width);
    let name = query::cell_preview(&profile.name, name_width);
    format!("{database} | {name}{mode}")
}

struct ToolbarButton<'a> {
    label: &'a str,
    action: Click,
    enabled: bool,
    primary: bool,
}

impl<'a> ToolbarButton<'a> {
    fn new(label: &'a str, action: Click, enabled: bool) -> Self {
        Self {
            label,
            action,
            enabled,
            primary: false,
        }
    }

    fn primary(mut self) -> Self {
        self.primary = true;
        self
    }
}

fn toolbar_layout(width: u16, buttons: Vec<ToolbarButton<'_>>) -> Vec<(Rect, ToolbarButton<'_>)> {
    let mut x = 0;
    let mut y = 0;
    buttons
        .into_iter()
        .filter_map(|button| {
            let length = button_width(button.label, button.action.shortcut());
            if length > width {
                return None;
            }
            if x + length > width {
                x = 0;
                y += 1;
            }
            let rect = Rect::new(x, y, length, 1);
            x += length + 1;
            Some((rect, button))
        })
        .collect()
}

fn toolbar_height(buttons: &[(Rect, ToolbarButton<'_>)]) -> u16 {
    buttons.last().map_or(0, |(rect, _)| rect.bottom())
}

fn draw_toolbar(
    frame: &mut Frame,
    area: Rect,
    layout: Vec<(Rect, ToolbarButton<'_>)>,
    hits: &mut Hits,
) {
    for (rect, item) in layout
        .into_iter()
        .take_while(|(rect, _)| rect.y < area.height)
    {
        button(
            frame,
            Rect::new(area.x + rect.x, area.y + rect.y, rect.width, rect.height),
            item.label,
            item.enabled,
            item.primary,
            item.action,
            hits,
        );
    }
}

fn draw_query(frame: &mut Frame, app: &mut App, area: Rect, hits: &mut Hits) {
    app.query_area = area;
    let [editor, results] = Layout::vertical([
        Constraint::Length(app.query_editor_height()),
        Constraint::Min(MIN_QUERY_RESULTS_HEIGHT),
    ])
    .areas(area);
    let focus = app.focus;
    let connected = app.view().is_some_and(|view| view.connected);
    let busy = app.busy();
    let driver = app.profile().map(|profile| profile.driver);
    let title = if driver == Some(Driver::Redis) {
        "Redis 命令"
    } else {
        "SQL 编辑器"
    };
    let border = panel(title, false);
    let inside = border.inner(editor);
    let mysql = driver == Some(Driver::Mysql);
    let compact = inside.height <= 4;
    let has_selection = app
        .view()
        .is_some_and(|view| view.editor_selection().is_some());
    let run_label = match (driver, has_selection) {
        (_, true) => "执行选区",
        (Some(Driver::Mysql), false) => "执行脚本",
        (Some(Driver::Redis), false) => "执行当前行",
        (None, false) => "执行",
    };
    let run = ToolbarButton::new(run_label, Click::Run, connected && !busy).primary();
    let stop = ToolbarButton::new(
        if mysql {
            "取消执行"
        } else {
            "停止等待"
        },
        Click::Stop,
        app.cancellable(),
    );
    let current = ToolbarButton::new(
        if compact {
            "当前"
        } else {
            "执行当前语句"
        },
        Click::RunStatement,
        connected && !busy,
    );
    let execution = match (mysql, compact, busy) {
        (_, true, true) => vec![stop],
        (true, true, false) => vec![run, current],
        (false, true, false) => vec![run],
        (true, false, _) if inside.width >= 54 => vec![run, current, stop],
        (true, false, _) => vec![run, stop, current],
        (false, false, _) => vec![run, stop],
    };
    let execution = toolbar_layout(inside.width, execution);
    let execution_rows = toolbar_height(&execution);

    let timeout = app
        .view()
        .map_or(query::DEFAULT_TIMEOUT, |view| view.timeout);
    let timeout = if inside.width < 38 {
        format!("{timeout}s")
    } else {
        format!("超时 {timeout}s")
    };
    let limit = app.view().map_or(query::LIMITS[0], |view| view.limit);
    let limit = if inside.width < 42 {
        format!("限 {limit} 行")
    } else {
        format!("上限 {limit} 行")
    };
    let mut settings = Vec::new();
    if mysql {
        let checked = app.view().is_some_and(|view| view.autocommit);
        let label = match (inside.width < 35, checked) {
            (true, true) => "[x] 自动",
            (true, false) => "[ ] 自动",
            (false, true) => "[x] 自动提交",
            (false, false) => "[ ] 自动提交",
        };
        settings.push(ToolbarButton::new(
            label,
            Click::Autocommit,
            app.transaction_available(),
        ));
        settings.push(ToolbarButton::new(
            "清空",
            Click::ClearEditor,
            app.view().is_some_and(|view| !view.editor.is_empty()),
        ));
    }
    settings.push(ToolbarButton::new(
        &timeout,
        Click::Timeout,
        !busy && app.active.is_some(),
    ));
    if mysql {
        settings.push(ToolbarButton::new(&limit, Click::Limit, !busy));
    }
    settings.push(ToolbarButton::new(
        "补全",
        Click::Complete,
        app.active.is_some(),
    ));
    let settings = toolbar_layout(inside.width, settings);

    let show_context = inside.height >= execution_rows + 4;
    let context_rows = u16::from(show_context);
    let available = inside.height.saturating_sub(execution_rows + context_rows);
    let settings_rows = toolbar_height(&settings).min(available.saturating_sub(2).max(1));
    let [context, actions, input, controls] = Layout::vertical([
        Constraint::Length(context_rows),
        Constraint::Length(execution_rows),
        Constraint::Min(1),
        Constraint::Length(settings_rows),
    ])
    .areas(inside);
    let context_width = usize::from(editor.width.saturating_sub(4));
    let endpoint = editor_endpoint(app, context_width);
    let title = if show_context {
        title.to_owned()
    } else if title.width() + endpoint.width() + 3 <= context_width {
        format!("{title} | {endpoint}")
    } else {
        endpoint.clone()
    };
    frame.render_widget(panel(&title, false), editor);
    if show_context {
        frame.render_widget(
            Line::styled(endpoint, Style::new().fg(Color::White)),
            right_of(context, 1),
        );
    }
    draw_toolbar(frame, actions, execution, hits);
    draw_toolbar(frame, controls, settings, hits);
    let divider = line_area(editor, editor.height - 1);
    let grip = Rect::new(divider.x + (divider.width - 3) / 2, divider.y, 3, 1);
    frame.render_widget(
        Line::styled("[=]", Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)),
        grip,
    );
    hits.push((divider, Click::QueryDivider));

    let input_style = Style::default().fg(Color::White).bg(INPUT_BACKGROUND);
    let input_box = Block::default()
        .borders(if input.height >= 3 {
            Borders::ALL
        } else {
            Borders::LEFT | Borders::RIGHT
        })
        .border_set(ASCII_BORDER)
        .border_style(Style::default().fg(if focus == Focus::Editor { ACCENT } else { DIM }))
        .style(input_style)
        .padding(Padding::horizontal(1));
    let text_area = input_box.inner(input);
    frame.render_widget(input_box, input);
    if let Some(view) = app.view_mut() {
        view.editor.set_style(input_style);
        view.editor.set_placeholder_style(Style::default().fg(DIM));
        view.editor
            .set_placeholder_text(if driver == Some(Driver::Redis) {
                "输入 Redis 命令..."
            } else {
                "输入 SQL..."
            });
        view.editor.set_cursor_style(if focus == Focus::Editor {
            Style::default().add_modifier(Modifier::REVERSED)
        } else {
            Style::default()
        });
        frame.render_widget(&view.editor, text_area);
        hits.push((input, Click::Editor));
    } else {
        frame.render_widget(
            Line::styled("请先选择连接", Style::default().fg(DIM)),
            text_area,
        );
    }
    let default_status = if app.active.is_some() {
        "请先选择连接"
    } else {
        "请先新建连接"
    };
    if let Some(view) = app.view_mut() {
        draw_results(frame, view, results, focus == Focus::Results, !busy, hits);
    } else {
        let border = panel("查询结果", focus == Focus::Results);
        let area = border.inner(results);
        frame.render_widget(border, results);
        frame.render_widget(Line::styled(default_status, Style::default().fg(DIM)), area);
    }
    if let Some(completion) = &app.completion {
        let box_height =
            (completion.values.len().max(1) as u16 + 2).min(area.height.saturating_sub(1));
        let x =
            text_area.x + (completion.position.1 as u16).min(text_area.width.saturating_sub(18));
        let y = (text_area.y + completion.position.0 as u16 + 1)
            .min(area.bottom().saturating_sub(box_height));
        let popup = Rect::new(x, y, 40.min(area.right().saturating_sub(x)), box_height);
        frame.render_widget(Clear, popup);
        let border = panel("补全", true);
        let inner = border.inner(popup);
        frame.render_widget(border, popup);
        if completion.values.is_empty() {
            frame.render_widget(
                Line::raw(if busy {
                    "正在查找..."
                } else {
                    "没有匹配的候选"
                }),
                inner,
            );
        }
        for (index, name) in completion
            .values
            .iter()
            .take(usize::from(inner.height))
            .enumerate()
        {
            let line = line_area(inner, index as u16);
            let style = if index == completion.selected {
                SELECTED
            } else {
                Style::default()
            };
            frame.render_widget(
                Line::styled(query::cell_preview(name, usize::from(line.width)), style),
                line,
            );
            hits.push((line, Click::Suggestion(index)));
        }
    }
}

fn result_summary(view: &View, width: u16) -> String {
    let result = view.shown_result();
    if result.running || result.error.is_some() {
        return String::new();
    }
    let elapsed = result
        .elapsed_ms
        .map_or_else(String::new, |ms| format!(" | {ms} ms"));
    if result.grid.columns.is_empty() {
        return result
            .elapsed_ms
            .map_or_else(String::new, |ms| format!("{ms} ms"));
    }
    let rows = result.grid.rows.len();
    let total = view
        .shown_total_rows()
        .map_or_else(|| "总数未知".into(), |total| format!("共 {total} 行"));
    let limit = if let Some(limit) = result.reached_default_limit {
        format!(" | 达到默认上限 {limit} 行")
    } else if result.truncated {
        " | 结果已截断".into()
    } else {
        String::new()
    };
    let full = format!("本页 {rows} 行 | {total}{elapsed}{limit}");
    let width = usize::from(width);
    if full.width() <= width {
        full
    } else if limit.is_empty() {
        query::cell_preview(&format!("{rows} 行 | {total}{elapsed}"), width)
    } else {
        query::cell_preview(&format!("{rows} 行{limit}{elapsed}"), width)
    }
}

fn draw_results(
    frame: &mut Frame,
    view: &mut View,
    area: Rect,
    focused: bool,
    ready: bool,
    hits: &mut Hits,
) {
    let result = view.shown_result();
    let summary = result_summary(view, area.width.saturating_sub(4));
    let border = panel(&summary, focused);
    let inside = border.inner(area);
    frame.render_widget(border, area);
    let edit_status = !result.edits.drafts.is_empty()
        || !result.edits.applied.is_empty()
        || !result.edits.status.is_empty()
        || (result.edits.target.is_some() && !result.grid.rows.is_empty());
    let reading_results = result.running
        && (result.counting || (!view.script.tabs.is_empty() && !result.grid.rows.is_empty()))
        && inside.height >= 4 + u16::from(edit_status);
    let has_footer = result.error.is_none()
        && result.receipt.is_none()
        && inside.height >= 4 + u16::from(edit_status)
        && (reading_results || (!result.running && !result.grid.columns.is_empty()));
    let result_ready = if view.script.tabs.is_empty() {
        ready
    } else {
        !result.running
    };
    let footer_gap = u16::from(has_footer && edit_status && inside.height >= 10);
    let [heading, body, _, footer, cell_status] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(u16::from(!edit_status || inside.height >= 3)),
        Constraint::Length(footer_gap),
        Constraint::Length(u16::from(has_footer)),
        Constraint::Length(u16::from(edit_status)),
    ])
    .areas(inside);
    if view.script.tabs.is_empty() {
        let title = view
            .preview
            .as_ref()
            .map_or_else(|| "查询结果".into(), |preview| preview.object.label());
        let action_width = if view.preview.is_some() {
            button_width("表结构", Click::Structure.shortcut())
        } else {
            0
        };
        let title_width = heading
            .width
            .saturating_sub(action_width)
            .min((title.width() + 1) as u16);
        frame.render_widget(
            Line::styled(
                query::cell_preview(&title, usize::from(title_width)),
                Style::default().add_modifier(Modifier::BOLD),
            ),
            Rect {
                width: title_width,
                ..heading
            },
        );
        if view.preview.is_some() {
            button(
                frame,
                right_of(heading, title_width),
                "表结构",
                view.browser_connected && ready,
                false,
                Click::Structure,
                hits,
            );
        }
    } else {
        draw_result_tabs(frame, view, heading, hits);
    }

    if has_footer {
        let mut page_status = right_of(footer, 1);
        let page = view.preview.as_ref();
        let cached = result.pages.as_ref().map(|pages| pages.page_count());
        let numbered = result
            .sql_pagination
            .as_ref()
            .map(|pagination| pagination.page_count())
            .or(cached);
        let can_page = result.sql_pagination.is_none() || (ready && view.connected);
        if numbered.is_some_and(|total| total > 1)
            || page.is_some_and(|preview| preview.pages.len() > 1)
        {
            page_status = button(
                frame,
                page_status,
                "上一页",
                numbered.map_or(ready && view.browser_connected, |_| {
                    can_page && result.page_index > 0
                }),
                false,
                Click::Previous,
                hits,
            );
        }
        if numbered.is_some_and(|total| total > 1)
            || page.is_some_and(|preview| preview.has_next)
            || view.more_keys
        {
            page_status = button(
                frame,
                page_status,
                "下一页",
                numbered.map_or(ready && view.browser_connected, |total| {
                    can_page && result.page_index + 1 < total
                }),
                false,
                Click::Next,
                hits,
            );
        }
        let mut label = if result.counting {
            "正在计算总页数...".into()
        } else if reading_results {
            "仍在读取后续结果...".into()
        } else {
            let (current, total) = if let Some(preview) = page {
                (preview.pages.len(), preview.total_pages)
            } else if result.key_scan {
                let current = result.page_index + 1;
                let total =
                    (!view.more_keys).then_some(if current == 1 && result.grid.rows.is_empty() {
                        0
                    } else {
                        current
                    });
                (current, total)
            } else {
                (
                    result.page_index + 1,
                    numbered.or_else(|| {
                        (!result.truncated).then_some(usize::from(!result.grid.rows.is_empty()))
                    }),
                )
            };
            let current = if total == Some(0) { 0 } else { current };
            let total = total.map_or_else(|| "?".into(), |total| total.to_string());
            let label = format!("第 {current} / {total} 页");
            if label.width() <= usize::from(page_status.width) {
                label
            } else {
                format!("{current}/{total}")
            }
        };
        if result.truncated && result.reached_default_limit.is_none() {
            if !label.is_empty() {
                label.push_str(" | ");
            }
            label.push_str("结果已截断");
        }
        frame.render_widget(
            Line::raw(query::cell_preview(&label, usize::from(page_status.width))),
            page_status,
        );
    }

    let transaction_ready = ready && view.connected;
    let edit_ready = transaction_ready && !view.applied_edits();
    let result = view.shown_result_mut();
    result.cursor.cell_width = 0;
    let pending = result
        .receipt
        .as_ref()
        .is_some_and(|receipt| receipt.state == ReceiptState::Pending);
    if let Some(error) = &result.error {
        let (error_area, partial) = if !result.grid.rows.is_empty() && body.height >= 3 {
            let [error, grid] = Layout::vertical([
                Constraint::Length((body.height - 2).min(3)),
                Constraint::Min(2),
            ])
            .areas(body);
            (error, grid)
        } else {
            (body, Rect::default())
        };
        let [content, actions] = Layout::vertical([
            Constraint::Min(1),
            Constraint::Length(u16::from(error_area.height > 1)),
        ])
        .areas(error_area);
        let mut text = vec![Line::styled(
            query::safe_text(&error.summary, false),
            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
        )];
        if let Some(hint) = error.hint {
            text.push(Line::styled(hint, Style::default().fg(DIM)));
        }
        frame.render_widget(Paragraph::new(text).wrap(Wrap { trim: false }), content);
        let remaining = button(
            frame,
            actions,
            "错误详情",
            true,
            false,
            Click::ErrorDetails,
            hits,
        );
        if pending {
            draw_transaction_actions(frame, remaining, transaction_ready, hits);
        }
        draw_grid(frame, result, partial, focused, hits);
    } else if let Some(receipt) = &result.receipt {
        let summary = match receipt.state {
            ReceiptState::Complete => "执行成功",
            ReceiptState::Pending => "写入成功 | 待提交",
            ReceiptState::Committed => "写入成功 | 已提交",
            ReceiptState::RolledBack => "写入已回滚",
            ReceiptState::Unknown => "事务结果未知",
        };
        frame.render_widget(
            Line::styled(summary, Style::default().fg(ACCENT)),
            line_area(body, 0),
        );
        if !matches!(
            receipt.state,
            ReceiptState::RolledBack | ReceiptState::Unknown
        ) {
            frame.render_widget(
                Line::styled(
                    format!("影响 {} 行", receipt.affected),
                    Style::default().fg(DIM),
                ),
                line_area(body, 1),
            );
        }
        if pending {
            draw_transaction_actions(frame, line_area(body, 2), transaction_ready, hits);
        }
    } else if result.grid.columns.is_empty() {
        frame.render_widget(
            Paragraph::new(query::safe_text(&result.status, false)).wrap(Wrap { trim: false }),
            body,
        );
    } else if result.grid.rows.is_empty() {
        let [header, empty] = Layout::vertical([
            Constraint::Length(body.height.saturating_sub(1).clamp(1, 4)),
            Constraint::Min(0),
        ])
        .areas(body);
        draw_grid(frame, result, header, focused, hits);
        let message = if result_ready {
            "没有匹配的数据"
        } else {
            "正在读取结果..."
        };
        frame.render_widget(Line::styled(message, Style::default().fg(DIM)), empty);
    } else if result_ready
        && result.edits.target.is_none()
        && result.grid.columns.len() == 1
        && result.grid.rows.len() == 1
        && result.pages.is_none()
        && !result.truncated
    {
        draw_scalar(frame, result, body, focused, hits);
    } else {
        draw_grid(frame, result, body, focused, hits);
    }
    if edit_status {
        draw_edit_status(
            frame,
            result,
            Rect {
                width: cell_status.width.saturating_sub(1),
                ..cell_status
            },
            transaction_ready && result_ready,
            edit_ready && result_ready,
            ready && result_ready,
            hits,
        );
    }
}

fn draw_result_tabs(frame: &mut Frame, view: &View, mut area: Rect, hits: &mut Hits) {
    let tabs = &view.script.tabs;
    let selected = view.script.selected;
    let tab_width = tabs.len().to_string().len() + 14;
    let width = usize::from(area.width);
    let slots = if tabs.len() <= width / tab_width {
        tabs.len()
    } else {
        (width.saturating_sub(8) / tab_width).max(1)
    };
    let start = selected / slots * slots;
    let end = (start + slots).min(tabs.len());
    if tabs.len() > slots {
        area = button_right(
            frame,
            area,
            ">",
            end < tabs.len(),
            false,
            Click::ResultTab(end),
            hits,
        );
        area = button(
            frame,
            area,
            "<",
            start > 0,
            false,
            Click::ResultTab(start.saturating_sub(1)),
            hits,
        );
    }
    for (index, tab) in tabs.iter().enumerate().take(end).skip(start) {
        let failed = tab.result.error.is_some();
        let label = format!(
            " {} {}{} ",
            index + 1,
            query::cell_preview(&tab.command, 8),
            if failed { " !" } else { "" }
        );
        let style = if index == selected {
            SELECTED
        } else {
            Style::new()
                .fg(if failed { Color::Red } else { DIM })
                .bg(INPUT_BACKGROUND)
        };
        let width = area.width.min(label.width() as u16);
        let rect = Rect { width, ..area };
        frame.render_widget(Line::styled(label, style), rect);
        hits.push((rect, Click::ResultTab(index)));
        area = right_of(area, width + 1);
    }
}

fn draw_transaction_actions(frame: &mut Frame, area: Rect, ready: bool, hits: &mut Hits) {
    let remaining = button(frame, area, "提交", ready, false, Click::Commit, hits);
    button(
        frame,
        remaining,
        "回滚",
        ready,
        false,
        Click::Rollback,
        hits,
    );
}

fn draw_edit_status(
    frame: &mut Frame,
    result: &QueryResult,
    area: Rect,
    online: bool,
    can_edit: bool,
    local: bool,
    hits: &mut Hits,
) {
    let mut status = area;
    if let Some(editor) = &result.edits.inline {
        status = button_right(
            frame,
            status,
            ("存入", "Enter"),
            true,
            true,
            Click::SaveCell,
            hits,
        );
        if editor.nullable {
            status = button_right(
                frame,
                status,
                "NULL",
                true,
                editor.null,
                Click::EditNull,
                hits,
            );
        }
        let label = if editor.error.is_empty() {
            "取消 Esc"
        } else {
            &editor.error
        };
        frame.render_widget(
            Line::styled(
                query::cell_preview(label, usize::from(status.width)),
                Style::default().fg(AMBER),
            ),
            status,
        );
        return;
    }
    let drafts = result.edits.drafts.len();
    let applied = result.edits.applied.len();
    if applied > 0 {
        status = button_right(frame, status, "回滚", online, false, Click::Rollback, hits);
        status = button_right(frame, status, "提交", online, true, Click::Commit, hits);
    } else if drafts > 0 {
        let save_available = can_edit && result.edits.can_save();
        status = button_right(
            frame,
            status,
            "放弃",
            local,
            false,
            Click::DiscardEdits,
            hits,
        );
        if save_available {
            status = button_right(frame, status, "保存", true, true, Click::SaveEdits, hits);
        }
        if local && (!save_available || status.width >= 30) {
            status = button_right(
                frame,
                status,
                "查看改动",
                true,
                !save_available,
                Click::ReviewEdits,
                hits,
            );
        }
    } else if result.cursor.cell_width > 0
        && result.grid.rows.get(result.cursor.row).is_some_and(|row| {
            result
                .edits
                .editable_column(row, result.cursor.col)
                .is_some()
        })
    {
        status = button_right(
            frame,
            status,
            "编辑",
            can_edit,
            false,
            Click::EditCell,
            hits,
        );
    }

    let label = if applied > 0 && result.edits.status.width() > usize::from(status.width) {
        format!("{applied} 待提交")
    } else if !result.edits.status.is_empty() {
        query::safe_text(&result.edits.status, false)
    } else if drafts > 0 {
        let label = format!("{drafts} 待保存");
        if label.width() <= usize::from(status.width) {
            label
        } else {
            "待保存".into()
        }
    } else if applied > 0 {
        format!("{applied} 待提交")
    } else {
        String::new()
    };
    frame.render_widget(
        Line::styled(
            query::cell_preview(&label, usize::from(status.width)),
            PENDING_CELL,
        ),
        status,
    );
}

struct ResultTableLayout {
    inner: Rect,
    header_height: u16,
    row_spacing: u16,
}

impl ResultTableLayout {
    fn new(area: Rect, has_rows: bool) -> Self {
        let bordered = area.width >= 5 && area.height >= if has_rows { 5 } else { 3 };
        let row_spacing = u16::from(bordered);
        let inner = area.inner(ratatui::layout::Margin::new(row_spacing, row_spacing));
        let header_height = inner
            .height
            .saturating_sub(u16::from(has_rows) * (1 + row_spacing))
            .clamp(1, 2);
        Self {
            inner,
            header_height,
            row_spacing,
        }
    }

    fn visible_rows(&self) -> usize {
        usize::from(self.inner.height.saturating_sub(self.header_height) / (1 + self.row_spacing))
    }

    fn row_y(&self, index: u16) -> u16 {
        self.inner.y + self.header_height + self.row_spacing + index * (1 + self.row_spacing)
    }

    fn render(
        &self,
        frame: &mut Frame,
        widths: &[u16],
        header: TableRow<'_>,
        rows: Vec<TableRow<'_>>,
    ) {
        let inner = Rect {
            width: widths.iter().sum::<u16>() + widths.len().saturating_sub(1) as u16,
            height: self
                .inner
                .height
                .min(self.header_height + rows.len() as u16 * (1 + self.row_spacing)),
            ..self.inner
        };
        frame.render_widget(
            Table::new(
                rows.into_iter().map(|row| row.top_margin(self.row_spacing)),
                widths.iter().copied().map(Constraint::Length),
            )
            .header(header.height(self.header_height).style(RESULT_HEADER))
            .column_spacing(1),
            inner,
        );
        if self.row_spacing > 0 {
            draw_result_grid_lines(frame, inner, widths, self.header_height);
        }
    }
}

fn draw_result_grid_lines(frame: &mut Frame, inner: Rect, widths: &[u16], header_height: u16) {
    let left = inner.x - 1;
    let runs: Vec<_> = widths
        .iter()
        .map(|&width| ASCII_BORDER.horizontal_top.repeat(usize::from(width)))
        .collect();
    let divider = format!("+{}+", runs.join("+"));
    let edges: Vec<_> = std::iter::once(left)
        .chain(widths.iter().scan(inner.x, |x, width| {
            let edge = *x + width;
            *x = edge + 1;
            Some(edge)
        }))
        .collect();
    let buffer = frame.buffer_mut();
    buffer.set_string(left, inner.y - 1, &divider, RESULT_GRID_LINE);
    let first_divider = inner.y + header_height;
    for y in inner.y..inner.bottom() {
        if y >= first_divider && (y - first_divider) % 2 == 0 {
            buffer.set_string(left, y, &divider, RESULT_GRID_LINE);
        } else {
            for &x in &edges {
                buffer.set_string(x, y, ASCII_BORDER.vertical_left, RESULT_GRID_LINE);
            }
        }
    }
    buffer.set_string(left, inner.bottom(), &divider, RESULT_GRID_LINE);
}

fn draw_scalar(
    frame: &mut Frame,
    result: &mut QueryResult,
    area: Rect,
    focused: bool,
    hits: &mut Hits,
) {
    if area.is_empty() || area.width < 3 {
        return;
    }
    let table = ResultTableLayout::new(area, true);
    let grid = &result.grid;
    let value = grid.rows[0]
        .first()
        .and_then(Option::as_deref)
        .unwrap_or("NULL");
    let field_width = (query::cell_preview(&grid.columns[0], 24)
        .width()
        .clamp(10, 24) as u16)
        .min((table.inner.width - 1) / 2);
    let value_width = (query::cell_preview(value, 26).width().clamp(8, 26) as u16)
        .min(table.inner.width - field_width - 1);
    let value_style = if focused {
        SELECTED
    } else {
        Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)
    };
    let row = TableRow::new([
        Cell::from(query::cell_preview(
            &grid.columns[0],
            usize::from(field_width),
        )),
        Cell::from(query::cell_preview(value, usize::from(value_width))).style(value_style),
    ]);
    table.render(
        frame,
        &[field_width, value_width],
        TableRow::new(["字段", "值"]),
        vec![row],
    );
    if table.visible_rows() > 0 {
        result.cursor.cell_width = usize::from(value_width);
        hits.push((
            Rect::new(
                table.inner.x + field_width + 1,
                table.row_y(0),
                value_width,
                1,
            ),
            Click::Detail(0, 0),
        ));
    }
}

fn draw_grid(
    frame: &mut Frame,
    result: &mut QueryResult,
    area: Rect,
    focused: bool,
    hits: &mut Hits,
) {
    let grid = &result.grid;
    let cursor = &mut result.cursor;
    let edits = &mut result.edits;
    if grid.columns.is_empty() || area.is_empty() {
        return;
    }
    let widths = grid
        .columns
        .iter()
        .enumerate()
        .map(|(col, heading)| {
            let width = grid
                .rows
                .iter()
                .take(20)
                .filter_map(|row| row.get(col)?.as_ref())
                .map(|value| query::cell_preview(value, 26).width())
                .max()
                .unwrap_or(0);
            query::cell_preview(heading, 26)
                .width()
                .max(width)
                .clamp(4, 26) as u16
        })
        .collect::<Vec<_>>();
    let has_rows = !grid.rows.is_empty();
    let horizontal_height = |area: Rect, max_left| {
        u16::from(max_left > 0 && has_rows && area.width >= 4 && area.height >= 6)
    };
    let initial = ResultTableLayout::new(area, has_rows);
    let horizontal = horizontal_height(area, last_column_offset(&widths, initial.inner.width));
    let initial_rows = ResultTableLayout::new(
        Rect {
            height: area.height - horizontal,
            ..area
        },
        has_rows,
    )
    .visible_rows();
    let show_vertical = area.width >= 6 && initial_rows > 0 && grid.rows.len() > initial_rows;
    let [area, vertical] = Layout::horizontal([
        Constraint::Min(1),
        Constraint::Length(u16::from(show_vertical)),
    ])
    .areas(area);
    let viewport_width = ResultTableLayout::new(area, has_rows).inner.width;
    let max_left = last_column_offset(&widths, viewport_width);
    let scrollbar_height = horizontal_height(area, max_left);
    let [area, scrollbar] =
        Layout::vertical([Constraint::Min(1), Constraint::Length(scrollbar_height)]).areas(area);
    let table = ResultTableLayout::new(area, has_rows);
    cursor.row = cursor.row.min(grid.rows.len().saturating_sub(1));
    cursor.col = cursor.col.min(grid.columns.len() - 1);
    cursor.height = table.visible_rows().max(1);
    let max_top = grid.rows.len().saturating_sub(cursor.height);
    cursor.top = cursor.top.min(max_top);
    cursor.left = cursor.left.min(cursor.col).min(max_left);
    let count = loop {
        let count = column_layout(&widths[cursor.left..], table.inner.width).len();
        if cursor.left + count > cursor.col || cursor.left >= cursor.col {
            break count;
        }
        cursor.left += 1;
    };
    cursor.columns = count.max(1);
    cursor.ensure_visible();
    let layout = column_layout(&widths[cursor.left..], table.inner.width);
    let header = grid
        .columns
        .iter()
        .skip(cursor.left)
        .zip(&layout)
        .map(|(name, width)| Cell::from(query::cell_preview(name, usize::from(*width))));
    let mut inline_area = Rect::default();
    let rows = grid
        .rows
        .iter()
        .enumerate()
        .skip(cursor.top)
        .take(table.visible_rows())
        .map(|(row, values)| {
            let mut x = table.inner.x;
            let y = table.row_y((row - cursor.top) as u16);
            let cells = layout
                .iter()
                .enumerate()
                .map(|(index, width)| {
                    let column = cursor.left + index;
                    let (value, pending) = edits.value(values, column);
                    let selected = cursor.row == row && cursor.col == column;
                    let value_width = width.saturating_sub(u16::from(pending));
                    let style = if pending {
                        if selected && focused {
                            SELECTED_PENDING_CELL
                        } else {
                            PENDING_CELL
                        }
                    } else if selected && focused {
                        SELECTED
                    } else if value.is_none() {
                        Style::default().fg(DIM).add_modifier(Modifier::ITALIC)
                    } else {
                        Style::default()
                    };
                    hits.push((Rect::new(x, y, *width, 1), Click::Detail(row, column)));
                    if selected {
                        cursor.cell_width = usize::from(value_width);
                    }
                    if edits
                        .inline
                        .as_ref()
                        .is_some_and(|editor| editor.row == row && editor.col == column)
                    {
                        inline_area = Rect::new(x + u16::from(pending), y, value_width, 1);
                    }
                    x += width + 1;
                    let value =
                        query::cell_preview(value.unwrap_or("NULL"), usize::from(value_width));
                    if pending {
                        Cell::from(format!("*{value}")).style(style)
                    } else {
                        Cell::from(value).style(style)
                    }
                })
                .collect::<Vec<_>>();
            let style = if row % 2 == 1 {
                RESULT_STRIPE
            } else {
                Style::default()
            };
            TableRow::new(cells).style(style)
        })
        .collect::<Vec<_>>();
    table.render(frame, &layout, TableRow::new(header), rows);
    if let Some(editor) = &mut edits.inline
        && !inline_area.is_empty()
    {
        draw_cell_input(frame, editor, inline_area);
    }
    if !scrollbar.is_empty() {
        let content_width = widths
            .iter()
            .map(|&width| usize::from(width) + 1)
            .sum::<usize>()
            - 1;
        draw_horizontal_scrollbar(
            frame,
            Rect {
                width: scrollbar.width - u16::from(show_vertical),
                ..scrollbar
            },
            cursor.left,
            max_left,
            (viewport_width, content_width),
            hits,
        );
    }
    if show_vertical {
        let vertical = Rect {
            height: area.height,
            ..vertical
        };
        draw_vertical_scrollbar(frame, vertical, cursor.top, max_top, cursor.height, hits);
    }
}

fn last_column_offset(widths: &[u16], viewport_width: u16) -> usize {
    let mut remaining = viewport_width;
    let fitting = widths
        .iter()
        .rev()
        .take_while(|&&width| {
            let fits = width <= remaining;
            remaining = remaining.saturating_sub(width + 1);
            fits
        })
        .count();
    widths.len() - fitting.max(1)
}

fn draw_horizontal_scrollbar(
    frame: &mut Frame,
    area: Rect,
    left: usize,
    max_left: usize,
    (viewport_width, content_width): (u16, usize),
    hits: &mut Hits,
) {
    let track_width = area.width - 2;
    let thumb_width = (usize::from(track_width) * usize::from(viewport_width) / content_width)
        .clamp(
            usize::from(2.min(track_width - 1)),
            usize::from(track_width - 1),
        );
    let track = ScrollTrack {
        axis: ScrollAxis::Horizontal,
        area: Rect::new(area.x + 1, area.y, track_width, area.height),
        thumb_length: thumb_width as u16,
        offset: left,
        max_offset: max_left,
    };
    let thumb = track.thumb();
    let buffer = frame.buffer_mut();
    let track_symbol = "-";
    buffer.set_string(
        track.area.x,
        area.y,
        track_symbol.repeat(usize::from(track_width)),
        Style::new().fg(INPUT_BACKGROUND),
    );
    buffer.set_string(
        thumb.x,
        thumb.y,
        "=".repeat(usize::from(thumb.width)),
        Style::new().fg(ACCENT),
    );
    hits.push((
        Rect::new(area.x, area.y, 1, area.height),
        Click::Scroll(track.axis, left.saturating_sub(1)),
    ));
    hits.push((track.area, Click::ScrollTrack(track)));
    hits.push((
        Rect::new(area.right() - 1, area.y, 1, area.height),
        Click::Scroll(track.axis, (left + 1).min(max_left)),
    ));
    buffer.set_string(area.x, area.y, "<", Style::new().fg(DIM));
    buffer.set_string(area.right() - 1, area.y, ">", Style::new().fg(DIM));
}

fn draw_vertical_scrollbar(
    frame: &mut Frame,
    area: Rect,
    top: usize,
    max_top: usize,
    visible_rows: usize,
    hits: &mut Hits,
) {
    let arrow = u16::from(area.height >= 4);
    let track_area = Rect::new(area.x, area.y + arrow, 1, area.height - arrow * 2);
    let track_length = usize::from(track_area.height);
    let thumb_length =
        (track_length * visible_rows / (max_top + visible_rows)).clamp(1, track_length - 1) as u16;
    let track = ScrollTrack {
        axis: ScrollAxis::Vertical,
        area: track_area,
        thumb_length,
        offset: top,
        max_offset: max_top,
    };
    let buffer = frame.buffer_mut();
    buffer.set_style(track.area, Style::new().bg(INPUT_BACKGROUND));
    buffer.set_style(track.thumb(), Style::new().bg(ACCENT));
    hits.push((track.area, Click::ScrollTrack(track)));
    if arrow > 0 {
        buffer.set_string(area.x, area.y, "^", Style::new().fg(DIM));
        buffer.set_string(area.x, area.bottom() - 1, "v", Style::new().fg(DIM));
        hits.push((
            Rect::new(area.x, area.y, 1, 1),
            Click::Scroll(track.axis, top.saturating_sub(1)),
        ));
        hits.push((
            Rect::new(area.x, area.bottom() - 1, 1, 1),
            Click::Scroll(track.axis, (top + 1).min(max_top)),
        ));
    }
}

fn column_layout(widths: &[u16], width: u16) -> Vec<u16> {
    let mut remaining = width;
    let mut layout = Vec::new();
    for &width in widths {
        if remaining == 0 {
            break;
        }
        let width = width.min(remaining);
        layout.push(width);
        remaining = remaining.saturating_sub(width + 1);
    }
    layout
}

fn render_modal(frame: &mut Frame, app: &App, modal: &mut Modal, hits: &mut Hits) {
    match modal {
        Modal::Form(form) => draw_form(frame, form, app.busy(), hits),
        Modal::Structure {
            object,
            data,
            scroll,
            left,
        } => draw_structure(frame, object, data, *scroll, *left, hits),
        Modal::Detail(detail) => draw_detail(frame, detail, hits),
        Modal::CellEditor(editor) => draw_cell_editor(frame, editor, hits),
        Modal::ReviewEdits { confirm, scroll } => {
            if let Some(view) = app.view() {
                draw_edit_review(
                    frame,
                    view.shown_result(),
                    *confirm,
                    scroll,
                    view.connected && !app.busy() && !view.applied_edits(),
                    hits,
                );
            }
        }
        Modal::EditConflict(conflict) => {
            let result = app.view().map(View::shown_result);
            draw_edit_conflict(frame, result, conflict, hits);
        }
        Modal::ConfirmEditCommit => {
            let area = dialog(frame, 58, 8, "提交事务", hits);
            let [description, actions] =
                Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(area);
            frame.render_widget(
                Paragraph::new("提交会保存单元格修改，以及当前连接事务内的其他修改。")
                    .wrap(Wrap { trim: false }),
                description,
            );
            let left = button_right(
                frame,
                actions,
                ("提交", "Enter"),
                true,
                true,
                Click::Commit,
                hits,
            );
            button_right(frame, left, "取消", true, false, Click::Close, hits);
        }
        Modal::Manage(selected) => {
            let area = dialog(frame, 62, 11, "连接管理", hits);
            if let (Some(profile), Some(view)) = (app.profile(), app.view()) {
                let host = profile
                    .seeds
                    .first()
                    .cloned()
                    .unwrap_or_else(|| format!("{}:{}", profile.host(), profile.port()));
                let endpoint = format!("{} | {host}", profile.name);
                frame.render_widget(
                    Line::raw(query::cell_preview(&endpoint, usize::from(area.width))),
                    line_area(area, 0),
                );
                let status = view.connection_status();
                let row = line_area(area, 1);
                let row = if matches!(
                    status,
                    ConnectionStatus::BrowserOnly | ConnectionStatus::EditorOnly
                ) {
                    button_right(frame, row, "重连", !app.busy(), false, Click::Connect, hits)
                } else {
                    row
                };
                let access = if profile.read_only {
                    "客户端只读"
                } else {
                    "读写模式"
                };
                let context = format!(
                    "{} | {access} | {}",
                    status.label(),
                    execution_database(profile, view)
                );
                frame.render_widget(
                    Line::raw(query::cell_preview(&context, usize::from(row.width))),
                    row,
                );
            }
            let keys = ["1", "2", "3", "F3"];
            for (index, label) in app.manage_items().into_iter().enumerate() {
                button(
                    frame,
                    line_area(area, index as u16 + 2),
                    (label, keys[index]),
                    true,
                    index == *selected,
                    Click::ManageItem(index),
                    hits,
                );
            }
        }
        Modal::EnableAutocommit { confirm } => {
            let area = dialog(frame, 52, 8, "开启自动提交", hits);
            let [description, actions] =
                Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(area);
            frame.render_widget(
                Paragraph::new("开启后，MySQL 会提交当前待处理的事务。").wrap(Wrap { trim: true }),
                description,
            );
            let remaining = button_right(
                frame,
                actions,
                "提交并开启",
                true,
                *confirm,
                Click::ConfirmAutocommit,
                hits,
            );
            button_right(
                frame,
                remaining,
                "取消",
                true,
                !*confirm,
                Click::Close,
                hits,
            );
        }
        Modal::Confirm(target) => {
            let title = match target {
                Confirmation::Remove => "删除连接及其凭据？",
                Confirmation::Credentials => "清除已保存的凭据？",
                Confirmation::Disconnect => "断开连接？",
                Confirmation::Exit => "退出 DBStride？",
            };
            let area = dialog(frame, 54, 8, title, hits);
            let warning = match target {
                Confirmation::Disconnect if app.view().is_some_and(|view| view.transaction) => {
                    "断开后，当前会话中未提交的事务将回滚。尚未保存的表格修改保留在当前工作区。"
                }
                Confirmation::Disconnect => {
                    "当前工作区还有未保存的表格修改。断开后仍可查看这些修改。"
                }
                Confirmation::Exit => {
                    "退出会关闭所有会话。正在执行的操作可能结果未知，请核对后再重试。未提交的事务会在服务端检测到断开后回滚。"
                }
                _ => "",
            };
            if !warning.is_empty() {
                frame.render_widget(
                    Paragraph::new(warning).wrap(Wrap { trim: false }),
                    Rect {
                        height: area.height.saturating_sub(1),
                        ..area
                    },
                );
            }
            button_right(
                frame,
                line_area(area, area.height.saturating_sub(1)),
                "确认",
                true,
                true,
                Click::ConfirmAction,
                hits,
            );
        }
        Modal::Filter(prefix) => {
            let area = dialog(frame, 58, 7, "Redis 键名前缀", hits);
            frame.render_widget(
                Paragraph::new(vec![
                    Line::raw(query::safe_text(prefix, false)),
                    Line::styled("浏览 Enter", Style::default().fg(DIM)),
                ])
                .wrap(Wrap { trim: false }),
                area,
            );
        }
        Modal::Help { scroll } => draw_shortcuts(frame, scroll, hits),
    }
}

fn draw_shortcuts(frame: &mut Frame, scroll: &mut u16, hits: &mut Hits) {
    let area = dialog(frame, 66, 26, "快捷键", hits);
    let [list, hint] = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(area);
    let key_style = Style::default().fg(ACCENT);
    let groups: &[(&str, &[(&str, &str)])] = &[
        (
            "通用",
            &[
                ("Tab / Shift+Tab", "切换焦点"),
                ("Ctrl+B", "显示或隐藏侧栏"),
                ("Esc", "取消执行、编辑或关闭弹窗"),
                ("F10", "退出"),
                ("Ctrl+C", "在侧栏或结果区退出"),
            ],
        ),
        (
            "连接与对象",
            &[
                ("F2", "新建连接 / 保存连接表单"),
                ("F3", "编辑连接"),
                ("F4", "连接或重连"),
                ("F8", "查看表结构"),
                ("F11", "刷新 MySQL 对象"),
                ("F12", "打开连接管理"),
                ("Ctrl+L", "浏览 Redis 键"),
            ],
        ),
        (
            "查询编辑器",
            &[
                ("F5", "执行查询 / 测试连接"),
                ("Shift+F5", "执行光标处的 SQL"),
                ("Ctrl+Space", "打开补全"),
                (Click::ClearEditor.shortcut(), "清空编辑器"),
                ("F6", "切换默认行数上限"),
                ("F7", "切换超时"),
                ("Ctrl+T", "切换 MySQL 自动提交"),
            ],
        ),
        (
            "结果表格",
            &[
                ("方向键", "移动选中单元格"),
                ("PgUp / PgDn", "在当前页内翻屏"),
                ("Ctrl+PgUp / Ctrl+PgDn", "切换结果页签"),
                ("F9 / Shift+F9", "下一页 / 上一页"),
                ("Enter", "查看或编辑单元格"),
                ("E", "编辑单元格"),
                ("Ctrl+S", "保存单元格或确认修改"),
                ("Ctrl+E", "查看错误详情"),
                (Click::ReviewEdits.shortcut(), "查看改动"),
                (Click::DiscardEdits.shortcut(), "放弃改动"),
                (Click::Commit.shortcut(), "提交事务"),
                (Click::Rollback.shortcut(), "回滚事务"),
            ],
        ),
        (
            "表单与详情",
            &[
                ("Ctrl+U", "清空当前表单输入框"),
                ("J / R", "查看格式化 JSON / 原始内容"),
                ("Alt+J / Alt+R", "编辑时切换 JSON 格式"),
                (Click::EditNull.shortcut(), "切换单元格 NULL"),
                (Click::TogglePassword(0).shortcut(), "显示或隐藏密码"),
            ],
        ),
    ];
    let mut lines = Vec::new();
    let width = usize::from(list.width);
    for (title, keys) in groups {
        if !lines.is_empty() {
            lines.push(Line::default());
        }
        lines.push(Line::styled(
            *title,
            Style::default().add_modifier(Modifier::BOLD),
        ));
        for (key, action) in *keys {
            let key_column = 24;
            if key.width() <= key_column && key_column + action.width() <= width {
                lines.push(Line::from(vec![
                    Span::styled(
                        format!("{key}{}", " ".repeat(key_column - key.width())),
                        key_style,
                    ),
                    Span::raw(*action),
                ]));
            } else {
                lines.push(Line::styled(query::cell_preview(key, width), key_style));
                lines.push(Line::raw(query::cell_preview(
                    &format!("  {action}"),
                    width,
                )));
            }
        }
    }
    let max_scroll = lines.len().saturating_sub(usize::from(list.height)) as u16;
    *scroll = (*scroll).min(max_scroll);
    frame.render_widget(Paragraph::new(lines).scroll((*scroll, 0)), list);
    if max_scroll > 0 {
        frame.render_widget(Line::styled("方向键滚动", Style::default().fg(DIM)), hint);
    }
}

fn draw_form(frame: &mut Frame, form: &Form, busy: bool, hits: &mut Hits) {
    let fields = form.fields();
    let area = dialog(
        frame,
        72,
        fields.len() as u16 + 7,
        if form.original.is_some() {
            "编辑连接"
        } else {
            "新建连接"
        },
        hits,
    );
    let [header, list, notice, controls] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(2),
        Constraint::Length(1),
    ])
    .areas(area);
    let label_width = (area.width / 2).min(16);
    let headings = Style::default().fg(DIM);
    frame.render_widget(
        Line::styled(" 字段", headings),
        Rect {
            width: label_width,
            ..header
        },
    );
    frame.render_widget(
        Line::styled("输入 / 选项", headings),
        right_of(header, label_width),
    );
    let top = form
        .selected
        .saturating_sub(usize::from(list.height).saturating_sub(1));
    for (index, field) in fields
        .into_iter()
        .enumerate()
        .skip(top)
        .take(usize::from(list.height))
    {
        let row = line_area(list, (index - top) as u16);
        let focused = index == form.selected;
        let label_style = if focused {
            Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        let label = format!(" {} ", field.label(form.profile.driver));
        frame.render_widget(
            Line::styled(
                query::cell_preview(&label, usize::from(label_width)),
                label_style,
            ),
            Rect {
                width: label_width,
                ..row
            },
        );
        hits.push((row, Click::FormField(index)));
        let mut value_area = right_of(row, label_width);
        if let Some(options) = field.choices() {
            let mut remaining = value_area;
            for (option, label) in options.into_iter().enumerate() {
                let active = form.choice(field) == option;
                let label = format!("[{label}]");
                let choice = Rect {
                    width: remaining.width.min(label.width() as u16),
                    ..remaining
                };
                if choice.is_empty() {
                    break;
                }
                let style = if active && focused {
                    SELECTED
                } else if active {
                    Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(DIM)
                };
                frame.render_widget(Line::styled(label, style), choice);
                hits.push((choice, Click::FormChoice { row: index, option }));
                remaining = right_of(remaining, choice.width + 2);
            }
        } else {
            if matches!(field, Field::Password) {
                let label = if form.password_visible {
                    "隐藏"
                } else {
                    "显示"
                };
                if value_area.width
                    >= button_width(label, Click::TogglePassword(index).shortcut()) + 4
                {
                    value_area = button_right(
                        frame,
                        value_area,
                        label,
                        true,
                        form.password_visible,
                        Click::TogglePassword(index),
                        hits,
                    );
                }
            }
            draw_form_input(frame, form, field, value_area, focused);
        }
    }
    let message = if form.notice.is_empty() {
        "Tab 或上下键选字段 | 左右键或空格切换选项"
    } else {
        &form.notice
    };
    frame.render_widget(
        Paragraph::new(query::safe_text(message, false))
            .wrap(Wrap { trim: false })
            .style(Style::default().fg(DIM)),
        notice,
    );
    let remaining = button_right(frame, controls, "保存", !busy, true, Click::Save, hits);
    button_right(
        frame,
        remaining,
        "测试连接",
        !busy,
        false,
        Click::Test,
        hits,
    );
}

fn draw_form_input(frame: &mut Frame, form: &Form, field: Field, area: Rect, focused: bool) {
    if area.width < 3 || area.is_empty() {
        return;
    }
    let border = Style::default().fg(if focused { ACCENT } else { DIM });
    frame.render_widget(Line::styled("[", border), Rect { width: 1, ..area });
    frame.render_widget(
        Line::styled("]", border),
        Rect::new(area.right() - 1, area.y, 1, 1),
    );
    let inside = Rect::new(area.x + 1, area.y, area.width - 2, 1);
    let value = form.value(field);
    let column = if focused {
        form.cursor_column(field, &value)
    } else {
        0
    };
    let offset = column.saturating_sub(usize::from(inside.width - 1));
    let (text, style) = if value.is_empty() {
        (form.placeholder(field), Style::default().fg(DIM))
    } else {
        (query::safe_text(&value, false), Style::default())
    };
    frame.render_widget(
        Paragraph::new(text).style(style).scroll((0, offset as u16)),
        inside,
    );
    if focused {
        frame.set_cursor_position((inside.x + (column - offset) as u16, inside.y));
    }
}

fn draw_structure(
    frame: &mut Frame,
    object: &Object,
    data: &Structure,
    scroll: u16,
    left: usize,
    hits: &mut Hits,
) {
    let title = format!(
        "{} | {}结构",
        query::safe_text(&object.label(), false),
        if object.view { "视图" } else { "表" }
    );
    let area = dialog(frame, 100, 26, &title, hits);
    let [fields, indexes, hints] = Layout::vertical([
        Constraint::Min(4),
        Constraint::Length(if data.indexes.is_empty() {
            0
        } else {
            (data.indexes.len() as u16 + 2).min(6)
        }),
        Constraint::Length(1),
    ])
    .areas(area);
    meta_table(
        frame,
        fields,
        &[
            "字段名",
            "数据类型",
            "允许 NULL",
            "默认值",
            "键",
            "额外属性",
        ],
        &[21, 19, 10, 18, 8, 25],
        &data.fields,
        scroll,
        left,
    );
    if !data.indexes.is_empty() {
        let [title, table] =
            Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(indexes);
        frame.render_widget(Line::styled("索引", Style::default().fg(DIM)), title);
        meta_table(
            frame,
            table,
            &["索引名", "字段", "类型"],
            &[26, 26, 14],
            &data.indexes,
            scroll,
            0,
        );
    }
    frame.render_widget(Line::styled("方向键滚动", Style::default().fg(DIM)), hints);
}

fn meta_table(
    frame: &mut Frame,
    area: Rect,
    columns: &[&str],
    widths: &[u16],
    rows: &[Row],
    scroll: u16,
    left: usize,
) {
    if area.is_empty() {
        return;
    }
    let layout = column_layout(&widths[left..], area.width);
    let header = TableRow::new(columns.iter().skip(left).zip(&layout).map(|(name, width)| {
        Cell::from(query::cell_preview(name, usize::from(*width)))
            .style(Style::default().fg(ACCENT).add_modifier(Modifier::BOLD))
    }));
    let capacity = usize::from(area.height.saturating_sub(1));
    let start = usize::from(scroll).min(rows.len().saturating_sub(capacity));
    let rows = rows.iter().skip(start).take(capacity).map(|row| {
        TableRow::new(row.iter().skip(left).zip(&layout).map(|(value, width)| {
            query::cell_preview(
                value.as_deref().filter(|s| !s.is_empty()).unwrap_or("—"),
                usize::from(*width),
            )
        }))
    });
    frame.render_widget(
        Table::new(rows, layout.iter().copied().map(Constraint::Length))
            .header(header)
            .column_spacing(1),
        area,
    );
}

fn draw_detail(frame: &mut Frame, detail: &mut Detail, hits: &mut Hits) {
    let area = dialog(frame, 94, 26, &query::safe_text(&detail.title, false), hits);
    let separate_edit = detail.edit.is_some() && detail.json.is_some() && area.width < 32;
    let [buttons, body] = Layout::vertical([
        Constraint::Length(
            u16::from(detail.json.is_some() || detail.edit.is_some()) + u16::from(separate_edit),
        ),
        Constraint::Min(1),
    ])
    .areas(area);
    let mut buttons_left = line_area(buttons, 0);
    if detail.json.is_some() {
        buttons_left = draw_json_actions(frame, buttons_left, detail.formatted, false, hits);
    }
    if let Some((row, col)) = detail.edit {
        let actions = if separate_edit {
            line_area(buttons, 1)
        } else {
            buttons_left
        };
        button_right(
            frame,
            actions,
            "编辑",
            true,
            false,
            Click::EditDetail(row, col),
            hits,
        );
    }
    let value = if detail.formatted {
        detail.json.as_deref().unwrap_or(&detail.raw)
    } else {
        &detail.raw
    };
    let value = query::safe_text(value, true);
    let visual_lines = value
        .split('\n')
        .map(|line| line.width().max(1).div_ceil(usize::from(body.width.max(1))))
        .sum::<usize>();
    let max_scroll = visual_lines
        .saturating_sub(usize::from(body.height))
        .min(usize::from(u16::MAX)) as u16;
    detail.scroll = detail.scroll.min(max_scroll);
    let lines = value
        .split('\n')
        .map(|line| {
            if detail.formatted {
                json_line(line)
            } else {
                Line::raw(line)
            }
        })
        .collect::<Vec<_>>();
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((detail.scroll, 0)),
        body,
    );
}

fn draw_json_actions(
    frame: &mut Frame,
    area: Rect,
    formatted: bool,
    editable: bool,
    hits: &mut Hits,
) -> Rect {
    let (format_key, raw_key) = if editable {
        ("Alt+J", "Alt+R")
    } else {
        ("J", "R")
    };
    let right = button(
        frame,
        area,
        ("格式化", format_key),
        true,
        formatted,
        Click::Format,
        hits,
    );
    let raw = if right.width >= button_width("原始内容", raw_key) {
        "原始内容"
    } else {
        "原始"
    };
    button(
        frame,
        right,
        (raw, raw_key),
        true,
        !formatted,
        Click::Raw,
        hits,
    )
}

fn draw_cell_editor(frame: &mut Frame, editor: &mut CellEditor, hits: &mut Hits) {
    let area = dialog(frame, 94, 26, &query::safe_text(&editor.title, false), hits);
    let [controls, body, error, actions] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(area);
    let kind = if editor.kind.eq_ignore_ascii_case("json") {
        draw_json_actions(frame, controls, editor.formatted, true, hits)
    } else {
        controls
    };
    frame.render_widget(
        Line::styled(
            query::cell_preview(&editor.kind, usize::from(kind.width)),
            Style::default().fg(DIM),
        ),
        kind,
    );
    draw_cell_input(frame, editor, body);
    frame.render_widget(
        Line::styled(
            query::cell_preview(&editor.error, usize::from(error.width)),
            Style::default().fg(Color::Red),
        ),
        error,
    );
    let left = button_right(frame, actions, "存入", true, true, Click::SaveCell, hits);
    if editor.nullable {
        button(
            frame,
            left,
            "NULL",
            true,
            editor.null,
            Click::EditNull,
            hits,
        );
    }
}

fn draw_cell_input(frame: &mut Frame, editor: &mut CellEditor, area: Rect) {
    if area.is_empty() {
        return;
    }
    let style = Style::default().fg(Color::White).bg(INPUT_BACKGROUND);
    frame.render_widget(Clear, area);
    frame.render_widget(Block::default().style(style), area);
    if editor.null {
        frame.render_widget(Line::styled("NULL", PENDING_CELL), line_area(area, 0));
    } else {
        editor.input.set_style(style);
        editor
            .input
            .set_cursor_style(Style::default().add_modifier(Modifier::REVERSED));
        frame.render_widget(&editor.input, area);
    }
}

fn draw_edit_review(
    frame: &mut Frame,
    result: &QueryResult,
    confirm: bool,
    scroll: &mut usize,
    can_write: bool,
    hits: &mut Hits,
) {
    let title = if confirm {
        "确认保存修改"
    } else {
        "检查待保存的修改"
    };
    let area = dialog(frame, 94, 26, title, hits);
    let [summary, entries, actions] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .areas(area);
    let count = result.edits.drafts.len();
    let page_size = usize::from(entries.height / 3).max(1);
    *scroll = (*scroll).min(count.saturating_sub(page_size));
    let range = if count > page_size {
        format!(
            "{}-{} / {count} | 方向键浏览",
            *scroll + 1,
            *scroll + page_size
        )
    } else {
        format!("{count} 项修改")
    };
    frame.render_widget(
        Line::raw(query::cell_preview(&range, usize::from(summary.width))),
        summary,
    );
    for (index, change) in result
        .edits
        .drafts
        .iter()
        .skip(*scroll)
        .take(page_size)
        .enumerate()
    {
        let row = (index * 3) as u16;
        let field = result.edits.target.as_ref().map_or_else(
            || format!("第 {} 列", change.column + 1),
            |target| edit_field(target, &change.key, change.column),
        );
        let key = (index + 1).to_string();
        let heading = button_right(
            frame,
            line_area(entries, row),
            ("全文", key.as_str()),
            true,
            false,
            Click::ViewEditChange(*scroll + index),
            hits,
        );
        frame.render_widget(
            Line::styled(
                query::cell_preview(&field, usize::from(heading.width)),
                Style::default().fg(ACCENT),
            ),
            heading,
        );
        let width = usize::from(entries.width);
        frame.render_widget(
            Line::styled(
                edit_value_preview("原值 ", change.before.as_deref(), width),
                Style::default().fg(DIM),
            ),
            line_area(entries, row + 1),
        );
        frame.render_widget(
            Line::styled(
                edit_value_preview("新值 ", change.after.as_deref(), width),
                PENDING_CELL,
            ),
            line_area(entries, row + 2),
        );
    }
    let (label, action) = if confirm {
        let label = if actions.width >= 27 {
            "确认写入"
        } else {
            "确认"
        };
        (label, Click::ConfirmEdits)
    } else {
        ("保存", Click::SaveEdits)
    };
    let left = button_right(
        frame,
        actions,
        (label, "Enter"),
        can_write && result.edits.can_save(),
        true,
        action,
        hits,
    );
    button_right(frame, left, "取消", true, false, Click::Close, hits);
}

fn edit_field(target: &EditTarget, key: &Row, column: usize) -> String {
    let mut label = target.object.label();
    if let Some(column) = target.columns.get(column).and_then(Option::as_ref) {
        label.push('.');
        label.push_str(&column.name);
    }
    for (column, value) in target.key_columns.iter().zip(key) {
        label.push_str(" | ");
        label.push_str(&column.name);
        label.push('=');
        label.push_str(&query::cell_preview(value.as_deref().unwrap_or("NULL"), 14));
    }
    label
}

fn edit_value_preview(label: &str, value: Option<&str>, width: usize) -> String {
    let width = width.saturating_sub(label.width());
    let preview = if let Some(text) = value {
        let byte_end = text
            .char_indices()
            .nth(width * 4 + 32)
            .map_or(text.len(), |(index, _)| index);
        query::cell_preview(&format!("{:?}", &text[..byte_end]), width)
    } else {
        query::cell_preview("NULL", width)
    };
    format!("{label}{preview}")
}

fn draw_edit_conflict(
    frame: &mut Frame,
    result: Option<&QueryResult>,
    conflict: &EditConflict,
    hits: &mut Hits,
) {
    let area = dialog(frame, 94, 26, "单元格已在数据库中更改", hits);
    let [heading, original, current, mine, actions] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Fill(1),
        Constraint::Fill(1),
        Constraint::Length(1),
    ])
    .areas(area);
    let change = &conflict.change;
    if let Some(result) = result
        && let Some(target) = &result.edits.target
    {
        let field = edit_field(target, &change.key, change.column);
        frame.render_widget(
            Line::styled(
                query::cell_preview(&field, usize::from(heading.width)),
                Style::default().fg(ACCENT),
            ),
            heading,
        );
    }
    let current_value = match conflict.current.as_ref() {
        Some(value) => value.as_deref().unwrap_or("NULL"),
        None => "行已删除",
    };
    for (area, label, value, style) in [
        (
            original,
            "原值",
            change.before.as_deref().unwrap_or("NULL"),
            Style::default(),
        ),
        (
            current,
            "数据库当前值",
            current_value,
            Style::default().fg(Color::Red),
        ),
        (
            mine,
            "我的修改",
            change.after.as_deref().unwrap_or("NULL"),
            PENDING_CELL,
        ),
    ] {
        frame.render_widget(
            Paragraph::new(vec![
                Line::styled(label, style.add_modifier(Modifier::BOLD)),
                Line::raw(query::safe_text(value, false)),
            ])
            .wrap(Wrap { trim: false }),
            area,
        );
    }
    if conflict.current.is_some() {
        button_right(
            frame,
            actions,
            "使用当前值重试",
            true,
            true,
            Click::UseCurrentValue,
            hits,
        );
    }
}

fn json_line(text: &str) -> Line<'_> {
    let bytes = text.as_bytes();
    let mut spans = Vec::new();
    let mut start = 0;
    while start < bytes.len() {
        let mut end = start + 1;
        let color = if bytes[start] == b'"' {
            while end < bytes.len() {
                if bytes[end] == b'\\' {
                    end = (end + 2).min(bytes.len());
                } else if bytes[end] == b'"' {
                    end += 1;
                    break;
                } else {
                    end += 1;
                }
            }
            if text[end..].trim_start().starts_with(':') {
                Color::Cyan
            } else {
                Color::Green
            }
        } else if bytes[start].is_ascii_alphanumeric() || bytes[start] == b'-' {
            while end < bytes.len()
                && (bytes[end].is_ascii_alphanumeric() || b"+-.".contains(&bytes[end]))
            {
                end += 1;
            }
            if bytes[start].is_ascii_alphabetic() {
                Color::Magenta
            } else {
                Color::Yellow
            }
        } else {
            Color::Reset
        };
        spans.push(Span::styled(&text[start..end], Style::default().fg(color)));
        start = end;
    }
    Line::from(spans)
}

fn dialog(frame: &mut Frame, width: u16, height: u16, title: &str, hits: &mut Hits) -> Rect {
    let full = frame.area();
    let width = width.min(full.width.saturating_sub(4));
    let height = height.min(full.height.saturating_sub(2));
    let area = Rect::new(
        full.x + (full.width - width) / 2,
        full.y + (full.height - height) / 2,
        width,
        height,
    );
    frame.render_widget(Clear, area);
    let border = Block::default()
        .borders(Borders::ALL)
        .border_set(ASCII_BORDER)
        .border_style(Style::default().fg(ACCENT));
    let inner = border.inner(area);
    frame.render_widget(border, area);
    let [heading, body] =
        Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(inner);
    let left = button_right(frame, heading, "关闭", true, false, Click::Close, hits);
    frame.render_widget(
        Line::styled(
            query::cell_preview(title, usize::from(left.width)),
            Style::default().add_modifier(Modifier::BOLD),
        ),
        left,
    );
    body
}

fn line_area(area: Rect, row: u16) -> Rect {
    Rect::new(
        area.x,
        area.y.saturating_add(row),
        area.width,
        u16::from(row < area.height),
    )
}

fn right_of(area: Rect, width: u16) -> Rect {
    let take = width.min(area.width);
    Rect::new(area.x + take, area.y, area.width - take, area.height)
}

struct ButtonLabel<'a> {
    text: &'a str,
    shortcut: Option<&'a str>,
}

impl<'a> From<&'a str> for ButtonLabel<'a> {
    fn from(text: &'a str) -> Self {
        Self {
            text,
            shortcut: None,
        }
    }
}

impl<'a> From<(&'a str, &'a str)> for ButtonLabel<'a> {
    fn from((text, shortcut): (&'a str, &'a str)) -> Self {
        Self {
            text,
            shortcut: Some(shortcut),
        }
    }
}

fn button_width(label: &str, shortcut: &str) -> u16 {
    (label.width() + 2 + usize::from(!shortcut.is_empty()) + shortcut.width()) as u16
}

fn button<'a>(
    frame: &mut Frame,
    area: Rect,
    label: impl Into<ButtonLabel<'a>>,
    enabled: bool,
    primary: bool,
    action: Click,
    hits: &mut Hits,
) -> Rect {
    if area.is_empty() {
        return area;
    }
    let label = label.into();
    let shortcut = label.shortcut.unwrap_or_else(|| action.shortcut());
    let width = button_width(label.text, shortcut).min(area.width);
    let block = Rect { width, ..area };
    let style = if !enabled {
        DISABLED_BUTTON
    } else if primary {
        SELECTED
    } else {
        BUTTON
    };
    let key_style = Style::new()
        .fg(if enabled { ACCENT } else { DIM })
        .add_modifier(Modifier::BOLD);
    let line = if !shortcut.is_empty() && usize::from(width) >= shortcut.width() + 4 {
        let text = query::cell_preview(label.text, usize::from(width) - shortcut.width() - 3);
        Line::from(vec![
            Span::raw(format!(" {text} ")),
            Span::styled(shortcut, key_style),
            Span::raw(" "),
        ])
        .style(style)
    } else {
        Line::styled(
            query::cell_preview(&format!(" {} ", label.text), usize::from(width)),
            style,
        )
    };
    frame.render_widget(line, block);
    if enabled {
        hits.push((block, action));
    }
    right_of(area, width.saturating_add(1))
}

fn button_right<'a>(
    frame: &mut Frame,
    area: Rect,
    label: impl Into<ButtonLabel<'a>>,
    enabled: bool,
    primary: bool,
    action: Click,
    hits: &mut Hits,
) -> Rect {
    if area.is_empty() {
        return area;
    }
    let label = label.into();
    let shortcut = label.shortcut.unwrap_or_else(|| action.shortcut());
    let width = button_width(label.text, shortcut).min(area.width);
    let button_area = Rect::new(area.right() - width, area.y, width, area.height);
    button(frame, button_area, label, enabled, primary, action, hits);
    Rect {
        width: area.width.saturating_sub(width + 1),
        ..area
    }
}

#[cfg(test)]
mod editor_tests {
    use super::*;
    use dbstride::config::{Config, Profile};
    use dbstride::db::Grid;
    use ratatui::{Terminal, backend::TestBackend};

    fn test_app() -> App {
        let config = Config {
            connections: vec![Profile {
                name: "mysql".into(),
                ..Profile::default()
            }],
        };
        App::new(config, "connections.toml".into(), None).unwrap()
    }

    fn screen(terminal: &Terminal<TestBackend>) -> String {
        let mut padding = 0;
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .filter_map(|cell| {
                if padding > 0 {
                    padding -= 1;
                    return None;
                }
                let symbol = cell.symbol();
                padding = symbol.width().saturating_sub(1);
                Some(symbol)
            })
            .collect()
    }

    #[test]
    fn shortcut_reference_opens_from_the_footer_and_scrolls() {
        use crossterm::event::{
            Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
        };

        let mut app = test_app();
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let shown = screen(&terminal);
        assert_eq!(shown.matches("快捷键 F1").count(), 1);
        for action in [
            "新建连接 F2",
            "连接管理 F12",
            "刷新对象 F11",
            "执行脚本 F5",
            "执行当前语句 Shift+F5",
            "上限 20 行 F6",
            "取消执行 Esc",
            "自动提交 Ctrl+T",
            "清空 Alt+K",
            "补全 Ctrl+Space",
            "侧栏 Ctrl+B",
            "退出 F10",
        ] {
            assert!(shown.contains(action), "missing {action}");
        }
        let help = app
            .hits
            .iter()
            .find_map(|(area, click)| matches!(click, Click::Help).then_some(*area))
            .unwrap();
        app.on_event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: help.x,
            row: help.y,
            modifiers: KeyModifiers::NONE,
        }));
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert!(screen(&terminal).contains("连接与对象"));
        app.on_event(Event::Key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE)));
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert!(screen(&terminal).contains("表单与详情") && screen(&terminal).contains("Ctrl+U"));
        app.on_event(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
        assert!(app.modal.is_none());
        app.on_event(Event::Key(KeyEvent::new(KeyCode::F(1), KeyModifiers::NONE)));
        assert!(matches!(app.modal, Some(Modal::Help { scroll: 0 })));
    }

    #[test]
    fn query_divider_doubles_default_height_and_drags_within_the_workspace() {
        use crossterm::event::{Event, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

        let mut app = test_app();
        app.focus = Focus::Editor;
        let mut terminal = Terminal::new(TestBackend::new(100, 45)).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let divider = |app: &App| {
            app.hits
                .iter()
                .find_map(|(rect, action)| matches!(action, Click::QueryDivider).then_some(*rect))
                .unwrap()
        };
        let initial = divider(&app);
        let query = app.query_area;
        let original_height = (query.height / 3).clamp(7, 12);
        assert_eq!(initial.bottom() - query.y, original_height * 2);
        assert!(screen(&terminal).contains("[=]"));

        let send_mouse = |app: &mut App, kind, row| {
            app.on_event(Event::Mouse(MouseEvent {
                kind,
                column: initial.x + initial.width / 2,
                row,
                modifiers: KeyModifiers::NONE,
            }));
        };
        send_mouse(&mut app, MouseEventKind::Down(MouseButton::Left), initial.y);
        send_mouse(
            &mut app,
            MouseEventKind::Drag(MouseButton::Left),
            initial.y - 4,
        );
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert_eq!(divider(&app).y, initial.y - 4);

        send_mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 0);
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert_eq!(divider(&app).bottom() - query.y, 5);

        send_mouse(
            &mut app,
            MouseEventKind::Drag(MouseButton::Left),
            query.bottom(),
        );
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let lowest = divider(&app);
        assert_eq!(query.bottom() - lowest.bottom(), MIN_QUERY_RESULTS_HEIGHT);
        assert!(screen(&terminal).contains("查询结果"));

        send_mouse(&mut app, MouseEventKind::Up(MouseButton::Left), lowest.y);
        send_mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), initial.y);
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert_eq!(divider(&app), lowest);

        let mut compact = Terminal::new(TestBackend::new(32, 12)).unwrap();
        compact.draw(|frame| draw(frame, &mut app)).unwrap();
        assert_eq!(
            app.query_area.bottom() - divider(&app).bottom(),
            MIN_QUERY_RESULTS_HEIGHT
        );
    }

    #[test]
    fn sidebar_shows_host_and_uses_connection_status_for_indicator() {
        let mut app = test_app();
        app.config.connections[0].host = "10.1.2.3".into();
        app.config.connections.push(Profile {
            name: "redis".into(),
            driver: Driver::Redis,
            seeds: vec!["[2001:db8::1]:6379".into()],
            ..Profile::default()
        });
        let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert!(!app.busy());
        assert!(screen(&terminal).contains("mysql (10.1.2.3)    未连接"));
        let row = app
            .hits
            .iter()
            .find(|(_, action)| matches!(action, Click::Sidebar(SidebarItem::Profile(_))))
            .unwrap()
            .0;

        app.view_mut().unwrap().browser_connected = true;
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert!(screen(&terminal).contains("mysql (10.1.2.3)    仅浏览"));
        assert!(screen(&terminal).contains("redis"));
        assert!(
            app.hits
                .iter()
                .any(|(_, action)| matches!(action, Click::Refresh))
        );
        assert!(
            !app.hits
                .iter()
                .any(|(_, action)| matches!(action, Click::Run))
        );
        let state_x = row.right() - 7;
        assert_eq!(terminal.backend().buffer()[(state_x, row.y)].fg, AMBER);
        assert_eq!(
            terminal.backend().buffer()[(state_x, row.y)].bg,
            SELECTION_BACKGROUND
        );

        assert!(screen(&terminal).contains("重连 F4"));
        assert!(
            app.hits
                .iter()
                .any(|(_, action)| matches!(action, Click::Connect))
        );

        app.view_mut().unwrap().connected = true;
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert!(screen(&terminal).contains("mysql (10.1.2.3)    已连接"));
        for focus in [Focus::Sidebar, Focus::Editor] {
            app.focus = focus;
            terminal.draw(|frame| draw(frame, &mut app)).unwrap();
            let status = &terminal.backend().buffer()[(state_x, row.y)];
            assert_eq!(status.fg, Color::Indexed(232));
            assert_eq!(status.bg, Color::Indexed(255));
            assert!(status.modifier.contains(Modifier::BOLD));
        }
        app.focus = Focus::Sidebar;

        app.view_mut().unwrap().browser_connected = false;
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert!(screen(&terminal).contains("mysql (10.1.2.3)    仅执行"));

        app.view_mut().unwrap().connected = false;
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert!(screen(&terminal).contains("mysql (10.1.2.3)    未连接"));
    }

    #[test]
    fn sidebar_nests_schemas_and_tables_under_the_owning_connection() {
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

        let mut app = test_app();
        app.config.connections.push(Profile {
            name: "other".into(),
            ..Profile::default()
        });
        let view = app.view_mut().unwrap();
        view.browser_connected = true;
        view.objects = [
            ("mysql", "events"),
            ("mysql", "users"),
            ("reporting", "daily"),
        ]
        .into_iter()
        .map(|(schema, name)| Object {
            schema: schema.into(),
            name: name.into(),
            view: false,
        })
        .collect();
        view.expanded.insert("mysql".into());
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let shown = screen(&terminal);
        let offsets = [
            " mysql          仅浏览",
            "  +- - mysql",
            "  |  +- events",
            "  |  `- users",
            "  `- + reporting",
            " other          未连接",
        ]
        .map(|text| {
            shown
                .find(text)
                .unwrap_or_else(|| panic!("missing tree row {text}"))
        });
        assert!(offsets.windows(2).all(|pair| pair[0] < pair[1]));

        app.on_event(Event::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)));
        assert!(matches!(&app.selected, Some(SidebarItem::Schema(name)) if name == "mysql"));
        app.on_event(Event::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        )));
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert!(screen(&terminal).contains("  +- + mysql"));
        assert!(!screen(&terminal).contains("  |  +- events"));
    }

    #[test]
    fn connection_manager_shows_target_and_confirms_disconnect_in_a_transaction() {
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

        let mut app = test_app();
        app.config.connections[0].host = "db.example".into();
        app.config.connections[0].read_only = true;
        let view = app.view_mut().unwrap();
        view.browser_connected = true;
        view.connected = true;
        view.transaction = true;
        view.database = Some("reporting".into());
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();

        let press = |app: &mut App, code| {
            app.on_event(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)));
        };
        press(&mut app, KeyCode::F(12));
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let shown = screen(&terminal);
        assert!(shown.contains("mysql | db.example:3306"));
        assert!(shown.contains("已连接 | 客户端只读 | 库 reporting"));
        assert!(shown.contains("编辑连接 F3"));
        press(&mut app, KeyCode::Char('1'));
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert!(screen(&terminal).contains("未提交的事务将回滚"));
        assert!(!app.busy());
        press(&mut app, KeyCode::Esc);
        assert!(app.view().unwrap().transaction);
        press(&mut app, KeyCode::F(12));
        press(&mut app, KeyCode::F(3));
        assert!(matches!(app.modal, Some(Modal::Form(_))));
    }

    #[test]
    fn exiting_with_a_transaction_requires_confirmation() {
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

        let mut app = test_app();
        app.view_mut().unwrap().transaction = true;
        let press = |app: &mut App, code| {
            app.on_event(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)));
        };
        press(&mut app, KeyCode::F(10));
        assert!(matches!(
            app.modal,
            Some(Modal::Confirm(Confirmation::Exit))
        ));
        assert!(!app.exit);

        press(&mut app, KeyCode::Esc);
        assert!(app.modal.is_none());
        assert!(app.view().unwrap().transaction);
        press(&mut app, KeyCode::F(10));
        press(&mut app, KeyCode::Enter);
        assert!(app.exit);
    }

    #[test]
    fn editor_shows_execution_target_selection_and_structured_result_summary() {
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
        use tui_textarea::CursorMove;

        let mut app = test_app();
        let view = app.view_mut().unwrap();
        view.connected = true;
        view.database = Some("reporting".into());
        view.editor.insert_str("SHOW DATABASES;\nSELECT 2;");
        view.editor.start_selection();
        view.editor.move_cursor(CursorMove::Head);
        view.result.grid = Grid {
            columns: vec!["value".into()],
            rows: vec![vec![Some("2".into())]],
        };
        view.result.elapsed_ms = Some(84);
        view.result.total_rows = Some(136);
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let shown = screen(&terminal);
        assert!(shown.contains("库 reporting | mysql"));
        assert!(shown.contains("执行选区 F5"));
        assert!(shown.contains("本页 1 行 | 共 136 行 | 84 ms"));

        let view = app.view_mut().unwrap();
        view.result.truncated = true;
        view.result.reached_default_limit = Some(20);
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let shown = screen(&terminal);
        assert!(shown.contains("总数未知") && shown.contains("达到默认上限 20 行"));
        assert!(!shown.contains("共 136 行"));

        app.on_event(Event::Key(KeyEvent::new(KeyCode::F(5), KeyModifiers::NONE)));
        assert_eq!(app.view().unwrap().script.tabs[0].command, "SELECT");
    }

    #[test]
    fn mysql_autocommit_confirms_pending_transactions() {
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

        let mut app = test_app();
        let view = app.view_mut().unwrap();
        view.connected = true;
        view.transaction = true;
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let run = app
            .hits
            .iter()
            .find(|(_, action)| matches!(action, Click::Run))
            .unwrap()
            .0;
        let checkbox = app
            .hits
            .iter()
            .find(|(_, action)| matches!(action, Click::Autocommit))
            .unwrap()
            .0;
        assert!(run.y < checkbox.y);
        assert!(screen(&terminal).contains("[ ] 自动提交"));

        app.on_event(Event::Key(KeyEvent::new(
            KeyCode::Char('t'),
            KeyModifiers::CONTROL,
        )));
        assert!(matches!(
            app.modal,
            Some(Modal::EnableAutocommit { confirm: false })
        ));
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert!(screen(&terminal).contains("提交并开启"));
        app.on_event(Event::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        )));
        assert!(app.modal.is_none());
        assert!(!app.busy());
        assert!(!app.view().unwrap().autocommit);
    }

    #[test]
    fn horizontal_scrollbar_moves_all_columns() {
        use crossterm::event::{Event, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

        let mut app = test_app();
        app.view_mut().unwrap().result.grid = Grid {
            columns: (0..20).map(|index| format!("column_{index:02}")).collect(),
            rows: vec![
                (0..20)
                    .map(|col| {
                        Some(if col % 4 == 2 {
                            "wider value".repeat(3)
                        } else {
                            "value".into()
                        })
                    })
                    .collect(),
            ],
        };
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let shown = screen(&terminal);
        assert!(shown.contains("column_00") && !shown.contains("column_19"));
        let first_cell = app
            .hits
            .iter()
            .find_map(|(rect, action)| matches!(action, Click::Detail(0, 0)).then_some(*rect))
            .unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(buffer[(first_cell.right(), first_cell.y)].symbol(), "|");
        assert_eq!(buffer[(first_cell.right(), first_cell.y - 1)].symbol(), "+");
        assert_eq!(buffer[(first_cell.right(), first_cell.y + 1)].symbol(), "+");
        assert!(!app.hits.iter().any(|(rect, action)| {
            matches!(action, Click::Detail(..))
                && rect.contains((first_cell.right(), first_cell.y).into())
        }));
        let get_track = |app: &App| {
            app.hits
                .iter()
                .find_map(|(_, action)| match action {
                    Click::ScrollTrack(track) => Some(*track),
                    _ => None,
                })
                .unwrap()
        };
        let track = get_track(&app);
        assert_eq!(buffer[(track.area.x - 1, track.area.y)].symbol(), "<");
        assert_eq!(buffer[(track.area.right(), track.area.y)].symbol(), ">");
        assert!(
            (track.area.x..track.area.right())
                .all(|x| { buffer[(x, track.area.bottom() + 1)].symbol() == "-" })
        );
        let thumb = track.thumb();
        assert_eq!(thumb.height, 1);
        assert_eq!(buffer[(thumb.x, thumb.y)].symbol(), "=");
        assert_eq!(buffer[(thumb.x, thumb.y)].fg, ACCENT);
        assert_ne!(buffer[(thumb.x, thumb.y)].bg, ACCENT);
        let send_mouse = |app: &mut App, kind, column, row| {
            app.on_event(Event::Mouse(MouseEvent {
                kind,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            }));
        };
        let grab = thumb.right() - 1;
        send_mouse(
            &mut app,
            MouseEventKind::Down(MouseButton::Left),
            grab,
            thumb.y,
        );
        assert_eq!(app.view().unwrap().result.cursor.left, 0);
        let mut previous = 0;
        for x in (grab..track.area.right())
            .step_by(3)
            .chain([track.area.right() - 1])
        {
            send_mouse(
                &mut app,
                MouseEventKind::Drag(MouseButton::Left),
                x,
                thumb.y - 1,
            );
            terminal.draw(|frame| draw(frame, &mut app)).unwrap();
            let updated = get_track(&app);
            assert_eq!(updated.thumb_length, track.thumb_length);
            assert!(updated.offset >= previous);
            previous = updated.offset;
        }
        assert_eq!(previous, track.max_offset);
        let shown = screen(&terminal);
        assert!(shown.contains("column_19") && !shown.contains("column_00"));

        send_mouse(
            &mut app,
            MouseEventKind::Up(MouseButton::Left),
            track.area.right() - 1,
            thumb.y - 1,
        );
        send_mouse(
            &mut app,
            MouseEventKind::Drag(MouseButton::Left),
            grab,
            thumb.y,
        );
        assert_eq!(app.view().unwrap().result.cursor.left, track.max_offset);
        send_mouse(
            &mut app,
            MouseEventKind::Down(MouseButton::Left),
            track.area.x,
            thumb.y,
        );
        assert_eq!(app.view().unwrap().result.cursor.left, 0);
    }

    #[test]
    fn vertical_scrollbar_drags_to_the_last_row_without_turning_the_page() {
        use crate::app::Preview;
        use crossterm::event::{Event, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        use dbstride::db::EditColumn;

        let mut app = test_app();
        let view = app.view_mut().unwrap();
        view.browser_connected = true;
        view.connected = true;
        let object = Object {
            schema: "example".into(),
            name: "items".into(),
            view: false,
        };
        view.preview = Some(Preview {
            object: object.clone(),
            pages: vec![None],
            next: Some("20".into()),
            has_next: true,
            total_pages: Some(2),
            total_rows: Some(40),
        });
        view.result.edits.target = Some(Box::new(EditTarget {
            object,
            keys: vec![1],
            key_columns: vec![EditColumn {
                name: "column_01".into(),
                kind: "varchar".into(),
                nullable: false,
            }],
            columns: vec![Some(EditColumn {
                name: "column_00".into(),
                kind: "varchar".into(),
                nullable: false,
            })],
        }));
        view.result.grid = Grid {
            columns: (0..12).map(|col| format!("column_{col:02}")).collect(),
            rows: (0..20)
                .map(|row| vec![Some(format!("record_{row:02}")); 12])
                .collect(),
        };
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let track = app
            .hits
            .iter()
            .find_map(|(_, action)| match action {
                Click::ScrollTrack(track) if track.axis == ScrollAxis::Vertical => Some(*track),
                _ => None,
            })
            .unwrap();
        let horizontal = app
            .hits
            .iter()
            .find_map(|(_, action)| match action {
                Click::ScrollTrack(track) if track.axis == ScrollAxis::Horizontal => Some(*track),
                _ => None,
            })
            .unwrap();
        let next = app
            .hits
            .iter()
            .find_map(|(rect, action)| matches!(action, Click::Next).then_some(*rect))
            .unwrap();
        let edit = app
            .hits
            .iter()
            .find_map(|(rect, action)| matches!(action, Click::EditCell).then_some(*rect))
            .unwrap();
        assert!(next.right() < edit.x);
        assert!(next.y > horizontal.area.bottom());
        assert!(horizontal.area.right() + 1 < track.area.x);
        let thumb = track.thumb();
        assert_eq!(terminal.backend().buffer()[(thumb.x, thumb.y)].bg, ACCENT);
        let mouse = |app: &mut App, kind, column, row| {
            app.on_event(Event::Mouse(MouseEvent {
                kind,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            }));
        };
        mouse(
            &mut app,
            MouseEventKind::Down(MouseButton::Left),
            thumb.x,
            thumb.y,
        );
        mouse(
            &mut app,
            MouseEventKind::Drag(MouseButton::Left),
            thumb.x - 1,
            track.area.bottom() - 1,
        );
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let result = app.view().unwrap().shown_result();
        assert_eq!(result.cursor.top, track.max_offset);
        assert_eq!(result.cursor.left, 0);
        assert_eq!(result.page_index, 0);
        assert!(screen(&terminal).contains("record_19"));
        mouse(
            &mut app,
            MouseEventKind::Up(MouseButton::Left),
            thumb.x - 1,
            track.area.bottom() - 1,
        );
        mouse(
            &mut app,
            MouseEventKind::Drag(MouseButton::Left),
            thumb.x,
            track.area.y,
        );
        assert_eq!(
            app.view().unwrap().shown_result().cursor.top,
            track.max_offset
        );
    }

    #[test]
    fn selected_pending_cell_stays_amber_and_status_actions_fit() {
        use dbstride::db::{CellChange, EditColumn};

        let mut app = test_app();
        app.focus = Focus::Results;
        let view = app.view_mut().unwrap();
        view.connected = true;
        view.result.grid = Grid {
            columns: vec!["id".into(), "payload".into()],
            rows: vec![vec![Some("1".into()), Some("old".into())]],
        };
        view.result.cursor.col = 1;
        view.result.edits.target = Some(Box::new(EditTarget {
            object: Object {
                schema: "example".into(),
                name: "items".into(),
                view: false,
            },
            keys: vec![0],
            key_columns: vec![EditColumn {
                name: "id".into(),
                kind: "int".into(),
                nullable: false,
            }],
            columns: vec![
                None,
                Some(EditColumn {
                    name: "payload".into(),
                    kind: "varchar".into(),
                    nullable: true,
                }),
            ],
        }));
        view.result.edits.drafts.push(CellChange {
            key: vec![Some("1".into())],
            column: 1,
            before: Some("old".into()),
            after: Some("new".into()),
        });
        let mut terminal = Terminal::new(TestBackend::new(37, 20)).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();

        let shown = screen(&terminal);
        assert!(
            shown.contains("*new") && shown.contains("待保存"),
            "{shown}"
        );
        let cell = app
            .hits
            .iter()
            .find_map(|(rect, click)| matches!(click, Click::Detail(0, 1)).then_some(*rect))
            .unwrap();
        assert_eq!(terminal.backend().buffer()[(cell.x, cell.y)].bg, AMBER);
        assert_eq!(app.view().unwrap().result.cursor.cell_width, 6);
        assert!(
            app.hits
                .iter()
                .any(|(_, action)| matches!(action, Click::SaveEdits))
        );
        assert!(
            app.hits
                .iter()
                .any(|(_, action)| matches!(action, Click::DiscardEdits))
        );

        app.view_mut().unwrap().connected = false;
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert!(
            app.hits
                .iter()
                .any(|(_, action)| matches!(action, Click::ReviewEdits))
        );
        assert!(
            app.hits
                .iter()
                .any(|(_, action)| matches!(action, Click::DiscardEdits))
        );
        assert!(
            !app.hits
                .iter()
                .any(|(_, action)| matches!(action, Click::SaveEdits))
        );
        app.view_mut().unwrap().result.truncated = true;
        let mut compact = Terminal::new(TestBackend::new(32, 12)).unwrap();
        compact.draw(|frame| draw(frame, &mut app)).unwrap();
        assert!(
            app.hits
                .iter()
                .any(|(_, action)| matches!(action, Click::DiscardEdits))
        );

        app.view_mut().unwrap().connected = true;
        let result = &mut app.view_mut().unwrap().result;
        result.edits.applied = std::mem::take(&mut result.edits.drafts);
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert!(screen(&terminal).contains("待提交"));
        assert!(
            app.hits
                .iter()
                .any(|(_, action)| matches!(action, Click::Commit))
        );
        assert!(
            app.hits
                .iter()
                .any(|(_, action)| matches!(action, Click::Rollback))
        );
    }

    #[test]
    fn unwriteable_draft_stays_reviewable_and_distinguishes_null_from_text() {
        use dbstride::db::CellChange;

        let mut app = test_app();
        app.focus = Focus::Results;
        let view = app.view_mut().unwrap();
        view.connected = true;
        view.result.edits.drafts.push(CellChange {
            key: vec![Some("1".into())],
            column: 1,
            before: None,
            after: Some("NULL".into()),
        });
        let mut terminal = Terminal::new(TestBackend::new(37, 20)).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert!(
            app.hits
                .iter()
                .any(|(_, click)| matches!(click, Click::ReviewEdits))
        );
        assert!(
            app.hits
                .iter()
                .any(|(_, click)| matches!(click, Click::DiscardEdits))
        );
        assert!(
            !app.hits
                .iter()
                .any(|(_, click)| matches!(click, Click::SaveEdits))
        );

        app.modal = Some(Modal::ReviewEdits {
            confirm: true,
            scroll: 0,
        });
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let shown = screen(&terminal);
        assert!(shown.contains("原值 NULL"));
        assert!(shown.contains("新值 \"NULL\""));
        assert!(
            app.hits
                .iter()
                .any(|(_, click)| matches!(click, Click::ViewEditChange(0)))
        );
        assert!(
            !app.hits
                .iter()
                .any(|(_, click)| matches!(click, Click::ConfirmEdits))
        );
    }

    #[test]
    fn clear_button_removes_sql_and_preserves_results_and_undo() {
        use crossterm::event::{
            Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
        };
        use tui_textarea::CursorMove;

        let mut app = test_app();
        let view = app.view_mut().unwrap();
        view.connected = true;
        view.transaction = true;
        view.result.status = "previous result".into();
        let sql = "SELECT '中文';\nSELECT 2;";
        view.editor.insert_str(sql);
        view.editor.start_selection();
        view.editor.move_cursor(CursorMove::Back);
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let checkbox = app
            .hits
            .iter()
            .find(|(_, action)| matches!(action, Click::Autocommit))
            .unwrap()
            .0;
        let clear_x = checkbox.right() + 1;
        assert_eq!(
            terminal.backend().buffer()[(clear_x + 1, checkbox.y)].symbol(),
            "清"
        );

        app.on_event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: clear_x,
            row: checkbox.y,
            modifiers: KeyModifiers::NONE,
        }));
        assert!(app.focus == Focus::Editor);
        let view = app.view().unwrap();
        assert!(view.editor.is_empty());
        assert_eq!(view.result.status, "previous result");
        assert!(view.transaction);
        app.on_event(Event::Key(KeyEvent::new(
            KeyCode::Char('u'),
            KeyModifiers::CONTROL,
        )));
        assert_eq!(app.view().unwrap().editor.lines().join("\n"), sql);

        let mut compact = Terminal::new(TestBackend::new(32, 12)).unwrap();
        compact.draw(|frame| draw(frame, &mut app)).unwrap();
        assert!(
            app.hits
                .iter()
                .any(|(_, action)| matches!(action, Click::Run))
        );
        assert!(
            app.hits
                .iter()
                .any(|(_, action)| matches!(action, Click::ClearEditor))
        );
        let shown = screen(&compact);
        assert!(shown.contains("执行脚本 F5") && shown.contains("清空 Alt+K"));
        app.on_event(Event::Key(KeyEvent::new(
            KeyCode::Char('k'),
            KeyModifiers::ALT,
        )));
        assert!(app.view().unwrap().editor.is_empty());
    }

    #[test]
    fn script_result_tabs_keep_independent_contents_and_accept_mouse_and_keyboard() {
        use crate::app::{QueryResult, ResultTab};
        use crossterm::event::{
            Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
        };

        let mut app = test_app();
        let view = app.view_mut().unwrap();
        view.script.tabs = ["first_value", "second_value"]
            .into_iter()
            .map(|value| ResultTab {
                command: "SELECT".into(),
                result: QueryResult {
                    grid: Grid {
                        columns: vec!["test_value".into()],
                        rows: vec![vec![Some(value.into())]],
                    },
                    ..QueryResult::default()
                },
            })
            .collect();
        view.script.selected = 1;
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert!(screen(&terminal).contains("second_value"));
        assert!(!screen(&terminal).contains("first_value"));
        let first = app
            .hits
            .iter()
            .find_map(|(rect, click)| matches!(click, Click::ResultTab(0)).then_some(*rect))
            .unwrap();
        app.on_event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: first.x,
            row: first.y,
            modifiers: KeyModifiers::NONE,
        }));
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert!(screen(&terminal).contains("first_value"));
        assert!(!screen(&terminal).contains("second_value"));
        assert_eq!(
            terminal.backend().buffer()[(first.x, first.y)].bg,
            SELECTION_BACKGROUND
        );

        app.on_event(Event::Key(KeyEvent::new(
            KeyCode::PageDown,
            KeyModifiers::CONTROL,
        )));
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert!(screen(&terminal).contains("second_value"));
    }

    #[test]
    fn outcomes_render_in_the_body_with_type_specific_layouts() {
        use crate::app::Receipt;
        use dbstride::db::Failure;

        let mut app = test_app();
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        let view = app.view_mut().unwrap();
        view.result.grid.columns = vec!["Database".into()];
        view.result.grid.rows = vec![vec![Some("app".into())], vec![Some("中文".into())]];
        view.result.status = "2 行".into();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let shown = screen(&terminal);
        assert!(shown.contains("Database") && shown.contains('中') && shown.contains('文'));
        assert!(shown.contains("第 1 / 1 页"));
        assert!(shown.contains("本页 2 行 | 共 2 行"));
        let first_cell = app
            .hits
            .iter()
            .find_map(|(rect, action)| matches!(action, Click::Detail(0, 0)).then_some(*rect))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let title = &buffer[(first_cell.x, first_cell.y - 3)];
        assert_eq!(title.symbol(), "D");
        assert!(title.modifier.contains(Modifier::BOLD));
        let padding = &buffer[(first_cell.x, first_cell.y - 2)];
        assert_eq!(padding.symbol(), " ");
        assert_eq!(padding.bg, title.bg);
        assert_eq!(buffer[(first_cell.x - 1, first_cell.y - 4)].symbol(), "+");
        assert_eq!(buffer[(first_cell.x, first_cell.y - 1)].symbol(), "-");
        assert_eq!(buffer[(first_cell.x, first_cell.y)].symbol(), "a");
        assert_eq!(buffer[(first_cell.x - 1, first_cell.y + 1)].symbol(), "+");
        assert_eq!(buffer[(first_cell.x, first_cell.y + 2)].symbol(), "中");
        assert_eq!(buffer[(first_cell.x + 2, first_cell.y + 2)].symbol(), "文");
        assert_eq!(buffer[(first_cell.x - 1, first_cell.y + 3)].symbol(), "+");

        let view = app.view_mut().unwrap();
        view.result.grid.columns = vec!["user_count".into()];
        view.result.grid.rows = vec![vec![Some("42".into())]];
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let shown = screen(&terminal);
        assert!(
            shown.contains("字段")
                && shown.contains("值")
                && shown.contains("user_count")
                && shown.contains("42")
        );
        assert!(
            app.hits
                .iter()
                .any(|(_, action)| matches!(action, Click::Detail(0, 0)))
        );

        app.view_mut().unwrap().result.grid.rows.clear();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let shown = screen(&terminal);
        assert!(shown.contains("user_count") && shown.contains("没有匹配的数据"));
        assert!(shown.contains("第 0 / 0 页"));

        let view = app.view_mut().unwrap();
        view.connected = true;
        view.result.receipt = Some(Receipt {
            affected: 1,
            state: ReceiptState::Pending,
        });
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert!(screen(&terminal).contains("写入成功 | 待提交"));
        assert!(
            app.hits
                .iter()
                .any(|(_, action)| matches!(action, Click::Rollback))
        );

        app.view_mut().unwrap().result.error = Some(Failure {
            summary: "未选择数据库".into(),
            detail: "MySQL 1046 · SQLSTATE 3D000\\nNo database selected".into(),
            hint: Some("执行 USE 库名。"),
        });
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let shown = screen(&terminal);
        assert!(shown.contains("未选择数据库") && shown.contains("错误详情"));
        assert!(!shown.contains("SQLSTATE"));
    }

    #[test]
    fn editor_has_a_separate_clickable_input_surface() {
        let config = Config {
            connections: vec![Profile {
                name: "test".into(),
                ..Profile::default()
            }],
        };
        let mut app = App::new(config, "connections.toml".into(), None).unwrap();
        app.focus = Focus::Editor;
        app.view_mut().unwrap().editor.insert_str("SHOW DATABASES;");
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let (input, _) = app
            .hits
            .iter()
            .find(|(_, action)| matches!(action, Click::Editor))
            .unwrap();
        let screen = terminal.backend().buffer();
        assert_eq!(screen[(input.x, input.y)].symbol(), "+");
        assert_eq!(screen[(input.x, input.y)].fg, ACCENT);
        assert_eq!(screen[(input.x + 2, input.y + 1)].symbol(), "S");
        assert_eq!(screen[(input.x + 2, input.y + 1)].bg, Color::Indexed(236));

        let input = *input;
        app.focus = Focus::Results;
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let screen = terminal.backend().buffer();
        assert_eq!(screen[(input.x, input.y)].fg, DIM);
        assert_eq!(screen[(input.x + 2, input.y + 1)].symbol(), "S");

        let mut compact = Terminal::new(TestBackend::new(40, 12)).unwrap();
        app.focus = Focus::Editor;
        compact.draw(|frame| draw(frame, &mut app)).unwrap();
        let (input, _) = app
            .hits
            .iter()
            .find(|(_, action)| matches!(action, Click::Editor))
            .unwrap();
        assert_eq!(
            compact.backend().buffer()[(input.x + 2, input.y)].symbol(),
            "S"
        );
    }

    #[test]
    fn query_actions_wrap_without_clipping_labels_or_coloring_the_top_bar() {
        let mut app = test_app();
        app.focus = Focus::Editor;
        let view = app.view_mut().unwrap();
        view.connected = true;
        view.browser_connected = true;
        view.editor.insert_str("SELECT '中文';");

        for width in [32, 66, 100] {
            let mut terminal = Terminal::new(TestBackend::new(width, 30)).unwrap();
            terminal.draw(|frame| draw(frame, &mut app)).unwrap();
            let shown = screen(&terminal);
            assert!(shown.contains("执行脚本 F5"));
            assert!(shown.contains("执行当前语句 Shift+F5"));
            assert!(shown.contains("清空 Alt+K"));
            assert!(shown.contains("SELECT '中文';"));

            let rect = |predicate: fn(&Click) -> bool| {
                app.hits
                    .iter()
                    .find_map(|(rect, click)| predicate(click).then_some(*rect))
                    .unwrap()
            };
            let run = rect(|click| matches!(click, Click::Run));
            let statement = rect(|click| matches!(click, Click::RunStatement));
            let sql = rect(|click| matches!(click, Click::Editor));
            let clear = rect(|click| matches!(click, Click::ClearEditor));
            assert_eq!(run.y == statement.y, width == 100);
            assert!(run.y < sql.y && statement.y < sql.y && clear.y >= sql.bottom());
            let buffer = terminal.backend().buffer();
            assert_eq!(buffer[(10, 0)].bg, Color::Reset);
            assert_eq!(buffer[(run.x + 1, run.y)].bg, SELECTION_BACKGROUND);
            assert_eq!(
                buffer[(statement.x + 1, statement.y)].bg,
                Color::Indexed(238)
            );
            assert_eq!(buffer[(sql.x, sql.y)].symbol(), "+");
        }
    }
}
