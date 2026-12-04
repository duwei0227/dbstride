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
fn mysql_adds_default_limit_only_to_unbounded_table_selects() {
    for sql in [
        "SELECT * FROM orders",
        "SELECT * FROM orders WHERE status = 'LIMIT' ORDER BY id -- first page",
        "SELECT /*+ NO_RANGE_OPTIMIZATION(orders) */ * FROM orders # LIMIT 1",
        "SELECT * FROM (SELECT * FROM orders LIMIT 100) AS recent",
        "WITH recent AS (SELECT * FROM orders LIMIT 100) SELECT * FROM recent",
        "SELECT id FROM orders UNION ALL SELECT id FROM archived_orders",
    ] {
        assert_eq!(
            query::mysql_with_default_limit(sql, 20),
            format!("{sql}\nLIMIT 20")
        );
    }
    for sql in [
        "SELECT * FROM orders LIMIT 0",
        "SELECT * FROM orders LIMIT 50 OFFSET 10",
        "WITH recent AS (SELECT * FROM orders) SELECT * FROM recent LIMIT 5",
        "WITH recent AS (SELECT id FROM orders) DELETE FROM orders WHERE id IN (SELECT id FROM recent)",
        "INSERT INTO cache SELECT * FROM orders",
        "SELECT * FROM orders FOR UPDATE",
        "SELECT * FROM orders INTO OUTFILE '/tmp/orders'",
        "SELECT @row := id FROM orders",
        "SELECT * FROM orders /*! LIMIT 1 */",
        "SELECT 1",
        "SELECT * FROM orders; SELECT * FROM archived_orders",
    ] {
        assert_eq!(query::mysql_with_default_limit(sql, 20), sql);
    }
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
fn configuration_rejects_conflicting_password_sources_and_duplicate_profiles() {
    for other_source in ["password_env='DB_PASSWORD'", "credential_ref='legacy'"] {
        let source =
            format!("[[connections]]\nname='a'\npassword='example-secret'\n{other_source}");
        let error = config::parse(&source).unwrap_err();
        assert!(format!("{error:#}").contains("只能设置一种密码来源"));
        assert!(!format!("{error:#}").contains("example-secret"));
    }
    assert!(config::parse("[[connections]]\nname='a'\n[[connections]]\nname='a'").is_err());
    assert!(
        config::parse(
            "[[connections]]\nname='a'\ndriver='redis'\nseeds=['127.0.0.1:6379']\ndatabase='1'"
        )
        .is_err()
    );
}

#[test]
fn configuration_round_trips_plaintext_password_in_a_private_file() {
    let password = "example-$ecret\\\"中文";
    let source = format!("[[connections]]\nname='local'\npassword='{password}'");
    let profiles = config::parse(&source).unwrap();
    assert!(!format!("{profiles:?}").contains("example-$ecret"));
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("connections.toml");
    std::fs::write(&path, "").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    }
    config::save(&path, &profiles).unwrap();
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(saved.contains("password ="));
    assert!(saved.contains("example-$ecret"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    }
    let reloaded = config::load(&path).unwrap();
    assert_eq!(
        config::password(&reloaded.connections[0])
            .unwrap()
            .unwrap()
            .as_str(),
        password
    );
}

#[test]
fn cell_previews_keep_graphemes_whole_and_escape_nonprinting_data() {
    assert_eq!(query::cell_preview("订单👩‍💻e\u{301}", 7), "订单👩‍💻e\u{301}");
    assert_eq!(query::cell_preview("订单👩‍💻未处理", 9), "订单👩‍💻...");
    assert_eq!(query::cell_preview("Cafe\u{301}Z长", 6), "Caf...");
    assert_eq!(
        query::cell_preview("中\r\n\t\u{202e}\u{fffd}文", 32),
        "中\\r\\n\\t\\u{202e}\\u{fffd}文"
    );
    assert_eq!(query::cell_preview("abc\u{202e}", 7), "abc...");
    assert_eq!(query::cell_preview("中文", 1), ".");
    assert_eq!(query::cell_preview("中文", 0), "");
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
