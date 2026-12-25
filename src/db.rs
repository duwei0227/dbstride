use crate::{
    config::{self, Driver, Password, Profile},
    query,
};
use anyhow::{Context, Result, bail, ensure};
use mysql_async::{
    Conn, Opts, OptsBuilder, Row as MysqlRow, SslOpts, Value as MysqlValue, consts::StatusFlags,
    prelude::Queryable,
};
use redis::{
    ConnectionAddr, ConnectionInfo, RedisConnectionInfo, Value as RedisValue,
    cluster::{ClusterClient, TlsMode},
    cluster_async::ClusterConnection,
    cluster_routing::{RoutingInfo, SingleNodeRoutingInfo},
};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs::File,
    future::Future,
    io::{BufRead, BufReader, BufWriter, Seek, SeekFrom, Write},
    sync::{Arc, Mutex as StdMutex, mpsc},
    time::Duration,
};
use tokio::sync::{Mutex, oneshot};
use tokio::time::{Instant, sleep_until, timeout as with_timeout};

#[path = "mysql_edit.rs"]
mod mysql_edit;

pub type Row = Vec<Option<String>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Object {
    pub schema: String,
    pub name: String,
    pub view: bool,
}

impl Object {
    pub fn label(&self) -> String {
        format!("{}.{}", self.schema, self.name)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditTarget {
    pub object: Object,
    pub keys: Vec<usize>,
    pub key_columns: Vec<EditColumn>,
    pub columns: Vec<Option<EditColumn>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditColumn {
    pub name: String,
    pub kind: String,
    pub nullable: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CellChange {
    pub key: Row,
    pub column: usize,
    pub before: Option<String>,
    pub after: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditConflict {
    pub change: CellChange,
    pub current: Option<Option<String>>,
}

pub enum EditResult {
    Edited(Vec<Option<String>>),
    Conflict(EditConflict),
}

#[derive(Default)]
pub struct Structure {
    pub fields: Vec<Row>,
    pub indexes: Vec<Row>,
}

#[derive(Clone, Default)]
pub struct Grid {
    pub columns: Vec<String>,
    pub rows: Vec<Row>,
}

pub struct ResultPages {
    file: File,
    offsets: Vec<u64>,
}

impl ResultPages {
    pub fn page_count(&self) -> usize {
        self.offsets.len()
    }

    pub fn read_page(&mut self, index: usize) -> Result<Vec<Row>> {
        let offset = *self.offsets.get(index).context("结果页不存在")?;
        self.file.seek(SeekFrom::Start(offset))?;
        BufReader::new(&self.file)
            .lines()
            .take(query::RESULT_PAGE_SIZE)
            .map(|line| Ok(serde_json::from_str(&line?)?))
            .collect()
    }
}

struct ResultPageWriter {
    file: BufWriter<File>,
    offsets: Vec<u64>,
    row_count: usize,
}

impl ResultPageWriter {
    fn new() -> Result<Self> {
        Ok(Self {
            file: BufWriter::new(tempfile::tempfile().context("无法创建查询结果缓存")?),
            offsets: Vec::new(),
            row_count: 0,
        })
    }

    fn push(&mut self, row: &Row) -> Result<()> {
        if self.row_count.is_multiple_of(query::RESULT_PAGE_SIZE) {
            self.offsets.push(self.file.stream_position()?);
        }
        serde_json::to_writer(&mut self.file, row)?;
        self.file.write_all(b"\n")?;
        self.row_count += 1;
        Ok(())
    }

    fn finish(self) -> Result<Box<ResultPages>> {
        let file = self.file.into_inner().map_err(|error| error.into_error())?;
        Ok(Box::new(ResultPages {
            file,
            offsets: self.offsets,
        }))
    }
}

pub enum Action {
    Connect,
    Test,
    Disconnect,
    Objects,
    Sql(String),
    SqlPage(SqlPagination, usize),
    Command(String),
    Structure(Object),
    Preview {
        object: Object,
        after: Option<String>,
        page: usize,
        count_total: bool,
    },
    Scan(Option<String>),
    CompleteKeys(String),
    CompleteColumns(Object),
    Transaction(TransactionAction),
    EditCells(EditTarget, Vec<CellChange>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SessionKind {
    Editor,
    Browser,
}

#[derive(Clone, Copy)]
pub enum TransactionAction {
    Commit,
    Rollback,
    SetAutocommit(bool),
    CommitAndEnable,
}

pub enum Update {
    Columns(Vec<String>),
    Rows(Vec<Row>),
    Counting,
    Finished {
        result: Result<Outcome, Failure>,
        connected: bool,
        mysql_status: Option<StatusFlags>,
    },
}

#[derive(Default)]
pub struct Outcome {
    pub message: String,
    pub objects: Option<Vec<Object>>,
    pub structure: Option<Structure>,
    pub next: Option<String>,
    pub more_keys: bool,
    pub suggestions: Vec<String>,
    pub database: Option<String>,
    pub transaction: Option<bool>,
    pub autocommit: Option<bool>,
    pub affected_rows: Option<u64>,
    pub truncated: bool,
    pub pages: Option<Box<ResultPages>>,
    pub sql_pagination: Option<SqlPagination>,
    pub preview_total_pages: Option<usize>,
    pub preview_total_rows: Option<usize>,
    pub preview_has_next: bool,
    pub returned_rows: Option<usize>,
    pub reached_default_limit: Option<usize>,
    pub edit_target: Option<Box<EditTarget>>,
    pub edit_result: Option<Box<EditResult>>,
}

#[derive(Clone)]
pub struct SqlPagination {
    sql: String,
    database: Option<String>,
    connection_id: u32,
    pub total_rows: usize,
}

impl SqlPagination {
    pub fn page_count(&self) -> usize {
        self.total_rows.div_ceil(query::RESULT_PAGE_SIZE)
    }
}

pub struct Failure {
    pub summary: String,
    pub detail: String,
    pub hint: Option<&'static str>,
}

impl Failure {
    fn interrupted(stop: StopReason, seconds: u64) -> Self {
        let summary = match stop {
            StopReason::Timeout(true) => format!("结果读取超时（{seconds} 秒），已取消当前语句"),
            StopReason::Timeout(false) => format!("SQL 执行超时（{seconds} 秒），已取消当前语句"),
            StopReason::Requested => "已取消当前语句".into(),
        };
        Self {
            summary,
            detail: "MySQL 已中断当前语句，原会话仍可用。已显示的结果可能不完整。".into(),
            hint: Some("如涉及写入或提交，请核对结果及当前事务状态。"),
        }
    }

    fn stopped(stop: StopReason, seconds: u64, had_session: bool) -> Self {
        match stop {
            StopReason::Timeout(reading_results) => {
                Self::timed_out(seconds, had_session, reading_results)
            }
            StopReason::Requested if had_session => {
                "客户端已停止等待。执行会话已断开，执行结果可能未知".into()
            }
            StopReason::Requested => "客户端已停止等待".into(),
        }
    }

    fn timed_out(seconds: u64, had_session: bool, reading_results: bool) -> Self {
        if reading_results {
            return Self {
                summary: format!("结果读取超时（{seconds} 秒），已保留已显示的行"),
                detail: format!(
                    "查询已开始返回数据，但后续结果超过 {seconds} 秒没有进展。当前结果可能不完整，客户端已断开会话。"
                ),
                hint: Some("按 F4 重连。涉及写入或提交时，重试前请先核对原执行结果。"),
            };
        }
        let summary = format!("已超时（{seconds} 秒）");
        if had_session {
            Self {
                summary: format!("{summary}，会话已断开"),
                detail: format!(
                    "客户端等待 {seconds} 秒后关闭了会话。若本次执行涉及写入或提交，服务端结果可能未知。"
                ),
                hint: Some("按 F7 延长超时，按 F4 重连。重试写入前请先核对原执行结果。"),
            }
        } else {
            Self {
                summary,
                detail: format!("客户端等待 {seconds} 秒后结束了本次连接尝试。"),
                hint: None,
            }
        }
    }
}

impl From<&str> for Failure {
    fn from(summary: &str) -> Self {
        Self {
            summary: summary.into(),
            detail: summary.into(),
            hint: None,
        }
    }
}

impl From<anyhow::Error> for Failure {
    fn from(error: anyhow::Error) -> Self {
        if let Some(mysql_async::Error::Server(server)) = error.downcast_ref::<mysql_async::Error>()
        {
            let missing_database = server.code == 1046;
            return Self {
                summary: if missing_database {
                    "未选择数据库".into()
                } else {
                    server.message.clone()
                },
                detail: format!(
                    "MySQL {} · SQLSTATE {}\n{}",
                    server.code, server.state, server.message
                ),
                hint: missing_database.then_some("执行 USE 库名，或在 SQL 中使用 库名.表名。"),
            };
        }
        let summary = error.to_string();
        let detail = format!("{error:#}");
        Self {
            summary,
            detail,
            hint: None,
        }
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.detail)
    }
}

pub struct Event {
    pub id: u64,
    pub update: Update,
}

struct Output {
    id: u64,
    tx: mpsc::Sender<Event>,
    result_activity: StdMutex<Option<Instant>>,
}

impl Output {
    fn send(&self, update: Update) {
        let _ = self.tx.send(Event {
            id: self.id,
            update,
        });
    }

    fn grid(&self, columns: &[&str], rows: Vec<Row>) {
        self.send(Update::Columns(
            columns.iter().map(|name| (*name).to_owned()).collect(),
        ));
        self.send(Update::Rows(rows));
    }

    fn received_result(&self) {
        *self.result_activity.lock().unwrap() = Some(Instant::now());
    }

    async fn wait_until_idle(&self, duration: Duration) -> bool {
        let mut deadline = Instant::now() + duration;
        loop {
            sleep_until(deadline).await;
            let last_result = *self.result_activity.lock().unwrap();
            match last_result {
                Some(last) if last + duration > Instant::now() => deadline = last + duration,
                _ => return last_result.is_some(),
            }
        }
    }
}

pub struct Pending {
    pub id: u64,
    cancel: Option<oneshot::Sender<()>>,
}

impl Pending {
    pub fn cancel(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            let _ = cancel.send(());
        }
    }
}

type Slot = Arc<Mutex<Option<Session>>>;
const SESSION_CLOSE_TIMEOUT: Duration = Duration::from_millis(750);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Default)]
struct ProfileSessions {
    editor: Slot,
    browser: Slot,
}

impl ProfileSessions {
    async fn close(self) {
        async fn close_slot(slot: Slot) {
            if let Some(session) = slot.lock().await.take() {
                let _ = session.close().await;
            }
        }
        tokio::join!(close_slot(self.editor), close_slot(self.browser));
    }
}

#[derive(Clone, Copy)]
enum StopReason {
    Timeout(bool),
    Requested,
}

pub struct Worker {
    runtime: tokio::runtime::Runtime,
    slots: HashMap<String, ProfileSessions>,
    tx: mpsc::Sender<Event>,
    pub rx: mpsc::Receiver<Event>,
    id: u64,
}

impl Worker {
    pub fn new() -> Result<Self> {
        let (tx, rx) = mpsc::channel();
        Ok(Self {
            runtime: tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .worker_threads(2)
                .build()?,
            slots: HashMap::new(),
            tx,
            rx,
            id: 0,
        })
    }

    pub fn forget(&mut self, name: &str) {
        if let Some(sessions) = self.slots.remove(name) {
            self.runtime.spawn(sessions.close());
        }
    }

    pub fn shutdown(self) {
        let Self { runtime, slots, .. } = self;
        let started = std::time::Instant::now();
        runtime.block_on(async {
            let mut closing = tokio::task::JoinSet::new();
            for sessions in slots.into_values() {
                closing.spawn(sessions.close());
            }
            let _ = with_timeout(SHUTDOWN_TIMEOUT, async {
                while closing.join_next().await.is_some() {}
            })
            .await;
        });
        runtime.shutdown_timeout(SHUTDOWN_TIMEOUT.saturating_sub(started.elapsed()));
    }

    pub fn start(
        &mut self,
        profile: Profile,
        password: Option<Password>,
        action: Action,
        limit: usize,
        timeout: u64,
    ) -> Pending {
        self.start_in(
            profile,
            password,
            action,
            limit,
            timeout,
            SessionKind::Editor,
        )
    }

    pub fn start_in(
        &mut self,
        profile: Profile,
        password: Option<Password>,
        action: Action,
        limit: usize,
        timeout: u64,
        kind: SessionKind,
    ) -> Pending {
        self.id += 1;
        let output = Output {
            id: self.id,
            tx: self.tx.clone(),
            result_activity: StdMutex::new(None),
        };
        let slot = if matches!(action, Action::Test) {
            Slot::default()
        } else {
            let slots = self.slots.entry(profile.name.clone()).or_default();
            match kind {
                SessionKind::Editor => slots.editor.clone(),
                SessionKind::Browser => slots.browser.clone(),
            }
        };
        let (cancel, mut cancelled) = oneshot::channel();
        self.runtime.spawn(async move {
            let mut saved = slot.lock().await;
            let mut session = saved.take();
            let had_session = session.is_some();
            let cancel_target = match (&session, &action) {
                (Some(Session::Mysql(conn, Some(server_uuid))), Action::Sql(_) | Action::SqlPage(..)) => {
                    Some(MysqlCancelTarget {
                        opts: conn.opts().clone(),
                        server_uuid: server_uuid.clone(),
                        connection_id: conn.id(),
                    })
                }
                _ => None,
            };
            let test = matches!(action, Action::Test);
            let (executed, stop) = {
                let mut future = std::pin::pin!(async {
                    match action {
                        Action::Connect | Action::Test => {
                            let supplied = match password {
                                Some(password) => Some(password),
                                None => {
                                    let profile = profile.clone();
                                    tokio::task::spawn_blocking(move || config::password(&profile))
                                        .await??
                                }
                            };
                            let connected = Session::connect(
                                &profile,
                                supplied.as_deref().map(String::as_str),
                                kind,
                            )
                            .await?;
                            if test {
                                let _ = connected.close().await;
                                return Ok(Outcome {
                                    message: "连接测试成功".into(),
                                    ..Outcome::default()
                                });
                            }
                            session = Some(connected);
                            Ok(Outcome {
                                message: "已连接".into(),
                                transaction: Some(false),
                                ..Outcome::default()
                            })
                        }
                        Action::Disconnect => {
                            if let Some(session) = session.take() {
                                session.close().await?;
                            }
                            Ok(Outcome {
                                message: "已断开".into(),
                                transaction: Some(false),
                                ..Outcome::default()
                            })
                        }
                        action => {
                            session
                                .as_mut()
                                .context("请先连接")?
                                .execute(&profile, action, limit, &output)
                                .await
                        }
                    }
                });
                let stop_request = async {
                    tokio::select! {
                        reading_results = output.wait_until_idle(Duration::from_secs(timeout)) => StopReason::Timeout(reading_results),
                        _ = &mut cancelled => StopReason::Requested,
                    }
                };
                tokio::select! {
                    biased;
                    result = &mut future => (Some(result), None),
                    reason = stop_request => {
                        let executed = if let Some(target) = cancel_target {
                            finish_mysql_after_stop(target, &mut future).await
                        } else {
                            None
                        };
                        (executed, Some(reason))
                    }
                }
            };
            let mut recovered_status = None;
            let mut close_session = false;
            let mut result = match (executed, stop) {
                (Some(Err(error)), Some(reason))
                    if matches!(error.downcast_ref::<mysql_async::Error>(),
                        Some(mysql_async::Error::Server(server)) if server.code == 1317) =>
                {
                    let Some(Session::Mysql(conn, _)) = &mut session else {
                        unreachable!()
                    };
                    if matches!(
                        with_timeout(Duration::from_secs(3), conn.query_drop("DO 0")).await,
                        Ok(Ok(()))
                    ) {
                        recovered_status = mysql_status(conn);
                        Err(Failure::interrupted(reason, timeout))
                    } else {
                        close_session = true;
                        Err(Failure::stopped(reason, timeout, had_session))
                    }
                }
                (Some(result), _) => {
                    close_session = result.as_ref().err().is_some_and(fatal);
                    result.map_err(Failure::from)
                }
                (None, Some(reason)) => {
                    close_session = true;
                    Err(Failure::stopped(reason, timeout, had_session))
                }
                (None, None) => unreachable!(),
            };
            if close_session && let Some(session) = session.take() {
                let _ = session.close().await;
            }
            let mysql_status = match &session {
                Some(Session::Mysql(conn, _)) => mysql_status(conn),
                _ => None,
            };
            if let (Ok(outcome), Some(flags)) = (&mut result, mysql_status) {
                outcome.transaction = Some(flags.contains(StatusFlags::SERVER_STATUS_IN_TRANS));
                outcome.autocommit = Some(flags.contains(StatusFlags::SERVER_STATUS_AUTOCOMMIT));
            }
            let connected = session.is_some();
            *saved = session;
            output.send(Update::Finished {
                result,
                connected,
                mysql_status: recovered_status,
            });
        });
        Pending {
            id: self.id,
            cancel: Some(cancel),
        }
    }
}

struct MysqlCancelTarget {
    opts: Opts,
    server_uuid: String,
    connection_id: u32,
}

async fn finish_mysql_after_stop(
    target: MysqlCancelTarget,
    mut running: impl Future<Output = Result<Outcome>> + Unpin,
) -> Option<Result<Outcome>> {
    with_timeout(Duration::from_secs(5), async {
        let control = async {
            let mut conn =
                Conn::new(OptsBuilder::from_opts(target.opts).db_name(None::<String>)).await?;
            let server_uuid: Option<String> = conn.query_first("SELECT @@server_uuid").await?;
            ensure!(
                server_uuid.as_deref() == Some(target.server_uuid.as_str()),
                "取消连接指向了不同的 MySQL 实例"
            );
            Ok::<_, anyhow::Error>(conn)
        };
        let mut control = tokio::select! {
            biased;
            result = &mut running => return result,
            connection = control => match connection {
                Ok(conn) => conn,
                Err(_) => return running.await,
            },
        };
        // Keep the original response alive and wait for the control request before reusing it.
        let kill = control.query_drop(format!("KILL QUERY {}", target.connection_id));
        let (result, _) = tokio::join!(running, kill);
        result
    })
    .await
    .ok()
}

fn fatal(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<mysql_async::Error>()
        .is_some_and(mysql_async::Error::is_fatal)
        || error
            .downcast_ref::<redis::RedisError>()
            .is_some_and(|error| error.is_io_error() || error.is_connection_dropped())
        || error.is::<mysql_edit::RecoveryError>()
}

enum Session {
    Mysql(Box<Conn>, Option<String>),
    Redis(RedisSession),
}

impl Session {
    async fn close(self) -> Result<()> {
        match self {
            Self::Mysql(conn, _) => {
                with_timeout(SESSION_CLOSE_TIMEOUT, conn.disconnect())
                    .await
                    .context("本地连接已关闭，MySQL 协议断开超时")?
                    .context("本地连接已关闭，MySQL 协议断开失败")?;
            }
            Self::Redis(session) => drop(session),
        }
        Ok(())
    }

    async fn connect(profile: &Profile, password: Option<&str>, kind: SessionKind) -> Result<Self> {
        match profile.driver {
            Driver::Mysql => {
                let ssl = profile.tls.then(|| {
                    let opts = SslOpts::default();
                    match &profile.ca_file {
                        Some(path) => opts.with_root_certs(vec![path.clone().into()]),
                        None => opts,
                    }
                });
                let opts = OptsBuilder::default()
                    .ip_or_hostname(profile.host().to_owned())
                    .tcp_port(profile.port())
                    .prefer_socket(false)
                    .user((!profile.username.is_empty()).then(|| profile.username.clone()))
                    .db_name((!profile.database.is_empty()).then(|| profile.database.clone()))
                    .pass(password)
                    .ssl_opts(ssl);
                let mut connection = Conn::new(opts).await.context("MySQL 连接失败")?;
                if profile.read_only || kind == SessionKind::Browser {
                    connection
                        .query_drop("SET SESSION TRANSACTION READ ONLY")
                        .await?;
                }
                if kind == SessionKind::Browser {
                    connection.query_drop("SET SESSION autocommit = 1").await?;
                    return Ok(Self::Mysql(Box::new(connection), None));
                }
                connection.query_drop("SET SESSION autocommit = 0").await?;
                let server_uuid = match connection
                    .query_first::<(u32, String), _>("SELECT CONNECTION_ID(), @@server_uuid")
                    .await
                {
                    Ok(identity) => identity
                        .filter(|(id, _)| *id == connection.id())
                        .map(|(_, uuid)| uuid),
                    Err(mysql_async::Error::Server(error)) if error.code == 1193 => None,
                    Err(error) => return Err(error.into()),
                };
                Ok(Self::Mysql(Box::new(connection), server_uuid))
            }
            Driver::Redis => Ok(Self::Redis(RedisSession::connect(profile, password).await?)),
        }
    }

    async fn execute(
        &mut self,
        profile: &Profile,
        action: Action,
        limit: usize,
        output: &Output,
    ) -> Result<Outcome> {
        match (self, action) {
            (Self::Mysql(conn, _), Action::Objects) => mysql_objects(conn).await,
            (Self::Mysql(conn, _), Action::Structure(object)) => {
                mysql_structure(conn, &object).await
            }
            (
                Self::Mysql(conn, _),
                Action::Preview {
                    object,
                    after,
                    page,
                    count_total,
                },
            ) => {
                mysql_preview(
                    conn,
                    &object,
                    (after.as_deref(), page, count_total),
                    limit.clamp(1, query::RESULT_PAGE_SIZE),
                    output,
                    !profile.read_only,
                )
                .await
            }
            (Self::Mysql(conn, _), Action::EditCells(target, changes)) => {
                ensure!(!profile.read_only, "客户端只读，已阻止执行");
                mysql_edit::apply(conn, &target, &changes).await
            }
            (Self::Mysql(conn, _), Action::Transaction(action)) => {
                mysql_transaction(conn, action).await
            }
            (Self::Mysql(conn, _), Action::Sql(sql)) => {
                let sql = query::single_sql(&sql)?;
                ensure!(
                    !profile.read_only || query::sql_read_only(sql),
                    "客户端只读，已阻止执行"
                );
                let upper = query::without_comments(sql).to_ascii_uppercase();
                let head = upper.split_whitespace().next().unwrap_or_default();
                let mut outcome = if matches!(
                    head,
                    "BEGIN" | "START" | "COMMIT" | "ROLLBACK" | "SAVEPOINT" | "RELEASE" | "USE"
                ) {
                    conn.query_drop(sql).await?;
                    Outcome {
                        message: "已执行".into(),
                        ..Outcome::default()
                    }
                } else {
                    let limited = query::mysql_with_default_limit(sql, limit);
                    let added_limit = matches!(limited, std::borrow::Cow::Owned(_));
                    let pagination = if added_limit && query::mysql_can_count_and_page(sql) {
                        // Finish the count before the user statement sets FOUND_ROWS().
                        let statement = conn.prep(limited.as_ref()).await?;
                        output.send(Update::Counting);
                        if let Some(total_rows) =
                            mysql_count_query(conn, sql, statement.columns().len()).await?
                        {
                            Some(SqlPagination {
                                sql: sql.to_owned(),
                                database: mysql_current_database(conn).await?,
                                connection_id: conn.id(),
                                total_rows,
                            })
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    let mut result =
                        mysql_query(conn, sql, limited.as_ref(), output, !profile.read_only)
                            .await?;
                    result.sql_pagination = pagination;
                    if added_limit
                        && result.sql_pagination.is_none()
                        && result.returned_rows == Some(limit.max(1))
                    {
                        result.truncated = true;
                        result.reached_default_limit = Some(limit.max(1));
                    }
                    result
                };
                if head == "USE" {
                    outcome.database = conn.query_first("SELECT DATABASE()").await?;
                }
                Ok(outcome)
            }
            (Self::Mysql(conn, _), Action::SqlPage(pagination, page)) => {
                ensure!(page < pagination.page_count(), "结果页不存在");
                ensure!(
                    conn.id() == pagination.connection_id
                        && mysql_current_database(conn).await? == pagination.database,
                    "执行会话或默认库已变化，请重新执行查询"
                );
                let offset = page * query::RESULT_PAGE_SIZE;
                let sql = format!(
                    "{}\nLIMIT {} OFFSET {offset}",
                    pagination.sql,
                    query::RESULT_PAGE_SIZE
                );
                mysql_query(conn, &pagination.sql, &sql, output, !profile.read_only).await
            }
            (Self::Mysql(conn, _), Action::CompleteColumns(object)) => {
                let columns: Vec<String> = conn.exec(
                    "SELECT COLUMN_NAME FROM information_schema.COLUMNS WHERE TABLE_SCHEMA=? AND TABLE_NAME=? ORDER BY ORDINAL_POSITION",
                    (&object.schema, &object.name)).await?;
                Ok(Outcome {
                    suggestions: columns,
                    ..Outcome::default()
                })
            }
            (Self::Redis(conn), Action::Command(text)) => {
                conn.command(profile, &text, limit, output).await
            }
            (Self::Redis(conn), Action::Scan(prefix)) => {
                conn.scan(prefix, limit.clamp(1, query::RESULT_PAGE_SIZE), output)
                    .await
            }
            (Self::Redis(conn), Action::CompleteKeys(prefix)) => conn.complete_keys(&prefix).await,
            _ => bail!("此连接不支持该操作"),
        }
    }
}

fn mysql_status(conn: &Conn) -> Option<StatusFlags> {
    conn.last_ok_packet().map(|packet| packet.status_flags())
}

async fn mysql_transaction(conn: &mut Conn, action: TransactionAction) -> Result<Outcome> {
    let (sql, message) = match action {
        TransactionAction::Commit => ("COMMIT AND NO CHAIN NO RELEASE", "事务已提交"),
        TransactionAction::Rollback => ("ROLLBACK AND NO CHAIN NO RELEASE", "事务已回滚"),
        TransactionAction::SetAutocommit(false) => ("SET SESSION autocommit = 0", "自动提交已关闭"),
        TransactionAction::CommitAndEnable => {
            ("SET SESSION autocommit = 1", "事务已提交，自动提交已开启")
        }
        TransactionAction::SetAutocommit(true) => {
            // Refresh the server flags without starting a table transaction.
            conn.query_drop("DO 0").await?;
            let status = mysql_status(conn).context("无法确认当前事务状态")?;
            ensure!(
                !status.contains(StatusFlags::SERVER_STATUS_IN_TRANS),
                "请先提交或回滚当前事务，再开启自动提交"
            );
            ("SET SESSION autocommit = 1", "自动提交已开启")
        }
    };
    conn.query_drop(sql).await?;
    Ok(Outcome {
        message: message.into(),
        ..Outcome::default()
    })
}

async fn mysql_objects(conn: &mut Conn) -> Result<Outcome> {
    let rows: Vec<(String, String, String)> = conn
        .query(
            "SELECT TABLE_SCHEMA,TABLE_NAME,TABLE_TYPE FROM information_schema.TABLES \
         WHERE TABLE_SCHEMA NOT IN ('information_schema','performance_schema','sys','mysql') \
         ORDER BY TABLE_SCHEMA,TABLE_NAME LIMIT 5001",
        )
        .await?;
    let truncated = rows.len() > 5000;
    let objects = rows
        .into_iter()
        .take(5000)
        .map(|(schema, name, kind)| Object {
            schema,
            name,
            view: kind == "VIEW",
        })
        .collect();
    Ok(Outcome {
        objects: Some(objects),
        message: if truncated {
            "仅加载前 5000 个对象"
        } else {
            "已加载数据库对象"
        }
        .into(),
        ..Outcome::default()
    })
}

async fn mysql_structure(conn: &mut Conn, object: &Object) -> Result<Outcome> {
    let args = (&object.schema, &object.name);
    let fields: Vec<MysqlRow> = conn.exec(
        "SELECT COLUMN_NAME,COLUMN_TYPE,IS_NULLABLE,COLUMN_DEFAULT,COLUMN_KEY,EXTRA \
         FROM information_schema.COLUMNS WHERE TABLE_SCHEMA=? AND TABLE_NAME=? ORDER BY ORDINAL_POSITION", args).await?;
    let indexes: Vec<MysqlRow> = conn.exec(
        "SELECT INDEX_NAME,COALESCE(COLUMN_NAME,EXPRESSION),IF(INDEX_NAME='PRIMARY','PRIMARY',IF(NON_UNIQUE=0,'UNIQUE',INDEX_TYPE)) \
         FROM information_schema.STATISTICS WHERE TABLE_SCHEMA=? AND TABLE_NAME=? ORDER BY INDEX_NAME,SEQ_IN_INDEX", args).await
        .or_else(|error| match error { mysql_async::Error::Server(ref error) if error.code == 1054 => Ok(Vec::new()), _ => Err(error) })?;
    let indexes = if indexes.is_empty() && !object.view {
        conn.exec("SELECT INDEX_NAME,COLUMN_NAME,IF(INDEX_NAME='PRIMARY','PRIMARY',IF(NON_UNIQUE=0,'UNIQUE',INDEX_TYPE)) FROM information_schema.STATISTICS WHERE TABLE_SCHEMA=? AND TABLE_NAME=? ORDER BY INDEX_NAME,SEQ_IN_INDEX", args).await?
    } else {
        indexes
    };
    Ok(Outcome {
        structure: Some(Structure {
            fields: fields.into_iter().map(mysql_row).collect(),
            indexes: indexes.into_iter().map(mysql_row).collect(),
        }),
        ..Outcome::default()
    })
}

fn ident(input: &str) -> String {
    format!("\x60{}\x60", input.replace('\x60', "\x60\x60"))
}

async fn mysql_preview(
    conn: &mut Conn,
    object: &Object,
    (after, page, count_total): (Option<&str>, usize, bool),
    limit: usize,
    output: &Output,
    editable: bool,
) -> Result<Outcome> {
    let primary: Vec<(String, String)> = if object.view {
        Vec::new()
    } else {
        conn.exec("SELECT COLUMN_NAME,DATA_TYPE FROM information_schema.COLUMNS WHERE TABLE_SCHEMA=? AND TABLE_NAME=? AND COLUMN_KEY='PRI'", (&object.schema,&object.name)).await?
    };
    let key = match primary.as_slice() {
        [(name, kind)]
            if matches!(
                kind.as_str(),
                "tinyint" | "smallint" | "mediumint" | "int" | "bigint"
            ) =>
        {
            Some(name)
        }
        _ => None,
    };
    let table = format!("{}.{}", ident(&object.schema), ident(&object.name));
    let mut sql = format!("SELECT * FROM {table}");
    let mut params = Vec::new();
    if let Some(key) = key {
        let escaped = ident(key);
        if let Some(after) = after {
            sql.push_str(&format!(" WHERE {escaped} > CAST(? AS DECIMAL(65,0))"));
            params.push(MysqlValue::from(after));
        }
        sql.push_str(&format!(" ORDER BY {escaped}"));
    } else if !primary.is_empty() {
        let columns = primary
            .iter()
            .map(|(name, _)| ident(name))
            .collect::<Vec<_>>();
        sql.push_str(&format!(" ORDER BY {}", columns.join(", ")));
    }
    sql.push_str(&format!(" LIMIT {}", limit + 1));
    if after.is_none() && page > 0 {
        sql.push_str(&format!(" OFFSET {}", page * limit));
    }
    let source = editable
        .then(|| mysql_edit::Source::preview(object))
        .flatten();
    let edit_table = mysql_edit::load_table(conn, source).await?;
    let mut result = conn.exec_iter(sql, params).await?;
    let mut edit =
        edit_table.and_then(|table| mysql_edit::Projection::new(table, result.columns_ref()));
    let columns = result
        .columns_ref()
        .iter()
        .map(|column| column.name_str().into_owned())
        .collect::<Vec<_>>();
    let key_index = key.and_then(|key| columns.iter().position(|column| column == key));
    output.send(Update::Columns(columns));
    let mut rows = Vec::new();
    let mut last = None;
    while rows.len() < limit {
        let Some(row) = result.next().await? else {
            break;
        };
        if let Some(edit) = &mut edit {
            edit.inspect(&row);
        }
        let row = mysql_row(row);
        last = key_index.and_then(|index| row[index].clone());
        rows.push(row);
    }
    let more = result.next().await?.is_some();
    result.drop_result().await?;
    let count = rows.len();
    output.send(Update::Rows(rows));
    output.received_result();
    let edit_target = edit.and_then(mysql_edit::Projection::target);
    let preview_total_rows = if count_total {
        output.send(Update::Counting);
        mysql_count(conn, format!("SELECT COUNT(*) FROM {table}")).await?
    } else {
        None
    };
    Ok(Outcome {
        message: format!("本页 {count} 行"),
        preview_total_pages: preview_total_rows.map(|total| total.div_ceil(limit)),
        preview_total_rows,
        preview_has_next: more,
        next: if more { last } else { None },
        edit_target,
        ..Outcome::default()
    })
}

async fn mysql_query(
    conn: &mut Conn,
    sql: &str,
    execution_sql: &str,
    output: &Output,
    editable: bool,
) -> Result<Outcome> {
    let source = editable.then(|| mysql_edit::select_source(sql)).flatten();
    // Inspect the source first so diagnostics still refer to the user's statement.
    let edit_table = mysql_edit::load_table(conn, source).await?;
    let mut result = conn.exec_iter(execution_sql, ()).await?;
    let mut edit =
        edit_table.and_then(|table| mysql_edit::Projection::new(table, result.columns_ref()));
    let columns: Vec<_> = result
        .columns_ref()
        .iter()
        .map(|column| column.name_str().into_owned())
        .collect();
    let affected = result.affected_rows();
    if columns.is_empty() {
        result.drop_result().await?;
        return Ok(Outcome {
            message: format!("受影响 {affected} 行"),
            affected_rows: Some(affected),
            ..Outcome::default()
        });
    }
    output.send(Update::Columns(columns));
    let page_size = query::RESULT_PAGE_SIZE;
    let mut first_page = Vec::new();
    let mut count = 0;
    while count < page_size {
        let Some(row) = result.next().await? else {
            break;
        };
        output.received_result();
        if let Some(edit) = &mut edit {
            edit.inspect(&row);
        }
        let row = mysql_row(row);
        first_page.push(row.clone());
        output.send(Update::Rows(vec![row]));
        count += 1;
    }
    let extra = if count == page_size {
        result.next().await?
    } else {
        None
    };
    let pages = if let Some(first_extra) = extra {
        let mut cache = ResultPageWriter::new()?;
        for row in first_page {
            cache.push(&row)?;
        }
        let mut next = Some(first_extra);
        while let Some(row) = next {
            output.received_result();
            if let Some(edit) = &mut edit {
                edit.inspect(&row);
            }
            cache.push(&mysql_row(row))?;
            count += 1;
            next = result.next().await?;
        }
        Some(cache.finish()?)
    } else {
        None
    };
    // Drain remaining sets without treating a progressing stream as idle.
    while !result.is_empty() {
        result.next().await?;
        output.received_result();
    }
    result.drop_result().await?;
    let edit_target = edit.and_then(mysql_edit::Projection::target);
    Ok(Outcome {
        message: format!("{count} 行"),
        returned_rows: Some(count),
        pages,
        edit_target,
        ..Outcome::default()
    })
}

async fn mysql_current_database(conn: &mut Conn) -> Result<Option<String>> {
    Ok(conn
        .query_first::<(Option<String>,), _>("SELECT DATABASE()")
        .await?
        .and_then(|(name,)| name))
}

async fn mysql_count(conn: &mut Conn, sql: String) -> Result<Option<usize>> {
    count_result(conn.query_first::<u64, _>(sql).await)
}

async fn mysql_count_query(conn: &mut Conn, sql: &str, columns: usize) -> Result<Option<usize>> {
    let count = format!("SELECT COUNT(*) FROM ({sql}\n) AS dbstride_count");
    let result = conn.query_first::<u64, _>(&count).await;
    if matches!(&result, Err(mysql_async::Error::Server(error)) if error.code == 1060)
        && columns > 0
    {
        let aliases = (1..=columns)
            .map(|index| format!("c{index}"))
            .collect::<Vec<_>>();
        return mysql_count(conn, format!("{count} ({})", aliases.join(", "))).await;
    }
    count_result(result)
}

fn count_result(result: mysql_async::Result<Option<u64>>) -> Result<Option<usize>> {
    match result {
        Ok(count) => Ok(count.and_then(|count| usize::try_from(count).ok())),
        // A refused count must not replace an already retrieved result grid.
        Err(mysql_async::Error::Server(error))
            if matches!(error.code, 1054 | 1060 | 1064 | 1142 | 1143 | 1235 | 1356) =>
        {
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}

fn mysql_row(row: MysqlRow) -> Row {
    use mysql_async::consts::ColumnType::{MYSQL_TYPE_DATE, MYSQL_TYPE_NEWDATE};
    let columns = row.columns();
    row.unwrap()
        .into_iter()
        .zip(columns.iter().map(|col| col.column_type()))
        .map(|(value, kind)| match value {
            MysqlValue::NULL => None,
            MysqlValue::Bytes(bytes) => Some(bytes_text(bytes)),
            MysqlValue::Int(value) => Some(value.to_string()),
            MysqlValue::UInt(value) => Some(value.to_string()),
            MysqlValue::Float(value) => Some(value.to_string()),
            MysqlValue::Double(value) => Some(value.to_string()),
            MysqlValue::Date(y, m, d, h, min, s, us) => Some(if us != 0 {
                format!("{y:04}-{m:02}-{d:02} {h:02}:{min:02}:{s:02}.{us:06}")
            } else if matches!(kind, MYSQL_TYPE_DATE | MYSQL_TYPE_NEWDATE) {
                format!("{y:04}-{m:02}-{d:02}")
            } else {
                format!("{y:04}-{m:02}-{d:02} {h:02}:{min:02}:{s:02}")
            }),
            MysqlValue::Time(neg, d, h, m, s, us) => {
                let sign = if neg { "-" } else { "" };
                let hours = u64::from(d) * 24 + u64::from(h);
                let fraction = if us == 0 {
                    String::new()
                } else {
                    format!(".{us:06}")
                };
                Some(format!("{sign}{hours:02}:{m:02}:{s:02}{fraction}"))
            }
        })
        .collect()
}

fn bytes_text(bytes: Vec<u8>) -> String {
    match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) => {
            use std::fmt::Write;
            let mut text = String::from("0x");
            for byte in error.into_bytes() {
                let _ = write!(text, "{byte:02x}");
            }
            text
        }
    }
}

enum RedisConnection {
    Standalone(redis::aio::MultiplexedConnection),
    Cluster(ClusterConnection),
}

struct RedisSession {
    connection: RedisConnection,
    scan: Option<Scan>,
}

#[derive(Clone, PartialEq, Eq)]
struct Node {
    host: String,
    port: u16,
}

impl Node {
    fn label(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
}

struct Scan {
    prefix: String,
    nodes: Vec<Option<Node>>,
    index: usize,
    cursor: u64,
    pending: VecDeque<(Option<Node>, Vec<u8>)>,
}

impl RedisSession {
    async fn connect(profile: &Profile, password: Option<&str>) -> Result<Self> {
        let username = (!profile.username.is_empty()).then(|| profile.username.clone());
        let db = profile.database.parse::<i64>().unwrap_or(0);
        let info = |host: &str, port: u16| ConnectionInfo {
            addr: if profile.tls {
                ConnectionAddr::TcpTls {
                    host: host.to_owned(),
                    port,
                    insecure: false,
                    tls_params: None,
                }
            } else {
                ConnectionAddr::Tcp(host.to_owned(), port)
            },
            redis: RedisConnectionInfo {
                db,
                username: username.clone(),
                password: password.map(str::to_owned),
                ..Default::default()
            },
        };
        let certs = if profile.tls {
            profile
                .ca_file
                .as_ref()
                .map(|path| -> Result<_> {
                    Ok(redis::TlsCertificates {
                        root_cert: Some(
                            std::fs::read(path)
                                .with_context(|| format!("读取 CA {}", path.display()))?,
                        ),
                        client_tls: None,
                    })
                })
                .transpose()?
        } else {
            None
        };
        let connection = if profile.cluster() {
            let seeds = profile
                .seeds
                .iter()
                .map(|node| config::seed_address(node).map(|(host, port)| info(host, port)))
                .collect::<Result<Vec<_>>>()?;
            let mut builder = ClusterClient::builder(seeds).retries(0);
            if profile.tls {
                builder = builder.tls(TlsMode::Secure);
            }
            if let Some(certs) = certs {
                builder = builder.certs(certs);
            }
            RedisConnection::Cluster(
                builder
                    .build()?
                    .get_async_connection()
                    .await
                    .context("Redis 集群连接失败")?,
            )
        } else {
            let info = info(profile.host(), profile.port());
            let client = match certs {
                Some(certs) => redis::Client::build_with_tls(info, certs)?,
                None => redis::Client::open(info)?,
            };
            RedisConnection::Standalone(
                client
                    .get_multiplexed_async_connection()
                    .await
                    .context("Redis 连接失败")?,
            )
        };
        Ok(Self {
            connection,
            scan: None,
        })
    }

    async fn execute(&mut self, command: &redis::Cmd, node: Option<&Node>) -> Result<RedisValue> {
        match &mut self.connection {
            RedisConnection::Standalone(conn) => Ok(command.query_async(conn).await?),
            RedisConnection::Cluster(conn) => match node {
                Some(node) => Ok(conn
                    .route_command(
                        command,
                        RoutingInfo::SingleNode(SingleNodeRoutingInfo::ByAddress {
                            host: node.host.clone(),
                            port: node.port,
                        }),
                    )
                    .await?),
                None => Ok(command.query_async(conn).await?),
            },
        }
    }

    async fn command(
        &mut self,
        profile: &Profile,
        text: &str,
        limit: usize,
        output: &Output,
    ) -> Result<Outcome> {
        let args = query::redis_args(text)?;
        let Some((verb, args)) = args.split_first() else {
            bail!("请输入 Redis 命令");
        };
        let verb = verb.to_ascii_uppercase();
        ensure!(
            !profile.read_only || query::redis_read_only(&verb),
            "客户端只读，已阻止执行"
        );
        ensure!(
            !profile.cluster() || verb != "SELECT",
            "Redis 集群仅支持 DB 0"
        );
        ensure!(
            !matches!(
                verb.as_str(),
                "SUBSCRIBE"
                    | "PSUBSCRIBE"
                    | "SSUBSCRIBE"
                    | "MONITOR"
                    | "HELLO"
                    | "QUIT"
                    | "RESET"
                    | "AUTH"
                    | "MULTI"
                    | "EXEC"
                    | "DISCARD"
                    | "WATCH"
                    | "UNWATCH"
            ) && !(verb == "CLIENT"
                && args
                    .first()
                    .is_some_and(|arg| arg.eq_ignore_ascii_case("REPLY"))),
            "此终端会话不支持该命令的连接或事务模式"
        );
        if profile.cluster() {
            check_cluster_slots(&verb, args)?;
        }
        let mut command = redis::cmd(&verb);
        command.arg(args);
        let value = self.execute(&command, None).await?;
        if verb == "SELECT" {
            self.scan = None;
        }
        let (columns, mut rows, count) = redis_rows(&verb, value, limit);
        let pages = if rows.len() > query::RESULT_PAGE_SIZE {
            let mut cache = ResultPageWriter::new()?;
            for row in &rows {
                cache.push(row)?;
            }
            rows.truncate(query::RESULT_PAGE_SIZE);
            Some(cache.finish()?)
        } else {
            None
        };
        output.grid(&columns, rows);
        Ok(Outcome {
            message: if count > limit {
                format!("仅显示前 {limit} 条")
            } else {
                format!("{count} 条")
            },
            truncated: count > limit,
            pages,
            database: (verb == "SELECT").then(|| args.first().cloned()).flatten(),
            ..Outcome::default()
        })
    }

    async fn scan_state(&mut self, prefix: String) -> Result<Scan> {
        let nodes = if matches!(self.connection, RedisConnection::Cluster(_)) {
            let mut command = redis::cmd("CLUSTER");
            command.arg("SLOTS");
            let value = match &mut self.connection {
                RedisConnection::Cluster(conn) => {
                    conn.route_command(
                        &command,
                        RoutingInfo::SingleNode(SingleNodeRoutingInfo::RandomPrimary),
                    )
                    .await?
                }
                _ => unreachable!(),
            };
            let RedisValue::Array(slots) = value else {
                bail!("无法从 Redis 读取集群槽位")
            };
            let mut unique = HashSet::new();
            let mut nodes = Vec::new();
            for slot in slots {
                let RedisValue::Array(slot) = slot else {
                    continue;
                };
                let Some(RedisValue::Array(primary)) = slot.get(2) else {
                    continue;
                };
                let [host, port, ..] = primary.as_slice() else {
                    continue;
                };
                let Ok(host) = redis::from_redis_value::<String>(host) else {
                    continue;
                };
                let Ok(port) = redis::from_redis_value::<u16>(port) else {
                    continue;
                };
                if !host.is_empty() && unique.insert((host.clone(), port)) {
                    nodes.push(Some(Node { host, port }));
                }
            }
            ensure!(!nodes.is_empty(), "集群未公布可以访问的主节点");
            nodes
        } else {
            vec![None]
        };
        Ok(Scan {
            prefix,
            nodes,
            index: 0,
            cursor: 0,
            pending: VecDeque::new(),
        })
    }

    async fn fill_scan(&mut self, scan: &mut Scan, limit: usize, rounds: usize) -> Result<()> {
        let mut seen: HashSet<_> = scan
            .pending
            .iter()
            .map(|(node, key)| (node.as_ref().map(Node::label), key.clone()))
            .collect();
        for _ in 0..rounds {
            if scan.pending.len() >= limit || scan.index >= scan.nodes.len() {
                break;
            }
            let node = scan.nodes[scan.index].clone();
            let mut pattern = String::new();
            for ch in scan.prefix.chars() {
                if matches!(ch, '*' | '?' | '[' | ']' | '\\') {
                    pattern.push('\\');
                }
                pattern.push(ch);
            }
            pattern.push('*');
            let mut command = redis::cmd("SCAN");
            command
                .arg(scan.cursor)
                .arg("MATCH")
                .arg(pattern)
                .arg("COUNT")
                .arg(100);
            let (cursor, keys): (u64, Vec<Vec<u8>>) =
                redis::from_redis_value(&self.execute(&command, node.as_ref()).await?)?;
            for key in keys {
                let label = node.as_ref().map(Node::label);
                if seen.insert((label, key.clone())) {
                    scan.pending.push_back((node.clone(), key));
                }
            }
            scan.cursor = cursor;
            if cursor == 0 {
                scan.index += 1;
            }
        }
        Ok(())
    }

    async fn scan(
        &mut self,
        prefix: Option<String>,
        limit: usize,
        output: &Output,
    ) -> Result<Outcome> {
        let mut scan = match prefix {
            Some(prefix) => self.scan_state(prefix).await?,
            None => self.scan.take().context("没有可继续的键浏览")?,
        };
        self.fill_scan(&mut scan, limit, 10).await?;
        let cluster = matches!(self.connection, RedisConnection::Cluster(_));
        let columns = if cluster {
            vec!["键", "类型", "TTL", "节点"]
        } else {
            vec!["键", "类型", "TTL"]
        };
        let count = limit.min(scan.pending.len());
        let page: Vec<_> = scan.pending.drain(..count).collect();
        let mut rows = Vec::with_capacity(count);
        for group in page.chunk_by(|a, b| a.0 == b.0) {
            let mut pipe = redis::pipe();
            for (_, key) in group {
                pipe.cmd("TYPE").arg(key).cmd("TTL").arg(key);
            }
            let responses: Vec<RedisValue> = match (&mut self.connection, &group[0].0) {
                (RedisConnection::Standalone(conn), _) => pipe.query_async(conn).await?,
                (RedisConnection::Cluster(conn), Some(node)) => {
                    conn.route_pipeline(
                        &pipe,
                        0,
                        pipe.len(),
                        SingleNodeRoutingInfo::ByAddress {
                            host: node.host.clone(),
                            port: node.port,
                        },
                    )
                    .await?
                }
                _ => bail!("缺少 Redis 集群节点"),
            };
            ensure!(
                responses.len() == group.len() * 2,
                "Redis 键元数据响应不完整"
            );
            let mut responses = responses.into_iter();
            for (node, key) in group {
                let kind = responses.next().and_then(redis_text);
                let ttl = match responses.next() {
                    Some(RedisValue::Int(-1)) => Some("无过期".into()),
                    Some(RedisValue::Int(-2)) => Some("已过期".into()),
                    Some(RedisValue::Int(ttl)) => Some(format!("{ttl} s")),
                    value => value.and_then(redis_text),
                };
                let mut row = vec![Some(bytes_text(key.clone())), kind, ttl];
                if let Some(node) = node {
                    row.push(Some(node.label()));
                }
                rows.push(row);
            }
        }
        let more = !scan.pending.is_empty() || scan.index < scan.nodes.len();
        let message = format!("本页 {} 个键", rows.len());
        self.scan = Some(scan);
        output.grid(&columns, rows);
        Ok(Outcome {
            message,
            more_keys: more,
            ..Outcome::default()
        })
    }

    async fn complete_keys(&mut self, prefix: &str) -> Result<Outcome> {
        let mut scan = self.scan_state(prefix.to_owned()).await?;
        self.fill_scan(&mut scan, 8, 3).await?;
        let suggestions = scan
            .pending
            .into_iter()
            .filter_map(|(_, bytes)| String::from_utf8(bytes).ok())
            .filter(|key| !key.chars().any(char::is_control))
            .take(8)
            .collect();
        Ok(Outcome {
            suggestions,
            ..Outcome::default()
        })
    }
}

fn check_cluster_slots(verb: &str, args: &[String]) -> Result<()> {
    let keys = match verb {
        "MGET" | "DEL" | "EXISTS" | "UNLINK" | "TOUCH" | "WATCH" => args,
        "MSET" | "JSON.MSET" => args,
        "JSON.MGET" => &args[..args.len().saturating_sub(1)],
        _ => return Ok(()),
    };
    let stride = match verb {
        "MSET" => 2,
        "JSON.MSET" => 3,
        _ => 1,
    };
    let mut slots = keys.iter().step_by(stride).map(|key| {
        let bytes = key.as_bytes();
        let tagged = key
            .split_once('{')
            .and_then(|(_, right)| right.split_once('}'))
            .filter(|(tag, _)| !tag.is_empty())
            .map_or(bytes, |(tag, _)| tag.as_bytes());
        crc16::State::<crc16::XMODEM>::calculate(tagged) % 16384
    });
    if let Some(first) = slots.next() {
        ensure!(
            slots.all(|slot| slot == first),
            "CROSSSLOT · 键不在同一哈希槽"
        );
    }
    Ok(())
}

fn redis_rows(verb: &str, value: RedisValue, limit: usize) -> (Vec<&'static str>, Vec<Row>, usize) {
    match value {
        RedisValue::Array(values) if verb == "HGETALL" => {
            let count = values.len().div_ceil(2);
            let mut values = values.into_iter();
            let rows = (0..count.min(limit))
                .map(|_| {
                    vec![
                        values.next().and_then(redis_text),
                        values.next().and_then(redis_text),
                    ]
                })
                .collect();
            (vec!["field", "value"], rows, count)
        }
        RedisValue::Array(values)
            if matches!(verb, "SCAN" | "HSCAN" | "SSCAN" | "ZSCAN") && values.len() == 2 =>
        {
            let mut values = values.into_iter();
            let cursor = values.next().and_then(redis_text);
            let entries = match values.next() {
                Some(RedisValue::Array(items)) => items,
                _ => Vec::new(),
            };
            let pairs = matches!(verb, "HSCAN" | "ZSCAN");
            let count = if pairs {
                entries.len().div_ceil(2)
            } else {
                entries.len()
            }
            .max(1);
            let mut entries = entries.into_iter();
            let rows = (0..count.min(limit))
                .map(|index| {
                    let mut row = vec![
                        if index == 0 { cursor.clone() } else { None },
                        entries.next().and_then(redis_text),
                    ];
                    if pairs {
                        row.push(entries.next().and_then(redis_text));
                    }
                    row
                })
                .collect();
            let columns = match verb {
                "HSCAN" => vec!["cursor", "field", "value"],
                "ZSCAN" => vec!["cursor", "member", "score"],
                _ => vec!["cursor", "value"],
            };
            (columns, rows, count)
        }
        RedisValue::Array(values) | RedisValue::Set(values) => {
            let count = values.len();
            let rows = values
                .into_iter()
                .take(limit)
                .enumerate()
                .map(|(index, value)| vec![Some(index.to_string()), redis_text(value)])
                .collect();
            (vec!["index", "value"], rows, count)
        }
        RedisValue::Map(values) => {
            let count = values.len();
            let rows = values
                .into_iter()
                .take(limit)
                .map(|(key, value)| vec![redis_text(key), redis_text(value)])
                .collect();
            (vec!["field", "value"], rows, count)
        }
        value => (vec!["value"], vec![vec![redis_text(value)]], 1),
    }
}

fn redis_text(value: RedisValue) -> Option<String> {
    match value {
        RedisValue::Nil => None,
        RedisValue::Okay => Some("OK".into()),
        RedisValue::BulkString(bytes) => Some(bytes_text(bytes)),
        RedisValue::SimpleString(value) | RedisValue::VerbatimString { text: value, .. } => {
            Some(value)
        }
        RedisValue::Int(value) => Some(value.to_string()),
        RedisValue::Boolean(value) => Some(value.to_string()),
        RedisValue::Double(value) => Some(value.to_string()),
        RedisValue::BigNumber(value) => Some(value.to_string()),
        RedisValue::Attribute { data, .. } => redis_text(*data),
        value => Some(format!("{value:?}")),
    }
}
