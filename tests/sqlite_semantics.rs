//! Cases where Burrow once disagreed with SQLite. Expected values are what
//! SQLite 3.53 returns for the same statements.

use burrow::{Database, Value};

fn rows(db: &mut Database, sql: &str) -> Vec<Vec<Value>> {
    db.query(sql).unwrap_or_else(|e| panic!("{sql}: {e}")).rows
}

fn ints(v: &[i64]) -> Vec<Vec<Value>> {
    v.iter().map(|&n| vec![Value::Int(n)]).collect()
}

fn affinity_db() -> Database {
    let mut db = Database::open_memory().unwrap();
    db.execute("CREATE TABLE t(id INTEGER PRIMARY KEY, a INTEGER, b TEXT)")
        .unwrap();
    db.execute("INSERT INTO t VALUES (1,1,'1'),(2,2,'x'),(3,NULL,'3')")
        .unwrap();
    db
}

#[test]
fn in_list_uses_the_left_side_affinity() {
    let mut db = affinity_db();
    assert_eq!(rows(&mut db, "SELECT id FROM t WHERE a IN (b)"), ints(&[1]));
    assert_eq!(rows(&mut db, "SELECT id FROM t WHERE b IN (a)"), ints(&[1]));
    assert_eq!(rows(&mut db, "SELECT id FROM t WHERE a IN (b, 5)"), ints(&[1]));
    assert_eq!(
        rows(&mut db, "SELECT id FROM t WHERE a NOT IN (b, 5) ORDER BY id"),
        ints(&[2])
    );
    // Unlike =, only the left side counts: a bare literal has no affinity.
    assert_eq!(rows(&mut db, "SELECT id FROM t WHERE '1' IN (a)"), ints(&[]));
    assert_eq!(rows(&mut db, "SELECT id FROM t WHERE '1' = a"), ints(&[1]));
}

#[test]
fn in_list_after_grouping_keeps_affinity() {
    let mut db = affinity_db();
    assert_eq!(
        rows(&mut db, "SELECT a, count(*) FROM t GROUP BY a HAVING a IN ('1')"),
        vec![vec![Value::Int(1), Value::Int(1)]]
    );
    assert_eq!(
        rows(&mut db, "SELECT a IN ('1','2') FROM t GROUP BY a ORDER BY a"),
        vec![vec![Value::Null], vec![Value::Int(1)], vec![Value::Int(1)]]
    );
}

#[test]
fn order_by_prefers_output_alias() {
    let mut db = affinity_db();
    let got = rows(&mut db, "SELECT a AS b, b AS a FROM t ORDER BY a");
    let firsts: Vec<Value> = got.into_iter().map(|r| r[0].clone()).collect();
    assert_eq!(firsts, vec![Value::Int(1), Value::Null, Value::Int(2)]);
}

#[test]
fn group_by_ordinals_and_aliases() {
    let mut db = affinity_db();
    assert_eq!(
        rows(&mut db, "SELECT b, count(*) FROM t GROUP BY 1 ORDER BY 1"),
        vec![
            vec![Value::Text("1".into()), Value::Int(1)],
            vec![Value::Text("3".into()), Value::Int(1)],
            vec![Value::Text("x".into()), Value::Int(1)]
        ]
    );
    assert_eq!(
        rows(
            &mut db,
            "SELECT a + 1 AS k, count(*) FROM t WHERE a IS NOT NULL GROUP BY k ORDER BY 1"
        ),
        vec![vec![Value::Int(2), Value::Int(1)], vec![Value::Int(3), Value::Int(1)]]
    );
}

#[test]
fn relational_operators_bind_tighter_than_equality() {
    let mut db = Database::open_memory().unwrap();
    assert_eq!(rows(&mut db, "SELECT 2 = 1 < 3"), ints(&[0]));
    assert_eq!(rows(&mut db, "SELECT 1 < 2 = 2 > 1"), ints(&[1]));
    assert_eq!(rows(&mut db, "SELECT 1 = 1 = 1"), ints(&[1]));
}

#[test]
fn outer_joins_are_rejected_not_silently_inner() {
    let mut db = Database::open_memory().unwrap();
    db.execute("CREATE TABLE a(aid INTEGER PRIMARY KEY, v TEXT)").unwrap();
    db.execute("CREATE TABLE b(bid INTEGER PRIMARY KEY, a_id INTEGER)")
        .unwrap();
    for sql in [
        "SELECT v FROM a LEFT JOIN b ON a_id = aid",
        "SELECT v FROM a LEFT OUTER JOIN b ON a_id = aid",
        "SELECT count(*) FROM a NATURAL JOIN b",
        "SELECT v FROM a RIGHT JOIN b ON a_id = aid",
    ] {
        let err = db.query(sql).expect_err(sql).to_string();
        assert!(err.contains("only inner joins"), "{sql}: {err}");
    }
}

#[test]
fn huge_limit_and_offset() {
    let mut db = affinity_db();
    assert_eq!(rows(&mut db, "SELECT id FROM t ORDER BY id LIMIT 4294967296").len(), 3);
    assert_eq!(
        rows(&mut db, "SELECT id FROM t ORDER BY id LIMIT 1 OFFSET 4294967296").len(),
        0
    );
}

#[test]
fn deep_expressions_are_errors_not_crashes() {
    let mut db = Database::open_memory().unwrap();
    let parens = format!("SELECT {}1{}", "(".repeat(5000), ")".repeat(5000));
    assert!(db.query(&parens).unwrap_err().to_string().contains("too deeply"));
    let chain = format!("SELECT 1{}", "+1".repeat(5000));
    assert!(db.query(&chain).unwrap_err().to_string().contains("too large"));
    let nots = format!("SELECT {}1", "NOT ".repeat(5000));
    assert!(db.query(&nots).is_err());
    // Reasonable sizes still work.
    assert_eq!(
        rows(&mut db, &format!("SELECT {}1{}", "(".repeat(50), ")".repeat(50))),
        ints(&[1])
    );
    assert_eq!(rows(&mut db, &format!("SELECT 0{}", "+1".repeat(500))), ints(&[500]));
}

#[test]
fn row_budget_stops_runaway_joins() {
    let mut db = Database::open_memory().unwrap();
    db.execute("CREATE TABLE a(id INTEGER PRIMARY KEY)").unwrap();
    let vals: Vec<String> = (1..=2000).map(|i| format!("({i})")).collect();
    db.execute(&format!("INSERT INTO a VALUES {}", vals.join(","))).unwrap();
    db.pager.row_budget = Some(100_000);
    let err = db.query("SELECT count(*) FROM a x, a y").unwrap_err().to_string();
    assert!(err.contains("query stopped"), "{err}");
    assert_eq!(rows(&mut db, "SELECT count(*) FROM a"), ints(&[2000]));
}
