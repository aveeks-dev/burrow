//! The file layer. The database only ever talks to `File`, so the same engine
//! runs on a real disk, in memory (the browser demo), or on `SimDisk`, a fake
//! disk that can lose power at any moment.

use std::cell::RefCell;
use std::io;
use std::rc::Rc;

use crate::rng::Rng;

#[allow(clippy::len_without_is_empty)]
pub trait File {
    /// Read into `buf` at `off`. Bytes past the end of the file read as zero.
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> io::Result<()>;
    fn write_at(&mut self, off: u64, data: &[u8]) -> io::Result<()>;
    /// Make every earlier write durable.
    fn sync(&mut self) -> io::Result<()>;
    fn len(&mut self) -> io::Result<u64>;
    fn set_len(&mut self, len: u64) -> io::Result<()>;
}

fn read_from_vec(bytes: &[u8], off: u64, buf: &mut [u8]) {
    buf.fill(0);
    let off = off as usize;
    if off < bytes.len() {
        let n = buf.len().min(bytes.len() - off);
        buf[..n].copy_from_slice(&bytes[off..off + n]);
    }
}

fn write_to_vec(bytes: &mut Vec<u8>, off: u64, data: &[u8]) {
    let end = off as usize + data.len();
    if bytes.len() < end {
        bytes.resize(end, 0);
    }
    bytes[off as usize..end].copy_from_slice(data);
}

// ---------------------------------------------------------------------------
// In-memory file
// ---------------------------------------------------------------------------

#[derive(Default, Clone)]
pub struct MemFile {
    pub bytes: Rc<RefCell<Vec<u8>>>,
}

impl MemFile {
    pub fn new() -> Self {
        Self::default()
    }
}

impl File for MemFile {
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> io::Result<()> {
        read_from_vec(&self.bytes.borrow(), off, buf);
        Ok(())
    }
    fn write_at(&mut self, off: u64, data: &[u8]) -> io::Result<()> {
        write_to_vec(&mut self.bytes.borrow_mut(), off, data);
        Ok(())
    }
    fn sync(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn len(&mut self) -> io::Result<u64> {
        Ok(self.bytes.borrow().len() as u64)
    }
    fn set_len(&mut self, len: u64) -> io::Result<()> {
        self.bytes.borrow_mut().resize(len as usize, 0);
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Real file
// ---------------------------------------------------------------------------

#[cfg(not(target_arch = "wasm32"))]
pub struct DiskFile(std::fs::File);

#[cfg(not(target_arch = "wasm32"))]
impl DiskFile {
    pub fn open(path: &std::path::Path) -> io::Result<Self> {
        let f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        Ok(DiskFile(f))
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl File for DiskFile {
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> io::Result<()> {
        use std::io::{Read, Seek, SeekFrom};
        buf.fill(0);
        self.0.seek(SeekFrom::Start(off))?;
        let mut done = 0;
        while done < buf.len() {
            let n = self.0.read(&mut buf[done..])?;
            if n == 0 {
                break;
            }
            done += n;
        }
        Ok(())
    }
    fn write_at(&mut self, off: u64, data: &[u8]) -> io::Result<()> {
        use std::io::{Seek, SeekFrom, Write};
        self.0.seek(SeekFrom::Start(off))?;
        self.0.write_all(data)
    }
    fn sync(&mut self) -> io::Result<()> {
        self.0.sync_data()
    }
    fn len(&mut self) -> io::Result<u64> {
        Ok(self.0.metadata()?.len())
    }
    fn set_len(&mut self, len: u64) -> io::Result<()> {
        self.0.set_len(len)
    }
}

// ---------------------------------------------------------------------------
// Simulated disk with power loss
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum Op {
    Write(u64, Vec<u8>),
    SetLen(u64),
}

/// A disk that remembers which writes have been synced. `crash` throws away
/// a random subset of the unsynced writes and tears some of the rest, which
/// is what a real disk is allowed to do when the power goes out.
#[derive(Default)]
pub struct SimDisk {
    durable: Vec<u8>,
    current: Vec<u8>,
    pending: Vec<Op>,
}

#[derive(Default)]
pub struct SimState {
    /// Operations left before the simulated power cut. `None` = no cut planned.
    pub ops_left: Option<u64>,
    pub dead: bool,
}

/// One simulated file plus a shared "power" switch, so a crash can be
/// scheduled across both the main file and the log.
#[derive(Clone)]
pub struct SimFile {
    pub disk: Rc<RefCell<SimDisk>>,
    pub power: Rc<RefCell<SimState>>,
}

impl SimFile {
    pub fn new(power: Rc<RefCell<SimState>>) -> Self {
        SimFile {
            disk: Rc::new(RefCell::new(SimDisk::default())),
            power,
        }
    }

    fn tick(&self) -> io::Result<()> {
        let mut p = self.power.borrow_mut();
        if p.dead {
            return Err(io::Error::other("power lost"));
        }
        if let Some(n) = p.ops_left.as_mut() {
            if *n == 0 {
                p.dead = true;
                return Err(io::Error::other("power lost"));
            }
            *n -= 1;
        }
        Ok(())
    }
}

impl SimDisk {
    /// Simulate the power going out: keep, drop or tear each unsynced write.
    pub fn crash(&mut self, rng: &mut Rng) {
        let mut bytes = self.durable.clone();
        for op in self.pending.drain(..) {
            match op {
                Op::Write(off, data) => match rng.below(3) {
                    0 => {} // lost
                    1 => write_to_vec(&mut bytes, off, &data),
                    _ => {
                        // Torn: only some 512-byte sectors made it. Usually a
                        // prefix, but disks may also persist sectors out of order.
                        let sectors = data.len().div_ceil(512);
                        if rng.below(2) == 0 {
                            let keep = (rng.below(sectors as u64 + 1) as usize * 512).min(data.len());
                            write_to_vec(&mut bytes, off, &data[..keep]);
                        } else {
                            for s in 0..sectors {
                                if rng.below(2) == 0 {
                                    let (a, b) = (s * 512, ((s + 1) * 512).min(data.len()));
                                    write_to_vec(&mut bytes, off + a as u64, &data[a..b]);
                                }
                            }
                        }
                    }
                },
                Op::SetLen(len) => {
                    if rng.below(2) == 0 {
                        bytes.resize(len as usize, 0);
                    }
                }
            }
        }
        self.durable = bytes.clone();
        self.current = bytes;
    }

    /// Number of writes not yet made durable.
    pub fn unsynced(&self) -> usize {
        self.pending.len()
    }
}

impl File for SimFile {
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> io::Result<()> {
        // Reads do not count toward the power cut (they cannot lose data),
        // so the cut lands on a write or fsync.
        if self.power.borrow().dead {
            return Err(io::Error::other("power lost"));
        }
        read_from_vec(&self.disk.borrow().current, off, buf);
        Ok(())
    }
    fn write_at(&mut self, off: u64, data: &[u8]) -> io::Result<()> {
        self.tick()?;
        let mut d = self.disk.borrow_mut();
        write_to_vec(&mut d.current, off, data);
        d.pending.push(Op::Write(off, data.to_vec()));
        Ok(())
    }
    fn sync(&mut self) -> io::Result<()> {
        self.tick()?;
        let mut d = self.disk.borrow_mut();
        let d = &mut *d;
        for op in d.pending.drain(..) {
            match op {
                Op::Write(off, data) => write_to_vec(&mut d.durable, off, &data),
                Op::SetLen(len) => d.durable.resize(len as usize, 0),
            }
        }
        Ok(())
    }
    fn len(&mut self) -> io::Result<u64> {
        Ok(self.disk.borrow().current.len() as u64)
    }
    fn set_len(&mut self, len: u64) -> io::Result<()> {
        self.tick()?;
        let mut d = self.disk.borrow_mut();
        d.current.resize(len as usize, 0);
        d.pending.push(Op::SetLen(len));
        Ok(())
    }
}
