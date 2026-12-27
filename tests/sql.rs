use burrow::{Database, Value};

fn rows(db: &mut Database, sql: &str) -> Vec<Vec<Value>> {
    db.query(sql).unwrap_or_else(|e| panic!("{sql}: {e}")).rows
}

fn ints(db: &mut Database, sql: &str) -> Vec<i64> {
    rows(db, sql)
        .into_iter()
        .map(|r| match r[0] {
            Value::Int(i) => i,
            ref v => panic!("not an int: {v:?}"),
        })
        .collect()
}

#[test]
fn data_survives_closing_and_reopening_a_file() {
    let dir = std::env::temp_dir().join(format!("burrow-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("test.db");
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(dir.join("test.db-wal"));
    {
        let mut db = Database::open(&path).unwrap();
        db.pager.checkpoint_frames = 50;
        db.execute("CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT); CREATE INDEX t_name ON t(name);")
            .unwrap();
        db.execute("BEGIN").unwrap();
        for i in 0..5_000 {
            db.execute(&format!("INSERT INTO t (name) VALUES ('name {}')", i % 97))
                .unwrap();
        }
        db.execute("COMMIT").unwrap();
        db.execute("DELETE FROM t WHERE id % 2 = 0").unwrap();
        db.execute("BEGIN; INSERT INTO t (name) VALUES ('never'); ROLLBACK;")
            .unwrap();
    }
    let mut db = Database::open(&path).unwrap();
    db.integrity_check().unwrap();
    assert_eq!(ints(&mut db, "SELECT count(*) FROM t"), vec![2_500]);
    assert_eq!(ints(&mut db, "SELECT count(*) FROM t WHERE name = 'never'"), vec![0]);
    assert_eq!(ints(&mut db, "SELECT max(id) FROM t"), vec![4_999]);
    drop(db);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn planner_uses_indexes() {
    let mut db = Database::open_memory().unwrap();
    db.execute(
        "CREATE TABLE users (id INTEGER PRIMARY KEY, email TEXT, age INTEGER);
         CREATE TABLE orders (id INTEGER PRIMARY KEY, user_id INTEGER, total INTEGER);
         CREATE INDEX users_email ON users(email);
         CREATE INDEX orders_user ON orders(user_id);",
    )
    .unwrap();
    let plan = |db: &mut Database, sql: &str| db.query(&format!("EXPLAIN {sql}")).unwrap().plan.join("\n");
    assert!(plan(&mut db, "SELECT * FROM users WHERE id = 7").contains("SEARCH users USING ROWID"));
    assert!(plan(&mut db, "SELECT * FROM users WHERE email = 'a@b.c'").contains("USING INDEX users_email"));
    assert!(plan(&mut db, "SELECT * FROM users WHERE id BETWEEN 5 AND 9").contains("ROWID RANGE"));
    assert!(plan(&mut db, "SELECT * FROM users WHERE age = 3").contains("SCAN users"));
    let join = plan(&mut db, "SELECT * FROM users u JOIN orders o ON o.user_id = u.id");
    assert!(join.contains("SEARCH orders AS o USING INDEX orders_user"), "{join}");
    let sorted = plan(&mut db, "SELECT * FROM users ORDER BY id LIMIT 3");
    assert!(sorted.contains("no sort") && !sorted.contains("SORT BY"), "{sorted}");
}

#[test]
fn limit_stops_the_scan_early() {
    let mut db = Database::open_memory().unwrap();
    db.execute("CREATE TABLE t (id INTEGER PRIMARY KEY, v INTEGER)")
        .unwrap();
    db.execute("BEGIN").unwrap();
    for i in 0..10_000 {
        db.execute(&format!("INSERT INTO t VALUES ({i}, {})", i * 7 % 13))
            .unwrap();
    }
    db.execute("COMMIT").unwrap();
    let out = db.query("SELECT * FROM t ORDER BY id LIMIT 5").unwrap();
    assert_eq!(out.rows.len(), 5);
    assert_eq!(out.rows_examined, 5);
    let out = db.query("SELECT * FROM t WHERE id >= 9000 AND id < 9010").unwrap();
    assert_eq!(out.rows_examined, 10);
}

#[test]
fn transactions_and_statement_atomicity() {
    let mut db = Database::open_memory().unwrap();
    db.execute("CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT NOT NULL)")
        .unwrap();
    db.execute("INSERT INTO t VALUES (1, 'a')").unwrap();
    // A failing multi-row insert leaves nothing behind.
    assert!(db.execute("INSERT INTO t VALUES (2, 'b'), (1, 'dup')").is_err());
    assert_eq!(ints(&mut db, "SELECT count(*) FROM t"), vec![1]);
    // Inside a transaction, only the failing statement is undone.
    db.execute("BEGIN; INSERT INTO t VALUES (3, 'c');").unwrap();
    assert!(db.execute("INSERT INTO t VALUES (4, NULL)").is_err());
    db.execute("COMMIT").unwrap();
    assert_eq!(ints(&mut db, "SELECT id FROM t ORDER BY id"), vec![1, 3]);
    // DDL rolls back too.
    db.execute("BEGIN; CREATE TABLE gone (x INTEGER); ROLLBACK;").unwrap();
    assert!(db.execute("SELECT * FROM gone").is_err());
    assert!(db.execute("COMMIT").is_err());
}

#[test]
fn helpful_errors() {
    let mut db = Database::open_memory().unwrap();
    db.execute("CREATE TABLE t (id INTEGER PRIMARY KEY, a INTEGER, b TEXT)")
        .unwrap();
    db.execute("CREATE TABLE u (id INTEGER PRIMARY KEY, a INTEGER)")
        .unwrap();
    let err = |db: &mut Database, sql: &str| db.execute(sql).unwrap_err().to_string();
    assert_eq!(err(&mut db, "SELECT nope FROM t"), "no such column: nope");
    assert_eq!(err(&mut db, "SELECT a FROM t, u"), "ambiguous column name: a");
    assert_eq!(err(&mut db, "SELECT * FROM missing"), "no such table: missing");
    assert!(err(&mut db, "SELECT a, count(*) FROM t").contains("GROUP BY"));
    assert!(err(&mut db, "SELECT * FROM t WHERE count(*) > 1").contains("aggregate"));
    assert!(err(&mut db, "INSERT INTO t VALUES (1)").contains("1 values for 3 columns"));
    assert!(err(&mut db, "CREATE TABLE v (name TEXT PRIMARY KEY)").contains("INTEGER PRIMARY KEY"));
}

#[test]
fn aggregates_and_grouping() {
    let mut db = Database::open_memory().unwrap();
    db.execute(
        "CREATE TABLE s (id INTEGER PRIMARY KEY, team TEXT, pts INTEGER);
         INSERT INTO s (team, pts) VALUES ('a', 3), ('a', 5), ('b', NULL), ('b', 2), ('c', 9);",
    )
    .unwrap();
    let got = rows(
        &mut db,
        "SELECT team, count(*), count(pts), sum(pts), max(pts) FROM s GROUP BY team HAVING count(*) > 1 ORDER BY team",
    );
    assert_eq!(
        got,
        vec![
            vec![
                Value::Text("a".into()),
                Value::Int(2),
                Value::Int(2),
                Value::Int(8),
                Value::Int(5)
            ],
            vec![
                Value::Text("b".into()),
                Value::Int(2),
                Value::Int(1),
                Value::Int(2),
                Value::Int(2)
            ],
        ]
    );
    assert_eq!(
        rows(&mut db, "SELECT sum(pts) FROM s WHERE pts > 100"),
        vec![vec![Value::Null]]
    );
    assert_eq!(ints(&mut db, "SELECT count(DISTINCT team) FROM s"), vec![3]);
}

#[test]
fn explain_tracks_range_bounds_by_predicate() {
    let mut db = Database::open_memory().unwrap();
    db.execute(
        "CREATE TABLE t (id INTEGER PRIMARY KEY, label TEXT, v INTEGER);
                CREATE INDEX by_label ON t(label);
                INSERT INTO t VALUES (1,'A AND B',2),(2,'C',1),(3,'D',1),(4,'F',2);",
    )
    .unwrap();
    for (predicate, expected, ids) in [
        ("id BETWEEN 2 AND 3", "ROWID RANGE (id BETWEEN 2 AND 3)", vec![2, 3]),
        (
            "label BETWEEN 'A AND B' AND 'D' AND v = 1",
            "INDEX by_label RANGE (label BETWEEN 'A AND B' AND 'D') FILTER v = 1",
            vec![2, 3],
        ),
        ("label = 'A AND B'", "INDEX by_label (label = 'A AND B')", vec![1]),
        (
            "id > 0 AND id BETWEEN 2 AND 3",
            "ROWID RANGE (id > 0 AND id <= 3) FILTER id >= 2",
            vec![2, 3],
        ),
        (
            "id < 5 AND id BETWEEN 2 AND 3",
            "ROWID RANGE (id < 5 AND id >= 2) FILTER id <= 3",
            vec![2, 3],
        ),
        (
            "id >= 2 AND id <= 3 AND v = 1",
            "ROWID RANGE (id >= 2 AND id <= 3) FILTER v = 1",
            vec![2, 3],
        ),
    ] {
        let sql = format!("SELECT id FROM t WHERE {predicate}");
        let plan = db.query(&format!("EXPLAIN {sql}")).unwrap().plan.join("\n");
        assert!(plan.ends_with(expected), "{plan}");
        assert_eq!(ints(&mut db, &sql), ids);
    }
}

#[test]
fn explain_partial_range_defers_the_other_bound_until_join() {
    let mut db = Database::open_memory().unwrap();
    db.execute(
        "CREATE TABLE items (id INTEGER PRIMARY KEY);
         CREATE TABLE caps (ceiling INTEGER);
         INSERT INTO items VALUES (1), (2), (3);
         INSERT INTO caps VALUES (2);",
    )
    .unwrap();
    let sql = "SELECT items.id FROM items JOIN caps ON items.id BETWEEN 2 AND caps.ceiling";
    let plan = db.query(&format!("EXPLAIN {sql}")).unwrap().plan.join("\n");
    assert!(plan.contains("ROWID RANGE (items.id >= 2)"), "{plan}");
    assert!(plan.contains("SCAN caps FILTER items.id <= caps.ceiling"), "{plan}");
    assert_eq!(ints(&mut db, sql), vec![2]);
}
