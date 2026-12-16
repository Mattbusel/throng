//! Deterministic compute kernels. Deterministic so any node's answer can be
//! re-checked by the coordinator or another node (spot checks), which is what
//! makes untrusted-but-enrolled compute usable.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "k", rename_all = "snake_case")]
pub enum Kernel {
    /// Count primes in [lo, hi).
    Primes { lo: u64, hi: u64 },
    /// blake3 applied `rounds` times to `seed`.
    HashChain { seed: String, rounds: u64 },
    /// Monte Carlo: of `samples` points from xorshift(`seed`), how many fall in the unit quarter circle.
    PiHits { seed: u64, samples: u64 },
}

pub const NAMES: &[&str] = &["primes", "hash_chain", "pi_hits"];

impl Kernel {
    pub fn run(&self) -> String {
        match self {
            Kernel::Primes { lo, hi } => primes(*lo, *hi).to_string(),
            Kernel::HashChain { seed, rounds } => {
                let mut h = *blake3::hash(seed.as_bytes()).as_bytes();
                for _ in 1..*rounds {
                    h = *blake3::hash(&h).as_bytes();
                }
                throng_swarmnet::hex(&h)
            }
            Kernel::PiHits { seed, samples } => {
                let mut x = seed.wrapping_mul(0x9E3779B97F4A7C15) | 1;
                let mut hits = 0u64;
                for _ in 0..*samples {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    let a = (x >> 11) as f64 / (1u64 << 53) as f64;
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    let b = (x >> 11) as f64 / (1u64 << 53) as f64;
                    if a * a + b * b <= 1.0 {
                        hits += 1;
                    }
                }
                hits.to_string()
            }
        }
    }
}

fn primes(lo: u64, hi: u64) -> u64 {
    if hi <= 2 || hi <= lo {
        return 0;
    }
    let lo = lo.max(2);
    let r = (hi as f64).sqrt() as u64 + 1;
    let mut small = vec![true; (r + 1) as usize];
    let mut base = Vec::new();
    for i in 2..=r {
        if small[i as usize] {
            base.push(i);
            let mut j = i * i;
            while j <= r {
                small[j as usize] = false;
                j += i;
            }
        }
    }
    let mut seg = vec![true; (hi - lo) as usize];
    for &p in &base {
        let mut s = (lo.div_ceil(p) * p).max(p * p);
        while s < hi {
            seg[(s - lo) as usize] = false;
            s += p;
        }
    }
    seg.iter().filter(|&&b| b).count() as u64
}

/// Split a job into shards: `primes` over [0, n) in `shards` equal ranges, or
/// `pi_hits` with `samples_total` split across `shards` seeds.
pub fn split(job: &str, n: u64, shards: u64) -> Result<Vec<Kernel>, String> {
    let shards = shards.max(1);
    match job {
        "primes" => {
            let step = n.div_ceil(shards);
            Ok((0..shards).map(|i| Kernel::Primes { lo: i * step, hi: ((i + 1) * step).min(n) }).filter(|k| matches!(k, Kernel::Primes { lo, hi } if hi > lo)).collect())
        }
        "pi_hits" => Ok((0..shards).map(|i| Kernel::PiHits { seed: 1 + i, samples: n / shards }).collect()),
        "hash_chain" => Ok((0..shards).map(|i| Kernel::HashChain { seed: format!("shard-{i}"), rounds: n }).collect()),
        _ => Err(format!("unknown job {job:?}; have {}", NAMES.join(", "))),
    }
}

/// Combine shard outputs into the job's answer.
pub fn combine(job: &str, outs: &[String], samples_total: u64) -> String {
    match job {
        "primes" => outs.iter().filter_map(|o| o.parse::<u64>().ok()).sum::<u64>().to_string(),
        "pi_hits" => {
            let hits: u64 = outs.iter().filter_map(|o| o.parse::<u64>().ok()).sum();
            let n = (samples_total / outs.len().max(1) as u64) * outs.len() as u64;
            format!("{:.6}", 4.0 * hits as f64 / n.max(1) as f64)
        }
        _ => throng_swarmnet::hash_hex(outs.join(",").as_bytes()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn primes_known() {
        assert_eq!(Kernel::Primes { lo: 0, hi: 100 }.run(), "25");
        assert_eq!(Kernel::Primes { lo: 0, hi: 1_000_000 }.run(), "78498");
        let parts: Vec<String> = split("primes", 1_000_000, 7).unwrap().iter().map(|k| k.run()).collect();
        assert_eq!(combine("primes", &parts, 0), "78498");
    }
    #[test]
    fn deterministic() {
        let k = Kernel::PiHits { seed: 3, samples: 10_000 };
        assert_eq!(k.run(), k.run());
        let pi: f64 = combine("pi_hits", &split("pi_hits", 400_000, 4).unwrap().iter().map(|k| k.run()).collect::<Vec<_>>(), 400_000).parse().unwrap();
        assert!((pi - std::f64::consts::PI).abs() < 0.02, "{pi}");
    }
}
