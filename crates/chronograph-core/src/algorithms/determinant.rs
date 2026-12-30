//! Exact determinants for the matrix-tree theorem.
//!
//! By Tutte's theorem the number of spanning arborescences out of a root (weighted: the sum of
//! the products of their weights) is the determinant of the in-degree Laplacian without the
//! root's row and column; an undirected graph is the case where every edge is two opposite arcs
//! (Kirchhoff). [`arborescences`] computes it exactly in two steps:
//!
//! 1. An estimate by an elimination that only adds, multiplies and divides nonnegative
//!    numbers. The matrix is given by its off-diagonal weights and the weights of the arcs from
//!    the root, and stays of that form: eliminating a node joins every arc into it with every arc
//!    out of it. No digit cancels, so the estimate has a small relative error whatever the
//!    weights, which an elimination on the diagonal sums does not (their light terms are rounded
//!    away before the heavy ones cancel). The numbers carry exponents of 64 bits, because chains
//!    of light and heavy arcs leave the range of `f64`.
//! 2. The determinant modulo as many primes below `2^62` as the estimate says are needed (at
//!    most 17 for a count that a float holds), put together by the Chinese remainder theorem.

use super::memory::dense;
use crate::bigint::BigInt;
use crate::cancel::Ticker;
use crate::error::Result;

/// The arcs of a graph without those of its root.
pub(super) struct Arcs {
    /// `into[v * n + u]` is the weight of the arc `u -> v`, 0 without one.
    pub(super) into: Vec<u64>,
    /// The weight of the arc from the root to every node.
    pub(super) from_root: Vec<u64>,
}

/// The number of spanning arborescences out of the root, weighted, exactly. `None` if it is at
/// least `2^1024`. Every node must be reachable from the root along arcs of positive weight.
/// `O(n^3)` for the estimate and for every 62 bits of the result; nodes with few arcs come first
/// to keep a sparse matrix sparse.
pub(super) fn arborescences(arcs: &Arcs) -> Result<Option<BigInt>> {
    let ticker = Ticker::new();
    let n = arcs.from_root.len();
    let arcs_at = |v: usize| {
        let positive = |u: usize| usize::from(arcs.into[v * n + u] > 0);
        let out = |u: usize| usize::from(arcs.into[u * n + v] > 0);
        ticker.tick_by(1 + n / 16);
        (0..n).map(|u| positive(u) + out(u)).sum::<usize>()
    };
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by_cached_key(|&v| arcs_at(v));
    // The estimate is off by far less than a factor of 2, so the count is below 2^bits.
    let bits = estimate(arcs, &order)? + 2;
    if bits > 1027 {
        return Ok(None);
    }
    let (mut count, mut modulus) = (BigInt::zero(), BigInt::one());
    for p in primes() {
        let residue = determinant_modulo(arcs, &order, p)?;
        // count + modulus * digit is the residue modulo p.
        let digit = multiply(
            subtract(residue, remainder(&count, p), p),
            power(remainder(&modulus, p), p - 2, p),
            p,
        );
        count = &count + &(&modulus * &BigInt::from(digit));
        modulus = &modulus * &BigInt::from(p);
        if modulus.bits() > bits {
            break;
        }
    }
    if count.bits() > 1024 {
        return Ok(None);
    }
    Ok(Some(count))
}

/// `m * 2^e` with `m` in `[1, 2)`, or 0 if `m` is: a nonnegative float that neither overflows nor
/// underflows.
#[derive(Clone, Copy)]
struct Scaled {
    m: f64,
    e: i64,
}

impl Scaled {
    const ZERO: Scaled = Scaled { m: 0.0, e: 0 };

    /// `m * 2^e` for `m` in `(1/2, 4)` or 0.
    fn new(m: f64, e: i64) -> Scaled {
        if m >= 2.0 {
            Scaled {
                m: m / 2.0,
                e: e + 1,
            }
        } else if m < 1.0 {
            Scaled {
                m: m * 2.0,
                e: e - 1,
            }
        } else {
            Scaled { m, e }
        }
    }

    fn weight(w: u64) -> Scaled {
        let e = 63 - i64::from(w.max(1).leading_zeros());
        Scaled::new(w as f64 / (1u64 << e) as f64, e)
    }

    fn plus(self, other: Scaled) -> Scaled {
        let (large, small) = if other.m == 0.0 || (self.m > 0.0 && self.e >= other.e) {
            (self, other)
        } else {
            (other, self)
        };
        let shift = large.e - small.e;
        if small.m == 0.0 || shift > 60 {
            return large;
        }
        Scaled::new(large.m + small.m / (1u64 << shift) as f64, large.e)
    }

    fn times(self, other: Scaled) -> Scaled {
        Scaled::new(self.m * other.m, self.e + other.e)
    }

    fn over(self, other: Scaled) -> Scaled {
        Scaled::new(self.m / other.m, self.e - other.e)
    }
}

/// The base-2 logarithm of the count, rounded down, up to the rounding errors of the elimination.
fn estimate(arcs: &Arcs, order: &[usize]) -> Result<u64> {
    let ticker = Ticker::new();
    let n = order.len();
    let mut into: Vec<Scaled> = dense(n, n, Scaled::ZERO)?;
    into.clear();
    for &v in order {
        ticker.tick_by(1 + n / 8);
        into.extend(order.iter().map(|&u| Scaled::weight(arcs.into[v * n + u])));
    }
    let mut from_root: Vec<Scaled> = order
        .iter()
        .map(|&v| Scaled::weight(arcs.from_root[v]))
        .collect();
    let mut count = Scaled::weight(1);
    for p in 0..n {
        let (above, below) = into.split_at_mut((p + 1) * n);
        let pivot_row = &above[p * n + p + 1..];
        let degree = pivot_row.iter().fold(from_root[p], |d, &w| d.plus(w));
        count = count.times(degree);
        for (i, row) in below.chunks_exact_mut(n).enumerate() {
            let v = p + 1 + i;
            if row[p].m == 0.0 {
                continue;
            }
            ticker.tick_by(1 + (n - p) / 8);
            let share = row[p].over(degree);
            for (w, &x) in row[p + 1..].iter_mut().zip(pivot_row) {
                if x.m > 0.0 {
                    *w = w.plus(share.times(x));
                }
            }
            // An arc back to where the path came from is none.
            row[v] = Scaled::ZERO;
            from_root[v] = from_root[v].plus(share.times(from_root[p]));
        }
    }
    Ok(count.e.max(0) as u64)
}

/// The determinant of the in-degree Laplacian (transposed: row `v` holds the arcs into `v`)
/// modulo the prime `p`, by Gaussian elimination.
fn determinant_modulo(arcs: &Arcs, order: &[usize], p: u64) -> Result<u64> {
    let ticker = Ticker::new();
    let n = order.len();
    let mut a: Vec<u64> = dense(n, n, 0)?;
    a.clear();
    for (i, &v) in order.iter().enumerate() {
        ticker.tick_by(1 + n / 8);
        let mut degree = arcs.from_root[v] % p;
        for &u in order {
            let w = arcs.into[v * n + u] % p;
            degree = subtract(degree, subtract(0, w, p), p);
            a.push(subtract(0, w, p));
        }
        a[i * n + i] = degree;
    }
    let mut determinant = 1;
    for c in 0..n {
        let Some(pivot) = (c..n).find(|&r| a[r * n + c] != 0) else {
            return Ok(0);
        };
        if pivot != c {
            for k in c..n {
                a.swap(pivot * n + k, c * n + k);
            }
            determinant = subtract(0, determinant, p);
        }
        determinant = multiply(determinant, a[c * n + c], p);
        let inverse = power(a[c * n + c], p - 2, p);
        let (above, below) = a.split_at_mut((c + 1) * n);
        let pivot_row = &above[c * n + c + 1..];
        for row in below.chunks_exact_mut(n) {
            if row[c] == 0 {
                continue;
            }
            ticker.tick_by(1 + (n - c) / 16);
            let factor = multiply(row[c], inverse, p);
            // Shoup's multiplication by a constant: with factor / p in 64 binary places, the
            // quotient of factor * x by p is known up to 1 without a division.
            let places = ((u128::from(factor) << 64) / u128::from(p)) as u64;
            for (y, &x) in row[c + 1..].iter_mut().zip(pivot_row) {
                let quotient = ((u128::from(places) * u128::from(x)) >> 64) as u64;
                let product = factor
                    .wrapping_mul(x)
                    .wrapping_sub(quotient.wrapping_mul(p));
                *y = subtract(*y, if product < p { product } else { product - p }, p);
            }
        }
    }
    Ok(determinant)
}

/// The primes below `2^62`, largest first.
fn primes() -> impl Iterator<Item = u64> {
    (1u64..)
        .map(|k| (1 << 62) - (2 * k - 1))
        .filter(|&p| is_prime(p))
}

/// Miller and Rabin's test with the first twelve primes as bases, which is exact below `2^64`
/// (Sorenson and Webster, 2015). For odd `p` greater than 37.
fn is_prime(p: u64) -> bool {
    let zeros = (p - 1).trailing_zeros();
    [2, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37]
        .into_iter()
        .all(|base| {
            let mut x = power(base, (p - 1) >> zeros, p);
            if x == 1 {
                return true;
            }
            for _ in 1..zeros {
                if x == p - 1 {
                    break;
                }
                x = multiply(x, x, p);
            }
            x == p - 1
        })
}

fn subtract(a: u64, b: u64, p: u64) -> u64 {
    if a >= b { a - b } else { a + p - b }
}

fn multiply(a: u64, b: u64, p: u64) -> u64 {
    (u128::from(a) * u128::from(b) % u128::from(p)) as u64
}

fn power(mut base: u64, mut exponent: u64, p: u64) -> u64 {
    let mut out = 1;
    while exponent > 0 {
        if exponent & 1 == 1 {
            out = multiply(out, base, p);
        }
        base = multiply(base, base, p);
        exponent >>= 1;
    }
    out
}

/// `x` modulo `p`, for `x >= 0`.
fn remainder(x: &BigInt, p: u64) -> u64 {
    let (_, r) = x.div_rem(&BigInt::from(p)).expect("p is positive");
    r.to_u64().expect("a remainder is below p")
}

#[cfg(test)]
mod tests {
    use super::super::rng::Rng;
    use super::*;

    /// The determinant by Bareiss's elimination on big integers: every division is exact.
    fn bareiss(arcs: &Arcs) -> BigInt {
        let n = arcs.from_root.len();
        let mut a: Vec<BigInt> = Vec::new();
        for v in 0..n {
            let row = &arcs.into[v * n..(v + 1) * n];
            for (u, &w) in row.iter().enumerate() {
                a.push(if u == v {
                    row.iter().fold(BigInt::from(arcs.from_root[v]), |t, &w| {
                        &t + &BigInt::from(w)
                    })
                } else {
                    -BigInt::from(w)
                });
            }
        }
        let (mut negative, mut previous) = (false, BigInt::one());
        for k in 0..n {
            let Some(pivot) = (k..n).find(|&r| !a[r * n + k].is_zero()) else {
                return BigInt::zero();
            };
            if pivot != k {
                (0..n).for_each(|c| a.swap(pivot * n + c, k * n + c));
                negative = !negative;
            }
            for i in k + 1..n {
                for j in k + 1..n {
                    let x = &(&a[i * n + j] * &a[k * n + k]) - &(&a[i * n + k] * &a[k * n + j]);
                    a[i * n + j] = x.div_exact(&previous);
                }
            }
            previous = a[k * n + k].clone();
        }
        if negative { -previous } else { previous }
    }

    /// Random arcs on `n` nodes besides the root that reach all of them.
    fn random_arcs(
        rng: &mut Rng,
        n: usize,
        undirected: bool,
        weight: impl Fn(&mut Rng) -> u64,
    ) -> Arcs {
        let mut arcs = Arcs {
            into: vec![0; n * n],
            from_root: vec![0; n],
        };
        let join = |arcs: &mut Arcs, u: usize, v: usize, w: u64| {
            // Node n is the root.
            if u == n {
                arcs.from_root[v] = w;
            } else if v < n {
                arcs.into[v * n + u] = w;
            }
        };
        for v in 0..n {
            let mut pairs = vec![(
                if v == 0 {
                    n
                } else {
                    rng.below(v as u64) as usize
                },
                v,
            )];
            for _ in 0..rng.below(3) {
                pairs.push((
                    rng.below(n as u64 + 1) as usize,
                    rng.below(n as u64 + 1) as usize,
                ));
            }
            for (u, v) in pairs {
                if u != v {
                    let w = weight(rng);
                    join(&mut arcs, u, v, w);
                    if undirected {
                        join(&mut arcs, v, u, w);
                    }
                }
            }
        }
        arcs
    }

    #[test]
    fn counts_match_exact_elimination() {
        let mut rng = Rng::new(284);
        for round in 0..300 {
            let n = 1 + rng.below(9) as usize;
            let undirected = round % 2 == 0;
            let weight: fn(&mut Rng) -> u64 = match round % 3 {
                0 => |_| 1,
                1 => |rng| 1 + rng.below(9),
                // Every magnitude, and the largest weights.
                _ => |rng| (rng.next_u64() >> rng.below(64)).max(1),
            };
            let arcs = random_arcs(&mut rng, n, undirected, weight);
            let want = bareiss(&arcs);
            assert_eq!(
                arborescences(&arcs),
                Ok(Some(want.clone())),
                "round {round}"
            );
            // The estimate is tight.
            let order: Vec<usize> = (0..n).collect();
            let log2 = estimate(&arcs, &order).unwrap();
            assert!((log2 + 1).abs_diff(want.bits()) <= 1, "{log2} {want}");
        }
    }

    #[test]
    fn counts_of_any_size_are_exact_and_the_largest_ones_refused() {
        // From the root along light arcs, with heavy arcs back: one arborescence of weight 1,
        // but the elimination meets numbers down to 2^-64n.
        for n in [5, 40, 200] {
            let mut arcs = Arcs {
                into: vec![0; n * n],
                from_root: vec![0; n],
            };
            arcs.from_root[0] = 1;
            for v in 1..n {
                arcs.into[v * n + v - 1] = 1;
                arcs.into[(v - 1) * n + v] = u64::MAX;
            }
            let order: Vec<usize> = (0..n).collect();
            assert_eq!(estimate(&arcs, &order), Ok(0));
            assert_eq!(arborescences(&arcs), Ok(Some(BigInt::one())));
        }
        // A path of n arcs of weight w has the count w^n.
        let path = |n: usize, w: u64| {
            let mut arcs = Arcs {
                into: vec![0; n * n],
                from_root: vec![0; n],
            };
            arcs.from_root[0] = w;
            for v in 1..n {
                arcs.into[v * n + v - 1] = w;
            }
            arborescences(&arcs)
        };
        assert_eq!(path(16, 1 << 63), Ok(Some(BigInt::one().shl(1008))));
        assert_eq!(path(33, 1 << 31), Ok(Some(BigInt::one().shl(1023))));
        assert_eq!(path(32, 1 << 32), Ok(None));
        assert_eq!(path(400, u64::MAX), Ok(None));
    }

    #[test]
    fn moduli_are_distinct_primes() {
        // Known primes just below 2^62 (Crandall and Pomerance's kind of table: 2^62 - k).
        let offsets: Vec<u64> = primes().take(6).map(|p| (1 << 62) - p).collect();
        assert_eq!(offsets, [57, 87, 117, 143, 153, 167]);
        // Trial division decides small numbers, Carmichael numbers and strong pseudoprimes to
        // base 2 among them.
        for p in (39u64..20_000).step_by(2) {
            let prime = (3..)
                .step_by(2)
                .take_while(|d| d * d <= p)
                .all(|d| p % d != 0);
            assert_eq!(is_prime(p), prime, "{p}");
        }
    }
}
