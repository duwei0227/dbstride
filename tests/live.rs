//! Optional tests against disposable local database instances.
use dbstride::{
    config::{Driver, Password, Profile},
    db::{Action, Failure, Grid, Object, Outcome, TransactionAction, Update, Worker},
};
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
            Update::Finished { result, connected } => return (result, grid, connected),
        }
    }
}

fn success(reply: Reply) -> (Outcome, Grid) {
    assert!(reply.2, "session closed unexpectedly");
    (reply.0.unwrap_or_else(|error| panic!("{error}")), reply.1)
}

#[test]
#[ignore = "requires disposable MySQL and DBSTRIDE_TEST_MYSQL_* environment variables"]
fn mysql_live() {
    let ca_file = env::var_os("DBSTRIDE_TEST_CA_FILE").map(Into::into);
    let profile = Profile {
        name: "smoke-mysql".into(),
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
        Action::Preview(object.clone(), None),
        20,
        5,
    ));
    assert_eq!(grid.rows.len(), 20);
    assert_eq!(page.next.as_deref(), Some("20"));
    let (_, grid) = success(run(
        &mut worker,
        &profile,
        None,
        Action::Preview(object, page.next),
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
    let (limit, grid) = success(sql(
        &mut worker,
        &format!("SELECT * FROM {table} ORDER BY id"),
    ));
    assert_eq!(grid.rows.len(), 20);
    assert!(limit.message.contains("仅显示前 20"));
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
    let deadline = run(
        &mut worker,
        &profile,
        None,
        Action::Sql("SELECT SLEEP(4)".into()),
        20,
        1,
    );
    assert!(deadline.0.err().unwrap().summary.contains("已超时"));
    assert!(!deadline.2);
    assert_eq!(observe(&mut worker, "WHERE id=101"), "0");
    let (reconnected, _) = success(run(
        &mut worker,
        &profile,
        Some(&password),
        Action::Connect,
        20,
        5,
    ));
    assert_eq!(reconnected.autocommit, Some(false));
    success(sql(&mut worker, &format!("DROP TABLE {table}")));

    let mut pending = worker.start(
        profile.clone(),
        None,
        Action::Sql("SELECT SLEEP(4)".into()),
        20,
        5,
    );
    pending.cancel();
    let cancelled = collect(&worker, pending.id);
    assert!(cancelled.0.err().unwrap().summary.contains("停止等待"));
    assert!(!cancelled.2);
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
