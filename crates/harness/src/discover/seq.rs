//! Anytime-valid early rejection: betting confidence sequences.
//!
//! Method: Waudby-Smith & Ramdas, "Estimating means of bounded random
//! variables by betting" (JRSS-B 2024), with the predictable plug-in bet and
//! Ville's inequality (1939). For a stream x_1, x_2, ... in [0, 1] with mean
//! mu, and bets lambda_i in [0, 4/5] that depend only on x_1..x_{i-1},
//!
//!   K+_t(m) = prod (1 + lambda_i (x_i - m))   and   K-_t(m) = prod (1 - lambda_i (x_i - m))
//!
//! are nonnegative martingales at m = mu, so with probability >= 1 - delta
//! neither ever reaches 2/delta, at any time t, however the stream was
//! stopped or the looks were chosen. K+ falls and K- rises with m, so the
//! confidence set is an interval found by bisection.
//!
//! The early-rejection test of an arm against the incumbent: both streams get a
//! confidence sequence at delta = alpha / 2; the arm is dropped when its
//! upper bound is below the incumbent's lower bound. If the arm's mean is
//! at least the incumbent's, a wrong drop needs one of the two sequences to
//! miss its mean once: probability <= alpha, over any number of looks.

/// One stream's confidence sequence.
pub struct Cs {
    delta: f64,
    xs: Vec<f64>,
    lams: Vec<f64>,
    sum: f64,
    ssq: f64,
}

const CAP: f64 = 0.8;

impl Cs {
    pub fn new(delta: f64) -> Cs {
        Cs { delta, xs: Vec::new(), lams: Vec::new(), sum: 0.0, ssq: 0.0 }
    }

    pub fn len(&self) -> usize {
        self.xs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.xs.is_empty()
    }

    /// Add an observation in [0, 1]; the bet for it uses earlier ones only.
    pub fn push(&mut self, x: f64) {
        let x = x.clamp(0.0, 1.0);
        let i = (self.xs.len() + 1) as f64;
        let mu_hat = (0.5 + self.sum) / i;
        let var_hat = (0.25 + self.ssq) / i;
        let lam = ((2.0 * (2.0 / self.delta).ln()) / (var_hat * i * (1.0 + i).ln())).sqrt().min(CAP);
        self.lams.push(lam);
        self.ssq += (x - mu_hat) * (x - mu_hat);
        self.sum += x;
        self.xs.push(x);
    }

    fn ln_k(&self, m: f64, sign: f64) -> f64 {
        self.xs.iter().zip(&self.lams).map(|(x, l)| (1.0 + sign * l * (x - m)).ln()).sum()
    }

    /// (lower, upper): the means not yet ruled out. (0, 1) before any data.
    pub fn bounds(&self) -> (f64, f64) {
        let thr = (2.0 / self.delta).ln();
        let lower = if self.ln_k(0.0, 1.0) < thr {
            0.0
        } else {
            let (mut lo, mut hi) = (0.0, 1.0);
            for _ in 0..40 {
                let mid = 0.5 * (lo + hi);
                if self.ln_k(mid, 1.0) >= thr {
                    lo = mid;
                } else {
                    hi = mid;
                }
            }
            hi
        };
        let upper = if self.ln_k(1.0, -1.0) < thr {
            1.0
        } else {
            let (mut lo, mut hi) = (0.0, 1.0);
            for _ in 0..40 {
                let mid = 0.5 * (lo + hi);
                if self.ln_k(mid, -1.0) >= thr {
                    hi = mid;
                } else {
                    lo = mid;
                }
            }
            lo
        };
        (lower, upper)
    }
}

/// The look at which an arm was dropped.
#[derive(Clone, Debug, PartialEq)]
pub struct DropLook {
    /// 1-based position in `order`.
    pub look: usize,
    pub n_arm: usize,
    pub n_inc: usize,
    pub arm_upper: f64,
    pub inc_lower: f64,
}

/// Scan the interleaved stream (`true` = a row of the arm, `false` = of the
/// incumbent; values in [0, 1]) and return the first look at which the arm's
/// running upper bound falls below the incumbent's running lower bound.
/// Looks happen every `stride` rows once both have `min_n` rows; both
/// sequences are intersected over looks, which keeps them valid together.
/// `alpha` is the level of the whole test.
pub fn first_drop(order: &[(bool, f64)], alpha: f64, min_n: usize, stride: usize) -> Option<DropLook> {
    let (mut arm, mut inc) = (Cs::new(alpha / 2.0), Cs::new(alpha / 2.0));
    let (mut arm_u, mut inc_l) = (1.0f64, 0.0f64);
    let (mut arm_dirty, mut inc_dirty) = (false, false);
    for (i, &(is_arm, x)) in order.iter().enumerate() {
        if is_arm {
            arm.push(x);
            arm_dirty = true;
        } else {
            inc.push(x);
            inc_dirty = true;
        }
        if (i + 1) % stride.max(1) != 0 || arm.len() < min_n || inc.len() < min_n {
            continue;
        }
        if arm_dirty {
            arm_u = arm_u.min(arm.bounds().1);
            arm_dirty = false;
        }
        if inc_dirty {
            inc_l = inc_l.max(inc.bounds().0);
            inc_dirty = false;
        }
        if arm_u < inc_l {
            return Some(DropLook { look: i + 1, n_arm: arm.len(), n_inc: inc.len(), arm_upper: arm_u, inc_lower: inc_l });
        }
    }
    None
}
