//! Optional tests against disposable local database instances.
use dbstride::{
    config::{Driver, Password, Profile},
    db::{Action, Grid, Object, Outcome, Update, Worker},
};
use std::{env, time::Duration};

type Reply = (Result<Outcome, String>, Grid, bool);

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
    success(run(
        &mut worker,
        &profile,
        Some(&password),
        Action::Connect,
        20,
        10,
    ));
    let table = format!("dbstride_smoke_{}", uuid::Uuid::new_v4().simple());
    let object = Object {
        schema: profile.database.clone(),
        name: table.clone(),
        view: false,
    };
    let sql = |worker: &mut Worker, sql: &str| {
        run(worker, &profile, None, Action::Sql(sql.into()), 20, 5)
    };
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
    success(sql(
        &mut worker,
        &format!("INSERT INTO {table} (id,payload) VALUES {values}"),
    ));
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
        success(sql(&mut worker, "ROLLBACK")).0.transaction,
        Some(false)
    );
    assert!(
        success(sql(
            &mut worker,
            &format!("SELECT * FROM {table} WHERE id=100")
        ))
        .1
        .rows
        .is_empty()
    );

    let deadline = run(
        &mut worker,
        &profile,
        None,
        Action::Sql("SELECT SLEEP(4)".into()),
        20,
        1,
    );
    assert!(deadline.0.err().unwrap().contains("已超时"));
    assert!(!deadline.2);
    success(run(
        &mut worker,
        &profile,
        Some(&password),
        Action::Connect,
        20,
        5,
    ));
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
    assert!(cancelled.0.err().unwrap().contains("停止等待"));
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
