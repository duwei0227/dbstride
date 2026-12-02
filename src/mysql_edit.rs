use super::{
    CellChange, EditColumn, EditConflict, EditResult, EditTarget, Object, Outcome, Row, ident,
    mysql_row, mysql_status,
};
use crate::query;
use anyhow::{Context, Result, ensure};
use mysql_async::{Column, Conn, Row as MysqlRow, Value, consts::StatusFlags, prelude::Queryable};
use std::collections::{BTreeMap, HashSet};

pub(super) struct Source {
    schema: Option<String>,
    table: String,
}

impl Source {
    pub(super) fn preview(object: &Object) -> Option<Self> {
        (!object.view).then(|| Self {
            schema: Some(object.schema.clone()),
            table: object.name.clone(),
        })
    }
}

#[derive(PartialEq)]
enum Token<'a> {
    Word(&'a str),
    Quoted(String),
    Symbol(char),
    Literal,
}

impl Token<'_> {
    fn is_word(&self, word: &str) -> bool {
        matches!(self, Self::Word(value) if value.eq_ignore_ascii_case(word))
    }

    fn name(&self) -> Option<String> {
        match self {
            Self::Word(name) => Some((*name).to_owned()),
            Self::Quoted(name) => Some(name.clone()),
            _ => None,
        }
    }
}

fn sql_tokens(mut sql: &str) -> Option<Vec<Token<'_>>> {
    fn word(ch: char) -> bool {
        ch.is_alphanumeric() || matches!(ch, '_' | '$')
    }

    let mut tokens = Vec::new();
    while let Some(ch) = sql.chars().next() {
        if ch.is_whitespace() {
            sql = sql.trim_start();
        } else if ch == '#'
            || (sql.starts_with("--") && sql.as_bytes().get(2).is_none_or(u8::is_ascii_whitespace))
        {
            sql = sql.split_once('\n').map_or("", |(_, rest)| rest);
        } else if let Some(comment) = sql.strip_prefix("/*") {
            if comment.starts_with(['!', '+'])
                || comment.starts_with("M!")
                || comment.starts_with("m!")
            {
                return None;
            }
            sql = comment.split_once("*/")?.1;
        } else if matches!(ch, '`' | '\'' | '"') {
            sql = &sql[1..];
            let mut name = String::new();
            loop {
                let end = sql.find(ch)?;
                let part = &sql[..end];
                if ch == '`' {
                    name.push_str(part);
                } else if part.contains('\\') {
                    // The interpretation depends on the session's NO_BACKSLASH_ESCAPES mode.
                    return None;
                }
                sql = &sql[end + 1..];
                let Some(rest) = sql.strip_prefix(ch) else {
                    break;
                };
                if ch == '`' {
                    name.push(ch);
                }
                sql = rest;
            }
            tokens.push(if ch == '`' {
                Token::Quoted(name)
            } else {
                Token::Literal
            });
        } else if word(ch) {
            let end = sql.find(|ch| !word(ch)).unwrap_or(sql.len());
            tokens.push(Token::Word(&sql[..end]));
            sql = &sql[end..];
        } else {
            tokens.push(Token::Symbol(ch));
            sql = &sql[ch.len_utf8()..];
        }
    }
    Some(tokens)
}

fn take_name(tokens: &mut &[Token<'_>]) -> Option<String> {
    let (head, tail) = tokens.split_first()?;
    let name = head.name()?;
    *tokens = tail;
    Some(name)
}

fn take_symbol(tokens: &mut &[Token<'_>], symbol: char) -> bool {
    if let Some((Token::Symbol(found), tail)) = tokens.split_first()
        && *found == symbol
    {
        *tokens = tail;
        return true;
    }
    false
}

fn take_word(tokens: &mut &[Token<'_>], word: &str) -> bool {
    if let Some((token, tail)) = tokens.split_first()
        && token.is_word(word)
    {
        *tokens = tail;
        return true;
    }
    false
}

pub(super) fn select_source(sql: &str) -> Option<Source> {
    if !query::without_comments(sql)
        .get(..6)?
        .eq_ignore_ascii_case("SELECT")
    {
        return None;
    }
    let tokens = sql_tokens(sql)?;
    let mut tokens = tokens.as_slice();
    if !take_word(&mut tokens, "SELECT") {
        return None;
    }
    if tokens.first().is_some_and(|head| {
        [
            "ALL",
            "DISTINCT",
            "DISTINCTROW",
            "HIGH_PRIORITY",
            "STRAIGHT_JOIN",
            "SQL_SMALL_RESULT",
            "SQL_BIG_RESULT",
            "SQL_BUFFER_RESULT",
            "SQL_NO_CACHE",
            "SQL_CALC_FOUND_ROWS",
        ]
        .iter()
        .any(|word| head.is_word(word))
    }) {
        return None;
    }
    loop {
        if !take_symbol(&mut tokens, '*') {
            take_name(&mut tokens)?;
            while take_symbol(&mut tokens, '.') {
                if take_symbol(&mut tokens, '*') {
                    break;
                }
                take_name(&mut tokens)?;
            }
            if take_word(&mut tokens, "AS") {
                take_name(&mut tokens)?;
            } else if tokens.first().is_some_and(|head| !head.is_word("FROM")) {
                take_name(&mut tokens);
            }
        }
        if !take_symbol(&mut tokens, ',') {
            break;
        }
    }
    if !take_word(&mut tokens, "FROM") {
        return None;
    }
    let table = take_name(&mut tokens)?;
    let (schema, table) = if take_symbol(&mut tokens, '.') {
        (Some(table), take_name(&mut tokens)?)
    } else {
        (None, table)
    };
    let is_clause = |token: &Token<'_>| {
        ["WHERE", "ORDER", "LIMIT"]
            .iter()
            .any(|word| token.is_word(word))
    };
    let forbidden = |token: &Token<'_>| {
        [
            "SELECT",
            "JOIN",
            "STRAIGHT_JOIN",
            "UNION",
            "INTERSECT",
            "EXCEPT",
            "GROUP",
            "HAVING",
            "WINDOW",
            "OVER",
            "INTO",
            "FOR",
            "LOCK",
            "PROCEDURE",
        ]
        .iter()
        .any(|word| token.is_word(word))
    };
    if take_word(&mut tokens, "AS") {
        take_name(&mut tokens)?;
    } else if let Some(token) = tokens.first()
        && !is_clause(token)
        && !forbidden(token)
    {
        take_name(&mut tokens)?;
    }
    // Functions and variables may read connection state changed by the metadata lookup.
    if tokens.first().is_some_and(|head| !is_clause(head))
        || tokens
            .iter()
            .any(|token| forbidden(token) || matches!(token, Token::Symbol('(' | '@')))
    {
        return None;
    }
    Some(Source { schema, table })
}

pub(super) struct EditTable {
    object: Object,
    columns: Vec<TableColumn>,
}

pub(super) struct Projection {
    table: EditTable,
    names: Vec<String>,
    invalid: HashSet<usize>,
}

impl Projection {
    pub(super) fn new(table: EditTable, columns: &[Column]) -> Option<Self> {
        if columns.iter().any(|col| {
            col.schema_ref() != table.object.schema.as_bytes()
                || col.org_table_ref() != table.object.name.as_bytes()
        }) {
            return None;
        }
        let names: Vec<String> = columns
            .iter()
            .map(|col| std::str::from_utf8(col.org_name_ref()).map(str::to_owned))
            .collect::<std::result::Result<_, _>>()
            .ok()?;
        let distinct: HashSet<_> = names.iter().collect();
        if names.iter().any(String::is_empty) || distinct.len() != names.len() {
            return None;
        }
        Some(Self {
            table,
            names,
            invalid: HashSet::new(),
        })
    }

    pub(super) fn inspect(&mut self, row: &MysqlRow) {
        for (index, _) in self.names.iter().enumerate() {
            if let Some(Value::Bytes(bytes)) = row.as_ref(index)
                && std::str::from_utf8(bytes).is_err()
            {
                self.invalid.insert(index);
            }
        }
    }
}

struct TableColumn {
    edit: EditColumn,
    generated: bool,
    primary: Option<u64>,
    partial: bool,
}

impl TableColumn {
    fn editable(&self) -> bool {
        !self.generated
            && self.primary.is_none()
            && matches!(
                self.edit.kind.as_str(),
                "char"
                    | "varchar"
                    | "tinytext"
                    | "text"
                    | "mediumtext"
                    | "longtext"
                    | "enum"
                    | "set"
                    | "json"
                    | "tinyint"
                    | "smallint"
                    | "mediumint"
                    | "int"
                    | "bigint"
                    | "decimal"
                    | "float"
                    | "double"
                    | "date"
                    | "time"
                    | "datetime"
                    | "timestamp"
                    | "year"
            )
    }

    fn key_supported(&self) -> bool {
        !self.partial
            && !self.generated
            && matches!(
                self.edit.kind.as_str(),
                "char"
                    | "varchar"
                    | "tinyint"
                    | "smallint"
                    | "mediumint"
                    | "int"
                    | "bigint"
                    | "decimal"
            )
    }
}

fn qualified(object: &Object) -> String {
    format!("{}.{}", ident(&object.schema), ident(&object.name))
}

type ColumnInfo = (String, String, String, bool, Option<u64>, Option<u64>);

async fn table_columns(conn: &mut Conn, object: &Object) -> Result<Vec<TableColumn>> {
    let rows: Vec<ColumnInfo> = conn
        .exec(
            "SELECT c.COLUMN_NAME,c.DATA_TYPE,c.IS_NULLABLE,c.GENERATION_EXPRESSION <> '',s.SEQ_IN_INDEX,s.SUB_PART \
             FROM information_schema.TABLES t \
             JOIN information_schema.COLUMNS c ON t.TABLE_SCHEMA=c.TABLE_SCHEMA AND t.TABLE_NAME=c.TABLE_NAME \
                  AND BINARY t.TABLE_SCHEMA=BINARY c.TABLE_SCHEMA AND BINARY t.TABLE_NAME=BINARY c.TABLE_NAME \
             LEFT JOIN information_schema.STATISTICS s ON c.TABLE_SCHEMA=s.TABLE_SCHEMA AND c.TABLE_NAME=s.TABLE_NAME \
                  AND BINARY c.TABLE_SCHEMA=BINARY s.TABLE_SCHEMA AND BINARY c.TABLE_NAME=BINARY s.TABLE_NAME \
                  AND c.COLUMN_NAME=s.COLUMN_NAME AND s.INDEX_NAME='PRIMARY' \
             WHERE t.TABLE_SCHEMA=? AND t.TABLE_NAME=? AND BINARY t.TABLE_SCHEMA=? AND BINARY t.TABLE_NAME=? \
                  AND t.ENGINE='InnoDB' AND t.TABLE_TYPE='BASE TABLE'",
            (&object.schema, &object.name, &object.schema, &object.name),
        )
        .await?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    // A session-local temporary table may shadow a permanent table in information_schema.
    let statement = format!("SHOW CREATE TABLE {}", qualified(object));
    let ddl: Option<MysqlRow> = conn.query_first(statement).await?;
    if !ddl.is_some_and(
        |row| matches!(row.as_ref(1), Some(Value::Bytes(ddl)) if ddl.starts_with(b"CREATE TABLE ")),
    ) {
        return Ok(Vec::new());
    }
    Ok(rows
        .into_iter()
        .map(
            |(name, kind, nullable, generated, primary, partial)| TableColumn {
                edit: EditColumn {
                    name,
                    kind,
                    nullable: nullable == "YES",
                },
                generated,
                primary,
                partial: partial.is_some(),
            },
        )
        .collect())
}

fn primary_key(columns: &[TableColumn]) -> Vec<&TableColumn> {
    let mut keys: Vec<_> = columns.iter().filter(|col| col.primary.is_some()).collect();
    keys.sort_by_key(|col| col.primary);
    keys
}

async fn session_context(conn: &mut Conn) -> Result<(Option<String>, bool, u8)> {
    let values: Option<(Option<String>, bool, u8)> = conn
        .query_first(
            "SELECT DATABASE(), @@character_set_client='utf8mb4' \
             AND @@character_set_connection='utf8mb4' AND COALESCE(@@character_set_results='utf8mb4',FALSE), \
             @@lower_case_table_names",
        )
        .await?;
    values.context("无法确认会话字符集")
}

pub(super) async fn load_table(
    conn: &mut Conn,
    source: Option<Source>,
) -> Result<Option<EditTable>> {
    let Some(source) = source else {
        return Ok(None);
    };
    let result = load_source(conn, source).await;
    match result {
        // Metadata access is optional for displaying SQL results.
        Err(error)
            if matches!(
                error.downcast_ref::<mysql_async::Error>(),
                Some(mysql_async::Error::Server(_))
            ) =>
        {
            Ok(None)
        }
        result => result,
    }
}

async fn load_source(conn: &mut Conn, source: Source) -> Result<Option<EditTable>> {
    let (database, unicode, table_name_case) = session_context(conn).await?;
    let Some(schema) = source.schema.or(database).filter(|_| unicode) else {
        return Ok(None);
    };
    if mysql_status(conn)
        .is_some_and(|status| status.contains(StatusFlags::SERVER_STATUS_IN_TRANS_READONLY))
    {
        return Ok(None);
    }
    let mut object = Object {
        schema,
        name: source.table,
        view: false,
    };
    if table_name_case == 1 {
        object.schema = object.schema.to_lowercase();
        object.name = object.name.to_lowercase();
    }
    let columns = table_columns(conn, &object).await?;
    Ok((!columns.is_empty()).then_some(EditTable { object, columns }))
}

impl Projection {
    pub(super) fn target(self) -> Option<Box<EditTarget>> {
        let primary = primary_key(&self.table.columns);
        let keys = primary
            .iter()
            .map(|key| {
                self.names
                    .iter()
                    .position(|name| *name == key.edit.name)
                    .filter(|idx| key.key_supported() && !self.invalid.contains(idx))
            })
            .collect::<Option<Vec<_>>>()
            .filter(|keys| !keys.is_empty())?;
        let columns: Vec<_> = self
            .names
            .iter()
            .enumerate()
            .map(|(idx, name)| {
                self.table
                    .columns
                    .iter()
                    .find(|col| col.edit.name == *name && col.editable())
                    .filter(|_| !self.invalid.contains(&idx))
                    .map(|col| col.edit.clone())
            })
            .collect();
        if columns.iter().all(Option::is_none) {
            return None;
        }
        let key_columns = primary.iter().map(|key| key.edit.clone()).collect();
        Some(Box::new(EditTarget {
            object: self.table.object,
            keys,
            key_columns,
            columns,
        }))
    }
}

#[derive(Debug)]
pub(super) struct RecoveryError(anyhow::Error);

impl std::fmt::Display for RecoveryError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "无法恢复编辑事务，会话已断开：{:#}", self.0)
    }
}

impl std::error::Error for RecoveryError {}

pub(super) async fn apply(
    conn: &mut Conn,
    target: &EditTarget,
    changes: &[CellChange],
) -> Result<Outcome> {
    ensure!(
        !changes.is_empty() && !target.object.view,
        "没有可写入的单元格"
    );
    conn.query_drop("DO 0").await?;
    let status = mysql_status(conn).context("无法确认当前事务状态")?;
    let existing = status.contains(StatusFlags::SERVER_STATUS_IN_TRANS);
    ensure!(
        !status.contains(StatusFlags::SERVER_STATUS_IN_TRANS_READONLY),
        "当前事务为只读"
    );
    let autocommit = status.contains(StatusFlags::SERVER_STATUS_AUTOCOMMIT);
    let savepoint = format!("dbstride_edit_{}", uuid::Uuid::new_v4().simple());
    if existing {
        conn.query_drop(format!("SAVEPOINT {savepoint}")).await?;
    } else {
        conn.query_drop("START TRANSACTION").await?;
    }
    let result = apply_batch(conn, target, changes).await;
    if result
        .as_ref()
        .is_ok_and(|outcome| matches!(outcome.edit_result.as_deref(), Some(EditResult::Edited(_))))
    {
        if existing {
            conn.query_drop(format!("RELEASE SAVEPOINT {savepoint}"))
                .await
                .map_err(|err| RecoveryError(err.into()))?;
        } else if autocommit {
            conn.query_drop("COMMIT AND NO CHAIN NO RELEASE")
                .await
                .map_err(|err| RecoveryError(err.into()))?;
        }
    } else {
        let recovery = async {
            if existing {
                conn.query_drop(format!("ROLLBACK TO SAVEPOINT {savepoint}"))
                    .await?;
                conn.query_drop(format!("RELEASE SAVEPOINT {savepoint}"))
                    .await?;
            } else {
                conn.query_drop("ROLLBACK AND NO CHAIN NO RELEASE").await?;
            }
            Ok::<_, mysql_async::Error>(())
        };
        recovery.await.map_err(|err| RecoveryError(err.into()))?;
    }
    result
}

async fn apply_batch(
    conn: &mut Conn,
    target: &EditTarget,
    changes: &[CellChange],
) -> Result<Outcome> {
    ensure!(session_context(conn).await?.1, "编辑要求会话使用 utf8mb4");
    let table = qualified(&target.object);
    // Keep a metadata lock until the batch ends so concurrent DDL cannot change its target.
    conn.query_drop(format!("SELECT 1 FROM {table} LIMIT 0"))
        .await?;
    let schema = table_columns(conn, &target.object).await?;
    let keys = primary_key(&schema);
    ensure!(
        !keys.is_empty()
            && keys.len() == target.keys.len()
            && keys.iter().all(|key| key.key_supported())
            && keys.iter().map(|key| &key.edit).eq(&target.key_columns),
        "主键或表结构已变化，请重新执行查询"
    );
    let mut rows = BTreeMap::<&Row, Vec<(usize, &CellChange, &EditColumn)>>::new();
    let mut unique = HashSet::new();
    for (index, change) in changes.iter().enumerate() {
        let column = target
            .columns
            .get(change.column)
            .and_then(Option::as_ref)
            .context("列不可编辑")?;
        ensure!(
            schema
                .iter()
                .any(|current| current.editable() && &current.edit == column),
            "列结构已变化，请重新执行查询"
        );
        ensure!(
            unique.insert((&change.key, &column.name)),
            "同一单元格有多项修改"
        );
        ensure!(change.after.is_some() || column.nullable, "此列不接受 NULL");
        if let Some(value) = &change.after
            && column.kind == "json"
        {
            serde_json::from_str::<serde_json::Value>(value).context("JSON 格式无效")?;
        }
        rows.entry(&change.key)
            .or_default()
            .push((index, change, column));
    }

    let mut edits = Vec::with_capacity(rows.len());
    for (key, changes) in rows {
        let (predicate, params) = key_predicate(&keys, key)?;
        let columns = keys
            .iter()
            .map(|key| ident(&key.edit.name))
            .chain(changes.iter().map(|(_, _, column)| ident(&column.name)))
            .collect::<Vec<_>>();
        let read = format!(
            "SELECT {} FROM {table} WHERE {predicate} FOR UPDATE",
            columns.join(",")
        );
        let row = read_row(conn, &read, &params, key).await?;
        for (index, (_, change, _)) in changes.iter().enumerate() {
            let current = row.as_ref().map(|row| row[key.len() + index].clone());
            if current.as_ref() != Some(&change.before) {
                return Ok(Outcome {
                    message: "数据已变化，未写入本批修改".into(),
                    edit_result: Some(Box::new(EditResult::Conflict(EditConflict {
                        change: (*change).clone(),
                        current,
                    }))),
                    ..Outcome::default()
                });
            }
        }
        edits.push((key, changes, predicate, params, read));
    }

    let mut affected = 0;
    for (key, changes, predicate, params, read) in &edits {
        if affected > 0 {
            // Earlier writes may have changed another staged row through a cascade.
            let row = read_row(conn, read, params, key).await?;
            ensure!(
                row.is_some_and(|row| row
                    .iter()
                    .skip(key.len())
                    .zip(changes)
                    .all(|(value, (_, change, _))| value == &change.before)),
                "本批次中的其他更新改变了此行，修改已取消"
            );
        }
        let mut values = Vec::new();
        let assignments = changes
            .iter()
            .filter_map(|(_, change, column)| {
                if change.before == change.after {
                    return None;
                }
                values.push(change.after.as_ref().map_or(Value::NULL, Value::from));
                Some(format!("{}=?", ident(&column.name)))
            })
            .collect::<Vec<_>>();
        if !assignments.is_empty() {
            values.extend(params.iter().cloned());
            conn.exec_drop(
                format!(
                    "UPDATE {table} SET {} WHERE {predicate}",
                    assignments.join(",")
                ),
                values,
            )
            .await?;
            ensure!(conn.affected_rows() <= 1, "修改匹配了多行");
            ensure!(
                conn.last_ok_packet()
                    .is_some_and(|packet| packet.warnings() == 0),
                "MySQL 转换数据时产生警告，修改已取消"
            );
            affected += conn.affected_rows();
        }
    }
    let mut edited_values = vec![None; changes.len()];
    for (key, changes, _, params, read) in edits {
        let updated = read_row(conn, &read, &params, key)
            .await?
            .context("无法按原主键读取修改后的行")?;
        for ((index, _, _), value) in changes.into_iter().zip(updated.into_iter().skip(key.len())) {
            edited_values[index] = value;
        }
    }
    Ok(Outcome {
        message: format!("已应用 {} 项修改", changes.len()),
        affected_rows: Some(affected),
        edit_result: Some(Box::new(EditResult::Edited(edited_values))),
        ..Outcome::default()
    })
}

fn key_predicate(keys: &[&TableColumn], values: &Row) -> Result<(String, Vec<Value>)> {
    ensure!(keys.len() == values.len(), "主键不完整");
    let mut params = Vec::with_capacity(keys.len());
    let mut conditions = Vec::with_capacity(keys.len());
    for (key, value) in keys.iter().zip(values) {
        let value = value.as_ref().context("主键不能为空")?;
        let comparator = match key.edit.kind.as_str() {
            "varchar" | "char" => "?".into(),
            _ => {
                let value = value.strip_prefix('-').unwrap_or(value);
                let (whole, fraction) = value.split_once('.').unwrap_or((value, ""));
                ensure!(
                    !whole.is_empty()
                        && whole.len() + fraction.len() <= 65
                        && whole
                            .bytes()
                            .chain(fraction.bytes())
                            .all(|byte| byte.is_ascii_digit())
                        && fraction.len() <= if key.edit.kind == "decimal" { 30 } else { 0 },
                    "主键格式无效"
                );
                // Comparing an integer column directly with a string can round via DOUBLE.
                format!("CAST(? AS DECIMAL(65,{}))", fraction.len())
            }
        };
        conditions.push(format!("{}={comparator}", ident(&key.edit.name)));
        params.push(Value::from(value));
    }
    Ok((conditions.join(" AND "), params))
}

async fn read_row(conn: &mut Conn, sql: &str, params: &[Value], key: &Row) -> Result<Option<Row>> {
    let row: Option<MysqlRow> = conn.exec_first(sql, params.to_vec()).await?;
    let Some(row) = row else { return Ok(None) };
    ensure!(
        (0..row.len()).all(|index| !matches!(row.as_ref(index), Some(Value::Bytes(bytes)) if std::str::from_utf8(bytes).is_err())),
        "当前值无法无损显示"
    );
    let row = mysql_row(row);
    // A text key can compare equal under collation even if its stored spelling changed.
    Ok(row.starts_with(key).then_some(row))
}
