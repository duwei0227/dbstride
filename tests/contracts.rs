use dbstride::{config, query};

#[test]
fn profile_round_trip_keeps_only_a_credential_reference() {
    let input = r#"
        [[connections]]
        name = "local"
        driver = "redis"
        credential_ref = "profile-local"
    "#;
    let profiles = config::parse(input).unwrap();
    let output = toml::to_string(&profiles).unwrap();
    assert!(output.contains("profile-local"));
    assert!(!output.contains("password ="));
}

#[test]
fn selects_the_statement_under_the_cursor_and_preserves_quoted_delimiters() {
    let sql = "SELECT 'a;b';\nSELECT 2;";
    assert_eq!(query::statement(sql, 8), "SELECT 'a;b'");
    assert_eq!(query::statement(sql, sql.len()), "SELECT 2");
    assert_eq!(query::LIMITS, [20, 50, 100, 200]);
}

#[test]
fn mysql_statement_boundaries_accept_both_semicolons() {
    let sql = "SELECT 'a；b;c'； /* ;； */ SELECT `x；y`;";
    let script = format!("{sql}；; -- trailing comment；");
    let statements: Vec<_> = query::sql_commands(&script).collect();
    assert_eq!(statements, ["SELECT 'a；b;c'", "/* ;； */ SELECT `x；y`"]);
    assert_eq!(query::statement(sql, sql.len()), statements[1]);
    assert!(query::single_sql(sql).is_err());
}

#[test]
fn redis_arguments_preserve_empty_strings_and_spaces() {
    assert_eq!(
        query::redis_args(r#"SET "user profile" """#).unwrap(),
        ["SET", "user profile", ""]
    );
    assert!(query::redis_args("GET 'unfinished").is_err());
}

#[test]
fn configuration_rejects_plaintext_credentials_and_duplicate_profiles() {
    let error = config::parse("[[connections]]\nname='a'\npassword='plaintext'").unwrap_err();
    assert!(!error.to_string().contains("plaintext"));
    assert!(config::parse("[[connections]]\nname='a'\n[[connections]]\nname='a'").is_err());
    assert!(
        config::parse(
            "[[connections]]\nname='a'\ndriver='redis'\nseeds=['127.0.0.1:6379']\ndatabase='1'"
        )
        .is_err()
    );
}

#[test]
fn configuration_lock_excludes_a_second_writer() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("connections.toml");
    let guard = config::lock(&path).unwrap();
    assert!(config::lock(&path).is_err());
    drop(guard);
    assert!(config::lock(&path).is_ok());
}

#[test]
fn readonly_guards_and_terminal_escaping() {
    assert!(query::sql_read_only("/* example */ SELECT 2"));
    assert!(query::sql_read_only(
        "SELECT `update`, 'delete' /* DROP */ FROM example"
    ));
    assert!(!query::sql_read_only(
        "WITH q AS (SELECT 1) DELETE FROM test"
    ));
    assert!(!query::sql_read_only("SELECT 1 INTO OUTFILE '/tmp/test'"));
    assert!(!query::redis_read_only("EVAL"));
    assert_eq!(
        query::safe_text("line\n\x1b[31m", false),
        "line↵\\u{1b}[31m"
    );
    assert_eq!(query::preview("中文内容", 5), "中文…");
}
