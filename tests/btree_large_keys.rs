use std::collections::BTreeMap;

use burrow::btree::{self, Cursor, MAX_PAYLOAD};
use burrow::pager::Pager;
use burrow::rng::Rng;
use burrow::vfs::MemFile;

#[test]
fn big_keys_fuzz() {
    for seed in 0..200 {
        let mut r = Rng::new(seed);
        let mut p = Pager::open(Box::new(MemFile::new()), Box::new(MemFile::new())).unwrap();
        p.begin();
        p.allocate();
        let root = btree::create(&mut p);
        let mut model: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
        let pool: Vec<Vec<u8>> = (0..400)
            .map(|i| {
                let len = match r.below(4) {
                    0 => 1 + r.below(8),
                    1 => 1 + r.below(100),
                    2 => 500 + r.below(400),
                    _ => MAX_PAYLOAD as u64 - r.below(20),
                };
                let mut k = format!("{:04}", i).into_bytes();
                k.resize(len.max(4) as usize, b'a' + (i % 26) as u8);
                k
            })
            .collect();
        for step in 0..4000 {
            let k = pool[r.below(pool.len() as u64) as usize].clone();
            match r.below(10) {
                0..=5 => {
                    let room = MAX_PAYLOAD - k.len().min(MAX_PAYLOAD);
                    let v = vec![b'v'; r.below(room as u64 + 1) as usize];
                    assert_eq!(
                        btree::put(&mut p, root, &k, &v).unwrap(),
                        model.insert(k, v).is_some(),
                        "seed {seed} step {step}"
                    );
                }
                6..=8 => assert_eq!(btree::delete(&mut p, root, &k).unwrap(), model.remove(&k).is_some()),
                _ => assert_eq!(btree::get(&mut p, root, &k).unwrap(), model.get(&k).cloned()),
            }
            if step % 200 == 199 {
                assert_eq!(
                    btree::check(&mut p, root).unwrap_or_else(|e| panic!("seed {seed} step {step}: {e}")),
                    model.len()
                );
                assert_eq!(btree::last_key(&mut p, root).unwrap(), model.keys().last().cloned());
                let mut c = Cursor::seek(&mut p, root, None, None, false).unwrap();
                let mut got = Vec::new();
                while let Some(kv) = c.next(&mut p).unwrap() {
                    got.push(kv);
                }
                let want: Vec<_> = model.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                assert_eq!(got, want, "seed {seed}");
            }
        }
    }
}
