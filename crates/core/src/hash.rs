//! Tables with a hash that takes a few cycles. Files could be made to have
//! keys that collide; all that gets them is to take longer.

use std::hash::{BuildHasherDefault, Hasher};

pub type HashMap<K, V, S = BuildHasherDefault<Quick>> = std::collections::HashMap<K, V, S>;
pub type HashSet<K, S = BuildHasherDefault<Quick>> = std::collections::HashSet<K, S>;

#[derive(Default, Clone, Copy)]
pub struct Quick(u64);

const K: u64 = 0x9E37_79B9_7F4A_7C15;

impl Hasher for Quick {
    fn finish(&self) -> u64 {
        // Tables use the lowest bits and the highest ones.
        let p = self.0 as u128 * K as u128;
        p as u64 ^ (p >> 64) as u64
    }
    fn write(&mut self, b: &[u8]) {
        let (words, rest) = b.as_chunks::<8>();
        words.iter().for_each(|w| self.write_u64(u64::from_le_bytes(*w)));
        if !rest.is_empty() {
            let mut w = [0; 8];
            w[..rest.len()].copy_from_slice(rest);
            self.write_u64(u64::from_le_bytes(w) ^ (rest.len() as u64) << 56);
        }
    }
    fn write_u8(&mut self, v: u8) {
        self.write_u64(v as u64);
    }
    fn write_u16(&mut self, v: u16) {
        self.write_u64(v as u64);
    }
    fn write_u32(&mut self, v: u32) {
        self.write_u64(v as u64);
    }
    fn write_i32(&mut self, v: i32) {
        self.write_u64(v as u32 as u64);
    }
    fn write_usize(&mut self, v: usize) {
        self.write_u64(v as u64);
    }
    fn write_isize(&mut self, v: isize) {
        self.write_u64(v as u64);
    }
    fn write_u64(&mut self, v: u64) {
        self.0 = (self.0.rotate_left(23) ^ v).wrapping_mul(K);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::hash::Hash;

    /// Keys as files have them spread over tables, by both ends of the hash.
    #[test]
    fn keys_spread() {
        let of = |f: &dyn Fn(&mut Quick)| {
            let mut h = Quick::default();
            f(&mut h);
            h.finish()
        };
        let sets: [Vec<u64>; 4] = [
            (0..4096u32).map(|i| of(&|h| i.hash(h))).collect(),
            (0..4096u32).map(|i| of(&|h| (i * 1024, 0u16).hash(h))).collect(),
            (0..4096u64).map(|i| of(&|h| ((i as f64).to_bits(), 7i32).hash(h))).collect(),
            (0..4096).map(|i| of(&|h| format!("GS{i}").as_bytes().hash(h))).collect(),
        ];
        for (n, s) in sets.iter().enumerate() {
            for part in [|h: u64| h % 4096, |h: u64| h >> 52] {
                let mut seen = vec![0u32; 4096];
                s.iter().for_each(|&h| seen[part(h) as usize] += 1);
                let used = seen.iter().filter(|&&c| c > 0).count();
                // Chance alone gives 2589.
                assert!(used > 2400 && seen.iter().all(|&c| c < 16), "set {n}: {used}");
            }
        }
    }
}
