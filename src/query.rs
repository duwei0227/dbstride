use anyhow::{Result, ensure};
use std::borrow::Cow;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub const LIMITS: [usize; 4] = [20, 50, 100, 200];
pub const RESULT_PAGE_SIZE: usize = 20;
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

#[derive(PartialEq)]
pub(crate) enum SqlToken<'a> {
    Word(&'a str),
    Quoted(String),
    Symbol(char),
    Literal,
    OptimizerHint,
}

impl SqlToken<'_> {
    pub(crate) fn is_word(&self, word: &str) -> bool {
        matches!(self, Self::Word(value) if value.eq_ignore_ascii_case(word))
    }

    pub(crate) fn name(&self) -> Option<String> {
        match self {
            Self::Word(name) => Some((*name).to_owned()),
            Self::Quoted(name) => Some(name.clone()),
            _ => None,
        }
    }
}

pub(crate) fn sql_tokens(mut sql: &str) -> Option<Vec<SqlToken<'_>>> {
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
            if comment.starts_with('!') || comment.starts_with("M!") || comment.starts_with("m!") {
                return None;
            }
            if comment.starts_with('+') {
                tokens.push(SqlToken::OptimizerHint);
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
                SqlToken::Quoted(name)
            } else {
                SqlToken::Literal
            });
        } else if word(ch) {
            let end = sql.find(|ch| !word(ch)).unwrap_or(sql.len());
            tokens.push(SqlToken::Word(&sql[..end]));
            sql = &sql[end..];
        } else {
            tokens.push(SqlToken::Symbol(ch));
            sql = &sql[ch.len_utf8()..];
        }
    }
    Some(tokens)
}

pub fn mysql_with_default_limit(sql: &str, limit: usize) -> Cow<'_, str> {
    if mysql_needs_default_limit(sql) {
        // A newline keeps the appended clause outside any trailing line comment.
        Cow::Owned(format!("{sql}\nLIMIT {}", limit.max(1)))
    } else {
        Cow::Borrowed(sql)
    }
}

fn mysql_needs_default_limit(sql: &str) -> bool {
    use SqlToken::{OptimizerHint, Symbol};

    let Some(tokens) = sql_tokens(sql) else {
        return false;
    };
    let mut depth = 0;
    let mut outer = Vec::new();
    for token in &tokens {
        match token {
            Symbol('(') => depth += 1,
            Symbol(')') if depth > 0 => depth -= 1,
            Symbol(')' | ';' | '；') => return false,
            OptimizerHint => {}
            _ if depth == 0 => outer.push(token),
            _ => {}
        }
    }
    if depth != 0 {
        return false;
    }
    let Some(first) = outer.first() else {
        return false;
    };
    let command = if first.is_word("WITH") {
        outer.iter().copied().find(|token| {
            [
                "SELECT", "UPDATE", "DELETE", "INSERT", "REPLACE", "TABLE", "VALUES",
            ]
            .iter()
            .any(|word| token.is_word(word))
        })
    } else {
        Some(*first)
    };
    command.is_some_and(|command| command.is_word("SELECT"))
        && outer.iter().any(|token| token.is_word("FROM"))
        && !outer.iter().any(|token| {
            ["LIMIT", "INTO", "FOR", "LOCK", "PROCEDURE"]
                .iter()
                .any(|word| token.is_word(word))
        })
        && !tokens
            .windows(2)
            .any(|pair| matches!(pair, [Symbol(':'), Symbol('=')]))
}

pub(crate) fn mysql_can_count_and_page(sql: &str) -> bool {
    use SqlToken::{OptimizerHint, Quoted, Symbol, Word};

    if !mysql_needs_default_limit(sql) {
        return false;
    }
    let Some(tokens) = sql_tokens(sql) else {
        return false;
    };
    // A page replays the query. Leave user variables, locking reads, and
    // unrecognized functions on the one-execution path.
    !tokens.iter().any(|token| {
        matches!(token, Symbol('@') | OptimizerHint)
            || ["FOR", "LOCK", "INTO", "SQL_CALC_FOUND_ROWS"]
                .iter()
                .any(|word| token.is_word(word))
    }) && tokens
        .windows(3)
        .all(|tokens| !matches!(tokens, [Symbol('.'), Word(_) | Quoted(_), Symbol('(')]))
        && tokens.windows(2).all(|tokens| match tokens {
            [Quoted(_), Symbol('(')] => false,
            [Word(word), Symbol('(')] => matches!(
                word.to_ascii_uppercase().as_str(),
                "SELECT"
                    | "AS"
                    | "FROM"
                    | "WHERE"
                    | "ON"
                    | "IN"
                    | "EXISTS"
                    | "AND"
                    | "OR"
                    | "NOT"
                    | "HAVING"
                    | "BY"
                    | "JOIN"
                    | "ALL"
                    | "DISTINCT"
                    | "OVER"
                    | "UNION"
                    | "INTERSECT"
                    | "EXCEPT"
                    | "WHEN"
                    | "THEN"
                    | "ELSE"
                    | "COUNT"
                    | "SUM"
                    | "AVG"
                    | "MIN"
                    | "MAX"
                    | "ABS"
                    | "ROUND"
                    | "CEIL"
                    | "FLOOR"
                    | "COALESCE"
                    | "NULLIF"
                    | "IFNULL"
                    | "IF"
                    | "CAST"
                    | "CONVERT"
                    | "DATE"
                    | "YEAR"
                    | "MONTH"
                    | "DAY"
                    | "LOWER"
                    | "UPPER"
                    | "TRIM"
                    | "LENGTH"
                    | "CHAR_LENGTH"
                    | "CONCAT"
                    | "SUBSTRING"
                    | "JSON_EXTRACT"
                    | "ROW_NUMBER"
                    | "RANK"
                    | "DENSE_RANK"
                    | "DECIMAL"
                    | "CHAR"
            ),
            _ => true,
        })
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

pub fn cell_preview(value: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    fn escape_in_cell(ch: char) -> bool {
        ch.is_control()
            || matches!(
                ch,
                '\u{00ad}' | '\u{061c}' | '\u{200b}' | '\u{200e}'..='\u{200f}'
                    | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}'
                    | '\u{feff}' | '\u{fffd}'
            )
    }

    let ellipsis = &"..."[..width.min(3)];
    let max_bytes = width.saturating_mul(16).saturating_add(32);
    let mut preview = String::new();
    let mut used = 0;
    let mut ellipsis_at = 0;
    for grapheme in value.graphemes(true) {
        let zero_width = grapheme.width() == 0;
        let escaped = if zero_width || grapheme.chars().any(escape_in_cell) {
            let mut escaped = String::new();
            for ch in grapheme.chars() {
                if zero_width || escape_in_cell(ch) {
                    escaped.extend(ch.escape_default());
                } else {
                    escaped.push(ch);
                }
            }
            Cow::Owned(escaped)
        } else {
            Cow::Borrowed(grapheme)
        };
        used += escaped.width();
        if used > width || preview.len() + escaped.len() > max_bytes {
            preview.truncate(ellipsis_at);
            preview.push_str(ellipsis);
            break;
        }
        preview.push_str(&escaped);
        if used <= width - ellipsis.len() {
            ellipsis_at = preview.len();
        }
    }
    preview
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
