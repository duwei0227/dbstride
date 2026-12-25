use crossterm::event::{
    Event as Input, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
};
use dbstride::{
    config::{self, Config, Driver, Password, Profile},
    db::{
        Action, CellChange, EditColumn, EditConflict, EditResult, EditTarget, Failure, Grid,
        Object, Outcome, Pending, ResultPages, Row, SessionKind, SqlPagination, Structure,
        TransactionAction, Update, Worker,
    },
    query,
};
use ratatui::layout::Rect;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    time::Instant,
};
use tui_textarea::{CursorMove, TextArea};

const MIN_QUERY_EDITOR_HEIGHT: u16 = 5;
pub const MIN_QUERY_RESULTS_HEIGHT: u16 = 4;
const DEFAULT_QUERY_RESULTS_HEIGHT: u16 = 12;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Sidebar,
    Editor,
    Results,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ConnectionStatus {
    Disconnected,
    BrowserOnly,
    EditorOnly,
    Connected,
}

impl ConnectionStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Disconnected => "未连接",
            Self::BrowserOnly => "仅浏览",
            Self::EditorOnly => "仅执行",
            Self::Connected => "已连接",
        }
    }
}

#[derive(Clone)]
pub enum SidebarItem {
    Profile(String),
    Schema(String),
    Object(Object),
}

impl SidebarItem {
    pub fn matches(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Profile(a), Self::Profile(b)) | (Self::Schema(a), Self::Schema(b)) => a == b,
            (Self::Object(a), Self::Object(b)) => a == b,
            _ => false,
        }
    }
}

#[derive(Clone)]
pub enum Click {
    Sidebar(SidebarItem),
    Editor,
    QueryDivider,
    New,
    Edit,
    Connect,
    Manage,
    Run,
    RunStatement,
    ResultTab(usize),
    Autocommit,
    ClearEditor,
    ConfirmAutocommit,
    Commit,
    Rollback,
    ErrorDetails,
    EditCell,
    EditDetail(usize, usize),
    EditNull,
    SaveCell,
    ReviewEdits,
    SaveEdits,
    ConfirmEdits,
    ViewEditChange(usize),
    DiscardEdits,
    UseCurrentValue,
    Stop,
    Complete,
    Limit,
    Timeout,
    Structure,
    Next,
    Previous,
    Filter,
    Refresh,
    Collapse,
    Help,
    Quit,
    FormField(usize),
    FormChoice { row: usize, option: usize },
    TogglePassword(usize),
    Test,
    Save,
    Close,
    ConfirmAction,
    ManageItem(usize),
    Format,
    Raw,
    Detail(usize, usize),
    Scroll(ScrollAxis, usize),
    ScrollTrack(ScrollTrack),
    Suggestion(usize),
}

impl Click {
    pub fn shortcut(&self) -> &'static str {
        match self {
            Self::Help => "F1",
            Self::New | Self::Save => "F2",
            Self::Edit => "F3",
            Self::Connect => "F4",
            Self::Run | Self::Test => "F5",
            Self::RunStatement => "Shift+F5",
            Self::Limit => "F6",
            Self::Timeout => "F7",
            Self::Structure => "F8",
            Self::Next => "F9",
            Self::Previous => "Shift+F9",
            Self::Quit => "F10",
            Self::Refresh => "F11",
            Self::Manage => "F12",
            Self::Stop | Self::Close => "Esc",
            Self::Complete => "Ctrl+Space",
            Self::Collapse => "Ctrl+B",
            Self::Filter => "Ctrl+L",
            Self::Autocommit => "Ctrl+T",
            Self::ClearEditor => "Alt+K",
            Self::Commit => "Alt+C",
            Self::Rollback => "Alt+R",
            Self::ReviewEdits => "Alt+V",
            Self::DiscardEdits => "Alt+D",
            Self::EditNull => "Alt+0",
            Self::TogglePassword(_) => "Alt+P",
            Self::SaveCell | Self::SaveEdits => "Ctrl+S",
            Self::ErrorDetails => "Ctrl+E",
            Self::EditCell | Self::EditDetail(..) => "E",
            Self::ConfirmAction
            | Self::ConfirmEdits
            | Self::ConfirmAutocommit
            | Self::UseCurrentValue => "Enter",
            Self::Format => "J",
            Self::Raw => "R",
            _ => "",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ScrollAxis {
    Horizontal,
    Vertical,
}

impl ScrollAxis {
    fn coordinate(self, x: u16, y: u16) -> u16 {
        match self {
            Self::Horizontal => x,
            Self::Vertical => y,
        }
    }
}

#[derive(Clone, Copy)]
pub struct ScrollTrack {
    pub axis: ScrollAxis,
    pub area: Rect,
    pub thumb_length: u16,
    pub offset: usize,
    pub max_offset: usize,
}

impl ScrollTrack {
    fn travel(self) -> usize {
        usize::from(self.axis.coordinate(self.area.width, self.area.height) - self.thumb_length)
    }

    pub fn thumb(self) -> Rect {
        let start = ((self.offset * self.travel() + self.max_offset / 2) / self.max_offset) as u16;
        match self.axis {
            ScrollAxis::Horizontal => Rect::new(
                self.area.x + start,
                self.area.y,
                self.thumb_length,
                self.area.height,
            ),
            ScrollAxis::Vertical => Rect::new(
                self.area.x,
                self.area.y + start,
                self.area.width,
                self.thumb_length,
            ),
        }
    }

    fn offset_at(self, pointer: u16, grab_offset: u16) -> usize {
        let start = usize::from(
            pointer
                .saturating_sub(self.axis.coordinate(self.area.x, self.area.y))
                .saturating_sub(grab_offset),
        );
        let travel = self.travel();
        (start.min(travel) * self.max_offset + travel / 2) / travel
    }
}

#[derive(Clone, Copy)]
struct ScrollDrag {
    track: ScrollTrack,
    grab_offset: u16,
    origin_pointer: u16,
    origin_offset: usize,
}

#[derive(Default)]
pub struct Cursor {
    pub row: usize,
    pub col: usize,
    pub top: usize,
    pub left: usize,
    pub height: usize,
    pub columns: usize,
    pub cell_width: usize,
}

impl Cursor {
    pub fn move_by(&mut self, dy: isize, dx: isize, rows: usize, cols: usize) {
        self.row = self
            .row
            .saturating_add_signed(dy)
            .min(rows.saturating_sub(1));
        self.col = self
            .col
            .saturating_add_signed(dx)
            .min(cols.saturating_sub(1));
        self.ensure_visible();
    }

    pub fn ensure_visible(&mut self) {
        self.top = self
            .top
            .min(self.row)
            .max(self.row.saturating_sub(self.height.max(1) - 1));
        self.left = self
            .left
            .min(self.col)
            .max(self.col.saturating_sub(self.columns.max(1) - 1));
    }
}

pub struct Preview {
    pub object: Object,
    pub pages: Vec<Option<String>>,
    pub next: Option<String>,
    pub has_next: bool,
    pub total_pages: Option<usize>,
    pub total_rows: Option<usize>,
}

pub struct Receipt {
    pub affected: u64,
    pub state: ReceiptState,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ReceiptState {
    Complete,
    Pending,
    Committed,
    RolledBack,
    Unknown,
}

#[derive(Default)]
pub struct QueryResult {
    pub grid: Grid,
    pub cursor: Cursor,
    pub status: String,
    pub receipt: Option<Receipt>,
    pub error: Option<Failure>,
    pub truncated: bool,
    pub elapsed_ms: Option<u128>,
    pub total_rows: Option<usize>,
    pub reached_default_limit: Option<usize>,
    pub running: bool,
    pub counting: bool,
    pub pages: Option<Box<ResultPages>>,
    pub sql_pagination: Option<SqlPagination>,
    pub page_index: usize,
    pub key_scan: bool,
    pub edits: ResultEdits,
}

#[derive(Default)]
pub struct ResultEdits {
    pub target: Option<Box<EditTarget>>,
    pub drafts: Vec<CellChange>,
    pub applied: Vec<CellChange>,
    pub inline: Option<CellEditor>,
    pub status: String,
    stale: bool,
    saved: Vec<CellChange>,
}

impl ResultEdits {
    pub fn editable_column(&self, row: &Row, column: usize) -> Option<&EditColumn> {
        let target = self.target.as_ref()?;
        if self.stale
            || target.keys.is_empty()
            || row.get(column).is_none()
            || target
                .keys
                .iter()
                .any(|&index| row.get(index).is_none_or(Option::is_none))
        {
            return None;
        }
        if self.value(row, column).0.is_some_and(|value| {
            value
                .chars()
                .any(|ch| ch.is_control() && !matches!(ch, '\r' | '\n' | '\t'))
        }) {
            return None;
        }
        target.columns.get(column)?.as_ref()
    }

    pub fn can_save(&self) -> bool {
        !self.stale && self.target.is_some() && !self.drafts.is_empty() && self.applied.is_empty()
    }

    fn set_target(&mut self, target: Option<Box<EditTarget>>) {
        if self.target == target {
            return;
        }
        if self.unsettled() {
            self.stale = true;
            self.status = "表结构已变化，请放弃草稿后重新查询".into();
        } else {
            self.saved.clear();
            self.target = target;
        }
    }

    pub fn value<'a>(&'a self, row: &'a Row, column: usize) -> (Option<&'a str>, bool) {
        if let Some(target) = self.target.as_ref() {
            for (changes, pending) in [
                (&self.drafts, true),
                (&self.applied, true),
                (&self.saved, false),
            ] {
                if let Some(change) = changes.iter().find(|change| {
                    change.column == column
                        && change.key.len() == target.keys.len()
                        && target
                            .keys
                            .iter()
                            .zip(&change.key)
                            .all(|(&index, value)| row.get(index) == Some(value))
                }) {
                    return (change.after.as_deref(), pending);
                }
            }
        }
        (row.get(column).and_then(Option::as_deref), false)
    }

    fn key(&self, row: &Row) -> Option<Row> {
        self.target
            .as_ref()?
            .keys
            .iter()
            .map(|&index| row.get(index).cloned())
            .collect()
    }

    fn unsettled(&self) -> bool {
        self.inline.is_some() || !self.drafts.is_empty() || !self.applied.is_empty()
    }

    fn remember(&mut self, change: CellChange) {
        if let Some(existing) = self.saved.iter_mut().find(|item| same_cell(item, &change)) {
            *existing = change;
        } else {
            self.saved.push(change);
        }
    }

    fn settle(&mut self, state: ReceiptState) {
        if self.applied.is_empty() {
            return;
        }
        let changes = std::mem::take(&mut self.applied);
        self.status = match state {
            ReceiptState::Committed => {
                for change in changes {
                    self.remember(change);
                }
                if self.stale {
                    "已保存并提交 · 结果已过期，请重新查询"
                } else {
                    "已保存并提交"
                }
            }
            ReceiptState::RolledBack => {
                self.stale = true;
                "已回滚修改 · 结果已过期，请重新查询"
            }
            _ => {
                self.stale = true;
                "事务结果未知，请重新查询"
            }
        }
        .into();
    }
}

fn same_cell(left: &CellChange, right: &CellChange) -> bool {
    left.column == right.column && left.key == right.key
}

pub struct CellEditor {
    pub row: usize,
    pub col: usize,
    pub title: String,
    pub kind: String,
    pub nullable: bool,
    pub null: bool,
    pub formatted: bool,
    pub input: TextArea<'static>,
    pub error: String,
    key: Row,
    json_source: Option<(String, String)>,
}

impl CellEditor {
    fn text(&self) -> String {
        self.input.lines().join("\n")
    }

    fn replace_text(&mut self, text: &str) {
        self.input = TextArea::new(text.split('\n').map(str::to_owned).collect());
        self.input
            .set_cursor_line_style(ratatui::style::Style::default());
        self.input.move_cursor(CursorMove::End);
    }

    fn format_json(&mut self, formatted: bool) {
        if self.kind != "json" || self.null || self.formatted == formatted {
            return;
        }
        let text = self.text();
        match serde_json::from_str::<serde_json::Value>(&text) {
            Ok(value) => {
                let replacement = if formatted {
                    let pretty =
                        serde_json::to_string_pretty(&value).expect("JSON value serializes");
                    self.json_source = Some((text, pretty.clone()));
                    pretty
                } else if let Some((raw, pretty)) = &self.json_source
                    && pretty == &text
                {
                    raw.clone()
                } else {
                    value.to_string()
                };
                self.replace_text(&replacement);
                self.formatted = formatted;
                self.error.clear();
            }
            Err(_) => self.error = "JSON 格式有误，请先修正".into(),
        }
    }

    fn input(&mut self, key: KeyEvent) {
        if self.input.input(key) {
            self.null = false;
            self.error.clear();
        }
    }

    fn paste(&mut self, text: &str) {
        let text: String = text
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .chars()
            .filter(|ch| !ch.is_control() || matches!(ch, '\n' | '\t'))
            .collect();
        if !text.is_empty() {
            self.input.insert_str(text);
            self.null = false;
            self.error.clear();
        }
    }
}

pub struct ResultTab {
    pub command: String,
    pub result: QueryResult,
}

#[derive(Default)]
pub struct ScriptResults {
    pub tabs: Vec<ResultTab>,
    pub selected: usize,
    remaining: VecDeque<String>,
}

pub struct View {
    pub editor: TextArea<'static>,
    pub result: QueryResult,
    pub script: ScriptResults,
    pub objects: Vec<Object>,
    pub expanded: HashSet<String>,
    pub connected: bool,
    pub browser_connected: bool,
    pub transaction: bool,
    pub autocommit: bool,
    pub database: Option<String>,
    pub limit: usize,
    pub timeout: u64,
    pub preview: Option<Preview>,
    pub more_keys: bool,
    pub prefix: String,
}

impl Default for View {
    fn default() -> Self {
        let mut editor = TextArea::default();
        editor
            .set_selection_style(ratatui::style::Style::default().bg(ratatui::style::Color::Blue));
        editor.set_cursor_line_style(ratatui::style::Style::default());
        Self {
            editor,
            result: QueryResult {
                status: "请选择连接".into(),
                ..QueryResult::default()
            },
            script: ScriptResults::default(),
            objects: Vec::new(),
            expanded: HashSet::new(),
            connected: false,
            browser_connected: false,
            transaction: false,
            autocommit: false,
            database: None,
            limit: 20,
            timeout: query::DEFAULT_TIMEOUT,
            preview: None,
            more_keys: false,
            prefix: String::new(),
        }
    }
}

impl View {
    pub fn editor_selection(&self) -> Option<((usize, usize), (usize, usize))> {
        self.editor
            .selection_range()
            .filter(|(start, end)| start != end)
    }

    pub fn connection_status(&self) -> ConnectionStatus {
        match (self.browser_connected, self.connected) {
            (false, false) => ConnectionStatus::Disconnected,
            (true, false) => ConnectionStatus::BrowserOnly,
            (false, true) => ConnectionStatus::EditorOnly,
            (true, true) => ConnectionStatus::Connected,
        }
    }

    pub fn shown_result(&self) -> &QueryResult {
        self.script
            .tabs
            .get(self.script.selected)
            .map_or(&self.result, |tab| &tab.result)
    }

    pub fn shown_total_rows(&self) -> Option<usize> {
        let result = self.shown_result();
        if result.edits.stale {
            return None;
        }
        if let Some(page) = &result.sql_pagination {
            Some(page.total_rows)
        } else if let Some(preview) = &self.preview {
            preview.total_rows
        } else if result.key_scan || result.truncated {
            None
        } else {
            result.total_rows.or(Some(result.grid.rows.len()))
        }
    }

    pub fn shown_result_mut(&mut self) -> &mut QueryResult {
        self.script
            .tabs
            .get_mut(self.script.selected)
            .map_or(&mut self.result, |tab| &mut tab.result)
    }

    fn job_result(&mut self, purpose: &Purpose) -> &mut QueryResult {
        match purpose {
            Purpose::Sql(index)
            | Purpose::SqlPage { tab: index, .. }
            | Purpose::EditCells(Some(index)) => &mut self.script.tabs[*index].result,
            _ => &mut self.result,
        }
    }

    fn unsettled_edits(&self) -> bool {
        self.result.edits.unsettled()
            || self
                .script
                .tabs
                .iter()
                .any(|tab| tab.result.edits.unsettled())
    }

    pub fn applied_edits(&self) -> bool {
        !self.result.edits.applied.is_empty()
            || self
                .script
                .tabs
                .iter()
                .any(|tab| !tab.result.edits.applied.is_empty())
    }

    fn settle_receipts(&mut self, state: ReceiptState) {
        for result in std::iter::once(&mut self.result)
            .chain(self.script.tabs.iter_mut().map(|tab| &mut tab.result))
        {
            if let Some(receipt) = &mut result.receipt
                && receipt.state == ReceiptState::Pending
            {
                receipt.state = state;
            }
            result.edits.settle(state);
        }
    }
}

pub struct Detail {
    pub title: String,
    pub raw: String,
    pub json: Option<String>,
    pub formatted: bool,
    pub scroll: u16,
    pub edit: Option<(usize, usize)>,
    review: Option<(bool, usize)>,
}

pub enum Modal {
    Form(Box<Form>),
    Structure {
        object: Object,
        data: Structure,
        scroll: u16,
        left: usize,
    },
    Detail(Detail),
    CellEditor(Box<CellEditor>),
    ReviewEdits {
        confirm: bool,
        scroll: usize,
    },
    EditConflict(Box<EditConflict>),
    ConfirmEditCommit,
    Manage(usize),
    EnableAutocommit {
        confirm: bool,
    },
    Confirm(Confirmation),
    Filter(String),
    Help {
        scroll: u16,
    },
}

#[derive(Clone, Copy)]
pub enum Confirmation {
    Remove,
    Credentials,
    Disconnect,
    Exit,
}

#[derive(Clone, Copy)]
pub enum Field {
    Name,
    Driver,
    Cluster,
    Host,
    Port,
    Seeds,
    Database,
    Username,
    Password,
    Remember,
    ReadOnly,
    Tls,
    Ca,
}

impl Field {
    pub fn label(self, driver: Driver) -> &'static str {
        match self {
            Self::Name => "名称",
            Self::Driver => "数据库类型",
            Self::Cluster => "Redis 模式",
            Self::Host => "主机",
            Self::Port => "端口",
            Self::Seeds => "种子节点",
            Self::Database if driver == Driver::Redis => "逻辑库",
            Self::Database => "默认库",
            Self::Username => "用户名",
            Self::Password => "密码",
            Self::Remember => "保存密码",
            Self::ReadOnly => "客户端只读",
            Self::Tls => "TLS",
            Self::Ca => "CA 文件",
        }
    }

    pub fn choices(self) -> Option<[&'static str; 2]> {
        match self {
            Self::Driver => Some(["MySQL", "Redis"]),
            Self::Cluster => Some(["单机", "集群"]),
            Self::Remember | Self::ReadOnly | Self::Tls => Some(["关", "开"]),
            _ => None,
        }
    }
}

pub struct Form {
    pub original: Option<String>,
    pub profile: Profile,
    pub port: String,
    pub seeds: String,
    pub ca: String,
    pub secret: Password,
    pub password_visible: bool,
    pub remember: bool,
    pub cluster: bool,
    pub selected: usize,
    pub notice: String,
    cursor: usize,
    other_port: String,
    other_database: String,
}

impl Form {
    fn new(profile: Option<&Profile>) -> Self {
        let default = Profile::default();
        let original = profile.map(|profile| profile.name.clone());
        let mut profile = profile.unwrap_or(&default).clone();
        let port = profile
            .port
            .take()
            .map(|port| port.to_string())
            .unwrap_or_default();
        Self {
            original,
            cursor: profile.name.len(),
            port,
            seeds: profile.seeds.join(", "),
            ca: profile
                .ca_file
                .as_ref()
                .map(|path| path.display().to_string())
                .unwrap_or_default(),
            secret: Password::default(),
            password_visible: false,
            remember: profile.password.is_some() || profile.credential_ref.is_some(),
            cluster: profile.cluster(),
            profile,
            selected: 0,
            notice: String::new(),
            other_port: String::new(),
            other_database: String::new(),
        }
    }

    pub fn fields(&self) -> Vec<Field> {
        let mut fields = vec![Field::Name, Field::Driver];
        if self.profile.driver == Driver::Redis {
            fields.push(Field::Cluster);
        }
        if self.profile.driver == Driver::Redis && self.cluster {
            fields.push(Field::Seeds);
        } else {
            fields.extend([Field::Host, Field::Port, Field::Database]);
        }
        fields.extend([
            Field::Username,
            Field::Password,
            Field::Remember,
            Field::ReadOnly,
            Field::Tls,
        ]);
        if self.profile.tls {
            fields.push(Field::Ca);
        }
        fields
    }

    pub fn value(&self, field: Field) -> String {
        match field {
            Field::Name => self.profile.name.clone(),
            Field::Host => self.profile.host.clone(),
            Field::Port => self.port.clone(),
            Field::Seeds => self.seeds.clone(),
            Field::Database => self.profile.database.clone(),
            Field::Username => self.profile.username.clone(),
            Field::Password if self.password_visible => self.secret.to_string(),
            Field::Password => "*".repeat(self.secret.chars().count()),
            Field::Ca => self.ca.clone(),
            _ => String::new(),
        }
    }

    pub fn placeholder(&self, field: Field) -> String {
        match field {
            Field::Host => "默认 127.0.0.1".into(),
            Field::Port => format!("默认 {}", self.profile.port()),
            Field::Seeds => "host:port，用逗号分隔".into(),
            Field::Database if self.profile.driver == Driver::Redis => "默认 0".into(),
            Field::Password
                if self.profile.password.is_some()
                    || self.profile.credential_ref.is_some()
                    || self.profile.password_env.is_some() =>
            {
                "留空保留原密码".into()
            }
            _ => String::new(),
        }
    }

    pub fn choice(&self, field: Field) -> usize {
        usize::from(match field {
            Field::Driver => self.profile.driver == Driver::Redis,
            Field::Cluster => self.cluster,
            Field::Remember => self.remember,
            Field::ReadOnly => self.profile.read_only,
            Field::Tls => self.profile.tls,
            _ => false,
        })
    }

    fn choose(&mut self, field: Field, option: usize) {
        let enabled = option == 1;
        match field {
            Field::Driver if option != self.choice(field) => {
                self.profile.driver = if enabled {
                    Driver::Redis
                } else {
                    Driver::Mysql
                };
                std::mem::swap(&mut self.port, &mut self.other_port);
                std::mem::swap(&mut self.profile.database, &mut self.other_database);
            }
            Field::Cluster => self.cluster = enabled,
            Field::Remember => self.remember = enabled,
            Field::ReadOnly => self.profile.read_only = enabled,
            Field::Tls => self.profile.tls = enabled,
            _ => {}
        }
    }

    fn select(&mut self, index: usize) {
        if let Some(&field) = self.fields().get(index)
            && self.selected != index
        {
            self.selected = index;
            self.cursor = self.text_field(field).map_or(0, |text| text.len());
        }
    }

    pub fn cursor_column(&self, field: Field, value: &str) -> usize {
        use unicode_width::UnicodeWidthStr;
        match field {
            Field::Password if !self.password_visible => self.secret[..self.cursor].chars().count(),
            _ => query::safe_text(value.get(..self.cursor).unwrap_or(value), false).width(),
        }
    }

    fn build(&self) -> anyhow::Result<Profile> {
        let mut profile = self.profile.clone();
        profile.name = profile.name.trim().into();
        profile.host = profile.host.trim().into();
        profile.database = profile.database.trim().into();
        profile.username = profile.username.trim().into();
        profile.port = if self.port.trim().is_empty() {
            None
        } else {
            Some(self.port.trim().parse()?)
        };
        profile.seeds = if profile.driver == Driver::Redis && self.cluster {
            let seeds: Vec<String> = self
                .seeds
                .split(',')
                .map(str::trim)
                .filter(|node| !node.is_empty())
                .map(str::to_owned)
                .collect();
            anyhow::ensure!(!seeds.is_empty(), "请至少填写一个种子节点");
            profile.database = "0".into();
            profile.host.clear();
            profile.port = None;
            seeds
        } else {
            Vec::new()
        };
        profile.ca_file =
            (!self.ca.trim().is_empty() && profile.tls).then(|| PathBuf::from(self.ca.trim()));
        Config {
            connections: vec![profile.clone()],
        }
        .validate()?;
        Ok(profile)
    }

    fn input(&mut self, key: KeyEvent) {
        let field = self.fields()[self.selected];
        if field.choices().is_some() {
            let option = match key.code {
                KeyCode::Left | KeyCode::Home => 0,
                KeyCode::Right | KeyCode::End => 1,
                KeyCode::Enter | KeyCode::Char(' ') => 1 - self.choice(field),
                _ => return,
            };
            self.choose(field, option);
            return;
        }
        let mut cursor = self.cursor;
        if let Some(text) = self.text_field(field) {
            let previous = text[..cursor]
                .char_indices()
                .next_back()
                .map_or(0, |(index, _)| index);
            let next = cursor + text[cursor..].chars().next().map_or(0, char::len_utf8);
            match key.code {
                KeyCode::Left => cursor = previous,
                KeyCode::Right => cursor = next,
                KeyCode::Home => cursor = 0,
                KeyCode::End => cursor = text.len(),
                KeyCode::Backspace => {
                    text.replace_range(previous..cursor, "");
                    cursor = previous;
                }
                KeyCode::Delete => text.replace_range(cursor..next, ""),
                KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    if matches!(field, Field::Password) {
                        use zeroize::Zeroize;
                        text.zeroize();
                    } else {
                        text.clear();
                    }
                    cursor = 0;
                }
                KeyCode::Char(ch)
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                        && !ch.is_control() =>
                {
                    text.insert(cursor, ch);
                    cursor += ch.len_utf8();
                }
                _ => {}
            }
        }
        self.cursor = cursor;
    }
    fn text_field(&mut self, field: Field) -> Option<&mut String> {
        Some(match field {
            Field::Name => &mut self.profile.name,
            Field::Host => &mut self.profile.host,
            Field::Port => &mut self.port,
            Field::Seeds => &mut self.seeds,
            Field::Database => &mut self.profile.database,
            Field::Username => &mut self.profile.username,
            Field::Password => &mut self.secret,
            Field::Ca => &mut self.ca,
            _ => return None,
        })
    }

    fn paste(&mut self, text: String) {
        let field = self.fields()[self.selected];
        let mut text = Password::new(text);
        text.retain(|ch| !ch.is_control());
        let cursor = self.cursor;
        if let Some(value) = self.text_field(field) {
            value.insert_str(cursor, &text);
            self.cursor += text.len();
        }
    }
}

pub struct Completion {
    pub prefix: String,
    pub position: (usize, usize),
    pub values: Vec<String>,
    pub selected: usize,
    pub quote_redis: bool,
}

enum Purpose {
    Connect,
    BrowserConnect,
    Test,
    Disconnect,
    BrowserDisconnect,
    Objects,
    Query,
    Sql(usize),
    SqlPage {
        tab: usize,
        index: usize,
        grid: Grid,
    },
    EditCells(Option<usize>),
    Transaction(TransactionAction),
    Preview,
    Structure(Object),
    Scan,
    Suggest,
}

impl Purpose {
    fn session_kind(&self) -> SessionKind {
        match self {
            Self::BrowserConnect
            | Self::BrowserDisconnect
            | Self::Objects
            | Self::Structure(_)
            | Self::Preview
            | Self::Scan
            | Self::Suggest => SessionKind::Browser,
            _ => SessionKind::Editor,
        }
    }
}

struct Job {
    owner: String,
    purpose: Purpose,
    pending: Pending,
    started: Instant,
}

pub struct App {
    pub path: PathBuf,
    pub config: Config,
    pub active: Option<String>,
    views: HashMap<String, View>,
    secrets: HashMap<String, Password>,
    worker: Worker,
    job: Option<Job>,
    pub focus: Focus,
    pub sidebar: bool,
    pub selected: Option<SidebarItem>,
    pub sidebar_top: usize,
    pub modal: Option<Modal>,
    pub completion: Option<Completion>,
    pub hits: Vec<(Rect, Click)>,
    pub notice: String,
    pub exit: bool,
    last_cell_click: Option<(usize, usize, Instant)>,
    scroll_drag: Option<ScrollDrag>,
    pub query_area: Rect,
    editor_height_override: Option<u16>,
    resizing_query: bool,
}

impl App {
    pub fn query_editor_height(&self) -> u16 {
        let height = self.query_area.height;
        let original = (height / 3).clamp(7, 12);
        let results_height =
            (height / 2).clamp(MIN_QUERY_RESULTS_HEIGHT, DEFAULT_QUERY_RESULTS_HEIGHT);
        let default = (original * 2).min(height.saturating_sub(results_height));
        self.clamp_query_editor_height(self.editor_height_override.unwrap_or(default))
    }

    fn clamp_query_editor_height(&self, height: u16) -> u16 {
        height.clamp(
            MIN_QUERY_EDITOR_HEIGHT,
            self.query_area
                .height
                .saturating_sub(MIN_QUERY_RESULTS_HEIGHT)
                .max(MIN_QUERY_EDITOR_HEIGHT),
        )
    }

    pub fn new(config: Config, path: PathBuf, initial: Option<String>) -> anyhow::Result<Self> {
        let mut app = Self {
            path,
            config,
            active: None,
            views: HashMap::new(),
            secrets: HashMap::new(),
            worker: Worker::new()?,
            job: None,
            focus: Focus::Sidebar,
            sidebar: true,
            selected: None,
            sidebar_top: 0,
            modal: None,
            completion: None,
            hits: Vec::new(),
            notice: String::new(),
            exit: false,
            last_cell_click: None,
            scroll_drag: None,
            query_area: Rect::default(),
            editor_height_override: None,
            resizing_query: false,
        };
        if let Some(name) = initial {
            anyhow::ensure!(
                app.config
                    .connections
                    .iter()
                    .any(|profile| profile.name == name),
                "未找到连接 {name}"
            );
            app.select_profile(&name, true);
        } else if let Some(name) = app
            .config
            .connections
            .first()
            .map(|profile| profile.name.clone())
        {
            app.select_profile(&name, false);
        }
        Ok(app)
    }

    pub fn profile(&self) -> Option<&Profile> {
        self.profile_named(self.active.as_deref()?)
    }

    pub fn profile_named(&self, name: &str) -> Option<&Profile> {
        self.config
            .connections
            .iter()
            .find(|profile| profile.name == name)
    }

    pub fn connection_status(&self, name: &str) -> ConnectionStatus {
        self.views
            .get(name)
            .map_or(ConnectionStatus::Disconnected, View::connection_status)
    }

    pub fn view(&self) -> Option<&View> {
        self.views.get(self.active.as_ref()?)
    }
    pub fn view_mut(&mut self) -> Option<&mut View> {
        self.views.get_mut(self.active.as_ref()?)
    }
    pub fn busy(&self) -> bool {
        self.job.is_some()
    }
    pub fn cancellable(&self) -> bool {
        self.job.as_ref().is_some_and(|job| {
            matches!(
                job.purpose,
                Purpose::Sql(_) | Purpose::SqlPage { .. } | Purpose::Query
            )
        })
    }

    pub fn sidebar_items(&self) -> Vec<SidebarItem> {
        let mut items = Vec::new();
        for profile in &self.config.connections {
            items.push(SidebarItem::Profile(profile.name.clone()));
            if self.active.as_ref() != Some(&profile.name) {
                continue;
            }
            let Some(view) = self.views.get(&profile.name) else {
                continue;
            };
            let mut last = None;
            for object in &view.objects {
                if last != Some(object.schema.as_str()) {
                    items.push(SidebarItem::Schema(object.schema.clone()));
                    last = Some(object.schema.as_str());
                }
                if view.expanded.contains(&object.schema) {
                    items.push(SidebarItem::Object(object.clone()));
                }
            }
        }
        items
    }

    fn select_profile(&mut self, name: &str, connect: bool) {
        if self
            .job
            .as_ref()
            .is_some_and(|job| matches!(job.purpose, Purpose::EditCells(_)))
        {
            self.notice = "正在保存结果集修改".into();
            return;
        }
        self.active = Some(name.into());
        self.selected = Some(SidebarItem::Profile(name.into()));
        self.views.entry(name.into()).or_default();
        self.completion = None;
        self.notice.clear();
        if connect {
            self.connect_profile();
        }
    }

    fn connect_profile(&mut self) {
        match self.view() {
            Some(view) if !view.browser_connected => {
                self.start(Action::Connect, Purpose::BrowserConnect);
            }
            Some(view) if !view.connected => self.start(Action::Connect, Purpose::Connect),
            Some(view)
                if view.objects.is_empty()
                    && self
                        .profile()
                        .is_some_and(|profile| profile.driver == Driver::Mysql)
                    && !self.busy() =>
            {
                self.start(Action::Objects, Purpose::Objects);
            }
            None => self.notice = "请先新建连接".into(),
            _ => {}
        }
    }

    fn start(&mut self, action: Action, purpose: Purpose) {
        if self.busy() {
            self.notice = "正在等待当前操作".into();
            return;
        }
        let Some(owner) = self.active.clone() else {
            self.notice = "请先新建连接".into();
            return;
        };
        self.start_for(owner, action, purpose);
    }

    fn start_for(&mut self, owner: String, action: Action, purpose: Purpose) {
        let profile = self
            .profile_named(&owner)
            .expect("job owner has a profile")
            .clone();
        let secret = self.secrets.get(&owner).cloned();
        let view = self.views.get_mut(&owner).expect("job owner has a view");
        if matches!(purpose, Purpose::Query | Purpose::Preview | Purpose::Scan) {
            let page_index = if matches!(action, Action::Scan(None)) {
                view.result.page_index + 1
            } else {
                0
            };
            let edits = if matches!(purpose, Purpose::Preview) {
                let mut edits = std::mem::take(&mut view.result.edits);
                edits.saved.clear();
                edits
            } else {
                ResultEdits::default()
            };
            view.result = QueryResult {
                page_index,
                key_scan: matches!(purpose, Purpose::Scan),
                edits,
                ..QueryResult::default()
            };
            view.script = ScriptResults::default();
        }
        let status = match purpose {
            Purpose::Connect | Purpose::BrowserConnect => "正在连接…",
            Purpose::Objects => "正在读取对象…",
            Purpose::Suggest => "正在补全…",
            _ => "正在等待…",
        };
        let result = view.job_result(&purpose);
        if matches!(purpose, Purpose::EditCells(_)) {
            result.edits.status = "正在保存修改…".into();
        } else {
            result.error = None;
            result.status = status.into();
        }
        result.running = true;
        let limit = if matches!(purpose, Purpose::Preview | Purpose::Scan) {
            query::RESULT_PAGE_SIZE
        } else {
            view.limit
        };
        let pending = self.worker.start_in(
            profile,
            secret,
            action,
            limit,
            view.timeout,
            purpose.session_kind(),
        );
        if self.active.as_ref() == Some(&owner) {
            self.notice.clear();
        }
        self.job = Some(Job {
            owner,
            purpose,
            pending,
            started: Instant::now(),
        });
    }

    pub fn poll(&mut self) -> bool {
        let mut updated = false;
        while let Ok(event) = self.worker.rx.try_recv() {
            let Some(job) = self.job.as_mut().filter(|job| job.pending.id == event.id) else {
                continue;
            };
            updated = true;
            match event.update {
                Update::Columns(columns) => {
                    if let Purpose::SqlPage { grid, .. } = &mut job.purpose {
                        grid.columns = columns;
                    } else if let Some(view) = self.views.get_mut(&job.owner) {
                        let result = view.job_result(&job.purpose);
                        result.counting = false;
                        result.grid.columns = columns;
                    }
                }
                Update::Rows(rows) => {
                    if let Purpose::SqlPage { grid, .. } = &mut job.purpose {
                        grid.rows.extend(rows);
                    } else if let Some(view) = self.views.get_mut(&job.owner) {
                        view.job_result(&job.purpose).grid.rows.extend(rows);
                    }
                }
                Update::Counting => {
                    if let Some(view) = self.views.get_mut(&job.owner) {
                        view.job_result(&job.purpose).counting = true;
                    }
                }
                Update::Finished {
                    result,
                    connected,
                    mysql_status,
                } => {
                    let job = self.job.take().unwrap();
                    let next =
                        if matches!(job.purpose, Purpose::Sql(_)) && connected && result.is_ok() {
                            Some(job.owner.clone())
                        } else {
                            None
                        };
                    if let Some(flags) = mysql_status
                        && let Some(view) = self.views.get_mut(&job.owner)
                    {
                        use mysql_async::consts::StatusFlags;
                        let transaction = flags.contains(StatusFlags::SERVER_STATUS_IN_TRANS);
                        if view.transaction && !transaction {
                            view.settle_receipts(ReceiptState::Unknown);
                        }
                        view.transaction = transaction;
                        view.autocommit = flags.contains(StatusFlags::SERVER_STATUS_AUTOCOMMIT);
                    }
                    self.finish(job, result, connected);
                    if let Some(owner) = next {
                        self.run_next_sql(owner);
                    }
                }
            }
        }
        updated
    }

    pub fn shutdown(mut self) {
        if let Some(job) = self.job.take() {
            let mut pending = job.pending;
            pending.cancel();
        }
        self.worker.shutdown();
    }

    fn run_next_sql(&mut self, owner: String) {
        let script = &mut self
            .views
            .get_mut(&owner)
            .expect("job owner has a view")
            .script;
        let Some(sql) = script.remaining.pop_front() else {
            return;
        };
        let index = script.tabs.len();
        if script.selected.saturating_add(1) >= index {
            script.selected = index;
        }
        let command = query::without_comments(&sql)
            .split(|ch: char| !ch.is_ascii_alphabetic())
            .next()
            .filter(|word| !word.is_empty())
            .unwrap_or("SQL")
            .to_ascii_uppercase();
        script.tabs.push(ResultTab {
            command,
            result: QueryResult::default(),
        });
        self.start_for(owner, Action::Sql(sql), Purpose::Sql(index));
    }

    fn finish(&mut self, job: Job, result: Result<Outcome, Failure>, connected: bool) {
        if matches!(job.purpose, Purpose::Test) {
            if let Some(Modal::Form(form)) = &mut self.modal {
                form.notice = result
                    .map(|response| response.message)
                    .unwrap_or_else(|error| error.to_string());
            }
            return;
        }
        let active = self.active.as_deref() == Some(&job.owner);
        let mysql = self
            .profile_named(&job.owner)
            .is_some_and(|profile| profile.driver == Driver::Mysql);
        let Some(view) = self.views.get_mut(&job.owner) else {
            return;
        };
        let job_result = view.job_result(&job.purpose);
        job_result.running = false;
        job_result.counting = false;
        let had_transaction = view.transaction;
        let browser = job.purpose.session_kind() == SessionKind::Browser;
        if browser {
            view.browser_connected = connected;
            if !connected {
                view.objects.clear();
                view.more_keys = false;
                if let Some(preview) = &mut view.preview {
                    preview.next = None;
                    preview.has_next = false;
                }
            }
        } else {
            view.connected = connected;
            if !connected || matches!(job.purpose, Purpose::Connect) {
                view.database = None;
            }
            if !connected {
                view.transaction = false;
                view.autocommit = false;
                view.settle_receipts(ReceiptState::Unknown);
            }
        }
        if matches!(
            job.purpose,
            Purpose::Disconnect | Purpose::BrowserDisconnect
        ) {
            let disconnect_browser =
                matches!(job.purpose, Purpose::Disconnect) && view.browser_connected;
            let result_view = view.job_result(&job.purpose);
            let notice = match result {
                Ok(outcome) => {
                    result_view.status = outcome.message;
                    had_transaction.then_some("执行事务会话已断开".into())
                }
                Err(error) => {
                    result_view.status.clone_from(&error.summary);
                    let notice = error.summary.clone();
                    result_view.error = Some(error);
                    Some(notice)
                }
            };
            if disconnect_browser {
                self.start_for(job.owner, Action::Disconnect, Purpose::BrowserDisconnect);
            }
            if active && let Some(notice) = notice {
                self.notice = notice;
            }
            return;
        }
        if let Purpose::SqlPage { tab, index, grid } = job.purpose {
            match result {
                Ok(outcome) => {
                    view.transaction = outcome.transaction.unwrap_or(view.transaction);
                    view.autocommit = outcome.autocommit.unwrap_or(view.autocommit);
                    let result = &mut view.script.tabs[tab].result;
                    result.edits.set_target(outcome.edit_target);
                    result.grid = grid;
                    if result.edits.stale {
                        result.grid.rows.clear();
                    }
                    result.page_index = index;
                    result.cursor.row = 0;
                    result.cursor.top = 0;
                }
                Err(error) if active => self.notice = error.summary,
                Err(_) => {}
            }
            return;
        }
        if let Purpose::EditCells(tab) = job.purpose {
            match result {
                Ok(outcome) => {
                    view.transaction = outcome.transaction.unwrap_or(view.transaction);
                    view.autocommit = outcome.autocommit.unwrap_or(view.autocommit);
                    let pending = view.transaction;
                    let edits = &mut view.job_result(&job.purpose).edits;
                    match outcome.edit_result.map(|result| *result) {
                        Some(EditResult::Conflict(conflict)) => {
                            edits.status = "有并发修改，未保存".into();
                            if active && tab.is_none_or(|index| index == view.script.selected) {
                                self.modal = Some(Modal::EditConflict(Box::new(conflict)));
                            }
                        }
                        Some(EditResult::Edited(values)) if values.len() == edits.drafts.len() => {
                            let mut changes = std::mem::take(&mut edits.drafts);
                            for (change, value) in changes.iter_mut().zip(values) {
                                change.after = value;
                            }
                            if pending {
                                edits.applied = changes;
                                edits.status = "已保存至事务 · 待提交".into();
                            } else {
                                for change in changes {
                                    edits.remember(change);
                                }
                                edits.status = "已保存并提交".into();
                            }
                        }
                        _ => edits.status = "无法确认保存结果，请重新查询".into(),
                    }
                }
                Err(error) => {
                    let edits = &mut view.job_result(&job.purpose).edits;
                    edits.status = if connected {
                        format!("保存失败 · {}", error.summary)
                    } else {
                        format!("保存结果未知 · {}", error.summary)
                    };
                    if active {
                        self.notice.clone_from(&edits.status);
                    }
                }
            }
            return;
        }
        match result {
            Err(mut error) => {
                if had_transaction && !browser && !connected {
                    error.summary.push_str(" · 事务会话已丢失");
                }
                if matches!(job.purpose, Purpose::Sql(_)) {
                    let skipped = view.script.remaining.len();
                    view.script.remaining.clear();
                    if active && skipped > 0 {
                        self.notice = format!("脚本已停止，剩余 {skipped} 条语句未执行");
                    }
                } else if active && !view.script.tabs.is_empty() {
                    self.notice.clone_from(&error.summary);
                }
                let result = view.job_result(&job.purpose);
                result.status.clone_from(&error.summary);
                result.error = Some(error);
                if matches!(job.purpose, Purpose::Preview)
                    && let Some(preview) = &mut view.preview
                {
                    preview.next = None;
                    preview.has_next = false;
                }
                if active
                    && matches!(job.purpose, Purpose::Suggest)
                    && self
                        .completion
                        .as_ref()
                        .is_some_and(|menu| menu.values.is_empty())
                {
                    self.completion = None;
                }
            }
            Ok(outcome) => {
                if let Some(objects) = outcome.objects {
                    view.objects = objects;
                    if view.expanded.is_empty() {
                        let initial = self
                            .config
                            .connections
                            .iter()
                            .find(|profile| profile.name == job.owner)
                            .and_then(|profile| {
                                view.objects
                                    .iter()
                                    .find(|object| object.schema == profile.database)
                            })
                            .or_else(|| view.objects.first());
                        if let Some(initial) = initial {
                            view.expanded.insert(initial.schema.clone());
                        }
                    }
                }
                if !browser {
                    if let Some(database) = outcome.database {
                        view.database = Some(database);
                    }
                    if let Some(state) = outcome.transaction {
                        view.transaction = state;
                    }
                    if let Some(state) = outcome.autocommit {
                        view.autocommit = state;
                    }
                }
                match job.purpose {
                    Purpose::Transaction(
                        TransactionAction::Commit | TransactionAction::CommitAndEnable,
                    ) => {
                        view.settle_receipts(ReceiptState::Committed);
                    }
                    Purpose::Transaction(TransactionAction::Rollback) => {
                        view.settle_receipts(ReceiptState::RolledBack);
                    }
                    Purpose::Sql(index)
                        if had_transaction && outcome.transaction == Some(false) =>
                    {
                        let state = if view.script.tabs[index].command == "ROLLBACK" {
                            ReceiptState::RolledBack
                        } else {
                            ReceiptState::Committed
                        };
                        view.settle_receipts(state);
                    }
                    _ => {}
                }
                if let Some(affected) = outcome.affected_rows {
                    let state = if view.transaction {
                        ReceiptState::Pending
                    } else if affected > 0 {
                        ReceiptState::Committed
                    } else {
                        ReceiptState::Complete
                    };
                    view.job_result(&job.purpose).receipt = Some(Receipt { affected, state });
                }
                if matches!(job.purpose, Purpose::Preview)
                    && let Some(preview) = &mut view.preview
                {
                    preview.next = outcome.next;
                    preview.has_next = outcome.preview_has_next;
                    if let Some(total) = outcome.preview_total_rows {
                        preview.total_rows = Some(total);
                        preview.total_pages = outcome.preview_total_pages;
                    } else if !preview.has_next && preview.total_pages.is_none() {
                        preview.total_pages = Some(
                            if preview.pages.len() == 1 && view.result.grid.rows.is_empty() {
                                0
                            } else {
                                preview.pages.len()
                            },
                        );
                    }
                }
                if matches!(job.purpose, Purpose::Query | Purpose::Scan) {
                    view.more_keys = outcome.more_keys;
                }
                let result = view.job_result(&job.purpose);
                if matches!(job.purpose, Purpose::Sql(_) | Purpose::Preview) {
                    result.edits.set_target(outcome.edit_target);
                    if result.edits.stale {
                        result.grid.rows.clear();
                    }
                }
                if matches!(job.purpose, Purpose::Sql(_) | Purpose::Query) {
                    result.pages = outcome.pages;
                    result.sql_pagination = outcome.sql_pagination;
                }
                if !outcome.message.is_empty() {
                    result.status = outcome.message;
                }
                if matches!(
                    job.purpose,
                    Purpose::Sql(_) | Purpose::Query | Purpose::Preview | Purpose::Scan
                ) {
                    result.truncated = outcome.truncated;
                    result.reached_default_limit = outcome.reached_default_limit;
                    result.total_rows = outcome.returned_rows;
                    let elapsed = job.started.elapsed().as_millis();
                    result.elapsed_ms = Some(elapsed);
                    result.status.push_str(&format!(" · {elapsed} ms"));
                }
                if matches!(job.purpose, Purpose::BrowserConnect) && !view.connected {
                    self.start_for(job.owner, Action::Connect, Purpose::Connect);
                    return;
                }
                if matches!(job.purpose, Purpose::Connect | Purpose::BrowserConnect)
                    && view.browser_connected
                    && view.objects.is_empty()
                    && mysql
                {
                    self.start_for(job.owner, Action::Objects, Purpose::Objects);
                    return;
                }
                if active {
                    match job.purpose {
                        Purpose::Structure(object) => {
                            if let Some(data) = outcome.structure {
                                self.modal = Some(Modal::Structure {
                                    object,
                                    data,
                                    scroll: 0,
                                    left: 0,
                                });
                            }
                        }
                        Purpose::Suggest => {
                            if let Some(menu) = &mut self.completion
                                && menu.position == view.editor.cursor()
                            {
                                menu.values.extend(outcome.suggestions.into_iter().filter(
                                    |item| {
                                        item.to_lowercase().starts_with(&menu.prefix.to_lowercase())
                                    },
                                ));
                                menu.values.sort();
                                menu.values.dedup();
                                menu.values.truncate(8);
                                view.result.status = if menu.values.is_empty() {
                                    "没有匹配的补全"
                                } else {
                                    "↑↓ 选择 · Tab/Enter 插入"
                                }
                                .into();
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    fn preview(&mut self, object: Object) {
        if self.busy() || !self.view().is_some_and(|view| view.browser_connected) {
            return;
        }
        if self.view().is_some_and(View::unsettled_edits) {
            self.notice = "请先处理结果集中的修改，再打开其他表".into();
            return;
        }
        if let Some(view) = self.view_mut() {
            view.result.edits = ResultEdits::default();
            view.preview = Some(Preview {
                object: object.clone(),
                pages: vec![None],
                next: None,
                has_next: false,
                total_pages: None,
                total_rows: None,
            });
            view.more_keys = false;
        }
        self.focus = Focus::Results;
        self.start(
            Action::Preview {
                object,
                after: None,
                page: 0,
                count_total: true,
            },
            Purpose::Preview,
        );
    }

    fn page(&mut self, forward: bool) {
        let busy = self.busy();
        if let Some(view) = self.view_mut() {
            let tab = view.script.selected;
            let connected = view.connected;
            let result = view.shown_result_mut();
            if result.pages.is_some() || result.sql_pagination.is_some() {
                let total = result
                    .sql_pagination
                    .as_ref()
                    .map(SqlPagination::page_count)
                    .or_else(|| result.pages.as_ref().map(|pages| pages.page_count()))
                    .unwrap_or(0);
                let target = if forward {
                    result
                        .page_index
                        .checked_add(1)
                        .filter(|&index| index < total)
                } else {
                    result.page_index.checked_sub(1)
                };
                let Some(index) = target else { return };
                if let Some(pages) = result
                    .pages
                    .as_mut()
                    .filter(|pages| index < pages.page_count())
                {
                    match pages.read_page(index) {
                        Ok(rows)
                            if result.sql_pagination.as_ref().is_none_or(|pagination| {
                                let expected = (pagination.total_rows
                                    - index * query::RESULT_PAGE_SIZE)
                                    .min(query::RESULT_PAGE_SIZE);
                                rows.len() == expected
                            }) =>
                        {
                            result.grid.rows = rows;
                            result.page_index = index;
                            result.cursor.row = 0;
                            result.cursor.top = 0;
                            self.focus = Focus::Results;
                            self.notice.clear();
                            return;
                        }
                        Ok(_) => {}
                        Err(error) => {
                            self.notice = format!("无法读取结果页 · {error}");
                            return;
                        }
                    }
                }
                if !busy
                    && connected
                    && let Some(pagination) = result.sql_pagination.clone()
                {
                    self.focus = Focus::Results;
                    self.start(
                        Action::SqlPage(pagination, index),
                        Purpose::SqlPage {
                            tab,
                            index,
                            grid: Grid::default(),
                        },
                    );
                }
                return;
            }
        }
        if self.busy() {
            return;
        }
        let Some(view) = self.view_mut() else {
            return;
        };
        if !view.browser_connected {
            return;
        }
        if let Some(preview) = &mut view.preview {
            if forward {
                if !preview.has_next {
                    return;
                }
                preview.pages.push(preview.next.take());
            } else if preview.pages.len() > 1 {
                preview.pages.pop();
            } else {
                return;
            }
            let action = Action::Preview {
                object: preview.object.clone(),
                after: preview.pages.last().cloned().flatten(),
                page: preview.pages.len() - 1,
                count_total: false,
            };
            self.start(action, Purpose::Preview);
        } else if forward && view.more_keys {
            view.more_keys = false;
            self.start(Action::Scan(None), Purpose::Scan);
        }
    }

    fn run(&mut self, current_statement: bool) {
        if self.busy() {
            return;
        }
        if self.view().is_some_and(View::unsettled_edits) {
            self.notice = "请先处理结果集中的修改，再执行 SQL".into();
            return;
        }
        let Some(driver) = self.profile().map(|p| p.driver) else {
            self.notice = "请先新建连接".into();
            return;
        };
        let owner = self.active.clone().unwrap();
        let view = self.view_mut().unwrap();
        if !view.connected {
            self.notice = "请先连接数据库".into();
            return;
        }
        let lines = view.editor.lines();
        let (row, col) = view.editor.cursor();
        let input = lines.join("\n");
        let selection = view.editor_selection().map(|(start, end)| {
            let (a, b) = (byte_offset(lines, start), byte_offset(lines, end));
            input[a.min(b)..a.max(b)].trim()
        });
        let in_mysql = driver == Driver::Mysql;
        let text = if in_mysql && current_statement {
            query::statement(&input, byte_offset(lines, (row, col)))
        } else {
            selection.unwrap_or(if in_mysql { &input } else { lines[row].trim() })
        };
        let remaining = if in_mysql {
            query::sql_commands(text)
                .map(str::to_owned)
                .collect::<VecDeque<_>>()
        } else {
            VecDeque::new()
        };
        if (in_mysql && remaining.is_empty()) || text.is_empty() {
            self.notice = "请输入查询或命令".into();
            return;
        }
        let command = (!in_mysql).then(|| text.to_owned());
        view.preview = None;
        view.more_keys = false;
        if in_mysql {
            view.result = QueryResult::default();
            view.script = ScriptResults {
                remaining,
                ..ScriptResults::default()
            };
        }
        self.completion = None;
        if let Some(command) = command {
            self.start(Action::Command(command), Purpose::Query);
        } else {
            self.run_next_sql(owner);
        }
    }

    fn complete(&mut self) {
        if self.busy() {
            return;
        }
        let Some(driver) = self.profile().map(|profile| profile.driver) else {
            return;
        };
        let cluster = self.profile().is_some_and(Profile::cluster);
        let view = self.view().unwrap();
        let (row, col) = view.editor.cursor();
        let before: String = view.editor.lines()[row].chars().take(col).collect();
        let mut tail: Vec<char> = before
            .chars()
            .rev()
            .take_while(|ch| ch.is_alphanumeric() || "_:{}-".contains(*ch))
            .collect();
        tail.reverse();
        let prefix: String = tail.into_iter().collect();
        let lead = &before[..before.len() - prefix.len()];
        let upper = lead.to_ascii_uppercase();
        let mut dynamic = None;
        let mut quote_redis = false;
        let mut values = Vec::new();
        if driver == Driver::Mysql {
            let lead_words: Vec<_> = lead.split_whitespace().collect();
            let last = upper.split_whitespace().last().unwrap_or_default();
            let expects_table = |word: &str| {
                ["FROM", "JOIN", "UPDATE", "INTO"]
                    .iter()
                    .any(|keyword| word.eq_ignore_ascii_case(keyword))
            };
            let qualifier = lead_words.last().and_then(|word| word.strip_suffix('.'));
            let schema_after_table_keyword = qualifier.filter(|_| {
                lead_words
                    .iter()
                    .rev()
                    .nth(1)
                    .is_some_and(|word| expects_table(word))
            });
            if expects_table(last) || schema_after_table_keyword.is_some() {
                let default_schema = view
                    .database
                    .as_deref()
                    .or_else(|| self.profile().map(|p| p.database.as_str()));
                for object in &view.objects {
                    if let Some(schema) = schema_after_table_keyword {
                        if object.schema.eq_ignore_ascii_case(schema) {
                            values.push(object.name.clone());
                        }
                    } else if object
                        .name
                        .to_lowercase()
                        .starts_with(&prefix.to_lowercase())
                    {
                        values.push(if default_schema == Some(object.schema.as_str()) {
                            object.name.clone()
                        } else {
                            object.label()
                        });
                    }
                }
            } else {
                let all = view.editor.lines().join(" ");
                let words: Vec<_> = all.split_whitespace().collect();
                let table = words
                    .windows(2)
                    .find(|pair| pair[0].eq_ignore_ascii_case("FROM"))
                    .map(|pair| pair[1].trim_matches(|ch| ch == '\x60' || ch == ';'));
                if (lead.ends_with('.') || matches!(last, "SELECT" | "WHERE" | "BY" | "AND" | "ON"))
                    && let Some(object) = view.objects.iter().find(|object| {
                        table.is_some_and(|table| {
                            object.name.eq_ignore_ascii_case(table)
                                || object.label().eq_ignore_ascii_case(table)
                        })
                    })
                {
                    dynamic = Some(Action::CompleteColumns(object.clone()));
                }
                values.extend(
                    [
                        "SELECT", "FROM", "WHERE", "JOIN", "ORDER BY", "GROUP BY", "LIMIT", "SHOW",
                        "DESCRIBE", "EXPLAIN", "BEGIN", "COMMIT", "ROLLBACK",
                    ]
                    .map(str::to_owned),
                );
            }
        } else if lead.trim().is_empty() {
            values.extend(
                [
                    "GET", "SET", "HGETALL", "HGET", "HSET", "TYPE", "TTL", "SCAN", "LRANGE",
                    "SMEMBERS", "ZRANGE", "EXISTS", "DEL", "PING", "INFO",
                ]
                .map(str::to_owned),
            );
            if !cluster {
                values.push("SELECT".into());
            }
        } else {
            let words = query::redis_args(lead).unwrap_or_default();
            if words.len() == 1
                && matches!(
                    words[0].to_ascii_uppercase().as_str(),
                    "GET"
                        | "SET"
                        | "TYPE"
                        | "TTL"
                        | "HGETALL"
                        | "HGET"
                        | "HSET"
                        | "DEL"
                        | "EXISTS"
                        | "LRANGE"
                        | "SMEMBERS"
                        | "ZRANGE"
                )
            {
                dynamic = Some(Action::CompleteKeys(prefix.clone()));
                quote_redis = true;
            } else if words
                .first()
                .is_some_and(|word| word.eq_ignore_ascii_case("SCAN"))
            {
                values.extend(["MATCH", "COUNT", "TYPE"].map(str::to_owned));
            } else if words
                .first()
                .is_some_and(|word| word.eq_ignore_ascii_case("SET"))
            {
                values.extend(["EX", "PX", "NX", "XX", "KEEPTTL"].map(str::to_owned));
            }
        }
        values.retain(|value| {
            value.to_lowercase().starts_with(&prefix.to_lowercase())
                || (driver == Driver::Mysql
                    && value.rsplit_once('.').is_some_and(|(_, name)| {
                        name.to_lowercase().starts_with(&prefix.to_lowercase())
                    }))
        });
        values.sort();
        values.dedup();
        values.truncate(8);
        let connected = view.browser_connected;
        self.focus = Focus::Editor;
        self.completion = Some(Completion {
            prefix,
            position: (row, col),
            values,
            selected: 0,
            quote_redis,
        });
        if connected && let Some(action) = dynamic {
            self.start(action, Purpose::Suggest);
        }
    }

    fn accept(&mut self, index: usize) {
        let Some(menu) = self.completion.take() else {
            return;
        };
        let Some(value) = menu.values.get(index) else {
            return;
        };
        let Some(view) = self.view_mut() else {
            return;
        };
        if view.editor.cursor() != menu.position {
            return;
        }
        let (row, col) = menu.position;
        let start = col.saturating_sub(menu.prefix.chars().count());
        let tail = view.editor.lines()[row]
            .chars()
            .skip(col)
            .take_while(|ch| ch.is_alphanumeric() || "_:{}-".contains(*ch))
            .count();
        view.editor.cancel_selection();
        view.editor
            .move_cursor(CursorMove::Jump(row as u16, start as u16));
        for _ in 0..col - start + tail {
            view.editor.delete_next_char();
        }
        if menu.quote_redis
            && value
                .chars()
                .any(|ch| ch.is_whitespace() || "\\\"'".contains(ch))
        {
            if let Ok(quoted) = serde_json::to_string(value) {
                view.editor.insert_str(quoted);
            }
        } else {
            view.editor.insert_str(value);
        }
    }

    fn open_detail(&mut self, row: usize, col: usize) {
        let Some(view) = self.view() else {
            return;
        };
        let result = view.shown_result();
        let Some(values) = result
            .grid
            .rows
            .get(row)
            .filter(|values| values.get(col).is_some())
        else {
            return;
        };
        let raw = result
            .edits
            .value(values, col)
            .0
            .unwrap_or("NULL")
            .to_owned();
        let json = if raw.trim_start().starts_with(['{', '[']) {
            serde_json::from_str::<serde_json::Value>(&raw)
                .ok()
                .and_then(|value| serde_json::to_string_pretty(&value).ok())
        } else {
            None
        };
        let title = format!("{} · 第 {} 行", result.grid.columns[col], row + 1);
        let edit = (view.connected
            && !view.applied_edits()
            && result.edits.editable_column(values, col).is_some())
        .then_some((row, col));
        self.modal = Some(Modal::Detail(Detail {
            title,
            raw,
            formatted: json.is_some(),
            json,
            scroll: 0,
            edit,
            review: None,
        }));
    }

    fn selected_cell(&self) -> Option<(usize, usize)> {
        self.view().map(|view| {
            let cursor = &view.shown_result().cursor;
            (cursor.row, cursor.col)
        })
    }

    fn cell_clipped(&self, row: usize, col: usize) -> bool {
        let Some(result) = self.view().map(View::shown_result) else {
            return false;
        };
        let Some(values) = result.grid.rows.get(row) else {
            return false;
        };
        let value = result.edits.value(values, col).0.unwrap_or("NULL");
        query::cell_preview(value, result.cursor.cell_width) != value
    }

    fn edit_cell(&mut self, row: usize, col: usize, full: bool) {
        if self.busy()
            || self
                .profile()
                .is_none_or(|profile| profile.driver != Driver::Mysql)
        {
            return;
        }
        if self.profile().is_some_and(|profile| profile.read_only) {
            self.notice = "客户端只读，无法编辑单元格".into();
            return;
        }
        let full = full || self.cell_clipped(row, col);
        let Some(view) = self.view_mut() else {
            return;
        };
        if !view.connected {
            self.notice = "连接已断开，请重连后编辑".into();
            return;
        }
        if view.applied_edits() {
            self.notice = "请先提交或回滚已保存的修改".into();
            return;
        }
        let result = view.shown_result_mut();
        let Some(values) = result.grid.rows.get(row) else {
            return;
        };
        let Some(target) = result.edits.target.as_ref() else {
            self.notice = "编辑需要可定位到原表、且包含完整主键的 InnoDB 单表结果".into();
            return;
        };
        let Some(column) = result.edits.editable_column(values, col) else {
            self.notice = "该字段只读或无法根据当前行的主键安全编辑".into();
            return;
        };
        let Some(key) = result.edits.key(values) else {
            return;
        };
        let value = result.edits.value(values, col).0.unwrap_or("");
        let primary = key
            .iter()
            .map(|value| value.as_deref().unwrap_or("NULL"))
            .collect::<Vec<_>>()
            .join(", ");
        let mut editor = CellEditor {
            row,
            col,
            title: format!(
                "{} · 主键 ({primary}) · {}",
                target.object.label(),
                column.name
            ),
            kind: column.kind.clone(),
            nullable: column.nullable,
            null: result.edits.value(values, col).0.is_none(),
            formatted: false,
            input: TextArea::default(),
            error: String::new(),
            key,
            json_source: None,
        };
        editor.replace_text(value);
        if full {
            self.modal = Some(Modal::CellEditor(Box::new(editor)));
        } else {
            result.edits.inline = Some(editor);
        }
        self.focus = Focus::Results;
        self.completion = None;
        self.notice.clear();
    }

    fn stage_cell(&mut self, editor: &mut CellEditor) -> bool {
        let after = if editor.null {
            None
        } else {
            let text = editor.text();
            if editor.kind == "json" && serde_json::from_str::<serde_json::Value>(&text).is_err() {
                editor.error = "JSON 格式有误，请先修正".into();
                return false;
            }
            Some(text)
        };
        let Some(result) = self.view_mut().map(View::shown_result_mut) else {
            return true;
        };
        let Some(row) = result.grid.rows.get(editor.row) else {
            return true;
        };
        let mut change = CellChange {
            key: editor.key.clone(),
            column: editor.col,
            before: None,
            after,
        };
        let edits = &mut result.edits;
        let draft = edits
            .drafts
            .iter()
            .position(|item| same_cell(item, &change));
        change.before = draft.map_or_else(
            || edits.value(row, editor.col).0.map(str::to_owned),
            |index| edits.drafts[index].before.clone(),
        );
        let unchanged = change.before == change.after
            || editor.kind == "json"
                && change
                    .before
                    .as_deref()
                    .zip(change.after.as_deref())
                    .is_some_and(|(a, b)| {
                        serde_json::from_str::<serde_json::Value>(a).ok()
                            == serde_json::from_str::<serde_json::Value>(b).ok()
                    });
        match (draft, unchanged) {
            (Some(index), true) => {
                edits.drafts.remove(index);
            }
            (Some(index), false) => edits.drafts[index] = change,
            (None, false) => edits.drafts.push(change),
            _ => {}
        }
        edits.status.clear();
        true
    }

    fn finish_inline(&mut self, save: bool) -> bool {
        let Some(mut editor) = self
            .view_mut()
            .and_then(|view| view.shown_result_mut().edits.inline.take())
        else {
            return true;
        };
        if save && !self.stage_cell(&mut editor) {
            self.view_mut().unwrap().shown_result_mut().edits.inline = Some(editor);
            return false;
        }
        true
    }

    fn review_edits(&mut self, confirm: bool) {
        if confirm && self.view().is_some_and(View::applied_edits) {
            self.notice = "请先提交或回滚已保存的修改".into();
            return;
        }
        if confirm && !self.view().is_some_and(|view| view.connected) {
            self.notice = "连接已断开，请重连后保存".into();
            return;
        }
        if confirm
            && !self
                .view()
                .is_some_and(|view| view.shown_result().edits.can_save())
        {
            return;
        }
        if !self.busy()
            && self
                .view()
                .is_some_and(|view| !view.shown_result().edits.drafts.is_empty())
        {
            self.modal = Some(Modal::ReviewEdits { confirm, scroll: 0 });
        }
    }

    fn save_edits(&mut self) {
        if self.busy() {
            return;
        }
        let Some(view) = self
            .view()
            .filter(|view| view.connected && !view.applied_edits())
        else {
            return;
        };
        let edits = &view.shown_result().edits;
        let Some(target) = edits.target.as_deref() else {
            return;
        };
        if !edits.can_save() {
            return;
        }
        let tab = (!view.script.tabs.is_empty()).then_some(view.script.selected);
        self.start(
            Action::EditCells(target.clone(), edits.drafts.clone()),
            Purpose::EditCells(tab),
        );
    }

    fn rebase_conflict(&mut self, conflict: EditConflict) {
        let Some(current) = conflict.current else {
            return;
        };
        if let Some(view) = self.view_mut() {
            let edits = &mut view.shown_result_mut().edits;
            let mut known = conflict.change.clone();
            known.after.clone_from(&current);
            edits.remember(known);
            if let Some(index) = edits
                .drafts
                .iter()
                .position(|change| same_cell(change, &conflict.change))
            {
                if edits.drafts[index].after == current {
                    edits.drafts.remove(index);
                } else {
                    edits.drafts[index].before = current;
                }
            }
            edits.status = "已采用数据库当前值作为原值，请复核后保存".into();
        }
    }

    fn view_edit_change(&mut self, index: usize) {
        let Some(Modal::ReviewEdits { confirm, scroll }) = self.modal else {
            return;
        };
        let Some(edits) = self.view().map(|view| &view.shown_result().edits) else {
            return;
        };
        let Some(change) = edits.drafts.get(index) else {
            return;
        };
        let heading = edits
            .target
            .as_ref()
            .and_then(|target| target.columns.get(change.column))
            .and_then(Option::as_ref)
            .map_or("单元格", |column| column.name.as_str());
        fn describe(value: &Option<String>) -> String {
            match value.as_deref() {
                None => "SQL NULL".into(),
                Some("") => "空字符串".into(),
                Some(value) => format!("文本\n{value}"),
            }
        }
        self.modal = Some(Modal::Detail(Detail {
            title: format!("{heading} · 改动全文"),
            raw: format!(
                "原值 · {}\n\n新值 · {}",
                describe(&change.before),
                describe(&change.after)
            ),
            json: None,
            formatted: false,
            scroll: 0,
            edit: None,
            review: Some((confirm, scroll)),
        }));
    }

    fn activate_sidebar(&mut self, item: SidebarItem) {
        self.selected = Some(item.clone());
        match item {
            SidebarItem::Profile(name) => self.select_profile(&name, true),
            SidebarItem::Schema(name) => {
                if let Some(view) = self.view_mut()
                    && !view.expanded.remove(&name)
                {
                    view.expanded.insert(name);
                }
            }
            SidebarItem::Object(object) => self.preview(object),
        }
    }

    fn save_form(&mut self, form: &mut Form) -> anyhow::Result<()> {
        anyhow::ensure!(!self.busy(), "请等待当前操作完成");
        anyhow::ensure!(
            !form
                .original
                .as_ref()
                .and_then(|name| self.views.get(name))
                .is_some_and(View::unsettled_edits),
            "请先处理此连接的结果集修改"
        );
        let mut profile = form.build()?;
        let mut proposed = self.config.clone();
        let original = form.original.as_deref();
        let index = original.and_then(|name| {
            proposed
                .connections
                .iter()
                .position(|profile| profile.name == name)
        });
        let mut session_password = None;
        if !form.secret.is_empty() {
            profile.password_env = None;
            profile.credential_ref = None;
            profile.password = form.remember.then(|| form.secret.clone());
        } else if !form.remember {
            profile.credential_ref = None;
            session_password = profile.password.take();
        }
        if let Some(index) = index {
            proposed.connections[index] = profile.clone();
        } else {
            proposed.connections.push(profile.clone());
        }
        self.persist_config(&proposed)?;
        self.config = proposed;
        if let Some(original) = original {
            self.worker.forget(original);
            if let Some(mut view) = self.views.remove(original) {
                view.connected = false;
                view.browser_connected = false;
                view.transaction = false;
                view.autocommit = false;
                view.objects.clear();
                view.expanded.clear();
                view.preview = None;
                view.result = QueryResult::default();
                view.script = ScriptResults::default();
                view.database = None;
                view.more_keys = false;
                view.result.status = "配置已保存，请连接数据库".into();
                self.views.insert(profile.name.clone(), view);
            }
            if let Some(secret) = self.secrets.remove(original) {
                self.secrets.insert(profile.name.clone(), secret);
            }
        }
        if profile.password.is_some()
            || profile.credential_ref.is_some()
            || profile.password_env.is_some()
        {
            self.secrets.remove(&profile.name);
        } else {
            if !form.secret.is_empty() {
                session_password = Some(std::mem::take(&mut form.secret));
            }
            if let Some(password) = session_password {
                self.secrets.insert(profile.name.clone(), password);
            }
        }
        self.select_profile(&profile.name, false);
        self.notice = "配置已保存，请连接数据库".into();
        Ok(())
    }

    fn persist_config(&self, proposed: &Config) -> anyhow::Result<()> {
        let _lock = config::lock(&self.path)?;
        anyhow::ensure!(
            config::load(&self.path)? == self.config,
            "配置已在外部更改，请重新启动后再保存"
        );
        config::save(&self.path, proposed)
    }

    fn test_form(&mut self, form: &mut Form) {
        if self.busy() {
            form.notice = "请等待当前操作完成".into();
            return;
        }
        match form.build() {
            Ok(profile) => {
                let password = if form.secret.is_empty() {
                    form.original
                        .as_ref()
                        .and_then(|name| self.secrets.get(name))
                        .cloned()
                } else {
                    Some(form.secret.clone())
                };
                let pending = self
                    .worker
                    .start(profile.clone(), password, Action::Test, 20, 5);
                self.job = Some(Job {
                    owner: profile.name,
                    purpose: Purpose::Test,
                    pending,
                    started: Instant::now(),
                });
                form.notice = "正在测试连接…".into();
            }
            Err(error) => form.notice = format!("{error:#}"),
        }
    }

    pub fn manage_items(&self) -> [&'static str; 4] {
        let connected = self
            .view()
            .is_some_and(|view| view.connected || view.browser_connected);
        [
            if connected { "断开连接" } else { "连接" },
            "清除凭据",
            "删除连接",
            "编辑连接",
        ]
    }

    pub fn transaction_available(&self) -> bool {
        !self.busy()
            && self
                .profile()
                .is_some_and(|profile| profile.driver == Driver::Mysql)
            && self.view().is_some_and(|view| view.connected)
    }

    fn execute_transaction(&mut self, action: TransactionAction) {
        if self.transaction_available() {
            self.start(Action::Transaction(action), Purpose::Transaction(action));
        }
    }

    fn toggle_autocommit(&mut self) {
        if !self.transaction_available() {
            return;
        }
        self.completion = None;
        let Some(view) = self.view() else {
            return;
        };
        if !view.autocommit && view.transaction {
            self.modal = Some(Modal::EnableAutocommit { confirm: false });
        } else {
            self.execute_transaction(TransactionAction::SetAutocommit(!view.autocommit));
        }
    }

    fn open_error_details(&mut self) {
        if let Some(error) = self
            .view()
            .and_then(|view| view.shown_result().error.as_ref())
        {
            self.modal = Some(Modal::Detail(Detail {
                title: "错误详情".into(),
                raw: error.detail.clone(),
                json: None,
                formatted: false,
                scroll: 0,
                edit: None,
                review: None,
            }));
        }
    }

    fn execute_manage(&mut self, selected: usize) {
        match selected {
            0 if self
                .view()
                .is_some_and(|view| view.connection_status() != ConnectionStatus::Disconnected) =>
            {
                if self
                    .view()
                    .is_some_and(|view| view.transaction || view.unsettled_edits())
                {
                    self.modal = Some(Modal::Confirm(Confirmation::Disconnect));
                } else {
                    self.disconnect_profile();
                }
            }
            0 => self.connect_profile(),
            1 => self.modal = Some(Modal::Confirm(Confirmation::Credentials)),
            2 => self.modal = Some(Modal::Confirm(Confirmation::Remove)),
            3 => self.click(Click::Edit),
            _ => {}
        }
    }

    fn disconnect_profile(&mut self) {
        if let Some(view) = self.view() {
            if view.connected {
                self.start(Action::Disconnect, Purpose::Disconnect);
            } else if view.browser_connected {
                self.start(Action::Disconnect, Purpose::BrowserDisconnect);
            }
        }
    }

    fn confirm(&mut self, target: Confirmation) -> anyhow::Result<()> {
        if matches!(target, Confirmation::Exit) {
            self.exit = true;
            return Ok(());
        }
        anyhow::ensure!(!self.busy(), "请等待当前操作完成");
        if matches!(target, Confirmation::Disconnect) {
            self.disconnect_profile();
            return Ok(());
        }
        let Some(profile) = self.profile().cloned() else {
            return Ok(());
        };
        anyhow::ensure!(
            !matches!(target, Confirmation::Remove)
                || !self.view().is_some_and(View::unsettled_edits),
            "请先处理此连接的结果集修改"
        );
        let mut proposed = self.config.clone();
        match target {
            Confirmation::Remove => proposed
                .connections
                .retain(|item| item.name != profile.name),
            Confirmation::Credentials => {
                if let Some(item) = proposed
                    .connections
                    .iter_mut()
                    .find(|item| item.name == profile.name)
                {
                    item.credential_ref = None;
                    item.password_env = None;
                    item.password = None;
                }
            }
            Confirmation::Disconnect | Confirmation::Exit => {
                unreachable!("closing sessions does not change configuration");
            }
        }
        self.persist_config(&proposed)?;
        self.config = proposed;
        self.secrets.remove(&profile.name);
        if matches!(target, Confirmation::Remove) {
            self.worker.forget(&profile.name);
            self.views.remove(&profile.name);
            self.active = None;
            self.selected = None;
            if let Some(next) = self
                .config
                .connections
                .first()
                .map(|item| item.name.clone())
            {
                self.select_profile(&next, false);
            }
        }
        self.notice = if matches!(target, Confirmation::Remove) {
            "连接已删除"
        } else {
            "凭据已清除"
        }
        .into();
        if let Some(reference) = &profile.credential_ref
            && config::clear_password(reference).is_err()
        {
            self.notice.push_str(" · 旧系统凭据清理失败");
        }
        Ok(())
    }

    pub fn on_event(&mut self, event: Input) {
        match event {
            Input::Key(key) if key.kind != KeyEventKind::Release => self.key(key),
            Input::Paste(text) => match &mut self.modal {
                Some(Modal::CellEditor(editor)) => editor.paste(&text),
                Some(Modal::Form(form)) => form.paste(text),
                Some(Modal::Filter(prefix)) => {
                    prefix.extend(text.chars().filter(|ch| !ch.is_control()))
                }
                None if self.focus == Focus::Editor => {
                    self.completion = None;
                    if let Some(view) = self.view_mut() {
                        let text: String = text
                            .replace("\r\n", "\n")
                            .replace('\r', "\n")
                            .chars()
                            .filter(|ch| !ch.is_control() || matches!(ch, '\n' | '\t'))
                            .collect();
                        view.editor.insert_str(text);
                    }
                }
                None if self.focus == Focus::Results => {
                    if let Some(mut editor) = self
                        .view_mut()
                        .and_then(|view| view.shown_result_mut().edits.inline.take())
                    {
                        editor.paste(&text);
                        if text.contains(['\r', '\n', '\t']) {
                            self.modal = Some(Modal::CellEditor(Box::new(editor)));
                        } else if let Some(view) = self.view_mut() {
                            view.shown_result_mut().edits.inline = Some(editor);
                        }
                    }
                }
                _ => {}
            },
            Input::Mouse(mouse) => {
                let hit = self
                    .hits
                    .iter()
                    .rev()
                    .find(|(rect, _)| rect.contains((mouse.column, mouse.row).into()))
                    .map(|(_, action)| action.clone());
                match mouse.kind {
                    MouseEventKind::Down(MouseButton::Left) => {
                        self.scroll_drag = None;
                        self.resizing_query = false;
                        match hit {
                            Some(Click::QueryDivider) => {
                                self.resizing_query = true;
                                self.completion = None;
                                self.last_cell_click = None;
                            }
                            Some(Click::ScrollTrack(track)) => {
                                self.start_scroll_drag(
                                    track,
                                    track.axis.coordinate(mouse.column, mouse.row),
                                );
                            }
                            Some(action) => self.click(action),
                            None => {}
                        }
                    }
                    MouseEventKind::Drag(MouseButton::Left) if self.modal.is_none() => {
                        if self.resizing_query && !self.query_area.is_empty() {
                            let height = mouse
                                .row
                                .saturating_sub(self.query_area.y)
                                .saturating_add(1);
                            self.editor_height_override =
                                Some(self.clamp_query_editor_height(height));
                        } else if let Some(drag) = self.scroll_drag {
                            let pointer = drag.track.axis.coordinate(mouse.column, mouse.row);
                            let offset = if pointer == drag.origin_pointer {
                                drag.origin_offset
                            } else {
                                drag.track.offset_at(pointer, drag.grab_offset)
                            };
                            self.scroll_to(drag.track.axis, offset);
                        }
                    }
                    MouseEventKind::Up(MouseButton::Left) => {
                        self.scroll_drag = None;
                        self.resizing_query = false;
                    }
                    MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                        let dy = if mouse.kind == MouseEventKind::ScrollUp {
                            -3
                        } else {
                            3
                        };
                        if let Some(modal) = &mut self.modal {
                            match modal {
                                Modal::Detail(detail) => {
                                    detail.scroll = detail.scroll.saturating_add_signed(dy as i16)
                                }
                                Modal::Structure { scroll, .. } => {
                                    *scroll = scroll.saturating_add_signed(dy as i16)
                                }
                                Modal::Help { scroll } => {
                                    *scroll = scroll.saturating_add_signed(dy as i16)
                                }
                                Modal::Form(form) => {
                                    form.select(
                                        form.selected
                                            .saturating_add_signed(dy)
                                            .min(form.fields().len() - 1),
                                    );
                                }
                                _ => {}
                            }
                        } else if matches!(hit, Some(Click::Sidebar(_))) {
                            self.sidebar_move(dy);
                        } else if matches!(
                            hit,
                            Some(Click::Detail(_, _) | Click::Scroll(..) | Click::ScrollTrack(_))
                        ) {
                            self.move_results(
                                if mouse.modifiers.contains(KeyModifiers::SHIFT) {
                                    0
                                } else {
                                    dy
                                },
                                if mouse.modifiers.contains(KeyModifiers::SHIFT) {
                                    dy
                                } else {
                                    0
                                },
                            );
                        }
                    }
                    MouseEventKind::ScrollLeft | MouseEventKind::ScrollRight
                        if self.modal.is_none()
                            && matches!(
                                hit,
                                Some(
                                    Click::Detail(_, _) | Click::Scroll(..) | Click::ScrollTrack(_)
                                )
                            ) =>
                    {
                        self.move_results(
                            0,
                            if mouse.kind == MouseEventKind::ScrollLeft {
                                -1
                            } else {
                                1
                            },
                        );
                    }
                    _ => {}
                }
            }
            Input::Resize(..) => self.scroll_drag = None,
            _ => {}
        }
    }

    fn start_scroll_drag(&mut self, track: ScrollTrack, pointer: u16) {
        if self.modal.is_some()
            || self
                .view()
                .is_some_and(|view| view.shown_result().edits.inline.is_some())
        {
            return;
        }
        let thumb = track.thumb();
        let start = track.axis.coordinate(thumb.x, thumb.y);
        let (grab_offset, offset) = if (start..start + track.thumb_length).contains(&pointer) {
            (pointer - start, track.offset)
        } else {
            let grab_offset = track.thumb_length / 2;
            (grab_offset, track.offset_at(pointer, grab_offset))
        };
        self.scroll_drag = Some(ScrollDrag {
            track,
            grab_offset,
            origin_pointer: pointer,
            origin_offset: offset,
        });
        self.scroll_to(track.axis, offset);
    }

    fn scroll_to(&mut self, axis: ScrollAxis, offset: usize) {
        if let Some(view) = self.view_mut()
            && view.shown_result().edits.inline.is_none()
        {
            let result = view.shown_result_mut();
            let cursor = &mut result.cursor;
            match axis {
                ScrollAxis::Horizontal if cursor.left != offset => {
                    cursor.left = offset;
                    cursor.col = offset;
                }
                ScrollAxis::Vertical => {
                    let height = cursor.height.max(1);
                    cursor.top = offset.min(result.grid.rows.len().saturating_sub(height));
                    cursor.row = cursor.row.clamp(cursor.top, cursor.top + height - 1);
                }
                ScrollAxis::Horizontal => {}
            }
            self.last_cell_click = None;
            self.focus = Focus::Results;
        }
    }

    fn sidebar_move(&mut self, delta: isize) {
        let items = self.sidebar_items();
        if items.is_empty() {
            return;
        }
        let index = self
            .selected
            .as_ref()
            .and_then(|selected| items.iter().position(|item| item.matches(selected)))
            .unwrap_or(0);
        self.selected =
            Some(items[index.saturating_add_signed(delta).min(items.len() - 1)].clone());
    }

    fn move_results(&mut self, dy: isize, dx: isize) {
        if let Some(view) = self.view_mut() {
            let result = view.shown_result_mut();
            if result.edits.inline.is_some() {
                return;
            }
            result
                .cursor
                .move_by(dy, dx, result.grid.rows.len(), result.grid.columns.len());
        }
    }

    fn select_result(&mut self, index: usize) {
        if self
            .job
            .as_ref()
            .is_some_and(|job| matches!(job.purpose, Purpose::EditCells(_)))
        {
            return;
        }
        if let Some(view) = self.view_mut()
            && index < view.script.tabs.len()
        {
            view.script.selected = index;
            self.focus = Focus::Results;
            self.completion = None;
        }
    }

    fn key(&mut self, key: KeyEvent) {
        self.last_cell_click = None;
        self.scroll_drag = None;
        self.resizing_query = false;
        if key.code == KeyCode::F(10)
            || (key.code == KeyCode::Char('c')
                && key.modifiers == KeyModifiers::CONTROL
                && self.focus != Focus::Editor
                && self.modal.is_none()
                && !self
                    .view()
                    .is_some_and(|view| view.shown_result().edits.inline.is_some()))
        {
            self.request_exit();
            return;
        }
        if self.modal.is_some() {
            if key.code == KeyCode::Esc {
                self.close_modal();
            } else {
                self.modal_key(key);
            }
            return;
        }
        if let Some(menu) = &mut self.completion {
            match key.code {
                KeyCode::Up => {
                    menu.selected = menu.selected.saturating_sub(1);
                    return;
                }
                KeyCode::Down => {
                    menu.selected = (menu.selected + 1).min(menu.values.len().saturating_sub(1));
                    return;
                }
                KeyCode::Tab | KeyCode::Enter if !menu.values.is_empty() => {
                    let index = menu.selected;
                    self.accept(index);
                    return;
                }
                KeyCode::Esc => {
                    self.completion = None;
                    return;
                }
                _ => self.completion = None,
            }
        }
        if self
            .view()
            .is_some_and(|view| view.shown_result().edits.inline.is_some())
        {
            match key.code {
                KeyCode::Char('0') if key.modifiers == KeyModifiers::ALT => {
                    self.click(Click::EditNull);
                }
                KeyCode::Esc => {
                    self.finish_inline(false);
                }
                KeyCode::Enter => {
                    self.finish_inline(true);
                }
                KeyCode::Tab | KeyCode::BackTab => {
                    if self.finish_inline(true) {
                        self.move_results(
                            0,
                            if key.code == KeyCode::BackTab
                                || key.modifiers.contains(KeyModifiers::SHIFT)
                            {
                                -1
                            } else {
                                1
                            },
                        );
                    }
                }
                KeyCode::Char('s') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    if self.finish_inline(true) {
                        self.review_edits(true);
                    }
                }
                _ => {
                    if let Some(editor) = self
                        .view_mut()
                        .and_then(|view| view.shown_result_mut().edits.inline.as_mut())
                    {
                        editor.input(key);
                    }
                }
            }
            return;
        }
        let action = match key.code {
            KeyCode::F(1) => Some(Click::Help),
            KeyCode::F(2) => Some(Click::New),
            KeyCode::F(3) => Some(Click::Edit),
            KeyCode::F(4) => Some(Click::Connect),
            KeyCode::F(5) if key.modifiers.contains(KeyModifiers::SHIFT) => {
                Some(Click::RunStatement)
            }
            KeyCode::F(5) => Some(Click::Run),
            KeyCode::PageUp | KeyCode::PageDown
                if key.modifiers.contains(KeyModifiers::CONTROL) =>
            {
                self.view()
                    .filter(|view| !view.script.tabs.is_empty())
                    .map(|view| {
                        Click::ResultTab(if key.code == KeyCode::PageUp {
                            view.script.selected.saturating_sub(1)
                        } else {
                            view.script.selected.saturating_add(1)
                        })
                    })
            }
            KeyCode::F(6) => Some(Click::Limit),
            KeyCode::F(7) => Some(Click::Timeout),
            KeyCode::F(8) => Some(Click::Structure),
            KeyCode::F(9) if key.modifiers.contains(KeyModifiers::SHIFT) => Some(Click::Previous),
            KeyCode::F(9) => Some(Click::Next),
            KeyCode::F(11) => Some(Click::Refresh),
            KeyCode::F(12) => Some(Click::Manage),
            KeyCode::Char(' ') | KeyCode::Null if key.modifiers.contains(KeyModifiers::CONTROL) => {
                Some(Click::Complete)
            }
            KeyCode::Char('l') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                Some(Click::Filter)
            }
            KeyCode::Char('t') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                Some(Click::Autocommit)
            }
            KeyCode::Char('b') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                Some(Click::Collapse)
            }
            KeyCode::Char('k') if key.modifiers == KeyModifiers::ALT => Some(Click::ClearEditor),
            KeyCode::Char(ch @ ('c' | 'r' | 'v' | 'd'))
                if key.modifiers == KeyModifiers::ALT && self.focus == Focus::Results =>
            {
                Some(match ch {
                    'c' => Click::Commit,
                    'r' => Click::Rollback,
                    'v' => Click::ReviewEdits,
                    _ => Click::DiscardEdits,
                })
            }
            KeyCode::Esc if self.cancellable() => Some(Click::Stop),
            _ => None,
        };
        if let Some(action) = action {
            self.click(action);
            return;
        }
        if matches!(key.code, KeyCode::Tab | KeyCode::BackTab) {
            let backwards =
                key.code == KeyCode::BackTab || key.modifiers.contains(KeyModifiers::SHIFT);
            self.focus = match (self.focus, backwards, self.sidebar) {
                (Focus::Sidebar, false, _)
                | (Focus::Results, true, _)
                | (Focus::Results, false, false) => Focus::Editor,
                (Focus::Sidebar, true, _)
                | (Focus::Editor, false, _)
                | (Focus::Editor, true, false) => Focus::Results,
                _ => Focus::Sidebar,
            };
            return;
        }
        match self.focus {
            Focus::Sidebar => match key.code {
                KeyCode::Up => self.sidebar_move(-1),
                KeyCode::Down => self.sidebar_move(1),
                KeyCode::Enter | KeyCode::Right => {
                    if let Some(item) = self.selected.clone() {
                        self.activate_sidebar(item);
                    }
                }
                _ => {}
            },
            Focus::Editor => {
                if let Some(view) = self.view_mut() {
                    view.editor.input(key);
                }
            }
            Focus::Results => {
                let page = self
                    .view()
                    .map_or(1, |view| view.shown_result().cursor.height.max(1))
                    as isize;
                match key.code {
                    KeyCode::Up => self.move_results(-1, 0),
                    KeyCode::Down => self.move_results(1, 0),
                    KeyCode::Left => self.move_results(0, -1),
                    KeyCode::Right => self.move_results(0, 1),
                    KeyCode::PageUp => self.move_results(-page, 0),
                    KeyCode::PageDown => self.move_results(page, 0),
                    KeyCode::Char('e') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        self.open_error_details()
                    }
                    KeyCode::Char('e' | 'E')
                        if !key
                            .modifiers
                            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                    {
                        if let Some((row, col)) = self.selected_cell() {
                            self.edit_cell(row, col, false);
                        }
                    }
                    KeyCode::Char('s') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        self.review_edits(true)
                    }
                    KeyCode::Enter
                        if self.view().is_some_and(|view| {
                            let result = view.shown_result();
                            result.error.is_some() && result.grid.rows.is_empty()
                        }) =>
                    {
                        self.open_error_details()
                    }
                    KeyCode::Enter => {
                        if let Some((row, col)) = self.selected_cell() {
                            if self.cell_clipped(row, col) {
                                self.open_detail(row, col);
                            } else if self.cell_editable(row, col) {
                                self.edit_cell(row, col, false);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    fn request_exit(&mut self) {
        if self.views.values().any(View::unsettled_edits) {
            self.notice = "请先在结果状态栏保存或放弃修改，再退出".into();
        } else if self.busy() || self.views.values().any(|view| view.transaction) {
            self.modal = Some(Modal::Confirm(Confirmation::Exit));
        } else {
            self.exit = true;
        }
    }

    fn cell_editable(&self, row: usize, col: usize) -> bool {
        self.profile()
            .is_some_and(|profile| !profile.read_only && profile.driver == Driver::Mysql)
            && self.view().is_some_and(|view| {
                let result = view.shown_result();
                view.connected
                    && !view.applied_edits()
                    && result
                        .grid
                        .rows
                        .get(row)
                        .is_some_and(|values| result.edits.editable_column(values, col).is_some())
            })
    }

    fn close_modal(&mut self) {
        if let Some(job) = self
            .job
            .as_mut()
            .filter(|job| matches!(job.purpose, Purpose::Test))
        {
            job.pending.cancel();
        } else if let Some(Modal::Detail(detail)) = &self.modal
            && let Some((confirm, scroll)) = detail.review
        {
            self.modal = Some(Modal::ReviewEdits { confirm, scroll });
        } else {
            self.modal = None;
        }
    }

    fn modal_key(&mut self, key: KeyEvent) {
        let Some(modal) = self.modal.take() else {
            return;
        };
        match modal {
            Modal::Form(mut form) => {
                match key.code {
                    KeyCode::Char('p') if key.modifiers == KeyModifiers::ALT => {
                        if let Some(index) = form
                            .fields()
                            .iter()
                            .position(|field| matches!(field, Field::Password))
                        {
                            form.select(index);
                            form.password_visible = !form.password_visible;
                        }
                    }
                    KeyCode::F(5) => self.test_form(&mut form),
                    KeyCode::Enter if form.fields()[form.selected].choices().is_some() => {
                        form.input(key)
                    }
                    KeyCode::F(2) | KeyCode::Enter => match self.save_form(&mut form) {
                        Ok(()) => return,
                        Err(error) => form.notice = format!("{error:#}"),
                    },
                    KeyCode::Tab | KeyCode::Down => {
                        form.select((form.selected + 1) % form.fields().len());
                    }
                    KeyCode::BackTab | KeyCode::Up => {
                        form.select(
                            (form.selected + form.fields().len() - 1) % form.fields().len(),
                        );
                    }
                    _ => form.input(key),
                }
                self.modal = Some(Modal::Form(form));
            }
            Modal::Structure {
                object,
                data,
                mut scroll,
                mut left,
            } => {
                match key.code {
                    KeyCode::Right => left = (left + 1).min(5),
                    KeyCode::Left => left = left.saturating_sub(1),
                    _ => {
                        scroll = scroll
                            .saturating_add_signed(scroll_delta(key.code))
                            .min(data.fields.len().max(data.indexes.len()) as u16)
                    }
                }
                self.modal = Some(Modal::Structure {
                    object,
                    data,
                    scroll,
                    left,
                });
            }
            Modal::Detail(mut detail) => {
                if matches!(key.code, KeyCode::Char('e' | 'E'))
                    && let Some((row, col)) = detail.edit
                {
                    self.edit_cell(row, col, true);
                    return;
                }
                if matches!(key.code, KeyCode::Tab | KeyCode::Char('j' | 'r'))
                    && detail.json.is_some()
                {
                    detail.formatted = match key.code {
                        KeyCode::Char('j') => true,
                        KeyCode::Char('r') => false,
                        _ => !detail.formatted,
                    };
                    detail.scroll = 0;
                } else {
                    detail.scroll = detail.scroll.saturating_add_signed(scroll_delta(key.code));
                }
                self.modal = Some(Modal::Detail(detail));
            }
            Modal::CellEditor(mut editor) => {
                match key.code {
                    KeyCode::Char('s') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        if self.stage_cell(&mut editor) {
                            return;
                        }
                    }
                    KeyCode::Char('0') if key.modifiers == KeyModifiers::ALT && editor.nullable => {
                        editor.null = !editor.null;
                        editor.error.clear();
                    }
                    KeyCode::Char(ch @ ('j' | 'r'))
                        if key.modifiers == KeyModifiers::ALT
                            && editor.kind.eq_ignore_ascii_case("json") =>
                    {
                        editor.format_json(ch == 'j');
                    }
                    _ => editor.input(key),
                }
                self.modal = Some(Modal::CellEditor(editor));
            }
            Modal::ReviewEdits {
                confirm,
                mut scroll,
            } => {
                if key.code == KeyCode::Enter
                    && !self.busy()
                    && self.view().is_some_and(|view| {
                        view.connected
                            && !view.applied_edits()
                            && view.shown_result().edits.can_save()
                    })
                {
                    if confirm {
                        self.save_edits();
                    } else {
                        self.review_edits(true);
                    }
                    return;
                }
                if let KeyCode::Char(digit @ '1'..='7') = key.code {
                    self.modal = Some(Modal::ReviewEdits { confirm, scroll });
                    self.view_edit_change(scroll + (digit as usize - '1' as usize));
                    return;
                }
                let max = self.view().map_or(0, |view| {
                    view.shown_result().edits.drafts.len().saturating_sub(1)
                });
                scroll = scroll
                    .saturating_add_signed(isize::from(scroll_delta(key.code)))
                    .min(max);
                self.modal = Some(Modal::ReviewEdits { confirm, scroll });
            }
            Modal::EditConflict(conflict) => {
                if key.code == KeyCode::Enter && conflict.current.is_some() {
                    self.rebase_conflict(*conflict);
                } else {
                    self.modal = Some(Modal::EditConflict(conflict));
                }
            }
            Modal::ConfirmEditCommit => {
                if key.code == KeyCode::Enter {
                    self.execute_transaction(TransactionAction::Commit);
                } else {
                    self.modal = Some(Modal::ConfirmEditCommit);
                }
            }
            Modal::Manage(mut selected) => {
                match key.code {
                    KeyCode::Char(digit @ '1'..='3') if key.modifiers.is_empty() => {
                        self.execute_manage(usize::from(digit as u8 - b'1'));
                        return;
                    }
                    KeyCode::F(3) => {
                        self.click(Click::Edit);
                        return;
                    }
                    KeyCode::F(4) => {
                        self.connect_profile();
                        return;
                    }
                    KeyCode::Enter => {
                        self.execute_manage(selected);
                        return;
                    }
                    KeyCode::Up => selected = selected.saturating_sub(1),
                    KeyCode::Down | KeyCode::Tab => {
                        selected = (selected + 1) % self.manage_items().len()
                    }
                    _ => {}
                }
                self.modal = Some(Modal::Manage(selected));
            }
            Modal::EnableAutocommit { mut confirm } => {
                match key.code {
                    KeyCode::Enter => {
                        if confirm {
                            self.execute_transaction(TransactionAction::CommitAndEnable);
                        }
                        return;
                    }
                    KeyCode::Left => confirm = false,
                    KeyCode::Right => confirm = true,
                    KeyCode::Tab | KeyCode::BackTab => confirm = !confirm,
                    _ => {}
                }
                self.modal = Some(Modal::EnableAutocommit { confirm });
            }
            Modal::Confirm(target) => {
                if key.code == KeyCode::Enter || key.code == KeyCode::Char('y') {
                    if let Err(error) = self.confirm(target) {
                        self.notice = format!("{error:#}");
                    }
                } else {
                    self.modal = Some(Modal::Confirm(target));
                }
            }
            Modal::Filter(mut prefix) => {
                match key.code {
                    KeyCode::Backspace => {
                        prefix.pop();
                    }
                    KeyCode::Char(ch)
                        if !key.modifiers.contains(KeyModifiers::CONTROL) && !ch.is_control() =>
                    {
                        prefix.push(ch)
                    }
                    KeyCode::Enter => {
                        if let Some(view) = self.view_mut() {
                            view.prefix = prefix.clone();
                            view.preview = None;
                            view.more_keys = false;
                        }
                        self.start(Action::Scan(Some(prefix)), Purpose::Scan);
                        return;
                    }
                    _ => {}
                }
                self.modal = Some(Modal::Filter(prefix));
            }
            Modal::Help { scroll } => {
                self.modal = Some(Modal::Help {
                    scroll: scroll.saturating_add_signed(scroll_delta(key.code)),
                });
            }
        }
    }

    fn click(&mut self, action: Click) {
        if self.modal.is_some() {
            match action {
                Click::Close => self.close_modal(),
                Click::Save => self.modal_key(KeyEvent::new(KeyCode::F(2), KeyModifiers::NONE)),
                Click::Test => self.modal_key(KeyEvent::new(KeyCode::F(5), KeyModifiers::NONE)),
                Click::FormField(index) => {
                    if let Some(Modal::Form(form)) = &mut self.modal {
                        form.select(index);
                    }
                }
                Click::FormChoice { row, option } => {
                    if let Some(Modal::Form(form)) = &mut self.modal
                        && let Some(field) = form.fields().get(row).copied()
                    {
                        form.select(row);
                        form.choose(field, option);
                    }
                }
                Click::TogglePassword(row) => {
                    if let Some(Modal::Form(form)) = &mut self.modal {
                        form.select(row);
                        form.password_visible = !form.password_visible;
                    }
                }
                Click::ManageItem(index) => {
                    self.modal = None;
                    self.execute_manage(index);
                }
                Click::Connect if matches!(self.modal, Some(Modal::Manage(_))) => {
                    self.modal = None;
                    self.connect_profile();
                }
                Click::ConfirmAction => {
                    self.modal_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
                }
                Click::ConfirmAutocommit
                    if matches!(self.modal, Some(Modal::EnableAutocommit { .. })) =>
                {
                    self.modal = None;
                    self.execute_transaction(TransactionAction::CommitAndEnable);
                }
                Click::Format | Click::Raw => {
                    let formatted = matches!(action, Click::Format);
                    match &mut self.modal {
                        Some(Modal::Detail(detail)) => {
                            detail.formatted = formatted;
                            detail.scroll = 0;
                        }
                        Some(Modal::CellEditor(editor)) => editor.format_json(formatted),
                        _ => {}
                    }
                }
                Click::EditDetail(row, col) if matches!(self.modal, Some(Modal::Detail(_))) => {
                    self.modal = None;
                    self.edit_cell(row, col, true);
                }
                Click::EditNull => {
                    if let Some(Modal::CellEditor(editor)) = &mut self.modal
                        && editor.nullable
                    {
                        editor.null = !editor.null;
                        editor.error.clear();
                    }
                }
                Click::SaveCell if matches!(self.modal, Some(Modal::CellEditor(_))) => {
                    self.modal_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
                }
                Click::SaveEdits if matches!(self.modal, Some(Modal::ReviewEdits { .. })) => {
                    self.review_edits(true);
                }
                Click::ConfirmEdits
                    if matches!(self.modal, Some(Modal::ReviewEdits { confirm: true, .. })) =>
                {
                    self.modal = None;
                    self.save_edits();
                }
                Click::ViewEditChange(index) => self.view_edit_change(index),
                Click::UseCurrentValue if matches!(self.modal, Some(Modal::EditConflict(_))) => {
                    if let Some(Modal::EditConflict(conflict)) = self.modal.take() {
                        self.rebase_conflict(*conflict);
                    }
                }
                Click::Commit if matches!(self.modal, Some(Modal::ConfirmEditCommit)) => {
                    self.modal = None;
                    self.execute_transaction(TransactionAction::Commit);
                }
                _ => {}
            }
            return;
        }
        let editing = self
            .view()
            .and_then(|view| view.shown_result().edits.inline.as_ref())
            .map(|editor| (editor.row, editor.col));
        if let Some((row, col)) = editing {
            match action {
                Click::EditNull => {
                    if let Some(editor) = self
                        .view_mut()
                        .and_then(|view| view.shown_result_mut().edits.inline.as_mut())
                        && editor.nullable
                    {
                        editor.null = !editor.null;
                        editor.error.clear();
                    }
                    return;
                }
                Click::SaveCell => {
                    self.finish_inline(true);
                    return;
                }
                Click::Detail(r, c) if (r, c) == (row, col) => return,
                Click::DiscardEdits => {
                    self.finish_inline(false);
                }
                _ if !self.finish_inline(true) => return,
                _ => {}
            }
        }
        if !matches!(action, Click::Detail(..)) {
            self.last_cell_click = None;
        }
        match action {
            Click::Sidebar(item) => {
                self.focus = Focus::Sidebar;
                self.activate_sidebar(item);
            }
            Click::Editor => {
                self.focus = Focus::Editor;
                self.completion = None;
            }
            Click::New => self.modal = Some(Modal::Form(Box::new(Form::new(None)))),
            Click::Edit => {
                if let Some(profile) = self.profile() {
                    self.modal = Some(Modal::Form(Box::new(Form::new(Some(profile)))));
                }
            }
            Click::Connect => self.connect_profile(),
            Click::Manage => {
                if self.active.is_some() {
                    self.modal = Some(Modal::Manage(0));
                }
            }
            Click::Run => self.run(false),
            Click::RunStatement => self.run(true),
            Click::ResultTab(index) => self.select_result(index),
            Click::Autocommit => self.toggle_autocommit(),
            Click::ClearEditor => {
                if let Some(view) = self.view_mut() {
                    let editor = &mut view.editor;
                    // Select with cursor moves so long scripts are cleared in one undoable edit.
                    editor.cancel_selection();
                    editor.move_cursor(CursorMove::Bottom);
                    editor.move_cursor(CursorMove::End);
                    editor.start_selection();
                    editor.move_cursor(CursorMove::Top);
                    editor.move_cursor(CursorMove::Head);
                    editor.delete_next_char();
                    self.focus = Focus::Editor;
                    self.completion = None;
                }
            }
            Click::Commit
                if self.transaction_available() && self.view().is_some_and(View::applied_edits) =>
            {
                self.modal = Some(Modal::ConfirmEditCommit);
            }
            Click::Commit => self.execute_transaction(TransactionAction::Commit),
            Click::Rollback => self.execute_transaction(TransactionAction::Rollback),
            Click::ErrorDetails => self.open_error_details(),
            Click::EditCell => {
                if let Some((row, col)) = self.selected_cell() {
                    self.edit_cell(row, col, false);
                }
            }
            Click::ReviewEdits => self.review_edits(false),
            Click::SaveEdits => self.review_edits(true),
            Click::DiscardEdits if !self.busy() => {
                if let Some(view) = self.view_mut() {
                    let edits = &mut view.shown_result_mut().edits;
                    if edits.drafts.is_empty() {
                        return;
                    }
                    edits.drafts.clear();
                    edits.status = if edits.stale {
                        "已放弃修改 · 请重新查询"
                    } else {
                        "已放弃修改"
                    }
                    .into();
                }
            }
            Click::Stop if self.cancellable() => {
                if let Some(job) = &mut self.job {
                    if matches!(job.purpose, Purpose::Sql(_))
                        && let Some(view) = self.views.get_mut(&job.owner)
                    {
                        view.script.remaining.clear();
                    }
                    job.pending.cancel();
                }
            }
            Click::Complete => self.complete(),
            Click::Limit if !self.busy() => {
                if let Some(view) = self.view_mut() {
                    view.limit = cycle(&query::LIMITS, view.limit);
                }
            }
            Click::Timeout if !self.busy() => {
                if let Some(view) = self.view_mut() {
                    view.timeout = cycle(&query::TIMEOUTS, view.timeout);
                }
            }
            Click::Structure => {
                if let Some(object) = self
                    .view()
                    .filter(|view| view.browser_connected)
                    .and_then(|view| view.preview.as_ref())
                    .map(|preview| preview.object.clone())
                {
                    self.start(
                        Action::Structure(object.clone()),
                        Purpose::Structure(object),
                    );
                }
            }
            Click::Next => self.page(true),
            Click::Previous => self.page(false),
            Click::Filter => {
                if self
                    .profile()
                    .is_some_and(|profile| profile.driver == Driver::Redis)
                    && let Some(view) = self.view().filter(|view| view.browser_connected)
                {
                    self.modal = Some(Modal::Filter(view.prefix.clone()));
                }
            }
            Click::Refresh => {
                if self
                    .profile()
                    .is_some_and(|profile| profile.driver == Driver::Mysql)
                    && self.view().is_some_and(|view| view.browser_connected)
                {
                    self.start(Action::Objects, Purpose::Objects);
                }
            }
            Click::Collapse => {
                self.sidebar = !self.sidebar;
                self.focus = if self.sidebar {
                    Focus::Sidebar
                } else {
                    Focus::Editor
                };
            }
            Click::Help => self.modal = Some(Modal::Help { scroll: 0 }),
            Click::Quit => self.request_exit(),
            Click::Detail(row, col) => {
                self.focus = Focus::Results;
                if let Some(view) = self.view_mut() {
                    let cursor = &mut view.shown_result_mut().cursor;
                    cursor.row = row;
                    cursor.col = col;
                }
                if self.cell_editable(row, col) {
                    let double_click = self.last_cell_click.is_some_and(|(r, c, at)| {
                        (r, c) == (row, col) && at.elapsed() < std::time::Duration::from_millis(450)
                    });
                    self.last_cell_click = (!double_click).then_some((row, col, Instant::now()));
                    if double_click {
                        self.edit_cell(row, col, false);
                    }
                } else if self.cell_clipped(row, col) {
                    self.open_detail(row, col);
                }
            }
            Click::Scroll(axis, offset) => self.scroll_to(axis, offset),
            Click::Suggestion(index) => self.accept(index),
            _ => {}
        }
    }
}

fn byte_offset(lines: &[String], (row, col): (usize, usize)) -> usize {
    lines[..row]
        .iter()
        .map(|line| line.len() + 1)
        .sum::<usize>()
        + lines[row]
            .char_indices()
            .nth(col)
            .map_or(lines[row].len(), |(index, _)| index)
}

fn cycle<T: Copy + PartialEq>(values: &[T], value: T) -> T {
    values[(values.iter().position(|item| *item == value).unwrap_or(0) + 1) % values.len()]
}

fn scroll_delta(key: KeyCode) -> i16 {
    match key {
        KeyCode::Up => -1,
        KeyCode::Down => 1,
        KeyCode::PageUp => -12,
        KeyCode::PageDown => 12,
        KeyCode::Home => i16::MIN,
        KeyCode::End => i16::MAX,
        _ => 0,
    }
}

#[cfg(test)]
mod cell_edit_tests {
    use super::*;

    fn editable_app() -> App {
        let mut app = App::new(
            Config {
                connections: vec![Profile {
                    name: "test".into(),
                    ..Profile::default()
                }],
            },
            "connections.toml".into(),
            None,
        )
        .unwrap();
        app.focus = Focus::Results;
        let view = app.view_mut().unwrap();
        view.connected = true;
        let result = &mut view.result;
        result.grid = Grid {
            columns: vec!["id".into(), "name".into(), "settings".into()],
            rows: vec![vec![
                Some("1".into()),
                Some("短值".into()),
                Some(r#"{"x":1}"#.into()),
            ]],
        };
        result.cursor.col = 1;
        result.cursor.cell_width = 8;
        result.edits.target = Some(Box::new(EditTarget {
            object: Object {
                schema: "app".into(),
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
                    name: "name".into(),
                    kind: "varchar".into(),
                    nullable: false,
                }),
                Some(EditColumn {
                    name: "settings".into(),
                    kind: "json".into(),
                    nullable: true,
                }),
            ],
        }));
        app
    }

    #[test]
    fn fitting_cell_edits_in_place_and_can_be_discarded() {
        let mut app = editable_app();
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.modal.is_none());
        assert!(app.view().unwrap().result.edits.inline.is_some());
        app.on_event(Input::Paste("已改".into()));
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let result = &app.view().unwrap().result;
        assert_eq!(
            result.edits.value(&result.grid.rows[0], 1),
            (Some("短值已改"), true)
        );
        assert_eq!(result.grid.rows[0][1].as_deref(), Some("短值"));
        app.click(Click::DiscardEdits);
        let result = &app.view().unwrap().result;
        assert_eq!(
            result.edits.value(&result.grid.rows[0], 1),
            (Some("短值"), false)
        );
        assert_eq!(result.edits.status, "已放弃修改");
    }

    #[test]
    fn clipped_json_opens_the_editor_and_keeps_null_distinct() {
        let mut app = editable_app();
        let cursor = &mut app.view_mut().unwrap().result.cursor;
        cursor.col = 2;
        cursor.cell_width = 4;
        app.key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE));
        assert!(matches!(app.modal, Some(Modal::CellEditor(_))));
        app.click(Click::Format);
        assert!(matches!(&app.modal, Some(Modal::CellEditor(edit)) if edit.text().contains('\n')));
        app.click(Click::Raw);
        assert!(matches!(&app.modal, Some(Modal::CellEditor(edit)) if edit.text() == r#"{"x":1}"#));
        app.click(Click::EditNull);
        app.click(Click::SaveCell);
        let result = &app.view().unwrap().result;
        assert_eq!(result.edits.value(&result.grid.rows[0], 2), (None, true));
        assert_eq!(result.edits.drafts[0].before.as_deref(), Some(r#"{"x":1}"#));
    }

    #[test]
    fn multiline_paste_promotes_inline_edit_to_a_dialog() {
        let mut app = editable_app();
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        app.on_event(Input::Paste("第一行\r\n第二行".into()));
        assert!(app.view().unwrap().result.edits.inline.is_none());
        assert!(
            matches!(&app.modal, Some(Modal::CellEditor(edit)) if edit.text() == "短值第一行\n第二行")
        );
        app.click(Click::SaveCell);
        assert_eq!(
            app.view().unwrap().result.edits.drafts[0].after.as_deref(),
            Some("短值第一行\n第二行")
        );
    }

    #[test]
    fn metadata_changes_cannot_rebind_existing_drafts_to_a_column() {
        let mut app = editable_app();
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        app.on_event(Input::Paste("已改".into()));
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let edits = &mut app.view_mut().unwrap().result.edits;
        let original = edits.target.clone();
        let mut reordered = original.clone().unwrap();
        reordered.columns.swap(1, 2);
        edits.set_target(Some(reordered));
        assert!(!edits.can_save());
        assert_eq!(edits.target, original);
        assert_eq!(edits.drafts.len(), 1);
    }
}

#[cfg(test)]
mod form_tests {
    use super::*;

    #[test]
    fn form_persists_password_only_while_remember_is_enabled() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("connections.toml");
        let mut app = App::new(Config::default(), path.clone(), None).unwrap();
        let mut form = Form::new(None);
        form.profile.name = "local".into();
        form.secret = Password::new("example-secret".into());
        app.save_form(&mut form).unwrap();
        assert!(
            !std::fs::read_to_string(&path)
                .unwrap()
                .contains("example-secret")
        );
        assert_eq!(app.secrets["local"].as_str(), "example-secret");

        let mut form = Form::new(app.profile());
        form.remember = true;
        form.secret = Password::new("example-secret".into());
        app.save_form(&mut form).unwrap();
        let saved = config::load(&path).unwrap();
        let password = config::password(&saved.connections[0]).unwrap().unwrap();
        assert_eq!(password.as_str(), "example-secret");
        assert!(!app.secrets.contains_key("local"));

        let mut form = Form::new(app.profile());
        assert!(form.remember);
        app.save_form(&mut form).unwrap();
        assert_eq!(config::load(&path).unwrap(), saved);
        form.remember = false;
        app.save_form(&mut form).unwrap();
        assert_eq!(app.secrets["local"].as_str(), "example-secret");
        assert!(
            config::load(&path).unwrap().connections[0]
                .password
                .is_none()
        );
    }

    #[test]
    fn entering_a_replacement_for_a_legacy_password_needs_no_system_credential() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("connections.toml");
        let saved =
            config::parse("[[connections]]\nname='local'\ncredential_ref='legacy'").unwrap();
        config::save(&path, &saved).unwrap();
        let mut app = App::new(saved, path.clone(), None).unwrap();
        let mut form = Form::new(app.config.connections.first());
        assert!(form.remember);
        form.secret = Password::new("replacement".into());
        app.save_form(&mut form).unwrap();
        let reloaded = config::load(&path).unwrap();
        assert!(reloaded.connections[0].credential_ref.is_none());
        assert_eq!(
            config::password(&reloaded.connections[0])
                .unwrap()
                .unwrap()
                .as_str(),
            "replacement"
        );

        app.confirm(Confirmation::Credentials).unwrap();
        assert!(
            config::password(&config::load(&path).unwrap().connections[0])
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn enter_on_database_choice_switches_driver_without_saving() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("connections.toml");
        let mut app = App::new(Config::default(), path.clone(), None).unwrap();
        let mut form = Form::new(None);
        form.profile.name = "local".into();
        form.selected = 1;
        app.modal = Some(Modal::Form(Box::new(form)));
        app.modal_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(
            matches!(&app.modal, Some(Modal::Form(form)) if form.profile.driver == Driver::Redis)
        );
        assert!(!path.exists());
    }

    #[test]
    fn clicking_the_password_eye_reveals_and_hides_the_input() {
        use crossterm::event::MouseEvent;
        use ratatui::{Terminal, backend::TestBackend};

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("connections.toml");
        let mut app = App::new(Config::default(), path, None).unwrap();
        let mut form = Form::new(None);
        let row = form
            .fields()
            .iter()
            .position(|field| matches!(field, Field::Password))
            .unwrap();
        form.select(row);
        form.paste("測試".into());
        form.input(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
        app.modal = Some(Modal::Form(Box::new(form)));
        let mut terminal = Terminal::new(TestBackend::new(70, 24)).unwrap();

        for visible in [false, true, false] {
            terminal
                .draw(|frame| crate::ui::draw(frame, &mut app))
                .unwrap();
            let eye = app
                .hits
                .iter()
                .find_map(|(area, click)| {
                    matches!(click, Click::TogglePassword(index) if *index == row).then_some(*area)
                })
                .unwrap();
            let buffer = terminal.backend().buffer();
            assert_eq!(
                buffer[(eye.x + 1, eye.y)].symbol(),
                if visible { "隐" } else { "显" }
            );
            let row_area = app
                .hits
                .iter()
                .find_map(|(area, click)| {
                    matches!(click, Click::FormField(index) if *index == row).then_some(*area)
                })
                .unwrap();
            let input_start = (row_area.x..eye.x)
                .find(|&x| buffer[(x, eye.y)].symbol() == "[")
                .unwrap()
                + 1;
            assert_eq!(
                buffer[(input_start, eye.y)].symbol(),
                if visible { "測" } else { "*" }
            );
            let Some(Modal::Form(form)) = &app.modal else {
                panic!("expected the connection form");
            };
            let value = form.value(Field::Password);
            assert_eq!(
                form.cursor_column(Field::Password, &value),
                if visible { 2 } else { 1 }
            );

            app.on_event(Input::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: eye.x,
                row: eye.y,
                modifiers: KeyModifiers::NONE,
            }));
        }
    }

    #[test]
    fn form_renders_inputs_and_clicking_redis_exposes_cluster_options() {
        use crossterm::event::MouseEvent;
        use ratatui::{Terminal, backend::TestBackend};
        use unicode_width::UnicodeWidthStr;

        let screen = |terminal: &Terminal<TestBackend>| -> String {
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
        };
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("connections.toml");
        let mut app = App::new(Config::default(), path.clone(), None).unwrap();
        app.click(Click::New);
        let mut terminal = Terminal::new(TestBackend::new(70, 24)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let mysql = screen(&terminal);
        assert!(mysql.contains("[MySQL]  [Redis]"));
        assert!(mysql.contains("[默认 3306"));
        assert!(mysql.contains(&format!("[{}]", " ".repeat(46))));

        let (rect, _) = app
            .hits
            .iter()
            .find(|(_, click)| matches!(click, Click::FormChoice { row: 1, option: 1 }))
            .unwrap();
        app.on_event(Input::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: rect.x,
            row: rect.y,
            modifiers: KeyModifiers::NONE,
        }));
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let redis = screen(&terminal);
        assert!(redis.contains("[单机]  [集群]"));
        assert!(redis.contains("[默认 6379"));
        assert!(!path.exists());

        app.click(Click::FormChoice { row: 2, option: 1 });
        app.click(Click::FormField(3));
        app.on_event(Input::Paste("127.0.0.1:7001, 127.0.0.1:7002".into()));
        app.click(Click::FormField(0));
        app.on_event(Input::Paste("redis-local".into()));
        app.click(Click::Save);
        let result = config::load(&path).unwrap();
        assert_eq!(result.connections[0].driver, Driver::Redis);
        assert_eq!(
            result.connections[0].seeds,
            ["127.0.0.1:7001", "127.0.0.1:7002"]
        );
    }

    #[test]
    fn switching_driver_preserves_its_database_and_port_draft() {
        let mut form = Form::new(Some(&Profile {
            database: "app".into(),
            port: Some(3307),
            ..Profile::default()
        }));
        form.select(1);
        form.input(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        assert_eq!(form.profile.driver, Driver::Redis);
        assert_eq!(form.profile.port(), 6379);
        assert!(form.port.is_empty());
        form.profile.database = "3".into();
        form.port = "6380".into();
        form.input(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
        assert_eq!((&*form.profile.database, &*form.port), ("app", "3307"));
        form.input(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        assert_eq!((&*form.profile.database, &*form.port), ("3", "6380"));
    }

    #[test]
    fn text_fields_edit_at_unicode_cursor_boundaries() {
        let mut form = Form::new(None);
        form.paste("甲乙".into());
        form.input(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
        form.input(KeyEvent::new(KeyCode::Char('中'), KeyModifiers::NONE));
        form.input(KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE));
        assert_eq!(form.profile.name, "甲中");
        assert_eq!(form.cursor_column(Field::Name, &form.profile.name), 4);
    }
}
