//! The pager hands out fixed-size pages and makes transactions durable.
//!
//! Durability works like SQLite's WAL mode:
//!
//! * A transaction's changed pages stay in memory (they are never written to
//!   the main file early), so rolling back is just forgetting them.
//! * Commit appends every changed page to the write-ahead log as a "frame",
//!   marks the last frame as the commit, and fsyncs the log. Once that fsync
//!   returns, the commit survives any crash.
//! * Every frame carries a running CRC over the whole log so far. Recovery
//!   replays frames up to the last commit whose chain checks out, and ignores
//!   everything after it (torn writes, half-written transactions).
//! * When the log gets long, a checkpoint copies the newest version of each
//!   page into the main file, fsyncs it, and only then starts a new log with
//!   a fresh salt, so frames from the old log can never be mistaken for new.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::rc::Rc;

use crate::checksum::crc32;
use crate::vfs::File;

pub const PAGE_SIZE: usize = 4096;
pub type PageBuf = [u8; PAGE_SIZE];
pub type PageRef = Rc<PageBuf>;

const DB_MAGIC: &[u8; 8] = b"BURROW\x00\x01";
const WAL_MAGIC: &[u8; 8] = b"BRWWAL\x00\x01";
const WAL_HEADER: u64 = 24;
const FRAME_HEADER: u64 = 16;
const FRAME_SIZE: u64 = FRAME_HEADER + PAGE_SIZE as u64;

/// Page 0 holds the header; the B-tree layer owns everything else.
pub const HEADER_PAGE: u32 = 0;

#[derive(Debug)]
pub enum DbError {
    Io(io::Error),
    Corrupt(String),
    Sql(String),
}

impl std::fmt::Display for DbError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DbError::Io(e) => write!(f, "i/o error: {e}"),
            DbError::Corrupt(m) => write!(f, "database is corrupt: {m}"),
            DbError::Sql(m) => write!(f, "{m}"),
        }
    }
}

impl From<io::Error> for DbError {
    fn from(e: io::Error) -> Self {
        DbError::Io(e)
    }
}

pub type Result<T> = std::result::Result<T, DbError>;

#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    /// Pages read from the main file or the log (cache misses).
    pub disk_reads: u64,
    pub cache_hits: u64,
    pub frames_written: u64,
    pub syncs: u64,
    pub checkpoints: u64,
}

/// What recovery found when the database was opened.
#[derive(Clone, Debug, Default)]
pub struct RecoveryReport {
    pub frames_replayed: u64,
    pub commits_replayed: u64,
    /// Valid frames that belonged to a transaction that never committed.
    pub frames_discarded: u64,
    /// Bytes at the end of the log that were torn or garbage.
    pub torn_bytes: u64,
}

struct StmtUndo {
    touched: HashSet<u32>,
    undo: Vec<(u32, Option<PageRef>)>,
    page_count: u32,
}

pub struct Pager {
    db: Box<dyn File>,
    wal: Box<dyn File>,

    /// Clean pages, evicted least-recently-used first.
    cache: HashMap<u32, (u64, PageRef)>,
    lru: BTreeMap<u64, u32>,
    clock: u64,
    pub cache_capacity: usize,

    /// Pages changed by the open transaction. Never evicted.
    dirty: HashMap<u32, PageRef>,
    in_txn: bool,
    txn_page_count: u32,
    stmt: Option<StmtUndo>,
    poisoned: Option<String>,

    /// Committed page count.
    page_count: u32,

    /// Page number -> offset of its newest committed frame in the log.
    wal_index: HashMap<u32, u64>,
    wal_end: u64,
    wal_chain: u32,
    wal_salt: u32,
    pub checkpoint_frames: u64,

    pub stats: Stats,
    pub recovery: RecoveryReport,
    /// When set, every page number fetched is appended here (for the demo).
    pub trace: Option<Vec<u32>>,
    /// When set, a query that examines more rows than this stops with an
    /// error. The browser demo uses it so a runaway cross join can't hang the tab.
    pub row_budget: Option<u64>,
}

fn frame_crc(chain: u32, header: &[u8], page: &[u8]) -> u32 {
    crc32(crc32(chain, header), page)
}

impl Pager {
    pub fn open(db: Box<dyn File>, wal: Box<dyn File>) -> Result<Pager> {
        let mut p = Pager {
            db,
            wal,
            cache: HashMap::new(),
            lru: BTreeMap::new(),
            clock: 0,
            cache_capacity: 512,
            dirty: HashMap::new(),
            in_txn: false,
            txn_page_count: 0,
            stmt: None,
            poisoned: None,
            page_count: 0,
            wal_index: HashMap::new(),
            wal_end: 0,
            wal_chain: 0,
            wal_salt: 0,
            checkpoint_frames: 1000,
            stats: Stats::default(),
            recovery: RecoveryReport::default(),
            trace: None,
            row_budget: None,
        };
        p.recover()?;
        let header = p.read_raw(HEADER_PAGE)?;
        if header[..8] == [0u8; 8] && p.db.len()? == 0 && p.wal_index.is_empty() {
            p.page_count = 0; // brand-new database; the caller initialises it
        } else if &header[..8] != DB_MAGIC {
            return Err(DbError::Corrupt("bad header magic".into()));
        } else {
            p.page_count = u32::from_le_bytes(header[12..16].try_into().unwrap());
        }
        Ok(p)
    }

    // -- recovery ----------------------------------------------------------

    fn recover(&mut self) -> Result<()> {
        let len = self.wal.len()?;
        let mut hdr = [0u8; WAL_HEADER as usize];
        self.wal.read_at(0, &mut hdr)?;
        let valid_header = len >= WAL_HEADER
            && &hdr[..8] == WAL_MAGIC
            && crc32(0, &hdr[..20]) == u32::from_le_bytes(hdr[20..24].try_into().unwrap());
        if !valid_header {
            // No usable log (new database, or a crash tore the header while a
            // checkpoint was resetting it, after the main file was synced).
            // Empty the file durably first so no stale frame can survive.
            self.wal.set_len(0)?;
            self.wal.sync()?;
            self.reset_wal(1)?;
            return Ok(());
        }
        self.wal_salt = u32::from_le_bytes(hdr[8..12].try_into().unwrap());
        let mut chain = crc32(0, &hdr);
        let mut off = WAL_HEADER;
        let mut pending: Vec<(u32, u64)> = Vec::new();
        let mut committed_end = WAL_HEADER;
        let mut committed_chain = chain;
        let mut buf = vec![0u8; FRAME_SIZE as usize];
        while off + FRAME_SIZE <= len {
            self.wal.read_at(off, &mut buf)?;
            let pgno = u32::from_le_bytes(buf[0..4].try_into().unwrap());
            let commit = u32::from_le_bytes(buf[4..8].try_into().unwrap());
            let salt = u32::from_le_bytes(buf[8..12].try_into().unwrap());
            let sum = u32::from_le_bytes(buf[12..16].try_into().unwrap());
            let expect = frame_crc(chain, &buf[..12], &buf[FRAME_HEADER as usize..]);
            if salt != self.wal_salt || sum != expect {
                break;
            }
            chain = expect;
            pending.push((pgno, off));
            off += FRAME_SIZE;
            if commit != 0 {
                for (pg, at) in pending.drain(..) {
                    self.wal_index.insert(pg, at);
                    self.recovery.frames_replayed += 1;
                }
                self.recovery.commits_replayed += 1;
                committed_end = off;
                committed_chain = chain;
            }
        }
        self.recovery.frames_discarded = pending.len() as u64;
        self.recovery.torn_bytes = len - off;
        self.wal_end = committed_end;
        self.wal_chain = committed_chain;
        Ok(())
    }

    fn reset_wal(&mut self, salt: u32) -> Result<()> {
        let mut hdr = [0u8; WAL_HEADER as usize];
        hdr[..8].copy_from_slice(WAL_MAGIC);
        hdr[8..12].copy_from_slice(&salt.to_le_bytes());
        hdr[12..16].copy_from_slice(&(PAGE_SIZE as u32).to_le_bytes());
        let c = crc32(0, &hdr[..20]);
        hdr[20..24].copy_from_slice(&c.to_le_bytes());
        self.wal.write_at(0, &hdr)?;
        self.wal.set_len(WAL_HEADER)?;
        self.wal.sync()?;
        self.stats.syncs += 1;
        self.wal_salt = salt;
        self.wal_chain = crc32(0, &hdr);
        self.wal_end = WAL_HEADER;
        self.wal_index.clear();
        Ok(())
    }

    // -- reading -----------------------------------------------------------

    fn read_raw(&mut self, pgno: u32) -> Result<PageRef> {
        let mut page = Rc::new([0u8; PAGE_SIZE]);
        let buf = Rc::get_mut(&mut page).unwrap();
        if let Some(&off) = self.wal_index.get(&pgno) {
            self.wal.read_at(off + FRAME_HEADER, buf)?;
        } else {
            self.db.read_at(pgno as u64 * PAGE_SIZE as u64, buf)?;
        }
        Ok(page)
    }

    /// After an I/O error part-way through a commit or checkpoint, the
    /// in-memory view may no longer match the files. Refuse to go on; the
    /// next open rebuilds everything from disk through recovery.
    fn poison(&mut self, e: &DbError) {
        if self.poisoned.is_none() {
            self.poisoned = Some(format!("the database hit an I/O error and must be reopened ({e})"));
        }
    }

    fn check_poison(&self) -> Result<()> {
        match &self.poisoned {
            Some(m) => Err(DbError::Io(io::Error::other(m.clone()))),
            None => Ok(()),
        }
    }

    pub fn get(&mut self, pgno: u32) -> Result<PageRef> {
        self.check_poison()?;
        if let Some(t) = self.trace.as_mut() {
            t.push(pgno);
        }
        if let Some(p) = self.dirty.get(&pgno) {
            self.stats.cache_hits += 1;
            return Ok(p.clone());
        }
        if pgno >= self.current_page_count() {
            return Err(DbError::Corrupt(format!("page {pgno} is past the end of the database")));
        }
        self.clock += 1;
        if let Some((stamp, page)) = self.cache.get_mut(&pgno) {
            self.lru.remove(stamp);
            *stamp = self.clock;
            self.lru.insert(self.clock, pgno);
            self.stats.cache_hits += 1;
            return Ok(page.clone());
        }
        self.stats.disk_reads += 1;
        let page = self.read_raw(pgno)?;
        self.cache_insert(pgno, page.clone());
        Ok(page)
    }

    fn cache_insert(&mut self, pgno: u32, page: PageRef) {
        self.clock += 1;
        if let Some((old, _)) = self.cache.insert(pgno, (self.clock, page)) {
            self.lru.remove(&old);
        }
        self.lru.insert(self.clock, pgno);
        while self.cache.len() > self.cache_capacity {
            let (&stamp, &victim) = self.lru.iter().next().unwrap();
            self.lru.remove(&stamp);
            self.cache.remove(&victim);
        }
    }

    // -- writing -----------------------------------------------------------

    pub fn begin(&mut self) {
        assert!(!self.in_txn, "transaction already open");
        self.in_txn = true;
        self.txn_page_count = self.page_count;
    }

    pub fn in_txn(&self) -> bool {
        self.in_txn
    }

    fn current_page_count(&self) -> u32 {
        if self.in_txn {
            self.txn_page_count
        } else {
            self.page_count
        }
    }

    pub fn page_count(&self) -> u32 {
        self.current_page_count()
    }

    /// Replace a page's contents inside the open transaction.
    pub fn put(&mut self, pgno: u32, page: PageBuf) {
        assert!(self.in_txn, "write outside a transaction");
        assert!(pgno < self.txn_page_count);
        self.note(pgno);
        self.dirty.insert(pgno, Rc::new(page));
    }

    /// Allocate a new zeroed page at the end of the file.
    pub fn allocate(&mut self) -> u32 {
        assert!(self.in_txn);
        let pgno = self.txn_page_count;
        self.txn_page_count += 1;
        self.note(pgno);
        self.dirty.insert(pgno, Rc::new([0u8; PAGE_SIZE]));
        pgno
    }

    /// Start recording an undo log, so one failed statement can be undone
    /// without losing the rest of the transaction. Only pages the statement
    /// touches are recorded, so this costs nothing for big transactions.
    pub fn savepoint(&mut self) {
        self.stmt = Some(StmtUndo {
            touched: HashSet::new(),
            undo: Vec::new(),
            page_count: self.txn_page_count,
        });
    }

    /// Keep the statement's changes.
    pub fn release(&mut self) {
        self.stmt = None;
    }

    /// Undo everything since `savepoint`.
    pub fn restore(&mut self) {
        if let Some(s) = self.stmt.take() {
            for (pgno, prev) in s.undo.into_iter().rev() {
                match prev {
                    Some(page) => self.dirty.insert(pgno, page),
                    None => self.dirty.remove(&pgno),
                };
            }
            self.txn_page_count = s.page_count;
        }
    }

    fn note(&mut self, pgno: u32) {
        if let Some(s) = self.stmt.as_mut() {
            if s.touched.insert(pgno) {
                s.undo.push((pgno, self.dirty.get(&pgno).cloned()));
            }
        }
    }

    pub fn rollback(&mut self) {
        self.stmt = None;
        self.dirty.clear();
        self.in_txn = false;
    }

    pub fn commit(&mut self) -> Result<()> {
        assert!(self.in_txn);
        if let Err(e) = self.check_poison() {
            self.rollback();
            return Err(e);
        }
        if self.dirty.is_empty() && self.txn_page_count == self.page_count {
            self.in_txn = false;
            return Ok(());
        }
        // Keep the header's page count in step.
        let mut header = *self.get(HEADER_PAGE)?;
        if header[..8] != *DB_MAGIC || u32::from_le_bytes(header[12..16].try_into().unwrap()) != self.txn_page_count {
            header[..8].copy_from_slice(DB_MAGIC);
            header[8..12].copy_from_slice(&(PAGE_SIZE as u32).to_le_bytes());
            header[12..16].copy_from_slice(&self.txn_page_count.to_le_bytes());
            self.dirty.insert(HEADER_PAGE, Rc::new(header));
        }

        let mut pages: Vec<u32> = self.dirty.keys().copied().collect();
        pages.sort_unstable();
        let mut off = self.wal_end;
        let mut chain = self.wal_chain;
        let mut out = Vec::with_capacity(pages.len() * FRAME_SIZE as usize);
        for (i, &pgno) in pages.iter().enumerate() {
            let commit = if i + 1 == pages.len() { self.txn_page_count } else { 0 };
            let mut fh = [0u8; FRAME_HEADER as usize];
            fh[0..4].copy_from_slice(&pgno.to_le_bytes());
            fh[4..8].copy_from_slice(&commit.to_le_bytes());
            fh[8..12].copy_from_slice(&self.wal_salt.to_le_bytes());
            let page = &self.dirty[&pgno];
            chain = frame_crc(chain, &fh[..12], &page[..]);
            fh[12..16].copy_from_slice(&chain.to_le_bytes());
            out.extend_from_slice(&fh);
            out.extend_from_slice(&page[..]);
        }
        let result = self.wal.write_at(off, &out).and_then(|_| self.wal.sync());
        if let Err(e) = result {
            // Some of the frames may be in the file (or the OS cache) even
            // though the write or fsync failed. Cut the log back durably so a
            // transaction we report as failed can't come back after a restart.
            self.rollback();
            let e = DbError::from(e);
            let undone = self.wal.set_len(self.wal_end).and_then(|_| self.wal.sync());
            if undone.is_err() {
                self.poison(&e);
            }
            return Err(e);
        }
        self.stats.syncs += 1;
        self.stats.frames_written += pages.len() as u64;
        for pgno in pages {
            self.wal_index.insert(pgno, off);
            off += FRAME_SIZE;
            let page = self.dirty.remove(&pgno).unwrap();
            self.cache_insert(pgno, page);
        }
        self.wal_end = off;
        self.wal_chain = chain;
        self.page_count = self.txn_page_count;
        self.in_txn = false;

        // The commit is durable now, whatever happens next. A failed
        // checkpoint poisons the handle but doesn't turn this into an error.
        if (self.wal_end - WAL_HEADER) / FRAME_SIZE >= self.checkpoint_frames {
            let _ = self.checkpoint();
        }
        Ok(())
    }

    /// Copy the log into the main file and start a new log.
    pub fn checkpoint(&mut self) -> Result<()> {
        assert!(!self.in_txn);
        self.check_poison()?;
        let r = self.checkpoint_inner();
        if let Err(e) = &r {
            self.poison(e);
        }
        r
    }

    fn checkpoint_inner(&mut self) -> Result<()> {
        let mut entries: Vec<(u32, u64)> = self.wal_index.iter().map(|(&p, &o)| (p, o)).collect();
        entries.sort_unstable();
        let mut buf = [0u8; PAGE_SIZE];
        for (pgno, off) in entries {
            self.wal.read_at(off + FRAME_HEADER, &mut buf)?;
            self.db.write_at(pgno as u64 * PAGE_SIZE as u64, &buf)?;
        }
        self.db.set_len(self.page_count as u64 * PAGE_SIZE as u64)?;
        self.db.sync()?;
        self.stats.syncs += 1;
        // Only now is it safe to forget the log.
        let salt = self.wal_salt.wrapping_mul(0x9E37_79B1).wrapping_add(0x7F4A_7C15) | 1;
        self.reset_wal(salt)?;
        self.stats.checkpoints += 1;
        Ok(())
    }

    /// Pages changed by the open transaction.
    pub fn dirty_count(&self) -> usize {
        self.dirty.len()
    }

    pub fn wal_frames(&self) -> u64 {
        (self.wal_end - WAL_HEADER) / FRAME_SIZE
    }
}
