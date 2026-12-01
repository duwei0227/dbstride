use crossterm::event::{
    Event as Input, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
};
use dbstride::{
    config::{self, Config, Driver, Password, Profile},
    db::{
        Action, Failure, Grid, Object, Outcome, Pending, Structure, TransactionAction, Update,
        Worker,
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

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Sidebar,
    Editor,
    Results,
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
    New,
    Edit,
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
    Quit,
    FormField(usize),
    FormChoice { row: usize, option: usize },
    Test,
    Save,
    Close,
    ManageItem(usize),
    Format,
    Raw,
    Detail(usize, usize),
    Suggestion(usize),
}

#[derive(Default)]
pub struct Cursor {
    pub row: usize,
    pub col: usize,
    pub top: usize,
    pub left: usize,
    pub height: usize,
    pub columns: usize,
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
    pub page_size: usize,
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
    pub running: bool,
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
            transaction: false,
            autocommit: false,
            database: None,
            limit: 20,
            timeout: 5,
            preview: None,
            more_keys: false,
            prefix: String::new(),
        }
    }
}

impl View {
    pub fn shown_result(&self) -> &QueryResult {
        self.script
            .tabs
            .get(self.script.selected)
            .map_or(&self.result, |tab| &tab.result)
    }

    pub fn shown_result_mut(&mut self) -> &mut QueryResult {
        self.script
            .tabs
            .get_mut(self.script.selected)
            .map_or(&mut self.result, |tab| &mut tab.result)
    }

    fn job_result(&mut self, purpose: &Purpose) -> &mut QueryResult {
        match purpose {
            Purpose::Sql(index) => &mut self.script.tabs[*index].result,
            _ => &mut self.result,
        }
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
        }
    }
}

pub struct Detail {
    pub title: String,
    pub raw: String,
    pub json: Option<String>,
    pub formatted: bool,
    pub scroll: u16,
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
    Manage(usize),
    EnableAutocommit {
        confirm: bool,
    },
    Confirm(Confirmation),
    Filter(String),
    Help,
}

#[derive(Clone, Copy)]
pub enum Confirmation {
    Remove,
    Credentials,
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
            remember: profile.credential_ref.is_some(),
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
            Field::Password => "•".repeat(self.secret.chars().count()),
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
                if self.profile.credential_ref.is_some() || self.profile.password_env.is_some() =>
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
            Field::Password => self.secret[..self.cursor].chars().count(),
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
    Test,
    Disconnect,
    Objects,
    Query,
    Sql(usize),
    Transaction(TransactionAction),
    Preview,
    Structure(Object),
    Scan,
    Suggest,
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
}

impl App {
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

    pub fn is_connected(&self, name: &str) -> bool {
        self.views.get(name).is_some_and(|view| view.connected)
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
        self.job
            .as_ref()
            .is_some_and(|job| !matches!(job.purpose, Purpose::Disconnect))
    }

    pub fn sidebar_items(&self) -> Vec<SidebarItem> {
        let mut items = self
            .config
            .connections
            .iter()
            .map(|p| SidebarItem::Profile(p.name.clone()))
            .collect::<Vec<_>>();
        if let Some(view) = self.view() {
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
        self.active = Some(name.into());
        self.selected = Some(SidebarItem::Profile(name.into()));
        self.views.entry(name.into()).or_default();
        self.completion = None;
        self.notice.clear();
        if connect && !self.view().is_some_and(|view| view.connected) {
            self.start(Action::Connect, Purpose::Connect);
        } else if connect
            && !self.busy()
            && self
                .profile()
                .is_some_and(|profile| profile.driver == Driver::Mysql)
            && self.view().is_some_and(|view| view.objects.is_empty())
        {
            self.start(Action::Objects, Purpose::Objects);
        }
    }

    fn start(&mut self, action: Action, purpose: Purpose) {
        if self.busy() {
            self.notice = "正在等待当前操作".into();
            return;
        }
        let Some(owner) = self.active.clone() else {
            self.notice = "请先新建连接（F2）".into();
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
            view.result = QueryResult::default();
            view.script = ScriptResults::default();
        }
        let status = match purpose {
            Purpose::Connect => "正在连接…",
            Purpose::Objects => "正在读取对象…",
            Purpose::Suggest => "正在补全…",
            _ => "正在等待…",
        };
        let result = view.job_result(&purpose);
        result.error = None;
        result.status = status.into();
        result.running = true;
        let limit = if matches!(purpose, Purpose::Preview) {
            view.preview
                .as_ref()
                .map_or(view.limit, |preview| preview.page_size)
        } else {
            view.limit
        };
        let pending = self
            .worker
            .start(profile, secret, action, limit, view.timeout);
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
            let Some(job) = self.job.as_ref().filter(|job| job.pending.id == event.id) else {
                continue;
            };
            updated = true;
            match event.update {
                Update::Columns(columns) => {
                    if let Some(view) = self.views.get_mut(&job.owner) {
                        view.job_result(&job.purpose).grid.columns = columns;
                    }
                }
                Update::Rows(rows) => {
                    if let Some(view) = self.views.get_mut(&job.owner) {
                        view.job_result(&job.purpose).grid.rows.extend(rows);
                    }
                }
                Update::Finished { result, connected } => {
                    let job = self.job.take().unwrap();
                    let next =
                        if matches!(job.purpose, Purpose::Sql(_)) && connected && result.is_ok() {
                            Some(job.owner.clone())
                        } else {
                            None
                        };
                    self.finish(job, result, connected);
                    if let Some(owner) = next {
                        self.run_next_sql(owner);
                    }
                }
            }
        }
        updated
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
        let Some(view) = self.views.get_mut(&job.owner) else {
            return;
        };
        view.job_result(&job.purpose).running = false;
        let had_transaction = view.transaction;
        view.connected = connected;
        if !connected || matches!(job.purpose, Purpose::Connect) {
            view.database = None;
        }
        if !connected {
            view.transaction = false;
            view.autocommit = false;
            view.objects.clear();
            view.more_keys = false;
            view.settle_receipts(ReceiptState::Unknown);
            if let Some(preview) = &mut view.preview {
                preview.next = None;
            }
        }
        match result {
            Err(mut error) => {
                if had_transaction && !connected {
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
                if let Some(database) = outcome.database {
                    view.database = Some(database);
                }
                if let Some(state) = outcome.transaction {
                    view.transaction = state;
                }
                if let Some(state) = outcome.autocommit {
                    view.autocommit = state;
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
                }
                if matches!(job.purpose, Purpose::Query | Purpose::Scan) {
                    view.more_keys = outcome.more_keys;
                }
                let result = view.job_result(&job.purpose);
                if !outcome.message.is_empty() {
                    result.status = outcome.message;
                }
                if matches!(
                    job.purpose,
                    Purpose::Sql(_) | Purpose::Query | Purpose::Preview | Purpose::Scan
                ) {
                    result.truncated = outcome.truncated;
                    result
                        .status
                        .push_str(&format!(" · {} ms", job.started.elapsed().as_millis()));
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
                        Purpose::Connect
                            if self
                                .profile()
                                .is_some_and(|profile| profile.driver == Driver::Mysql) =>
                        {
                            self.start(Action::Objects, Purpose::Objects);
                        }
                        Purpose::Disconnect if had_transaction => {
                            if let Some(view) = self.view_mut() {
                                view.result.status.push_str(" · 事务会话已丢失");
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    fn preview(&mut self, object: Object) {
        if self.busy() {
            return;
        }
        if let Some(view) = self.view_mut() {
            view.preview = Some(Preview {
                object: object.clone(),
                pages: vec![None],
                next: None,
                page_size: view.limit,
            });
            view.more_keys = false;
        }
        self.focus = Focus::Results;
        self.start(Action::Preview(object, None), Purpose::Preview);
    }

    fn page(&mut self, forward: bool) {
        if self.busy() {
            return;
        }
        let Some(view) = self.view_mut() else {
            return;
        };
        if !view.connected {
            return;
        }
        if let Some(preview) = &mut view.preview {
            if forward {
                let Some(next) = preview.next.take() else {
                    return;
                };
                preview.pages.push(Some(next));
            } else if preview.pages.len() > 1 {
                preview.pages.pop();
            } else {
                return;
            }
            let action = Action::Preview(
                preview.object.clone(),
                preview.pages.last().cloned().flatten(),
            );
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
        let Some(driver) = self.profile().map(|p| p.driver) else {
            self.notice = "请先新建连接（F2）".into();
            return;
        };
        let owner = self.active.clone().unwrap();
        let view = self.view_mut().unwrap();
        if !view.connected {
            self.notice = "请先连接（F4）".into();
            return;
        }
        let lines = view.editor.lines();
        let (row, col) = view.editor.cursor();
        let input = lines.join("\n");
        let selection = view.editor.selection_range().map(|(start, end)| {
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
        let connected = view.connected;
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
        let grid = &view.shown_result().grid;
        let Some(value) = grid.rows.get(row).and_then(|row| row.get(col)) else {
            return;
        };
        let raw = value.clone().unwrap_or_else(|| "NULL".into());
        let json = if raw.trim_start().starts_with(['{', '[']) {
            serde_json::from_str::<serde_json::Value>(&raw)
                .ok()
                .and_then(|value| serde_json::to_string_pretty(&value).ok())
        } else {
            None
        };
        let title = format!("{} · 第 {} 行", grid.columns[col], row + 1);
        self.modal = Some(Modal::Detail(Detail {
            title,
            raw,
            formatted: json.is_some(),
            json,
            scroll: 0,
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
        let mut profile = form.build()?;
        let mut proposed = self.config.clone();
        let original = form.original.as_deref();
        let index = original.and_then(|name| {
            proposed
                .connections
                .iter()
                .position(|profile| profile.name == name)
        });
        let old_ref = index.and_then(|index| proposed.connections[index].credential_ref.clone());
        if !form.secret.is_empty() {
            profile.password_env = None;
        }
        let mut new_ref = None;
        if form.remember && !form.secret.is_empty() {
            let reference = uuid::Uuid::new_v4().to_string();
            profile.credential_ref = Some(reference.clone());
            new_ref = Some(reference);
        } else if !form.remember {
            profile.credential_ref = None;
        }
        if let Some(index) = index {
            proposed.connections[index] = profile.clone();
        } else {
            proposed.connections.push(profile.clone());
        }
        proposed.validate()?;
        let old_ref = old_ref
            .as_deref()
            .filter(|reference| Some(*reference) != profile.credential_ref.as_deref());
        self.persist_config(
            &proposed,
            old_ref,
            new_ref
                .as_deref()
                .map(|reference| (reference, form.secret.as_str())),
        )?;
        self.config = proposed;
        if let Some(original) = original {
            self.worker.forget(original);
            if let Some(mut view) = self.views.remove(original) {
                view.connected = false;
                view.transaction = false;
                view.autocommit = false;
                view.objects.clear();
                view.expanded.clear();
                view.preview = None;
                view.result = QueryResult::default();
                view.script = ScriptResults::default();
                view.database = None;
                view.more_keys = false;
                view.result.status = "配置已保存，按 F4 连接".into();
                self.views.insert(profile.name.clone(), view);
            }
            if let Some(secret) = self.secrets.remove(original) {
                self.secrets.insert(profile.name.clone(), secret);
            }
        }
        if profile.credential_ref.is_some() || profile.password_env.is_some() {
            self.secrets.remove(&profile.name);
        } else if !form.secret.is_empty() {
            self.secrets
                .insert(profile.name.clone(), std::mem::take(&mut form.secret));
        }
        self.select_profile(&profile.name, false);
        self.notice = "配置已保存，按 F4 连接".into();
        Ok(())
    }

    fn persist_config(
        &self,
        proposed: &Config,
        old: Option<&str>,
        new: Option<(&str, &str)>,
    ) -> anyhow::Result<()> {
        proposed.validate()?;
        let _lock = config::lock(&self.path)?;
        anyhow::ensure!(
            config::load(&self.path)? == self.config,
            "配置已在外部更改，请重新启动后再保存"
        );
        if let Some((reference, password)) = new {
            config::store_password(reference, password)?;
        }
        let backup = match old.map(config::take_password).transpose() {
            Ok(backup) => backup.flatten(),
            Err(error) => return Err(remove_new_credential(new, error)),
        };
        if let Err(error) = config::save(&self.path, proposed) {
            let restore = old
                .zip(backup.as_ref())
                .map(|(reference, password)| config::store_password(reference, password))
                .transpose();
            let error = match restore {
                Ok(_) => error,
                Err(restore) => error.context(format!("恢复旧凭据失败 · {restore:#}")),
            };
            return Err(remove_new_credential(new, error));
        }
        Ok(())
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

    pub fn manage_items(&self) -> [&'static str; 3] {
        let connected = self.view().is_some_and(|view| view.connected);
        [
            if connected { "断开连接" } else { "重连" },
            "清除凭据",
            "删除连接",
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
            }));
        }
    }

    fn execute_manage(&mut self, selected: usize) {
        match selected {
            0 if self.view().is_some_and(|view| view.connected) => {
                self.start(Action::Disconnect, Purpose::Disconnect)
            }
            0 => self.start(Action::Connect, Purpose::Connect),
            1 => self.modal = Some(Modal::Confirm(Confirmation::Credentials)),
            2 => self.modal = Some(Modal::Confirm(Confirmation::Remove)),
            _ => {}
        }
    }

    fn confirm(&mut self, target: Confirmation) -> anyhow::Result<()> {
        anyhow::ensure!(!self.busy(), "请等待当前操作完成");
        let Some(profile) = self.profile().cloned() else {
            return Ok(());
        };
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
                }
            }
        }
        self.persist_config(&proposed, profile.credential_ref.as_deref(), None)?;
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
        Ok(())
    }

    pub fn on_event(&mut self, event: Input) {
        match event {
            Input::Key(key) if key.kind != KeyEventKind::Release => self.key(key),
            Input::Paste(text) => match &mut self.modal {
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
                        if let Some(action) = hit {
                            self.click(action);
                        }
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
                        } else if matches!(hit, Some(Click::Detail(_, _))) {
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
                        if self.modal.is_none() && matches!(hit, Some(Click::Detail(_, _))) =>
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
            _ => {}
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
            result
                .cursor
                .move_by(dy, dx, result.grid.rows.len(), result.grid.columns.len());
        }
    }

    fn select_result(&mut self, index: usize) {
        if let Some(view) = self.view_mut()
            && index < view.script.tabs.len()
        {
            view.script.selected = index;
            self.focus = Focus::Results;
            self.completion = None;
        }
    }

    fn key(&mut self, key: KeyEvent) {
        if key.code == KeyCode::F(10)
            || (key.code == KeyCode::Char('c')
                && key.modifiers == KeyModifiers::CONTROL
                && self.focus != Focus::Editor)
        {
            self.exit = true;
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
        let action = match key.code {
            KeyCode::F(1) => {
                self.modal = Some(Modal::Help);
                return;
            }
            KeyCode::F(2) => Some(Click::New),
            KeyCode::F(3) => Some(Click::Edit),
            KeyCode::F(4) => {
                if !self.view().is_some_and(|view| view.connected) {
                    self.start(Action::Connect, Purpose::Connect);
                }
                return;
            }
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
                    KeyCode::Enter
                        if self.view().is_some_and(|view| {
                            let result = view.shown_result();
                            result.error.is_some() && result.grid.rows.is_empty()
                        }) =>
                    {
                        self.open_error_details()
                    }
                    KeyCode::Enter => {
                        if let Some(view) = self.view() {
                            let cursor = &view.shown_result().cursor;
                            self.open_detail(cursor.row, cursor.col);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    fn close_modal(&mut self) {
        if let Some(job) = self
            .job
            .as_mut()
            .filter(|job| matches!(job.purpose, Purpose::Test))
        {
            job.pending.cancel();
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
            Modal::Manage(mut selected) => {
                match key.code {
                    KeyCode::Enter => {
                        self.execute_manage(selected);
                        return;
                    }
                    KeyCode::Up => selected = selected.saturating_sub(1),
                    KeyCode::Down | KeyCode::Tab => selected = (selected + 1) % 3,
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
            Modal::Help => self.modal = Some(Modal::Help),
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
                Click::ManageItem(index) => {
                    self.modal = None;
                    self.execute_manage(index);
                }
                Click::ConfirmAutocommit
                    if matches!(self.modal, Some(Modal::EnableAutocommit { .. })) =>
                {
                    self.modal = None;
                    self.execute_transaction(TransactionAction::CommitAndEnable);
                }
                Click::Format | Click::Raw => {
                    if let Some(Modal::Detail(detail)) = &mut self.modal {
                        detail.formatted = matches!(action, Click::Format);
                        detail.scroll = 0;
                    }
                }
                _ => {}
            }
            return;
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
            Click::Commit => self.execute_transaction(TransactionAction::Commit),
            Click::Rollback => self.execute_transaction(TransactionAction::Rollback),
            Click::ErrorDetails => self.open_error_details(),
            Click::Stop => {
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
                    .filter(|view| view.connected)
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
                    && let Some(view) = self.view().filter(|view| view.connected)
                {
                    self.modal = Some(Modal::Filter(view.prefix.clone()));
                }
            }
            Click::Refresh => {
                if self
                    .profile()
                    .is_some_and(|profile| profile.driver == Driver::Mysql)
                    && self.view().is_some_and(|view| view.connected)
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
            Click::Quit => self.exit = true,
            Click::Detail(row, col) => {
                self.focus = Focus::Results;
                if let Some(view) = self.view_mut() {
                    let cursor = &mut view.shown_result_mut().cursor;
                    cursor.row = row;
                    cursor.col = col;
                }
                self.open_detail(row, col);
            }
            Click::Suggestion(index) => self.accept(index),
            _ => {}
        }
    }
}

fn remove_new_credential(new: Option<(&str, &str)>, error: anyhow::Error) -> anyhow::Error {
    match new
        .map(|(reference, _)| config::clear_password(reference))
        .transpose()
    {
        Ok(_) => error,
        Err(cleanup) => error.context(format!("回滚新凭据失败 · {cleanup:#}")),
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
mod form_tests {
    use super::*;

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
