use crate::app::{
    App, Click, Confirmation, Detail, Field, Focus, Form, Modal, ReceiptState, SidebarItem, View,
};
use dbstride::{
    config::{Driver, seed_address},
    db::{Grid, Object, Row, Structure},
    query,
};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{
        Block, BorderType, Borders, Cell, Clear, Padding, Paragraph, Row as TableRow, Table, Wrap,
    },
};
use unicode_width::UnicodeWidthStr;

const ACCENT: Color = Color::Cyan;
const DIM: Color = Color::Gray;
const INPUT_BACKGROUND: Color = Color::Indexed(236);
const RESULT_HEADER: Style = Style::new()
    .fg(ACCENT)
    .bg(INPUT_BACKGROUND)
    .add_modifier(Modifier::BOLD);
const RESULT_STRIPE: Style = Style::new().fg(Color::White).bg(Color::Indexed(235));
const SELECTED: Style = Style::new().fg(Color::Black).bg(Color::Cyan);
type Hits = Vec<(Rect, Click)>;

pub fn draw(frame: &mut Frame, app: &mut App) {
    let area = frame.area();
    let mut hits = Vec::new();
    if area.width < 32 || area.height < 12 {
        frame.render_widget(
            Paragraph::new("请扩大终端窗口 · F10 退出").wrap(Wrap { trim: true }),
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
        Line::from(vec![
            Span::styled(" dbstride ", SELECTED),
            Span::raw(" F1 帮助 "),
        ]),
        top,
    );
    button_right(
        frame,
        top,
        "侧栏 Ctrl+B",
        true,
        false,
        Click::Collapse,
        &mut hits,
    );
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

    let [shortcuts, message] =
        Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).areas(footer);
    let text = if show_sidebar {
        "Tab 切换焦点  F2 新建  F3 编辑  F4 连接  F12 管理"
    } else {
        "Tab 切换焦点  F2 新建  F4 连接"
    };
    frame.render_widget(Line::styled(text, Style::default().fg(DIM)), shortcuts);
    button_right(
        frame,
        shortcuts,
        "F10 退出",
        true,
        false,
        Click::Quit,
        &mut hits,
    );
    if !app.notice.is_empty() {
        frame.render_widget(
            Line::styled(
                query::preview(&app.notice, usize::from(message.width)),
                Style::default().fg(Color::Yellow),
            ),
            message,
        );
    } else {
        frame.render_widget(
            Line::styled(
                "方向键移动  PgUp/PgDn 翻屏  Enter 查看完整内容",
                Style::default().fg(DIM),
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
        .border_style(Style::default().fg(if focused { ACCENT } else { DIM }))
}

fn sidebar(frame: &mut Frame, app: &mut App, area: Rect, hits: &mut Hits) {
    let border = panel("连接与对象", app.focus == Focus::Sidebar);
    let inside = border.inner(area);
    frame.render_widget(border, area);
    let items = app.sidebar_items();
    if items.is_empty() {
        frame.render_widget(
            Paragraph::new("F2 新建连接").style(Style::default().fg(DIM)),
            inside,
        );
        hits.push((line_area(inside, 0), Click::New));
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
                let address = query::preview(address, width.saturating_sub(6));
                let name_width = width.saturating_sub(address.width() + 5);
                let name_label = query::preview(name, name_width);
                let (symbol, color) = if app.is_connected(name) {
                    ("●", Color::Green)
                } else {
                    ("○", DIM)
                };
                (
                    Line::from(vec![
                        Span::styled(symbol, Style::new().fg(color).bg(Color::Black)),
                        Span::raw(format!(" {name_label} ({address})")),
                    ]),
                    app.active.as_ref() == Some(name),
                )
            }
            SidebarItem::Schema(name) => {
                let expanded = app.view().is_some_and(|view| view.expanded.contains(name));
                (
                    Line::raw(query::preview(
                        &format!("{} {name}", if expanded { "▾" } else { "▸" }),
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
                (
                    Line::raw(query::preview(&format!("  {}", object.name), width)),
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
        "新建 F2",
        true,
        false,
        Click::New,
        hits,
    );
    button(
        frame,
        line_area(actions, 1),
        "连接管理 F12",
        app.active.is_some(),
        false,
        Click::Manage,
        hits,
    );
    let driver = app.profile().map(|profile| profile.driver);
    let connected = app.view().is_some_and(|view| view.connected);
    match driver {
        Some(Driver::Mysql) => {
            button(
                frame,
                line_area(actions, 2),
                "刷新对象 F11",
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
                "浏览键 Ctrl+L",
                connected,
                false,
                Click::Filter,
                hits,
            );
        }
        None => {}
    }
}

fn draw_query(frame: &mut Frame, app: &mut App, area: Rect, hits: &mut Hits) {
    let editor_height = (area.height / 3)
        .clamp(7, 12)
        .min(area.height.saturating_sub(4));
    let [editor, results] =
        Layout::vertical([Constraint::Length(editor_height), Constraint::Min(3)]).areas(area);
    let focus = app.focus;
    let connected = app.view().is_some_and(|view| view.connected);
    let busy = app.busy();
    let driver = app.profile().map(|profile| profile.driver);
    let title = if driver == Some(Driver::Redis) {
        "Redis 命令"
    } else {
        "SQL 编辑器"
    };
    let endpoint = match (app.profile(), app.view()) {
        (Some(profile), Some(view)) => {
            let database = view.database.as_deref().unwrap_or(&profile.database);
            let context = if profile.cluster() {
                "集群 · DB 0".to_string()
            } else if profile.driver == Driver::Redis {
                format!(
                    "单机 · DB {}",
                    if database.is_empty() { "0" } else { database }
                )
            } else if database.is_empty() {
                "默认库".into()
            } else {
                database.into()
            };
            let mode = if !view.connected {
                " · 已断开"
            } else if profile.read_only {
                " · 客户端只读"
            } else {
                ""
            };
            format!(
                "{} / {context}{mode}{}",
                profile.name,
                if view.transaction {
                    " · 事务中"
                } else {
                    ""
                }
            )
        }
        _ => "未选择连接".into(),
    };
    let border = panel(title, false);
    let inside = border.inner(editor);
    frame.render_widget(border, editor);
    let [heading, input, controls] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .areas(inside);
    let mysql = driver == Some(Driver::Mysql);
    let left = if mysql {
        let left = button_right(
            frame,
            heading,
            "清空",
            app.view().is_some_and(|view| !view.editor.is_empty()),
            false,
            Click::ClearEditor,
            hits,
        );
        let checked = app.view().is_some_and(|view| view.autocommit);
        button_right(
            frame,
            left,
            if checked {
                "[x] 自动提交"
            } else {
                "[ ] 自动提交"
            },
            app.transaction_available(),
            false,
            Click::Autocommit,
            hits,
        )
    } else {
        heading
    };
    let left = if mysql && left.width < 20 {
        let (label, enabled, primary, action) = if busy {
            ("停止", app.cancellable(), false, Click::Stop)
        } else {
            ("F5", connected, true, Click::Run)
        };
        button_right(frame, left, label, enabled, primary, action, hits)
    } else {
        let left = button_right(
            frame,
            left,
            "停止等待",
            app.cancellable(),
            false,
            Click::Stop,
            hits,
        );
        button_right(
            frame,
            left,
            "执行 F5",
            connected && !busy,
            true,
            Click::Run,
            hits,
        )
    };
    frame.render_widget(
        Line::styled(
            query::preview(&endpoint, usize::from(left.width)),
            Style::default().fg(DIM),
        ),
        left,
    );
    let limit = app.view().map_or(20, |view| view.limit);
    let timeout = app.view().map_or(5, |view| view.timeout);
    let left = button_right(
        frame,
        controls,
        &format!("超时 {timeout}s"),
        !busy && app.active.is_some(),
        false,
        Click::Timeout,
        hits,
    );
    let left = button_right(
        frame,
        left,
        &format!("行数上限 {limit}"),
        !busy && app.active.is_some(),
        false,
        Click::Limit,
        hits,
    );
    if left.width >= 9 {
        button(
            frame,
            left,
            if left.width >= 18 {
                "补全 Ctrl+Space"
            } else {
                "补全"
            },
            app.active.is_some(),
            false,
            Click::Complete,
            hits,
        );
    }
    let input_style = Style::default().fg(Color::White).bg(INPUT_BACKGROUND);
    let input_box = Block::default()
        .borders(if input.height >= 3 {
            Borders::ALL
        } else {
            Borders::LEFT | Borders::RIGHT
        })
        .border_type(BorderType::Rounded)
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
                "输入 Redis 命令…"
            } else {
                "输入 SQL…"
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
        "F4 连接"
    } else {
        "F2 新建连接"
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
                    "正在查找…"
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
                Line::styled(query::preview(name, usize::from(line.width)), style),
                line,
            );
            hits.push((line, Click::Suggestion(index)));
        }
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
    let border = panel("", focused);
    let inside = border.inner(area);
    frame.render_widget(border, area);
    let result = view.shown_result();
    let has_footer =
        result.error.is_none() && (view.preview.is_some() || view.more_keys || result.truncated);
    let result_ready = if view.script.tabs.is_empty() {
        ready
    } else {
        !result.running
    };
    let [heading, body, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(u16::from(has_footer)),
    ])
    .areas(inside);
    if view.script.tabs.is_empty() {
        let title = view
            .preview
            .as_ref()
            .map_or_else(|| "查询结果".into(), |preview| preview.object.label());
        let action_width = if view.preview.is_some() { 11 } else { 0 };
        let title_width = heading
            .width
            .saturating_sub(action_width)
            .min((title.width() + 1) as u16);
        frame.render_widget(
            Line::styled(
                query::preview(&title, usize::from(title_width)),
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
                view.connected && ready,
                false,
                Click::Structure,
                hits,
            );
        }
    } else {
        draw_result_tabs(frame, view, heading, hits);
    }

    if has_footer {
        let mut left = footer;
        let page = view.preview.as_ref();
        if page.is_some_and(|preview| preview.next.is_some()) || view.more_keys {
            left = button_right(
                frame,
                left,
                "下一页",
                ready && view.connected,
                false,
                Click::Next,
                hits,
            );
        }
        if page.is_some_and(|preview| preview.pages.len() > 1) {
            left = button_right(
                frame,
                left,
                "上一页",
                ready && view.connected,
                false,
                Click::Previous,
                hits,
            );
        }
        let mut label = page.map_or_else(String::new, |preview| {
            format!("第 {} 页", preview.pages.len())
        });
        if result.truncated {
            if !label.is_empty() {
                label.push_str(" · ");
            }
            label.push_str("结果已截断");
        }
        frame.render_widget(
            Line::raw(query::preview(&label, usize::from(left.width))),
            left,
        );
    }

    let transaction_ready = ready && view.connected;
    let result = view.shown_result_mut();
    let pending = result
        .receipt
        .as_ref()
        .is_some_and(|receipt| receipt.state == ReceiptState::Pending);
    if let Some(error) = &result.error {
        if body.is_empty() {
            return;
        }
        let (error_area, partial) = if !result.grid.rows.is_empty() && body.height >= 5 {
            let [error, grid] =
                Layout::vertical([Constraint::Length(3), Constraint::Min(2)]).areas(body);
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
        draw_grid(
            frame,
            &result.grid,
            &mut result.cursor,
            partial,
            focused,
            hits,
        );
    } else if let Some(receipt) = &result.receipt {
        let summary = match receipt.state {
            ReceiptState::Complete => "执行成功",
            ReceiptState::Pending => "写入成功 · 待提交",
            ReceiptState::Committed => "写入成功 · 已提交",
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
        let [header, empty] =
            Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(body);
        draw_grid(
            frame,
            &result.grid,
            &mut result.cursor,
            header,
            focused,
            hits,
        );
        let message = if result_ready {
            "没有匹配的数据"
        } else {
            "正在读取结果…"
        };
        frame.render_widget(Line::styled(message, Style::default().fg(DIM)), empty);
    } else if result_ready
        && result.grid.columns.len() == 1
        && result.grid.rows.len() == 1
        && !result.truncated
    {
        draw_scalar(frame, &result.grid, body, focused, hits);
    } else {
        draw_grid(frame, &result.grid, &mut result.cursor, body, focused, hits);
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
            "›",
            end < tabs.len(),
            false,
            Click::ResultTab(end),
            hits,
        );
        area = button(
            frame,
            area,
            "‹",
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
            query::preview(&tab.command, 8),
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

fn draw_scalar(frame: &mut Frame, grid: &Grid, area: Rect, focused: bool, hits: &mut Hits) {
    if area.is_empty() {
        return;
    }
    let value = grid.rows[0]
        .first()
        .and_then(Option::as_deref)
        .unwrap_or("NULL");
    let field_width =
        (grid.columns[0].width().clamp(10, 24) as u16).min(area.width.saturating_sub(1) / 2);
    let value_width = (query::preview(value, 26).width().clamp(8, 26) as u16)
        .min(area.width.saturating_sub(field_width + 1));
    let header = TableRow::new(["字段", "值"]).style(RESULT_HEADER);
    let value_style = if focused {
        SELECTED
    } else {
        Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)
    };
    let row = TableRow::new([
        Cell::from(query::preview(&grid.columns[0], usize::from(field_width))),
        Cell::from(query::preview(value, usize::from(value_width))).style(value_style),
    ]);
    frame.render_widget(
        Table::new(
            [row],
            [
                Constraint::Length(field_width),
                Constraint::Length(value_width),
            ],
        )
        .header(header)
        .column_spacing(1),
        area,
    );
    if area.height >= 2 {
        hits.push((
            Rect::new(area.x + field_width + 1, area.y + 1, value_width, 1),
            Click::Detail(0, 0),
        ));
    }
}

fn draw_grid(
    frame: &mut Frame,
    grid: &Grid,
    cursor: &mut crate::app::Cursor,
    area: Rect,
    focused: bool,
    hits: &mut Hits,
) {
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
                .map(|value| query::preview(value, 26).width())
                .max()
                .unwrap_or(0);
            heading.width().max(width).clamp(4, 26) as u16
        })
        .collect::<Vec<_>>();
    cursor.row = cursor.row.min(grid.rows.len().saturating_sub(1));
    cursor.col = cursor.col.min(grid.columns.len() - 1);
    cursor.height = usize::from(area.height.saturating_sub(1)).max(1);
    cursor.left = cursor.left.min(cursor.col);
    let count = loop {
        let count = column_layout(&widths[cursor.left..], area.width).len();
        if cursor.left + count > cursor.col || cursor.left >= cursor.col {
            break count;
        }
        cursor.left += 1;
    };
    cursor.columns = count.max(1);
    cursor.ensure_visible();
    let layout = column_layout(&widths[cursor.left..], area.width);
    let header = grid
        .columns
        .iter()
        .skip(cursor.left)
        .zip(&layout)
        .map(|(name, width)| Cell::from(query::preview(name, usize::from(*width))));
    let rows = grid
        .rows
        .iter()
        .enumerate()
        .skip(cursor.top)
        .take(cursor.height)
        .map(|(row, values)| {
            let mut x = area.x;
            let y = area.y + 1 + (row - cursor.top) as u16;
            let cells = layout
                .iter()
                .enumerate()
                .map(|(index, width)| {
                    let column = cursor.left + index;
                    let value = values.get(column).and_then(Option::as_deref);
                    let style = if cursor.row == row && cursor.col == column && focused {
                        SELECTED
                    } else if value.is_none() {
                        Style::default().fg(DIM).add_modifier(Modifier::ITALIC)
                    } else {
                        Style::default()
                    };
                    if y < area.bottom() {
                        hits.push((Rect::new(x, y, *width, 1), Click::Detail(row, column)));
                    }
                    x += width + 1;
                    Cell::from(query::preview(value.unwrap_or("NULL"), usize::from(*width)))
                        .style(style)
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
    frame.render_widget(
        Table::new(rows, layout.iter().copied().map(Constraint::Length))
            .header(TableRow::new(header).style(RESULT_HEADER))
            .column_spacing(1),
        area,
    );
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
        Modal::Manage(selected) => {
            let area = dialog(frame, 46, 8, "连接管理", hits);
            for (index, label) in app.manage_items().into_iter().enumerate() {
                button(
                    frame,
                    line_area(area, index as u16 + 1),
                    label,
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
            };
            let area = dialog(frame, 48, 6, title, hits);
            frame.render_widget(
                Paragraph::new("Enter / Y 确认     Esc 返回").wrap(Wrap { trim: true }),
                area,
            );
        }
        Modal::Filter(prefix) => {
            let area = dialog(frame, 58, 7, "Redis 键名前缀", hits);
            frame.render_widget(
                Paragraph::new(vec![
                    Line::raw(query::safe_text(prefix, false)),
                    Line::styled("Enter 浏览 · Esc 返回", Style::default().fg(DIM)),
                ])
                .wrap(Wrap { trim: false }),
                area,
            );
        }
        Modal::Help => {
            let area = dialog(frame, 72, 18, "快捷键", hits);
            frame.render_widget(Paragraph::new(
                "Tab / Shift+Tab 切换区域\nF2 新建 · F3 编辑 · F4 连接 · F12 连接管理\nF5 执行 MySQL 脚本/选区或 Redis 命令 · Esc 停止等待\nShift+F5 执行当前 SQL · Ctrl+PgUp/PgDn 切换结果页签\nCtrl+T 切换 MySQL 自动提交\nCtrl+Space 补全 · ↑↓ 选择 · Enter/Tab 插入\nF6 切换行数上限 · F7 切换超时\nF8 表结构 · F9 下一页 · Shift+F9 上一页\nF11 刷新 MySQL 对象 · Ctrl+L 浏览 Redis 键\n方向键移动 · PgUp/PgDn 翻屏 · Enter 单元格详情\nCtrl+B 切换侧栏 · F10 退出")
                .wrap(Wrap { trim: false }), area);
        }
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
                query::preview(&label, usize::from(label_width)),
                label_style,
            ),
            Rect {
                width: label_width,
                ..row
            },
        );
        hits.push((row, Click::FormField(index)));
        let value_area = right_of(row, label_width);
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
            draw_form_input(frame, form, field, value_area, focused);
        }
    }
    let message = if form.notice.is_empty() {
        "Tab/↑↓ 选字段 · ←/→ 或空格切换选项 · F2 保存"
    } else {
        &form.notice
    };
    frame.render_widget(
        Paragraph::new(query::safe_text(message, false))
            .wrap(Wrap { trim: false })
            .style(Style::default().fg(DIM)),
        notice,
    );
    let remaining = button_right(frame, controls, "保存 F2", !busy, true, Click::Save, hits);
    button_right(
        frame,
        remaining,
        "测试连接 F5",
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
        "{} · {}结构",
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
    frame.render_widget(
        Line::styled("方向键滚动 · Esc 关闭", Style::default().fg(DIM)),
        hints,
    );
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
        Cell::from(query::preview(name, usize::from(*width)))
            .style(Style::default().fg(ACCENT).add_modifier(Modifier::BOLD))
    }));
    let capacity = usize::from(area.height.saturating_sub(1));
    let start = usize::from(scroll).min(rows.len().saturating_sub(capacity));
    let rows = rows.iter().skip(start).take(capacity).map(|row| {
        TableRow::new(row.iter().skip(left).zip(&layout).map(|(value, width)| {
            query::preview(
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
    let [buttons, body] = Layout::vertical([
        Constraint::Length(u16::from(detail.json.is_some())),
        Constraint::Min(1),
    ])
    .areas(area);
    if detail.json.is_some() {
        let right = button(
            frame,
            buttons,
            "格式化 JSON",
            true,
            detail.formatted,
            Click::Format,
            hits,
        );
        button(
            frame,
            right,
            "原始内容",
            true,
            !detail.formatted,
            Click::Raw,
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
        .border_style(Style::default().fg(ACCENT));
    let inner = border.inner(area);
    frame.render_widget(border, area);
    let [heading, body] =
        Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(inner);
    let left = button_right(frame, heading, "Esc 关闭", true, false, Click::Close, hits);
    frame.render_widget(
        Line::styled(
            query::preview(title, usize::from(left.width)),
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

fn button(
    frame: &mut Frame,
    area: Rect,
    label: &str,
    enabled: bool,
    primary: bool,
    action: Click,
    hits: &mut Hits,
) -> Rect {
    if area.is_empty() {
        return area;
    }
    let width = (label.width() as u16 + 2).min(area.width);
    let block = Rect { width, ..area };
    let style = if !enabled {
        Style::default().fg(DIM)
    } else if primary {
        SELECTED
    } else {
        Style::default().fg(ACCENT).add_modifier(Modifier::REVERSED)
    };
    frame.render_widget(
        Line::styled(
            query::preview(&format!(" {label} "), usize::from(width)),
            style,
        ),
        block,
    );
    if enabled {
        hits.push((block, action));
    }
    right_of(area, width.saturating_add(1))
}

fn button_right(
    frame: &mut Frame,
    area: Rect,
    label: &str,
    enabled: bool,
    primary: bool,
    action: Click,
    hits: &mut Hits,
) -> Rect {
    if area.is_empty() {
        return area;
    }
    let width = (label.width() as u16 + 2).min(area.width);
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
    fn sidebar_shows_host_and_uses_connection_status_for_indicator() {
        let mut app = test_app();
        app.config.connections[0].host = "10.1.2.3".into();
        app.config.connections.push(Profile {
            name: "redis".into(),
            driver: Driver::Redis,
            seeds: vec!["[2001:db8::1]:6379".into()],
            ..Profile::default()
        });
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert!(!app.busy());
        assert!(screen(&terminal).contains("○ mysql (10.1.2.3)"));
        let row = app
            .hits
            .iter()
            .find(|(_, action)| matches!(action, Click::Sidebar(SidebarItem::Profile(_))))
            .unwrap()
            .0;

        app.view_mut().unwrap().connected = true;
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert!(screen(&terminal).contains("● mysql (10.1.2.3)"));
        assert!(screen(&terminal).contains("○ redis (2001:db8::1)"));
        assert_eq!(terminal.backend().buffer()[(row.x, row.y)].fg, Color::Green);

        app.view_mut().unwrap().connected = false;
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert!(screen(&terminal).contains("○ mysql (10.1.2.3)"));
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
        assert_eq!(run.y, checkbox.y);
        assert!(checkbox.x > run.right());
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
            Color::Cyan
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
        view.result.grid.rows = vec![vec![Some("app".into())], vec![Some("sys".into())]];
        view.result.status = "2 行".into();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let shown = screen(&terminal);
        assert!(shown.contains("Database") && shown.contains("sys"));
        assert!(!shown.contains("2 行"));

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

        let view = app.view_mut().unwrap();
        view.connected = true;
        view.result.receipt = Some(Receipt {
            affected: 1,
            state: ReceiptState::Pending,
        });
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert!(screen(&terminal).contains("写入成功 · 待提交"));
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
        assert_eq!(screen[(input.x, input.y)].symbol(), "╭");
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
}
