//! Multi-threaded f32 GEMM on std threads.
//!
//! `gemm` computes C[i, j] (+)= sum_p A(i, p) * B[p, j] where A is addressed with arbitrary
//! row/column strides (so A or A^T can be passed without a copy), B is row-major [P, J] and C
//! is row-major [I, J]. Rows of C are split across threads. The inner kernel is a 4x32 register
//! block; on x86_64 CPUs with AVX2+FMA it is compiled with those features (runtime detected).

use std::sync::OnceLock;

pub fn n_threads() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| {
        if let Ok(v) = std::env::var("TINYLM_THREADS") {
            if let Ok(n) = v.parse::<usize>() {
                return n.max(1);
            }
        }
        std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4)
    })
}

/// Raw pointer that may be shared across scoped threads (callers guarantee disjoint writes).
#[derive(Clone, Copy)]
pub struct SyncPtr(pub *mut f32);
unsafe impl Send for SyncPtr {}
unsafe impl Sync for SyncPtr {}

/// Run `f(start, end)` over [0, n) split into contiguous ranges, one per thread.
/// Range boundaries are multiples of `align` (except the last end).
pub fn par_ranges<F: Fn(usize, usize) + Sync>(n: usize, align: usize, f: F) {
    let nt = n_threads();
    if n == 0 {
        return;
    }
    let align = align.max(1);
    let per = n.div_ceil(nt).div_ceil(align) * align;
    if nt == 1 || per >= n {
        f(0, n);
        return;
    }
    std::thread::scope(|s| {
        let mut start = 0;
        while start < n {
            let end = (start + per).min(n);
            let fr = &f;
            s.spawn(move || fr(start, end));
            start = end;
        }
    });
}

/// C[I,J] (+)= A(I,P) * B[P,J]; A(i,p) = a[i*ars + p*acs].
#[allow(clippy::too_many_arguments)]
pub fn gemm(a: &[f32], ars: usize, acs: usize, b: &[f32], c: &mut [f32], ni: usize, np: usize, nj: usize, acc: bool) {
    assert!(b.len() >= np * nj && c.len() >= ni * nj);
    if ni > 0 && np > 0 {
        assert!(a.len() > (ni - 1) * ars + (np - 1) * acs);
    }
    let cp = SyncPtr(c.as_mut_ptr());
    par_ranges(ni, 4, |i0, i1| {
        let cp = cp;
        // SAFETY: each thread writes only rows [i0, i1) of C.
        let crows = unsafe { std::slice::from_raw_parts_mut(cp.0.add(i0 * nj), (i1 - i0) * nj) };
        gemm_rows(a, ars, acs, b, crows, i0, i1, np, nj, acc);
    });
}

#[allow(clippy::too_many_arguments)]
fn gemm_rows(a: &[f32], ars: usize, acs: usize, b: &[f32], c: &mut [f32], i0: usize, i1: usize, np: usize, nj: usize, acc: bool) {
    #[cfg(target_arch = "x86_64")]
    {
        if std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma") {
            // SAFETY: the CPU supports the enabled features (checked above).
            unsafe { gemm_rows_fma(a, ars, acs, b, c, i0, i1, np, nj, acc) };
            return;
        }
    }
    gemm_rows_impl::<false>(a, ars, acs, b, c, i0, i1, np, nj, acc);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
#[allow(clippy::too_many_arguments)]
unsafe fn gemm_rows_fma(a: &[f32], ars: usize, acs: usize, b: &[f32], c: &mut [f32], i0: usize, i1: usize, np: usize, nj: usize, acc: bool) {
    gemm_rows_impl::<true>(a, ars, acs, b, c, i0, i1, np, nj, acc);
}

#[inline(always)]
fn fmadd<const FMA: bool>(x: f32, y: f32, z: f32) -> f32 {
    if FMA {
        x.mul_add(y, z)
    } else {
        x * y + z
    }
}

const MR: usize = 4;
const NR: usize = 32;

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn gemm_rows_impl<const FMA: bool>(a: &[f32], ars: usize, acs: usize, b: &[f32], c: &mut [f32], i0: usize, i1: usize, np: usize, nj: usize, accumulate: bool) {
    let rows = i1 - i0;
    let mut jb = 0;
    while jb < nj {
        let nr = NR.min(nj - jb);
        let mut ib = 0;
        while ib < rows {
            let mr = MR.min(rows - ib);
            if mr == MR && nr == NR {
                let mut accb = [[0.0f32; NR]; MR];
                if accumulate {
                    for r in 0..MR {
                        accb[r].copy_from_slice(&c[(ib + r) * nj + jb..(ib + r) * nj + jb + NR]);
                    }
                }
                let base = [(i0 + ib) * ars, (i0 + ib + 1) * ars, (i0 + ib + 2) * ars, (i0 + ib + 3) * ars];
                for p in 0..np {
                    let brow: &[f32; NR] = b[p * nj + jb..p * nj + jb + NR].try_into().unwrap();
                    let pa = p * acs;
                    let av = [a[base[0] + pa], a[base[1] + pa], a[base[2] + pa], a[base[3] + pa]];
                    for r in 0..MR {
                        let ar = av[r];
                        let accr = &mut accb[r];
                        for x in 0..NR {
                            accr[x] = fmadd::<FMA>(ar, brow[x], accr[x]);
                        }
                    }
                }
                for r in 0..MR {
                    c[(ib + r) * nj + jb..(ib + r) * nj + jb + NR].copy_from_slice(&accb[r]);
                }
            } else {
                for r in 0..mr {
                    let i = i0 + ib + r;
                    let crow = &mut c[(ib + r) * nj + jb..(ib + r) * nj + jb + nr];
                    if !accumulate {
                        crow.iter_mut().for_each(|v| *v = 0.0);
                    }
                    for p in 0..np {
                        let av = a[i * ars + p * acs];
                        let brow = &b[p * nj + jb..p * nj + jb + nr];
                        for x in 0..nr {
                            crow[x] = fmadd::<FMA>(av, brow[x], crow[x]);
                        }
                    }
                }
            }
            ib += MR;
        }
        jb += NR;
    }
}

/// y[N,M] = x[N,K] * W[M,K]^T  (linear layer forward; W row-major [out, in]).
pub fn linear(x: &[f32], w: &[f32], n: usize, k: usize, m: usize) -> Vec<f32> {
    let wt = transpose(w, m, k);
    let mut y = vec![0.0f32; n * m];
    gemm(x, k, 1, &wt, &mut y, n, k, m, false);
    y
}

/// dx[N,K] (+)= dy[N,M] * W[M,K].
pub fn linear_bwd_x(dy: &[f32], w: &[f32], dx: &mut [f32], n: usize, k: usize, m: usize, acc: bool) {
    gemm(dy, m, 1, w, dx, n, m, k, acc);
}

/// dW[M,K] += dy[N,M]^T * x[N,K].
pub fn linear_bwd_w(dy: &[f32], x: &[f32], dw: &mut [f32], n: usize, k: usize, m: usize) {
    gemm(dy, 1, m, x, dw, m, n, k, true);
}

/// Transpose a row-major [r, c] matrix into [c, r].
pub fn transpose(w: &[f32], r: usize, c: usize) -> Vec<f32> {
    let mut t = vec![0.0f32; r * c];
    const BS: usize = 32;
    for i0 in (0..r).step_by(BS) {
        for j0 in (0..c).step_by(BS) {
            for i in i0..(i0 + BS).min(r) {
                for j in j0..(j0 + BS).min(c) {
                    t[j * r + i] = w[i * c + j];
                }
            }
        }
    }
    t
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rng::Rng;

    fn naive(a: &[f32], ars: usize, acs: usize, b: &[f32], ni: usize, np: usize, nj: usize) -> Vec<f32> {
        let mut c = vec![0.0f32; ni * nj];
        for i in 0..ni {
            for j in 0..nj {
                let mut s = 0.0f64;
                for p in 0..np {
                    s += a[i * ars + p * acs] as f64 * b[p * nj + j] as f64;
                }
                c[i * nj + j] = s as f32;
            }
        }
        c
    }

    #[test]
    fn gemm_matches_naive_all_layouts() {
        let mut rng = Rng::new(7);
        for &(ni, np, nj) in &[(1, 1, 1), (5, 7, 33), (37, 19, 70), (64, 64, 64), (9, 130, 31)] {
            let a: Vec<f32> = (0..ni * np).map(|_| rng.normal() as f32).collect();
            let b: Vec<f32> = (0..np * nj).map(|_| rng.normal() as f32).collect();
            // A row-major
            let want = naive(&a, np, 1, &b, ni, np, nj);
            let mut c = vec![1.0f32; ni * nj];
            gemm(&a, np, 1, &b, &mut c, ni, np, nj, false);
            for (x, y) in c.iter().zip(&want) {
                assert!((x - y).abs() < 1e-3, "{x} vs {y}");
            }
            // A transposed (stored [P, I]) + accumulate
            let at = transpose(&a, ni, np);
            let mut c2 = want.clone();
            gemm(&at, 1, ni, &b, &mut c2, ni, np, nj, true);
            for (x, y) in c2.iter().zip(&want) {
                assert!((x - 2.0 * y).abs() < 2e-3);
            }
        }
    }
}
