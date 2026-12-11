//! Command-line shell: `burrow [file.db]`. Without a file the database lives
//! in memory. Statements end with ';'. `.tables`, `.stats` and `.quit` work too.

use std::io::{self, BufRead, Write};

use burrow::{Database, Output, Value};

fn print(out: &Output) {
    if !out.columns.is_empty() {
        let cells: Vec<Vec<String>> = out
            .rows
            .iter()
            .map(|r| {
                r.iter()
                    .map(|v| {
                        if let Value::Null = v {
                            "NULL".into()
                        } else {
                            v.to_string()
                        }
                    })
                    .collect()
            })
            .collect();
        let mut widths: Vec<usize> = out.columns.iter().map(|c| c.chars().count()).collect();
        for r in &cells {
            for (w, c) in widths.iter_mut().zip(r) {
                *w = (*w).max(c.chars().count());
            }
        }
        let line = |vals: &[String]| {
            vals.iter()
                .zip(&widths)
                .map(|(v, w)| format!("{v:<w$}"))
                .collect::<Vec<_>>()
                .join(" | ")
        };
        println!("{}", line(&out.columns));
        println!(
            "{}",
            widths.iter().map(|w| "-".repeat(*w)).collect::<Vec<_>>().join("-+-")
        );
        for r in &cells {
            println!("{}", line(r));
        }
        println!("({} row{})", out.rows.len(), if out.rows.len() == 1 { "" } else { "s" });
    } else if !out.message.is_empty() {
        println!("{}", out.message);
    }
}

fn main() {
    let path = std::env::args().nth(1);
    let mut db = match &path {
        Some(p) => Database::open(std::path::Path::new(p)),
        None => Database::open_memory(),
    }
    .unwrap_or_else(|e| {
        eprintln!("error: {e}");
        std::process::exit(1);
    });
    let r = &db.pager.recovery;
    if r.commits_replayed > 0 || r.torn_bytes > 0 || r.frames_discarded > 0 {
        eprintln!(
            "recovered {} commits ({} pages) from the log; ignored {} uncommitted pages and {} torn bytes",
            r.commits_replayed, r.frames_replayed, r.frames_discarded, r.torn_bytes
        );
    }
    let interactive = std::io::IsTerminal::is_terminal(&io::stdin());
    let mut buf = String::new();
    let stdin = io::stdin();
    loop {
        if interactive {
            print!("{}", if buf.is_empty() { "burrow> " } else { "   ...> " });
            io::stdout().flush().ok();
        }
        let mut line = String::new();
        if stdin.lock().read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        let trimmed = line.trim();
        if buf.is_empty() && trimmed.starts_with('.') {
            match trimmed {
                ".quit" | ".exit" => break,
                ".tables" => db.tables().iter().for_each(|t| println!("{}", t.name)),
                ".stats" => {
                    let s = db.stats();
                    println!(
                        "pages: {}  disk reads: {}  cache hits: {}  log frames: {}  fsyncs: {}  checkpoints: {}",
                        db.pager.page_count(),
                        s.disk_reads,
                        s.cache_hits,
                        s.frames_written,
                        s.syncs,
                        s.checkpoints
                    );
                }
                _ => println!("unknown command: {trimmed}"),
            }
            continue;
        }
        buf.push_str(&line);
        if !trimmed.ends_with(';') {
            continue;
        }
        match db.execute(&buf) {
            Ok(outs) => outs.iter().for_each(print),
            Err(e) => println!("error: {e}"),
        }
        buf.clear();
    }
    if !buf.trim().is_empty() {
        match db.execute(&buf) {
            Ok(outs) => outs.iter().for_each(print),
            Err(e) => println!("error: {e}"),
        }
    }
}
