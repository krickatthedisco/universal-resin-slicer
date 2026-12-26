//! For tests: a good file, damaged every which way. A reader may refuse one
//! or make something of it, but never crash or hang.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::{Duration, Instant};

/// Gives `read` the file cut short in many places and with `changes` lots of
/// bytes changed, and fails with all it crashed on.
pub fn check(name: &str, bytes: &[u8], changes: usize, read: impl Fn(&[u8]) + Sync) {
    let n = bytes.len();
    let mut tries: Vec<(String, Vec<u8>)> = Vec::new();
    for cut in (0..n.min(64)).chain((64..n).step_by((n / 40).max(1))) {
        tries.push((format!("cut at {cut} of {n}"), bytes[..cut].to_vec()));
    }
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    for k in 0..changes {
        let mut hurt = bytes.to_vec();
        let mut at = Vec::new();
        for _ in 0..=k % 4 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let span = if seed & 1 == 0 { n.min(256) } else { n };
            let i = (seed >> 8) as usize % span;
            let roll = (seed >> 20) as usize;
            match k % 4 {
                // A count or an offset gone wild.
                0 if i + 4 <= n => {
                    let wild = [u32::MAX, 1 << 31, i32::MAX as u32, 1 << 24][roll % 4];
                    hurt[i..i + 4].copy_from_slice(&wild.to_le_bytes());
                }
                // A figure in text gone wild.
                1 => {
                    let near = (i..n).find(|&j| hurt[j].is_ascii_digit());
                    let wild: &[u8] = [&b"1e39"[..], b"-1", b"NaN", b"99999999999"][roll % 4];
                    if let Some(j) = near {
                        hurt.splice(j..j + 1, wild.iter().copied());
                    }
                }
                _ => hurt[i] = (seed >> 40) as u8,
            }
            at.push(i);
        }
        tries.push((format!("change {k} at {at:?}"), hurt));
    }
    // Threads of their own: in a full test run the shared ones are busy with
    // other tests, and a read waiting its turn there is not a slow read.
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(
            std::thread::available_parallelism()
                .map_or(2, |n| n.get() / 2)
                .max(2),
        )
        .build()
        .unwrap();
    let mut crashed = Vec::new();
    let mut slowest = (Duration::ZERO, "");
    for (what, hurt) in &tries {
        let started = Instant::now();
        if pool
            .install(|| catch_unwind(AssertUnwindSafe(|| read(hurt))))
            .is_err()
        {
            crashed.push(format!("{name}: {what}"));
        }
        let took = started.elapsed();
        if took > slowest.0 {
            slowest = (took, what);
        }
        if took > Duration::from_secs(20) {
            crashed.push(format!("{name}: {what} took {took:?}"));
        }
    }
    println!("{name}: {} tries, the slowest {slowest:?}", tries.len());
    assert!(crashed.is_empty(), "{}", crashed.join("\n"));
}
