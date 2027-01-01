use burrow::{Database, Value};

#[test]
fn batch_reports_completed_outputs_and_skips_the_tail() {
    let mut db = Database::open_memory().unwrap();
    db.execute("CREATE TABLE t(id INTEGER PRIMARY KEY, v TEXT)").unwrap();
    let failure = db
        .execute_batch(
            "INSERT INTO t VALUES (1,'a;b'); -- ;\n SELECT v FROM t;
             INSERT INTO t VALUES (2,'temp'),(1,'duplicate'); DELETE FROM t;",
        )
        .unwrap_err();
    assert_eq!(failure.statement_count, Some(4));
    assert_eq!(failure.completed.len(), 2);
    assert_eq!(failure.completed[0].affected, 1);
    assert_eq!(failure.completed[1].rows, vec![vec![Value::Text("a;b".into())]]);
    assert_eq!(db.query("SELECT v FROM t").unwrap().rows, failure.completed[1].rows);
    db.integrity_check().unwrap();
}

#[test]
fn syntax_error_runs_no_prefix_and_execution_error_keeps_transaction_open() {
    let mut db = Database::open_memory().unwrap();
    let parse = db.execute_batch("BEGIN; SELECT (").unwrap_err();
    assert_eq!(parse.statement_count, None);
    assert!(parse.completed.is_empty());
    assert!(!db.in_transaction());
    let runtime = db.execute_batch("BEGIN; SELECT * FROM missing; COMMIT").unwrap_err();
    assert_eq!(runtime.statement_count, Some(3));
    assert_eq!(runtime.completed.len(), 1);
    assert!(db.in_transaction());
    db.execute("ROLLBACK").unwrap();
}
