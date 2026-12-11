//! B+tree over 4 KB slotted pages.
//!
//! Page layout:
//!
//! ```text
//! 0      kind (1 = leaf, 2 = interior)
//! 2..4   number of cells
//! 4..8   leaf: next leaf (0 = none)   interior: rightmost child
//! 8..    cell offsets (u16 each), sorted by key
//! ...    free space
//! ...    cells, packed against the end of the page
//!
//! leaf cell:      key_len u16, val_len u16, key, value
//! interior cell:  child u32, key_len u16, key      (child holds keys < key)
//! ```
//!
//! Keys are compared as raw bytes; `value::encode_key` makes that match SQL
//! ordering. The root page number of a tree never changes: when the root
//! splits, its contents move to a new page and the root becomes the parent.

use std::cmp::Ordering;

use crate::pager::{DbError, PageBuf, PageRef, Pager, Result, PAGE_SIZE};

const LEAF: u8 = 1;
const INTERIOR: u8 = 2;
const HEADER: usize = 8;

/// Largest key + value a single leaf cell may hold. Four cells must fit in a
/// page, so splits always make progress.
pub const MAX_PAYLOAD: usize = (PAGE_SIZE - HEADER) / 4 - 10;

fn u16_at(p: &[u8], at: usize) -> usize {
    u16::from_le_bytes([p[at], p[at + 1]]) as usize
}

fn u32_at(p: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(p[at..at + 4].try_into().unwrap())
}

/// Read-only view of a page, used for searching without decoding everything.
struct View<'a>(&'a [u8]);

impl<'a> View<'a> {
    fn kind(&self) -> u8 {
        self.0[0]
    }
    fn len(&self) -> usize {
        u16_at(self.0, 2)
    }
    fn right(&self) -> u32 {
        u32_at(self.0, 4)
    }
    fn cell(&self, i: usize) -> usize {
        u16_at(self.0, HEADER + 2 * i)
    }
    fn key(&self, i: usize) -> &'a [u8] {
        let c = self.cell(i);
        if self.kind() == LEAF {
            let kl = u16_at(self.0, c);
            &self.0[c + 4..c + 4 + kl]
        } else {
            let kl = u16_at(self.0, c + 4);
            &self.0[c + 6..c + 6 + kl]
        }
    }
    fn value(&self, i: usize) -> &'a [u8] {
        let c = self.cell(i);
        let kl = u16_at(self.0, c);
        let vl = u16_at(self.0, c + 2);
        &self.0[c + 4 + kl..c + 4 + kl + vl]
    }
    fn child(&self, i: usize) -> u32 {
        u32_at(self.0, self.cell(i))
    }
    /// Index of the first key >= `key`.
    fn lower_bound(&self, key: &[u8]) -> usize {
        let (mut lo, mut hi) = (0, self.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            if self.key(mid) < key {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }
    /// Child that may contain `key`.
    fn route(&self, key: &[u8]) -> u32 {
        let (mut lo, mut hi) = (0, self.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            if self.key(mid) <= key {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo == self.len() {
            self.right()
        } else {
            self.child(lo)
        }
    }
}

/// A decoded page, used when a page is about to change.
#[derive(Clone, Debug)]
struct Node {
    leaf: bool,
    /// leaf: (key, value). interior: (key, child as 4 LE bytes).
    cells: Vec<(Vec<u8>, Vec<u8>)>,
    right: u32,
}

impl Node {
    fn decode(page: &[u8]) -> Result<Node> {
        let v = View(page);
        let leaf = match v.kind() {
            LEAF => true,
            INTERIOR => false,
            k => return Err(DbError::Corrupt(format!("unknown page kind {k}"))),
        };
        let cells = (0..v.len())
            .map(|i| {
                let val = if leaf {
                    v.value(i).to_vec()
                } else {
                    v.child(i).to_le_bytes().to_vec()
                };
                (v.key(i).to_vec(), val)
            })
            .collect();
        Ok(Node {
            leaf,
            cells,
            right: v.right(),
        })
    }

    fn cell_size(&self, k: &[u8], v: &[u8]) -> usize {
        if self.leaf {
            4 + k.len() + v.len() + 2
        } else {
            6 + k.len() + 2
        }
    }

    fn size(&self) -> usize {
        HEADER + self.cells.iter().map(|(k, v)| self.cell_size(k, v)).sum::<usize>()
    }

    fn encode(&self) -> PageBuf {
        let mut p = [0u8; PAGE_SIZE];
        p[0] = if self.leaf { LEAF } else { INTERIOR };
        p[2..4].copy_from_slice(&(self.cells.len() as u16).to_le_bytes());
        p[4..8].copy_from_slice(&self.right.to_le_bytes());
        let mut end = PAGE_SIZE;
        for (i, (k, v)) in self.cells.iter().enumerate() {
            let body = self.cell_size(k, v) - 2;
            end -= body;
            if self.leaf {
                p[end..end + 2].copy_from_slice(&(k.len() as u16).to_le_bytes());
                p[end + 2..end + 4].copy_from_slice(&(v.len() as u16).to_le_bytes());
                p[end + 4..end + 4 + k.len()].copy_from_slice(k);
                p[end + 4 + k.len()..end + body].copy_from_slice(v);
            } else {
                p[end..end + 4].copy_from_slice(v);
                p[end + 4..end + 6].copy_from_slice(&(k.len() as u16).to_le_bytes());
                p[end + 6..end + body].copy_from_slice(k);
            }
            p[HEADER + 2 * i..HEADER + 2 * i + 2].copy_from_slice(&(end as u16).to_le_bytes());
        }
        debug_assert!(HEADER + 2 * self.cells.len() <= end);
        p
    }

    /// Split point that leaves each half with roughly the same number of bytes.
    fn split_point(&self) -> usize {
        let total = self.size() - HEADER;
        let mut acc = 0;
        for (i, (k, v)) in self.cells.iter().enumerate() {
            acc += self.cell_size(k, v);
            if acc * 2 >= total {
                return (i + 1).clamp(1, self.cells.len() - 1);
            }
        }
        self.cells.len() / 2
    }
}

fn child_of(v: &[u8]) -> u32 {
    u32::from_le_bytes(v.try_into().unwrap())
}

/// Create an empty tree and return its root page.
pub fn create(pager: &mut Pager) -> u32 {
    let root = pager.allocate();
    let node = Node {
        leaf: true,
        cells: Vec::new(),
        right: 0,
    };
    pager.put(root, node.encode());
    root
}

/// Look up one key.
pub fn get(pager: &mut Pager, root: u32, key: &[u8]) -> Result<Option<Vec<u8>>> {
    let mut pgno = root;
    loop {
        let page = pager.get(pgno)?;
        let v = View(&page[..]);
        match v.kind() {
            INTERIOR => pgno = v.route(key),
            LEAF => {
                let i = v.lower_bound(key);
                return Ok((i < v.len() && v.key(i) == key).then(|| v.value(i).to_vec()));
            }
            k => return Err(DbError::Corrupt(format!("unknown page kind {k} on page {pgno}"))),
        }
    }
}

/// Insert or replace. Returns true if the key already existed.
pub fn put(pager: &mut Pager, root: u32, key: &[u8], val: &[u8]) -> Result<bool> {
    if key.len() + val.len() > MAX_PAYLOAD {
        return Err(DbError::Sql(format!(
            "row too large: {} bytes (the limit is {MAX_PAYLOAD})",
            key.len() + val.len()
        )));
    }
    let (existed, split) = insert_into(pager, root, key, val)?;
    if let Some((sep, right)) = split {
        // Keep the root page number: move the left half to a fresh page.
        let left = pager.allocate();
        let left_page = *pager.get(root)?;
        pager.put(left, left_page);
        let new_root = Node {
            leaf: false,
            cells: vec![(sep, left.to_le_bytes().to_vec())],
            right,
        };
        pager.put(root, new_root.encode());
    }
    Ok(existed)
}

type Split = Option<(Vec<u8>, u32)>;

fn insert_into(pager: &mut Pager, pgno: u32, key: &[u8], val: &[u8]) -> Result<(bool, Split)> {
    let page = pager.get(pgno)?;
    // Fast path: a new key that fits in the leaf's free space is written in
    // place, without decoding the page.
    {
        let v = View(&page[..]);
        if v.kind() == LEAF {
            let n = v.len();
            let i = v.lower_bound(key);
            if !(i < n && v.key(i) == key) {
                let body = 4 + key.len() + val.len();
                let content_start = (0..n).map(|j| v.cell(j)).min().unwrap_or(PAGE_SIZE);
                if HEADER + 2 * (n + 1) + body <= content_start {
                    let mut p = *page;
                    let at = content_start - body;
                    p[at..at + 2].copy_from_slice(&(key.len() as u16).to_le_bytes());
                    p[at + 2..at + 4].copy_from_slice(&(val.len() as u16).to_le_bytes());
                    p[at + 4..at + 4 + key.len()].copy_from_slice(key);
                    p[at + 4 + key.len()..at + body].copy_from_slice(val);
                    p.copy_within(HEADER + 2 * i..HEADER + 2 * n, HEADER + 2 * i + 2);
                    p[HEADER + 2 * i..HEADER + 2 * i + 2].copy_from_slice(&(at as u16).to_le_bytes());
                    p[2..4].copy_from_slice(&((n + 1) as u16).to_le_bytes());
                    pager.put(pgno, p);
                    return Ok((false, None));
                }
            }
        }
    }
    let mut node = Node::decode(&page[..])?;
    drop(page);
    let existed;
    if node.leaf {
        match node.cells.binary_search_by(|(k, _)| k.as_slice().cmp(key)) {
            Ok(i) => {
                node.cells[i].1 = val.to_vec();
                existed = true;
            }
            Err(i) => {
                node.cells.insert(i, (key.to_vec(), val.to_vec()));
                existed = false;
            }
        }
    } else {
        let i = node.cells.partition_point(|(k, _)| k.as_slice() <= key);
        let child = if i == node.cells.len() {
            node.right
        } else {
            child_of(&node.cells[i].1)
        };
        let (e, split) = insert_into(pager, child, key, val)?;
        existed = e;
        let Some((sep, new_right)) = split else {
            return Ok((existed, None));
        };
        // `child` kept the lower half; `new_right` holds keys >= sep.
        if i == node.cells.len() {
            node.cells.push((sep, child.to_le_bytes().to_vec()));
            node.right = new_right;
        } else {
            node.cells.insert(i, (sep, child.to_le_bytes().to_vec()));
            node.cells[i + 1].1 = new_right.to_le_bytes().to_vec();
        }
    }

    if node.size() <= PAGE_SIZE {
        pager.put(pgno, node.encode());
        return Ok((existed, None));
    }

    // Split.
    let m = node.split_point();
    let right_pg = pager.allocate();
    let (sep, right) = if node.leaf {
        let right_cells = node.cells.split_off(m);
        let sep = right_cells[0].0.clone();
        let right = Node {
            leaf: true,
            cells: right_cells,
            right: node.right,
        };
        node.right = right_pg;
        (sep, right)
    } else {
        let mut right_cells = node.cells.split_off(m);
        let (sep, mid_child) = right_cells.remove(0);
        let right = Node {
            leaf: false,
            cells: right_cells,
            right: node.right,
        };
        node.right = child_of(&mid_child);
        (sep, right)
    };
    pager.put(pgno, node.encode());
    pager.put(right_pg, right.encode());
    Ok((existed, Some((sep, right_pg))))
}

/// Largest key in the tree.
pub fn last_key(pager: &mut Pager, root: u32) -> Result<Option<Vec<u8>>> {
    let page = pager.get(root)?;
    let v = View(&page[..]);
    if v.kind() == LEAF {
        return Ok((v.len() > 0).then(|| v.key(v.len() - 1).to_vec()));
    }
    // Deleted rows can leave empty leaves, so walk right to left.
    let mut children: Vec<u32> = (0..v.len()).map(|i| v.child(i)).collect();
    children.push(v.right());
    drop(page);
    for c in children.into_iter().rev() {
        if let Some(k) = last_key(pager, c)? {
            return Ok(Some(k));
        }
    }
    Ok(None)
}

/// Remove a key. Returns true if it was there. Pages are not merged; space
/// freed in a leaf is reused by later inserts into the same key range.
pub fn delete(pager: &mut Pager, root: u32, key: &[u8]) -> Result<bool> {
    let mut pgno = root;
    loop {
        let page = pager.get(pgno)?;
        let v = View(&page[..]);
        if v.kind() == INTERIOR {
            pgno = v.route(key);
            continue;
        }
        let i = v.lower_bound(key);
        if i >= v.len() || v.key(i) != key {
            return Ok(false);
        }
        // Drop the cell pointer in place. The cell bytes become a hole that
        // the next full rewrite of this page compacts away.
        let n = v.len();
        let mut p = *page;
        p.copy_within(HEADER + 2 * (i + 1)..HEADER + 2 * n, HEADER + 2 * i);
        p[2..4].copy_from_slice(&((n - 1) as u16).to_le_bytes());
        pager.put(pgno, p);
        return Ok(true);
    }
}

/// Forward cursor over a key range.
pub struct Cursor {
    page: Option<PageRef>,
    pos: usize,
    end: Option<Vec<u8>>,
    end_inclusive: bool,
}

impl Cursor {
    /// Position at the first key >= `start` (or the first key if `None`).
    /// Iteration stops after `end` (inclusive or not), if given.
    pub fn seek(
        pager: &mut Pager,
        root: u32,
        start: Option<&[u8]>,
        end: Option<Vec<u8>>,
        end_inclusive: bool,
    ) -> Result<Cursor> {
        let mut pgno = root;
        loop {
            let page = pager.get(pgno)?;
            let v = View(&page[..]);
            match v.kind() {
                INTERIOR => {
                    pgno = match start {
                        Some(k) => v.route(k),
                        None if v.len() > 0 => v.child(0),
                        None => v.right(),
                    }
                }
                LEAF => {
                    let pos = start.map_or(0, |k| v.lower_bound(k));
                    return Ok(Cursor {
                        page: Some(page.clone()),
                        pos,
                        end,
                        end_inclusive,
                    });
                }
                k => return Err(DbError::Corrupt(format!("unknown page kind {k}"))),
            }
        }
    }

    pub fn next(&mut self, pager: &mut Pager) -> Result<Option<(Vec<u8>, Vec<u8>)>> {
        loop {
            let Some(page) = self.page.as_ref() else {
                return Ok(None);
            };
            let v = View(&page[..]);
            if self.pos < v.len() {
                let key = v.key(self.pos);
                if let Some(end) = &self.end {
                    let past = match key.cmp(end.as_slice()) {
                        Ordering::Greater => true,
                        Ordering::Equal => !self.end_inclusive,
                        Ordering::Less => false,
                    };
                    if past {
                        self.page = None;
                        return Ok(None);
                    }
                }
                let item = (key.to_vec(), v.value(self.pos).to_vec());
                self.pos += 1;
                return Ok(Some(item));
            }
            let next = v.right();
            self.page = if next == 0 { None } else { Some(pager.get(next)?) };
            self.pos = 0;
        }
    }
}

/// Shape of a tree, for tests and the demo.
#[derive(Debug, Clone)]
pub struct PageInfo {
    pub pgno: u32,
    pub depth: u32,
    pub leaf: bool,
    pub cells: usize,
    pub bytes_used: usize,
    pub first_key: Option<Vec<u8>>,
    pub last_key: Option<Vec<u8>>,
    pub children: Vec<u32>,
}

pub fn describe(pager: &mut Pager, root: u32) -> Result<Vec<PageInfo>> {
    let mut out = Vec::new();
    let mut queue = std::collections::VecDeque::from([(root, 0u32)]);
    while let Some((pgno, depth)) = queue.pop_front() {
        let page = pager.get(pgno)?;
        let node = Node::decode(&page[..])?;
        let mut children: Vec<u32> = Vec::new();
        if !node.leaf {
            children = node.cells.iter().map(|(_, c)| child_of(c)).collect();
            children.push(node.right);
            for &c in &children {
                queue.push_back((c, depth + 1));
            }
        }
        out.push(PageInfo {
            pgno,
            depth,
            leaf: node.leaf,
            cells: node.cells.len(),
            bytes_used: node.size(),
            first_key: node.cells.first().map(|c| c.0.clone()),
            last_key: node.cells.last().map(|c| c.0.clone()),
            children,
        });
    }
    Ok(out)
}

/// Check every structural invariant. Used by tests after random workloads.
pub fn check(pager: &mut Pager, root: u32) -> Result<usize> {
    fn walk(
        pager: &mut Pager,
        pgno: u32,
        lo: Option<&[u8]>,
        hi: Option<&[u8]>,
        depth: u32,
        leaf_depth: &mut Option<u32>,
        leaves: &mut Vec<u32>,
    ) -> Result<usize> {
        let page = pager.get(pgno)?;
        let node = Node::decode(&page[..])?;
        let bad = |m: &str| Err(DbError::Corrupt(format!("page {pgno}: {m}")));
        for w in node.cells.windows(2) {
            if w[0].0 >= w[1].0 {
                return bad("keys out of order");
            }
        }
        for (k, _) in &node.cells {
            if lo.is_some_and(|lo| k.as_slice() < lo) || hi.is_some_and(|hi| k.as_slice() >= hi) {
                return bad("key outside parent's range");
            }
        }
        if node.leaf {
            if *leaf_depth.get_or_insert(depth) != depth {
                return bad("leaves at different depths");
            }
            leaves.push(pgno);
            return Ok(node.cells.len());
        }
        let mut count = 0;
        let mut prev = lo;
        for (k, c) in &node.cells {
            count += walk(pager, child_of(c), prev, Some(k), depth + 1, leaf_depth, leaves)?;
            prev = Some(k);
        }
        count += walk(pager, node.right, prev, hi, depth + 1, leaf_depth, leaves)?;
        Ok(count)
    }
    let mut leaves = Vec::new();
    let n = walk(pager, root, None, None, 0, &mut None, &mut leaves)?;
    // The leaf chain must visit the leaves in order.
    for w in leaves.windows(2) {
        let page = pager.get(w[0])?;
        if View(&page[..]).right() != w[1] {
            return Err(DbError::Corrupt(format!("leaf {} does not link to {}", w[0], w[1])));
        }
    }
    if let Some(&last) = leaves.last() {
        if View(&pager.get(last)?[..]).right() != 0 {
            return Err(DbError::Corrupt("last leaf has a next pointer".into()));
        }
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rng::Rng;
    use crate::vfs::MemFile;
    use std::collections::BTreeMap;

    fn pager() -> Pager {
        let mut p = Pager::open(Box::new(MemFile::new()), Box::new(MemFile::new())).unwrap();
        p.begin();
        p.allocate(); // header page
        p
    }

    #[test]
    fn matches_btreemap_under_random_operations() {
        for seed in 0..6 {
            let mut r = Rng::new(seed);
            let mut p = pager();
            let root = create(&mut p);
            let mut model = BTreeMap::new();
            for step in 0..6_000 {
                let k = format!("k{:05}", r.below(3_000)).into_bytes();
                match r.below(10) {
                    0..=5 => {
                        let v = vec![b'v'; r.below(if seed % 2 == 0 { 40 } else { 600 }) as usize];
                        assert_eq!(put(&mut p, root, &k, &v).unwrap(), model.insert(k, v).is_some());
                    }
                    6..=7 => assert_eq!(delete(&mut p, root, &k).unwrap(), model.remove(&k).is_some()),
                    _ => assert_eq!(get(&mut p, root, &k).unwrap(), model.get(&k).cloned()),
                }
                if step % 1000 == 999 {
                    assert_eq!(check(&mut p, root).unwrap(), model.len());
                    // Range scan agrees with the model.
                    let lo = format!("k{:05}", r.below(3_000)).into_bytes();
                    let hi = format!("k{:05}", r.below(3_000)).into_bytes();
                    let mut c = Cursor::seek(&mut p, root, Some(&lo), Some(hi.clone()), true).unwrap();
                    let mut got = Vec::new();
                    while let Some((k, _)) = c.next(&mut p).unwrap() {
                        got.push(k);
                    }
                    let want: Vec<_> = model
                        .range(lo.clone()..)
                        .take_while(|(k, _)| **k <= hi)
                        .map(|(k, _)| k.clone())
                        .collect();
                    assert_eq!(got, want);
                }
            }
        }
    }

    #[test]
    fn sequential_inserts_build_a_deep_balanced_tree() {
        let mut p = pager();
        let root = create(&mut p);
        for i in 0..50_000u32 {
            put(&mut p, root, &i.to_be_bytes(), b"0123456789").unwrap();
        }
        assert_eq!(check(&mut p, root).unwrap(), 50_000);
        let pages = describe(&mut p, root).unwrap();
        assert!(pages.iter().map(|x| x.depth).max().unwrap() >= 2);
        let mut c = Cursor::seek(&mut p, root, None, None, false).unwrap();
        let mut n = 0u32;
        while let Some((k, _)) = c.next(&mut p).unwrap() {
            assert_eq!(k, n.to_be_bytes());
            n += 1;
        }
        assert_eq!(n, 50_000);
    }

    #[test]
    fn rejects_oversized_rows() {
        let mut p = pager();
        let root = create(&mut p);
        assert!(put(&mut p, root, b"k", &vec![0; MAX_PAYLOAD]).is_err());
        assert!(put(&mut p, root, b"k", &vec![0; MAX_PAYLOAD - 1]).is_ok());
    }
}
