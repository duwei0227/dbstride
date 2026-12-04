use anyhow::{Result, ensure};
use std::borrow::Cow;
use unicode_width::UnicodeWidthChar;

pub const LIMITS: [usize; 4] = [20, 50, 100, 200];
pub const DEFAULT_TIMEOUT: u64 = 30;
pub const TIMEOUTS: [u64; 6] = [1, 5, DEFAULT_TIMEOUT, 60, 120, 300];

fn sql_chars(sql: &str, mut visit: impl FnMut(usize, char)) {
    let mut chars = sql.char_indices().peekable();
    while let Some((index, ch)) = chars.next() {
        let next = chars.peek().map(|(_, ch)| *ch);
        match ch {
            '\'' | '"' | '\x60' => {
                while let Some((_, item)) = chars.next() {
                    if item == '\\' && ch != '\x60' {
                        chars.next();
                    } else if item == ch && chars.next_if(|(_, item)| *item == ch).is_none() {
                        break;
                    }
                }
            }
            '#' => {
                for (_, item) in chars.by_ref() {
                    if item == '\n' {
                        break;
                    }
                }
            }
            '-' if next == Some('-')
                && sql
                    .as_bytes()
                    .get(index + 2)
                    .is_none_or(u8::is_ascii_whitespace) =>
            {
                for (_, item) in chars.by_ref() {
                    if item == '\n' {
                        break;
                    }
                }
            }
            '/' if next == Some('*') => {
                chars.next();
                while let Some((_, item)) = chars.next() {
                    if item == '*' && chars.next_if(|(_, ch)| *ch == '/').is_some() {
                        break;
                    }
                }
            }
            _ => {
                visit(index, ch);
                continue;
            }
        }
        visit(index, ' ');
    }
}

pub fn statements(sql: &str) -> Vec<(usize, usize)> {
    let mut boundaries = Vec::new();
    let mut start = 0;
    sql_chars(sql, |index, ch| {
        if matches!(ch, ';' | '；') {
            boundaries.push((start, index));
            start = index + ch.len_utf8();
        }
    });
    boundaries.push((start, sql.len()));
    boundaries
}

pub fn statement(sql: &str, cursor: usize) -> &str {
    let spans = statements(sql);
    let index = spans
        .iter()
        .position(|&(_, end)| end >= cursor)
        .unwrap_or(spans.len() - 1);
    let (start, end) = spans[index];
    let value = sql[start..end].trim();
    if value.is_empty() && index == spans.len() - 1 && index > 0 {
        let (start, end) = spans[index - 1];
        sql[start..end].trim()
    } else {
        value
    }
}

pub fn single_sql(sql: &str) -> Result<&str> {
    let mut commands = sql_commands(sql);
    let command = commands.next().unwrap_or_default();
    ensure!(!command.is_empty(), "请输入 SQL");
    ensure!(commands.next().is_none(), "一次执行一条 SQL 语句");
    Ok(command)
}

pub fn sql_commands(sql: &str) -> impl Iterator<Item = &str> {
    statements(sql)
        .into_iter()
        .map(|(a, b)| sql[a..b].trim())
        .filter(|text| !without_comments(text).is_empty())
}

pub fn without_comments(mut sql: &str) -> &str {
    loop {
        sql = sql.trim_start();
        if sql.starts_with('#')
            || (sql.starts_with("--") && sql.as_bytes().get(2).is_none_or(u8::is_ascii_whitespace))
        {
            sql = sql.split_once('\n').map_or("", |(_, rest)| rest);
        } else if sql.starts_with("/*") && !sql.starts_with("/*!") && !sql.starts_with("/*M!") {
            match sql.split_once("*/") {
                Some((_, rest)) => sql = rest,
                None => return "",
            }
        } else {
            return sql;
        }
    }
}

pub fn sql_read_only(sql: &str) -> bool {
    let mut plain = String::new();
    sql_chars(sql, |_, ch| plain.push(ch));
    let words: Vec<String> = plain
        .split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_')
        .filter(|word| !word.is_empty())
        .map(str::to_ascii_uppercase)
        .collect();
    let command = words.first().map(String::as_str).unwrap_or_default();
    matches!(
        command,
        "SELECT"
            | "WITH"
            | "SHOW"
            | "DESCRIBE"
            | "DESC"
            | "EXPLAIN"
            | "BEGIN"
            | "START"
            | "COMMIT"
            | "ROLLBACK"
            | "SAVEPOINT"
            | "RELEASE"
    ) && (command != "START" || words.get(1).is_some_and(|word| word == "TRANSACTION"))
        && !words.iter().any(|word| {
            matches!(
                word.as_str(),
                "INTO"
                    | "INSERT"
                    | "UPDATE"
                    | "DELETE"
                    | "REPLACE"
                    | "ALTER"
                    | "CREATE"
                    | "DROP"
                    | "TRUNCATE"
                    | "ANALYZE"
                    | "WRITE"
            )
        })
        && !sql.contains("/*!")
        && !sql.contains("/*M!")
}

pub fn redis_args(input: &str) -> Result<Vec<String>> {
    let mut args = Vec::new();
    let mut value = String::new();
    let mut quote = None;
    let mut started = false;
    let mut chars = input.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            let next = chars
                .next()
                .ok_or_else(|| anyhow::anyhow!("不完整的转义"))?;
            value.push(match next {
                'n' => '\n',
                'r' => '\r',
                't' => '\t',
                other => other,
            });
            started = true;
        } else if let Some(open) = quote {
            if ch == open {
                quote = None;
            } else {
                value.push(ch);
            }
        } else if ch == '\'' || ch == '"' {
            started = true;
            quote = Some(ch);
        } else if ch.is_whitespace() {
            if started {
                args.push(std::mem::take(&mut value));
                started = false;
            }
        } else {
            started = true;
            value.push(ch);
        }
    }
    ensure!(quote.is_none(), "引号未闭合");
    if started {
        args.push(value);
    }
    Ok(args)
}

pub fn redis_read_only(command: &str) -> bool {
    matches!(
        command,
        "PING"
            | "ECHO"
            | "GET"
            | "MGET"
            | "EXISTS"
            | "TYPE"
            | "TTL"
            | "PTTL"
            | "HGET"
            | "HGETALL"
            | "HMGET"
            | "HKEYS"
            | "HVALS"
            | "HLEN"
            | "HSCAN"
            | "SCAN"
            | "LRANGE"
            | "LINDEX"
            | "LLEN"
            | "SMEMBERS"
            | "SISMEMBER"
            | "SCARD"
            | "SSCAN"
            | "ZRANGE"
            | "ZSCORE"
            | "ZCARD"
            | "ZSCAN"
            | "STRLEN"
            | "INFO"
            | "DBSIZE"
            | "SELECT"
    )
}

pub fn safe_text(value: &str, multiline: bool) -> String {
    let mut text = String::new();
    for ch in value.chars() {
        match ch {
            '\n' if multiline => text.push('\n'),
            '\t' if multiline => text.push_str("    "),
            '\n' => text.push('↵'),
            ch if ch.is_control() => text.extend(ch.escape_default()),
            ch => text.push(ch),
        }
    }
    text
}

pub fn preview(value: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let mut used = 0;
    let mut result = String::new();
    let mut complete = true;
    for (index, ch) in value.chars().enumerate() {
        let segment = match ch {
            '\n' => Cow::Borrowed("↵"),
            ch if ch.is_control() => Cow::Owned(ch.escape_default().to_string()),
            ch => {
                let size = ch.width().unwrap_or(0);
                if used + size <= width && index < width * 4 + 32 {
                    used += size;
                    result.push(ch);
                    continue;
                }
                complete = false;
                break;
            }
        };
        let size: usize = segment.chars().map(|ch| ch.width().unwrap_or(0)).sum();
        if used + size > width || index >= width * 4 + 32 {
            complete = false;
            break;
        }
        used += size;
        result.push_str(&segment);
    }
    if complete {
        return result;
    }
    while used >= width {
        let Some(ch) = result.pop() else {
            break;
        };
        used = used.saturating_sub(ch.width().unwrap_or(0));
    }
    result.push('…');
    result
}
