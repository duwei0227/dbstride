//! Optional tests against disposable local database instances.
use dbstride::{
    config::{Driver, Password, Profile},
    db::{
        Action, CellChange, EditResult, Failure, Grid, Object, Outcome, SessionKind,
        TransactionAction, Update, Worker,
    },
    query::DEFAULT_TIMEOUT,
};
use mysql_async::{Conn, OptsBuilder, SslOpts, prelude::Queryable};
use std::{env, time::Duration};

type Reply = (Result<Outcome, Failure>, Grid, bool);

fn run(
    worker: &mut Worker,
    profile: &Profile,
    secret: Option<&str>,
    action: Action,
    limit: usize,
    timeout: u64,
) -> Reply {
    let job = worker.start(
        profile.clone(),
        secret.map(|value| Password::new(value.into())),
        action,
        limit,
        timeout,
    );
    collect(worker, job.id)
}

fn collect(worker: &Worker, id: u64) -> Reply {
    let mut grid = Grid::default();
    loop {
        let event = worker
            .rx
            .recv_timeout(Duration::from_secs(25))
            .expect("database event");
        assert_eq!(event.id, id);
        match event.update {
            Update::Columns(columns) => grid.columns = columns,
            Update::Rows(rows) => grid.rows.extend(rows),
            Update::Counting => {}
            Update::Finished {
                result, connected, ..
            } => return (result, grid, connected),
        }
    }
}

fn success(reply: Reply) -> (Outcome, Grid) {
    assert!(reply.2, "session closed unexpectedly");
    (reply.0.unwrap_or_else(|error| panic!("{error}")), reply.1)
}

fn edited_values(outcome: Outcome) -> Vec<Option<String>> {
    let Some(EditResult::Edited(values)) = outcome.edit_result.map(|result| *result) else {
        panic!("expected successful edit");
    };
    values
}

fn mysql_text_protocol(profile: &Profile, password: &str, statement: String) {
    let ssl = profile
        .ca_file
        .as_ref()
        .map(|path| SslOpts::default().with_root_certs(vec![path.clone().into()]));
    let options = OptsBuilder::default()
        .ip_or_hostname(profile.host())
        .tcp_port(profile.port())
        .prefer_socket(false)
        .db_name(Some(profile.database.clone()))
        .user(Some(profile.username.clone()))
        .pass(Some(password))
        .ssl_opts(ssl);
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let mut conn = Conn::new(options).await.unwrap();
        conn.query_drop(statement).await.unwrap();
        conn.disconnect().await.unwrap();
    });
}

#[test]
#[ignore = "requires disposable MySQL and DBSTRIDE_TEST_MYSQL_* environment variables"]
fn mysql_grid_edits() {
    let (profile, password) = mysql_profile("edit-mysql");
    let observer = Profile {
        name: "edit-observer".into(),
        ..profile.clone()
    };
    let mut worker = Worker::new().unwrap();
    for connection in [&profile, &observer] {
        success(run(
            &mut worker,
            connection,
            Some(&password),
            Action::Connect,
            20,
            5,
        ));
    }
    let sql = |worker: &mut Worker, profile: &Profile, sql: String| {
        success(run(worker, profile, None, Action::Sql(sql), 20, 5))
    };
    let transaction = |worker: &mut Worker, profile: &Profile, action| {
        success(run(
            worker,
            profile,
            None,
            Action::Transaction(action),
            20,
            5,
        ))
    };
    transaction(
        &mut worker,
        &observer,
        TransactionAction::SetAutocommit(true),
    );
    let table = format!("dbstride_edit_{}", uuid::Uuid::new_v4().simple());
    sql(
        &mut worker,
        &observer,
        format!(
            "CREATE TABLE {table} (id BIGINT UNSIGNED PRIMARY KEY, label VARCHAR(12), payload JSON, raw VARBINARY(4), materialized INT GENERATED ALWAYS AS (1)) ENGINE=InnoDB"
        ),
    );
    sql(
        &mut worker,
        &observer,
        format!(
            "INSERT INTO {table} (id,label,payload) VALUES (18446744073709551614,'near',NULL),(18446744073709551615,'Case',NULL)"
        ),
    );

    let (result, grid) = sql(
        &mut worker,
        &profile,
        format!(
            "SELECT t.label AS display, t.id, t.payload, t.raw, t.materialized FROM {table} AS t WHERE t.id > 1 ORDER BY t.id"
        ),
    );
    let target = *result.edit_target.unwrap();
    assert_eq!(
        sql(&mut worker, &profile, "SELECT FOUND_ROWS()".into())
            .1
            .rows[0][0]
            .as_deref(),
        Some("2")
    );
    let (limited, grid_limited) = sql(
        &mut worker,
        &profile,
        format!("SELECT SQL_CALC_FOUND_ROWS id, label FROM {table} ORDER BY id LIMIT 1"),
    );
    assert!(limited.edit_target.is_none());
    assert_eq!(grid_limited.rows.len(), 1);
    let (uses_found_rows, grid_found_rows) = sql(
        &mut worker,
        &profile,
        format!("SELECT id, label FROM {table} WHERE FOUND_ROWS() = 2 ORDER BY id"),
    );
    assert!(uses_found_rows.edit_target.is_none());
    assert_eq!(grid_found_rows.rows.len(), 2);
    assert_eq!(target.keys, [1]);
    assert_eq!(target.columns[0].as_ref().unwrap().name, "label");
    assert!(target.columns[1].is_none());
    assert!(target.columns[3].is_none());
    assert!(target.columns[4].is_none());
    for statement in [
        format!("SELECT label FROM {table}"),
        format!("SELECT id, UPPER(label) FROM {table}"),
        format!("SELECT t.id, t.label FROM {table} t JOIN {table} u ON t.id=u.id"),
        format!("SELECT DISTINCT id, label FROM {table}"),
    ] {
        assert!(
            sql(&mut worker, &profile, statement)
                .0
                .edit_target
                .is_none()
        );
    }
    sql(&mut worker, &profile, "BEGIN".into());
    sql(
        &mut worker,
        &profile,
        format!("INSERT INTO {table} (id) VALUES (7)"),
    );
    let (uses_row_count, grid_row_count) = sql(
        &mut worker,
        &profile,
        format!("SELECT id, label FROM {table} WHERE id = 7 AND ROW_COUNT() = 1"),
    );
    assert!(uses_row_count.edit_target.is_none());
    assert_eq!(grid_row_count.rows.len(), 1);

    let change = |row: usize, column: usize, after: Option<&str>| CellChange {
        key: vec![grid.rows[row][1].clone()],
        column,
        before: grid.rows[row][column].clone(),
        after: after.map(str::to_owned),
    };
    let edit = |worker: &mut Worker, changes| {
        run(
            worker,
            &profile,
            None,
            Action::EditCells(target.clone(), changes),
            20,
            5,
        )
    };
    sql(
        &mut worker,
        &observer,
        format!("UPDATE {table} SET label='case' WHERE id=18446744073709551615"),
    );
    let (conflict, _) = success(edit(
        &mut worker,
        vec![change(0, 0, Some("first")), change(1, 0, Some("second"))],
    ));
    let Some(EditResult::Conflict(details)) = conflict.edit_result.map(|result| *result) else {
        panic!("expected edit conflict");
    };
    assert_eq!(details.current, Some(Some("case".into())));
    assert_eq!(conflict.transaction, Some(true));
    let labels = |worker: &mut Worker, profile: &Profile| {
        sql(
            worker,
            profile,
            format!("SELECT id,label FROM {table} ORDER BY id"),
        )
        .1
        .rows
    };
    let inside = labels(&mut worker, &profile);
    assert_eq!(inside[0][0].as_deref(), Some("7"));
    assert_eq!(inside[1][1].as_deref(), Some("near"));
    assert_eq!(labels(&mut worker, &observer).len(), 2);

    let failed = edit(
        &mut worker,
        vec![
            change(0, 0, Some("first")),
            change(0, 2, Some("invalid json")),
        ],
    );
    assert!(failed.2);
    assert!(failed.0.is_err());
    assert_eq!(labels(&mut worker, &profile)[1][1].as_deref(), Some("near"));
    let invalid_label = CellChange {
        before: Some("case".into()),
        ..change(1, 0, Some("too long for the column"))
    };
    let failed = edit(
        &mut worker,
        vec![change(0, 0, Some("first")), invalid_label],
    );
    assert!(failed.2);
    assert!(failed.0.is_err());
    let inside = labels(&mut worker, &profile);
    assert_eq!(inside[0][0].as_deref(), Some("7"));
    assert_eq!(inside[1][1].as_deref(), Some("near"));

    let (updated, _) = success(edit(
        &mut worker,
        vec![change(0, 0, None), change(0, 2, Some(r#"{"n": 1}"#))],
    ));
    assert_eq!(updated.affected_rows, Some(1));
    assert_eq!(updated.transaction, Some(true));
    assert_eq!(edited_values(updated)[0], None);
    assert_eq!(labels(&mut worker, &profile)[1][1], None);
    assert_eq!(
        labels(&mut worker, &observer)[0][1].as_deref(),
        Some("near")
    );
    transaction(&mut worker, &profile, TransactionAction::Rollback);
    transaction(
        &mut worker,
        &profile,
        TransactionAction::SetAutocommit(true),
    );
    let (updated, _) = success(edit(&mut worker, vec![change(0, 0, Some("committed"))]));
    assert_eq!(updated.transaction, Some(false));
    assert_eq!(
        labels(&mut worker, &observer)[0][1].as_deref(),
        Some("committed")
    );

    let trigger = format!("{table}_bu");
    mysql_text_protocol(
        &observer,
        &password,
        format!(
            "CREATE TRIGGER {trigger} BEFORE UPDATE ON {table} FOR EACH ROW SET NEW.label=UPPER(NEW.label)"
        ),
    );
    let (updated, _) = success(edit(
        &mut worker,
        vec![CellChange {
            before: Some("committed".into()),
            ..change(0, 0, Some("server"))
        }],
    ));
    assert_eq!(edited_values(updated), [Some("SERVER".into())]);
    mysql_text_protocol(&observer, &password, format!("DROP TRIGGER {trigger}"));
    mysql_text_protocol(
        &observer,
        &password,
        format!("CREATE TRIGGER {trigger} BEFORE UPDATE ON {table} FOR EACH ROW SET NEW.id=42"),
    );
    let failed = edit(
        &mut worker,
        vec![CellChange {
            before: Some("SERVER".into()),
            ..change(0, 0, Some("would-move"))
        }],
    );
    assert!(failed.2);
    assert!(failed.0.is_err());
    assert_eq!(
        labels(&mut worker, &observer)[0][0].as_deref(),
        Some("18446744073709551614")
    );

    let composite = format!("{table}_pk");
    sql(
        &mut worker,
        &observer,
        format!(
            "CREATE TABLE {composite} (tag VARCHAR(15), id BIGINT UNSIGNED, label VARCHAR(12), PRIMARY KEY (tag,id)) ENGINE=InnoDB"
        ),
    );
    sql(
        &mut worker,
        &observer,
        format!("INSERT INTO {composite} VALUES ('中文',18446744073709551615,'old')"),
    );
    let (preview, grid) = success(run(
        &mut worker,
        &profile,
        None,
        Action::Preview {
            object: Object {
                schema: profile.database.clone(),
                name: composite.clone(),
                view: false,
            },
            after: None,
            page: 0,
            count_total: true,
        },
        20,
        5,
    ));
    let target = *preview.edit_target.unwrap();
    assert_eq!(target.keys, [0, 1]);
    let row = &grid.rows[0];
    let change = CellChange {
        key: vec![row[0].clone(), row[1].clone()],
        column: 2,
        before: row[2].clone(),
        after: Some("new".into()),
    };
    let (updated, _) = success(run(
        &mut worker,
        &profile,
        None,
        Action::EditCells(target.clone(), vec![change.clone()]),
        20,
        5,
    ));
    assert_eq!(edited_values(updated), [Some("new".into())]);
    sql(
        &mut worker,
        &observer,
        format!("ALTER TABLE {composite} DROP PRIMARY KEY, ADD PRIMARY KEY (id,tag)"),
    );
    let stale = run(
        &mut worker,
        &profile,
        None,
        Action::EditCells(
            target,
            vec![CellChange {
                before: Some("new".into()),
                after: Some("stale".into()),
                ..change
            }],
        ),
        20,
        5,
    );
    assert!(stale.2);
    assert!(stale.0.err().unwrap().summary.contains("主键"));
    assert_eq!(
        sql(
            &mut worker,
            &observer,
            format!("SELECT label FROM {composite}")
        )
        .1
        .rows[0][0]
            .as_deref(),
        Some("new")
    );
    sql(
        &mut worker,
        &observer,
        format!("DROP TABLE {table}, {composite}"),
    );
}

fn mysql_profile(name: &str) -> (Profile, String) {
    let ca_file = env::var_os("DBSTRIDE_TEST_CA_FILE").map(Into::into);
    let profile = Profile {
        name: name.into(),
        database: env::var("DBSTRIDE_TEST_MYSQL_DATABASE").unwrap_or_else(|_| "app".into()),
        username: env::var("DBSTRIDE_TEST_MYSQL_USER").unwrap_or_else(|_| "root".into()),
        port: Some(
            env::var("DBSTRIDE_TEST_MYSQL_PORT")
                .unwrap()
                .parse()
                .unwrap(),
        ),
        tls: ca_file.is_some(),
        ca_file,
        ..Profile::default()
    };
    let password = env::var("DBSTRIDE_TEST_MYSQL_PASSWORD").unwrap();
    (profile, password)
}

#[test]
#[ignore = "requires disposable MySQL and DBSTRIDE_TEST_MYSQL_* environment variables"]
fn mysql_live() {
    let (profile, password) = mysql_profile("smoke-mysql");
    let mut worker = Worker::new().unwrap();
    let (session, _) = success(run(
        &mut worker,
        &profile,
        Some(&password),
        Action::Connect,
        20,
        10,
    ));
    assert_eq!(session.autocommit, Some(false));
    let table = format!("dbstride_smoke_{}", uuid::Uuid::new_v4().simple());
    let object = Object {
        schema: profile.database.clone(),
        name: table.clone(),
        view: false,
    };
    let sql = |worker: &mut Worker, sql: &str| {
        run(worker, &profile, None, Action::Sql(sql.into()), 20, 5)
    };
    let (session, mode) = success(sql(&mut worker, "SELECT @@session.autocommit"));
    assert_eq!(session.autocommit, Some(false));
    assert_eq!(mode.rows[0][0].as_deref(), Some("0"));
    success(sql(
        &mut worker,
        &format!(
            "CREATE TABLE {table} (id BIGINT PRIMARY KEY, payload JSON, label VARCHAR(12) DEFAULT 'ok')"
        ),
    ));
    let values = (1..=31)
        .map(|id| format!("({id}, '{{\"id\":{id}}}')"))
        .collect::<Vec<_>>()
        .join(",");
    let observer = Profile {
        name: "smoke-observer".into(),
        ..profile.clone()
    };
    success(run(
        &mut worker,
        &observer,
        Some(&password),
        Action::Connect,
        20,
        5,
    ));
    let transact = |worker: &mut Worker, profile: &Profile, action| {
        run(worker, profile, None, Action::Transaction(action), 20, 5)
    };
    assert_eq!(
        success(transact(
            &mut worker,
            &observer,
            TransactionAction::SetAutocommit(true)
        ))
        .0
        .autocommit,
        Some(true)
    );
    let observe = |worker: &mut Worker, predicate: &str| {
        let action = Action::Sql(format!("SELECT COUNT(*) FROM {table} {predicate}"));
        let (_, grid) = success(run(worker, &observer, None, action, 20, 5));
        grid.rows[0][0].clone().unwrap()
    };
    let (pending, _) = success(sql(
        &mut worker,
        &format!("INSERT INTO {table} (id,payload) VALUES {values}"),
    ));
    assert_eq!(pending.transaction, Some(true));
    assert_eq!(observe(&mut worker, ""), "0");
    let denied = transact(
        &mut worker,
        &profile,
        TransactionAction::SetAutocommit(true),
    );
    assert!(denied.2);
    assert!(denied.0.err().unwrap().summary.contains("请先提交或回滚"));
    assert_eq!(observe(&mut worker, ""), "0");
    let (committed, _) = success(transact(&mut worker, &profile, TransactionAction::Commit));
    assert_eq!(committed.transaction, Some(false));
    assert_eq!(committed.autocommit, Some(false));
    assert_eq!(observe(&mut worker, ""), "31");

    let (streamed, first_page) = success(run(
        &mut worker,
        &profile,
        None,
        Action::Sql(format!(
            "SELECT id, SLEEP(0.3), REPEAT('x', 65536) FROM {table} WHERE id <= 5 ORDER BY id LIMIT 5"
        )),
        1,
        1,
    ));
    assert_eq!(first_page.rows[0][0].as_deref(), Some("1"));
    assert_eq!(first_page.rows.len(), 5);
    assert!(streamed.pages.is_none());

    let (pending, _) = success(sql(
        &mut worker,
        &format!("INSERT INTO {table} (id) VALUES (102)"),
    ));
    assert_eq!(pending.affected_rows, Some(1));
    assert_eq!(observe(&mut worker, "WHERE id=102"), "0");
    let (enabled, _) = success(transact(
        &mut worker,
        &profile,
        TransactionAction::CommitAndEnable,
    ));
    assert_eq!(enabled.autocommit, Some(true));
    assert_eq!(enabled.transaction, Some(false));
    assert_eq!(observe(&mut worker, "WHERE id=102"), "1");
    success(sql(
        &mut worker,
        &format!("DELETE FROM {table} WHERE id=102"),
    ));
    assert_eq!(
        success(transact(
            &mut worker,
            &profile,
            TransactionAction::SetAutocommit(false)
        ))
        .0
        .autocommit,
        Some(false)
    );

    let without_database = Profile {
        name: "smoke-no-db".into(),
        database: String::new(),
        ..profile.clone()
    };
    success(run(
        &mut worker,
        &without_database,
        Some(&password),
        Action::Connect,
        20,
        5,
    ));
    let (error, _, _) = run(
        &mut worker,
        &without_database,
        None,
        Action::Sql(format!("SELECT * FROM {table}")),
        20,
        5,
    );
    let error = error.err().unwrap();
    assert_eq!(error.summary, "未选择数据库");
    assert!(error.detail.contains("MySQL 1046 · SQLSTATE 3D000"));
    assert!(error.hint.is_some());
    let (catalog, _) = success(run(&mut worker, &profile, None, Action::Objects, 20, 5));
    assert!(catalog.objects.unwrap().contains(&object));
    let (structure, _) = success(run(
        &mut worker,
        &profile,
        None,
        Action::Structure(object.clone()),
        20,
        5,
    ));
    let structure = structure.structure.unwrap();
    assert_eq!(structure.fields[1][0].as_deref(), Some("payload"));
    assert_eq!(structure.indexes[0][0].as_deref(), Some("PRIMARY"));
    let (page, grid) = success(run(
        &mut worker,
        &profile,
        None,
        Action::Preview {
            object: object.clone(),
            after: None,
            page: 0,
            count_total: true,
        },
        20,
        5,
    ));
    assert_eq!(grid.rows.len(), 20);
    assert_eq!(page.next.as_deref(), Some("20"));
    assert_eq!(page.preview_total_pages, Some(2));
    let (_, grid) = success(run(
        &mut worker,
        &profile,
        None,
        Action::Preview {
            object,
            after: page.next,
            page: 1,
            count_total: false,
        },
        20,
        5,
    ));
    assert_eq!(grid.rows.len(), 11);
    assert_eq!(grid.rows[0][0].as_deref(), Some("21"));
    let (_, grid) = success(sql(
        &mut worker,
        &format!("SELECT payload, label FROM {table} WHERE id < 0"),
    ));
    assert_eq!(grid.columns, ["payload", "label"]);
    assert!(grid.rows.is_empty());
    let (capped, grid) = success(sql(
        &mut worker,
        &format!("SELECT * FROM {table} WHERE id > 5 ORDER BY id -- use the client limit"),
    ));
    assert_eq!(grid.rows.len(), 20);
    assert_eq!(grid.rows.last().unwrap()[0].as_deref(), Some("25"));
    assert!(capped.pages.is_none());
    let pagination = capped.sql_pagination.unwrap();
    assert_eq!(pagination.total_rows, 26);
    assert_eq!(pagination.page_count(), 2);
    let (_, following_page) = success(run(
        &mut worker,
        &profile,
        None,
        Action::SqlPage(pagination, 1),
        20,
        5,
    ));
    assert_eq!(following_page.rows.len(), 6);
    assert_eq!(following_page.rows[0][0].as_deref(), Some("26"));
    let (joined, joined_grid) = success(sql(
        &mut worker,
        &format!(
            "SELECT a.id, b.id FROM {table} a JOIN {table} b ON a.id = b.id WHERE a.id > 5 ORDER BY a.id"
        ),
    ));
    assert_eq!(joined_grid.columns, ["id", "id"]);
    assert_eq!(joined.sql_pagination.unwrap().total_rows, 26);
    let (mut result, grid) = success(run(
        &mut worker,
        &profile,
        None,
        Action::Sql(format!("SELECT * FROM {table} ORDER BY id LIMIT 31")),
        50,
        5,
    ));
    assert_eq!(grid.rows.len(), 20);
    assert!(!result.truncated);
    assert!(result.sql_pagination.is_none());
    let mut pages = result.pages.take().unwrap();
    assert_eq!(pages.page_count(), 2);
    let second_page = pages.read_page(1).unwrap();
    assert_eq!(second_page.len(), 11);
    assert_eq!(second_page[0][0].as_deref(), Some("21"));
    assert_eq!(pages.read_page(0).unwrap(), grid.rows);
    assert_eq!(success(sql(&mut worker, "BEGIN")).0.transaction, Some(true));
    success(sql(
        &mut worker,
        &format!("INSERT INTO {table} (id) VALUES (100)"),
    ));
    assert_eq!(
        success(transact(&mut worker, &profile, TransactionAction::Rollback))
            .0
            .transaction,
        Some(false)
    );
    assert_eq!(observe(&mut worker, "WHERE id=100"), "0");
    assert!(
        success(sql(
            &mut worker,
            &format!("SELECT * FROM {table} WHERE id=100")
        ))
        .1
        .rows
        .is_empty()
    );

    success(sql(
        &mut worker,
        &format!("INSERT INTO {table} (id) VALUES (101)"),
    ));
    let (_, slow_query) = success(run(
        &mut worker,
        &profile,
        None,
        Action::Sql("SELECT SLEEP(6)".into()),
        20,
        DEFAULT_TIMEOUT,
    ));
    assert_eq!(slow_query.rows, [vec![Some("0".into())]]);
    let (_, before_timeout) = success(sql(&mut worker, "SELECT CONNECTION_ID()"));
    success(run(
        &mut worker,
        &observer,
        None,
        Action::Sql("START TRANSACTION".into()),
        20,
        5,
    ));
    let lock_row = format!("SELECT id FROM {table} WHERE id=1 FOR UPDATE");
    success(run(
        &mut worker,
        &observer,
        None,
        Action::Sql(lock_row.clone()),
        20,
        5,
    ));
    let deadline = run(&mut worker, &profile, None, Action::Sql(lock_row), 20, 1);
    let timeout = deadline.0.err().unwrap();
    assert_eq!(timeout.summary, "SQL 执行超时（1 秒），已取消当前语句");
    assert!(deadline.2);
    assert_eq!(observe(&mut worker, "WHERE id=101"), "0");
    let (retained, after_timeout) = success(sql(&mut worker, "SELECT CONNECTION_ID()"));
    assert_eq!(before_timeout.rows, after_timeout.rows);
    assert_eq!(retained.autocommit, Some(false));
    assert_eq!(retained.transaction, Some(true));
    success(transact(&mut worker, &profile, TransactionAction::Rollback));
    success(transact(
        &mut worker,
        &observer,
        TransactionAction::Rollback,
    ));
    let stalled = run(
        &mut worker,
        &profile,
        None,
        Action::Sql(format!(
            "SELECT id, REPEAT('x',65536) FROM {table} WHERE id <= 2 AND (id=1 OR SLEEP(3)=0) ORDER BY id LIMIT 2"
        )),
        1,
        1,
    );
    assert!(stalled.2);
    assert!(stalled.0.err().unwrap().summary.contains("结果读取超时"));
    assert_eq!(stalled.1.rows[0][0].as_deref(), Some("1"));
    let (_, after_read_timeout) = success(sql(&mut worker, "SELECT CONNECTION_ID()"));
    assert_eq!(before_timeout.rows, after_read_timeout.rows);

    let browse = |worker: &mut Worker, action| {
        let job = worker.start_in(
            profile.clone(),
            Some(Password::new(password.clone())),
            action,
            20,
            5,
            SessionKind::Browser,
        );
        success(collect(worker, job.id))
    };
    let (browser, _) = browse(&mut worker, Action::Connect);
    assert_eq!(browser.autocommit, Some(true));
    let (_, browser_before) = browse(&mut worker, Action::Sql("SELECT CONNECTION_ID()".into()));
    assert_ne!(browser_before.rows, before_timeout.rows);

    success(sql(
        &mut worker,
        &format!("INSERT INTO {table} (id) VALUES (103)"),
    ));
    let mut pending = worker.start(
        profile.clone(),
        None,
        Action::Sql(format!(
            "SELECT id, REPEAT('x',65536) FROM {table} WHERE id <= 2 AND (id=1 OR SLEEP(4)=0) ORDER BY id LIMIT 2"
        )),
        1,
        5,
    );
    loop {
        let event = worker.rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(event.id, pending.id);
        match event.update {
            Update::Rows(rows) => {
                assert_eq!(rows[0][0].as_deref(), Some("1"));
                break;
            }
            Update::Columns(_) | Update::Counting => {}
            Update::Finished { .. } => panic!("expected rows from the running query"),
        }
    }
    pending.cancel();
    let cancelled = collect(&worker, pending.id);
    assert_eq!(cancelled.0.err().unwrap().summary, "已取消当前语句");
    assert!(cancelled.2);
    let (retained, after_cancel) = success(sql(&mut worker, "SELECT CONNECTION_ID()"));
    assert_eq!(after_cancel.rows, before_timeout.rows);
    assert_eq!(retained.transaction, Some(true));
    let (_, browser_rows) = browse(
        &mut worker,
        Action::Sql(format!("SELECT id FROM {table} WHERE id=103")),
    );
    assert!(browser_rows.rows.is_empty());
    success(transact(&mut worker, &profile, TransactionAction::Rollback));
    assert!(
        run(&mut worker, &profile, None, Action::Disconnect, 20, 5)
            .0
            .is_ok()
    );
    let (_, browser_after) = browse(&mut worker, Action::Sql("SELECT CONNECTION_ID()".into()));
    assert_eq!(browser_before.rows, browser_after.rows);
    success(run(
        &mut worker,
        &observer,
        None,
        Action::Sql(format!("DROP TABLE {table}")),
        20,
        5,
    ));
}

#[test]
#[ignore = "requires disposable Redis standalone or cluster"]
fn redis_live() {
    let ca_file = env::var_os("DBSTRIDE_TEST_CA_FILE").map(Into::into);
    let seeds: Vec<_> = env::var("DBSTRIDE_TEST_REDIS_SEEDS")
        .ok()
        .into_iter()
        .flat_map(|value| value.split(',').map(str::to_owned).collect::<Vec<_>>())
        .collect();
    let profile = Profile {
        name: "smoke-redis".into(),
        driver: Driver::Redis,
        port: env::var("DBSTRIDE_TEST_REDIS_PORT")
            .ok()
            .map(|value| value.parse().unwrap()),
        seeds,
        tls: ca_file.is_some(),
        ca_file,
        ..Profile::default()
    };
    let mut worker = Worker::new().unwrap();
    success(run(&mut worker, &profile, None, Action::Connect, 20, 8));
    let prefix = format!("dbstride-smoke:{}:", uuid::Uuid::new_v4().simple());
    let command = |worker: &mut Worker, text: String| {
        run(worker, &profile, None, Action::Command(text), 20, 5)
    };
    let key = format!("{prefix}hash");
    success(command(
        &mut worker,
        format!(r#"HSET {key} payload '{{"active":true}}' label "two words""#),
    ));
    let (_, grid) = success(command(&mut worker, format!("HGETALL {key}")));
    assert_eq!(grid.columns, ["field", "value"]);
    assert_eq!(grid.rows.len(), 2);
    assert!(
        grid.rows
            .iter()
            .any(|row| row[1].as_deref() == Some("two words"))
    );
    for seed in 0..23 {
        success(command(
            &mut worker,
            format!("SET {prefix}{seed} value EX 90"),
        ));
    }
    let (first, first_grid) = success(run(
        &mut worker,
        &profile,
        None,
        Action::Scan(Some(prefix.clone())),
        20,
        5,
    ));
    assert_eq!(first_grid.rows.len(), 20);
    assert!(first.more_keys);
    let (_, second_grid) = success(run(&mut worker, &profile, None, Action::Scan(None), 20, 5));
    assert_eq!(second_grid.rows.len(), 4);
    let (suggestions, _) = success(run(
        &mut worker,
        &profile,
        None,
        Action::CompleteKeys(prefix.clone()),
        20,
        5,
    ));
    assert!(!suggestions.suggestions.is_empty());
    let list = format!("{prefix}list");
    let values = (1..=25)
        .map(|value| value.to_string())
        .collect::<Vec<_>>()
        .join(" ");
    success(command(&mut worker, format!("RPUSH {list} {values}")));
    let (redis_pages, first_page) = success(run(
        &mut worker,
        &profile,
        None,
        Action::Command(format!("LRANGE {list} 0 -1")),
        50,
        5,
    ));
    assert_eq!(first_page.rows.len(), 20);
    let mut pages = redis_pages.pages.unwrap();
    assert_eq!(pages.page_count(), 2);
    let second_page = pages.read_page(1).unwrap();
    assert_eq!(second_page.len(), 5);
    assert_eq!(second_page[0].last().and_then(Option::as_deref), Some("21"));
    success(command(&mut worker, format!("DEL {list}")));
    if profile.cluster() {
        assert_eq!(first_grid.columns.last().unwrap(), "节点");
        assert!(
            command(&mut worker, "SELECT 1".into())
                .0
                .err()
                .unwrap()
                .summary
                .contains("DB 0")
        );
        let cross = command(&mut worker, "MGET {one}:a {two}:b".into());
        assert!(
            cross.0.is_err(),
            "cluster cross-slot commands must be rejected"
        );
    } else {
        assert_eq!(
            success(command(&mut worker, "SELECT 1".into()))
                .0
                .database
                .as_deref(),
            Some("1")
        );
        assert!(
            success(command(&mut worker, format!("EXISTS {key}")))
                .1
                .rows[0][0]
                .as_deref()
                == Some("0")
        );
        success(command(&mut worker, "SELECT 0".into()));
    }
    for seed in 0..23 {
        success(command(&mut worker, format!("DEL {prefix}{seed}")));
    }
    success(command(&mut worker, format!("DEL {key}")));
}
