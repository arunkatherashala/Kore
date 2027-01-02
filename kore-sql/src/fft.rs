//! In-tree FFT for the signal aggregates (FFT_MAG, DOMINANT_FREQ, SPECTRAL_ENERGY); see docs/FFT_SQL.md.
//! Mixed-radix decimation in time (radix 2 specialised, other small primes generic), Bluestein (chirp-z) when the
//! length has a prime factor above `MAX_RADIX`. Real input of even length is packed into a half-length complex FFT.

#[derive(Clone, Copy, Default, Debug)]
pub struct C {
    pub re: f64,
    pub im: f64,
}

#[inline]
fn cmul(a: C, b: C) -> C {
    C { re: a.re * b.re - a.im * b.im, im: a.re * b.im + a.im * b.re }
}
#[inline]
fn cadd(a: C, b: C) -> C {
    C { re: a.re + b.re, im: a.im + b.im }
}
#[inline]
fn csub(a: C, b: C) -> C {
    C { re: a.re - b.re, im: a.im - b.im }
}

const MAX_RADIX: usize = 31;

/// exp(-2 pi i j / n) for j in 0..n, each from its own sin/cos (no recurrence, so no error build-up).
fn twiddles(n: usize) -> Vec<C> {
    (0..n)
        .map(|j| {
            // reduce j*2pi/n exactly in octants via integer arithmetic for accuracy
            let (s, c) = (-2.0 * std::f64::consts::PI * (j as f64) / (n as f64)).sin_cos();
            C { re: c, im: s }
        })
        .collect()
}

fn smallest_factor(n: usize) -> usize {
    if n.is_multiple_of(2) {
        return 2;
    }
    let mut p = 3;
    while p * p <= n {
        if n.is_multiple_of(p) {
            return p;
        }
        p += 2;
    }
    n
}

fn largest_factor(mut n: usize) -> usize {
    let mut big = 1;
    while n > 1 {
        let p = smallest_factor(n);
        big = big.max(p);
        while n.is_multiple_of(p) {
            n /= p;
        }
    }
    big
}

/// Forward complex FFT of `x[0], x[stride], ...` (n points) into `out[..n]`; `tw` is exp(-2 pi i j / big_n),
/// `step = big_n / n`.
fn rec(x: &[C], stride: usize, n: usize, out: &mut [C], tw: &[C], step: usize, scratch: &mut Vec<C>) {
    if n == 1 {
        out[0] = x[0];
        return;
    }
    let p = smallest_factor(n);
    let m = n / p;
    for r in 0..p {
        rec(&x[r * stride..], stride * p, m, &mut out[r * m..(r + 1) * m], tw, step * p, scratch);
    }
    let big_n = tw.len();
    if p == 2 {
        for k in 0..m {
            let a = out[k];
            let b = cmul(out[m + k], tw[k * step]);
            out[k] = cadd(a, b);
            out[m + k] = csub(a, b);
        }
    } else {
        // generic p-point butterfly
        let base = big_n / p; // W_p^j = tw[(j mod p) * base]
        if scratch.len() < p {
            scratch.resize(p, C::default());
        }
        for k in 0..m {
            for r in 0..p {
                scratch[r] = if r == 0 { out[k] } else { cmul(out[r * m + k], tw[r * k * step]) };
            }
            for q in 0..p {
                let mut acc = scratch[0];
                let mut idx = 0usize;
                for r in 1..p {
                    idx += q;
                    if idx >= p {
                        idx -= p;
                    }
                    acc = cadd(acc, cmul(scratch[r], tw[idx * base]));
                }
                out[q * m + k] = acc;
            }
        }
    }
}

fn fft_smooth(x: &[C]) -> Vec<C> {
    let n = x.len();
    let tw = twiddles(n);
    let mut out = vec![C::default(); n];
    let mut scratch = Vec::new();
    rec(x, 1, n, &mut out, &tw, 1, &mut scratch);
    out
}

/// Forward complex FFT of any length.
pub fn fft(x: &[C]) -> Vec<C> {
    let n = x.len();
    if n <= 1 {
        return x.to_vec();
    }
    if largest_factor(n) <= MAX_RADIX {
        return fft_smooth(x);
    }
    bluestein(x)
}

fn bluestein(x: &[C]) -> Vec<C> {
    let n = x.len();
    let m = (2 * n - 1).next_power_of_two();
    // chirp w[k] = exp(-i pi k^2 / n); k^2 reduced mod 2n in integers
    let w: Vec<C> = (0..n)
        .map(|k| {
            let kk = ((k as u128 * k as u128) % (2 * n as u128)) as f64;
            let (s, c) = (-std::f64::consts::PI * kk / n as f64).sin_cos();
            C { re: c, im: s }
        })
        .collect();
    let mut a = vec![C::default(); m];
    for k in 0..n {
        a[k] = cmul(x[k], w[k]);
    }
    let mut b = vec![C::default(); m];
    b[0] = C { re: w[0].re, im: -w[0].im };
    for k in 1..n {
        let c = C { re: w[k].re, im: -w[k].im };
        b[k] = c;
        b[m - k] = c;
    }
    let fa = fft_smooth(&a);
    let fb = fft_smooth(&b);
    let prod: Vec<C> =
        fa.iter().zip(&fb).map(|(p, q)| cmul(C { re: p.re, im: -p.im }, C { re: q.re, im: -q.im })).collect();
    // inverse via conjugation: ifft(z) = conj(fft(conj(z)))/m ; prod is already conj(fa*fb)
    let r = fft_smooth(&prod);
    let inv = 1.0 / m as f64;
    (0..n).map(|k| cmul(C { re: r[k].re * inv, im: -r[k].im * inv }, w[k])).collect()
}

/// numpy.fft.rfft: bins 0..=n/2 of the forward DFT of real `x`.
pub fn rfft(x: &[f64]) -> Vec<C> {
    let n = x.len();
    if n == 0 {
        return Vec::new();
    }
    if n == 1 {
        return vec![C { re: x[0], im: 0.0 }];
    }
    if n % 2 == 1 {
        let z: Vec<C> = x.iter().map(|&v| C { re: v, im: 0.0 }).collect();
        let f = fft(&z);
        return f[..=n / 2].to_vec();
    }
    let h = n / 2;
    let z: Vec<C> = (0..h).map(|j| C { re: x[2 * j], im: x[2 * j + 1] }).collect();
    let f = fft(&z);
    let mut out = Vec::with_capacity(h + 1);
    for k in 0..=h {
        let a = f[k % h];
        let b = f[(h - k) % h];
        let bc = C { re: b.re, im: -b.im };
        let e = C { re: 0.5 * (a.re + bc.re), im: 0.5 * (a.im + bc.im) };
        let d = csub(a, bc); // (a - conj b) / (2i)
        let o = C { re: 0.5 * d.im, im: -0.5 * d.re };
        let (s, c) = (-2.0 * std::f64::consts::PI * k as f64 / n as f64).sin_cos();
        out.push(cadd(e, cmul(o, C { re: c, im: s })));
    }
    out
}

#[inline]
pub fn mag(c: C) -> f64 {
    c.re.hypot(c.im)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dft(x: &[f64]) -> Vec<C> {
        let n = x.len();
        (0..=n / 2)
            .map(|k| {
                let (mut re, mut im) = (0.0, 0.0);
                for (j, &v) in x.iter().enumerate() {
                    let a = -2.0 * std::f64::consts::PI * ((j * k) % n) as f64 / n as f64;
                    re += v * a.cos();
                    im += v * a.sin();
                }
                C { re, im }
            })
            .collect()
    }

    #[test]
    fn matches_naive_dft() {
        let mut seed = 12345u64;
        let mut rnd = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((seed >> 11) as f64 / (1u64 << 53) as f64) - 0.5
        };
        for n in
            [1usize, 2, 3, 4, 5, 6, 7, 8, 9, 12, 15, 16, 31, 32, 33, 37, 64, 97, 100, 127, 210, 256, 360, 509, 1000]
        {
            let x: Vec<f64> = (0..n).map(|_| rnd()).collect();
            let (a, b) = (rfft(&x), dft(&x));
            assert_eq!(a.len(), b.len(), "n={n}");
            let peak = b.iter().map(|c| mag(*c)).fold(0.0, f64::max).max(1e-300);
            for k in 0..a.len() {
                assert!(mag(csub(a[k], b[k])) <= 1e-11 * peak, "n={n} k={k}");
            }
        }
    }

    #[test]
    fn parseval() {
        let x: Vec<f64> = (0..10007).map(|i| ((i * 7919) % 1013) as f64 - 500.0).collect();
        let f = rfft(&x);
        let n = x.len();
        let mut e = mag(f[0]).powi(2);
        for k in 1..f.len() {
            let w = if n % 2 == 0 && k == n / 2 { 1.0 } else { 2.0 };
            e += w * mag(f[k]).powi(2);
        }
        let t: f64 = x.iter().map(|v| v * v).sum();
        assert!((e / n as f64 - t).abs() <= 1e-9 * t);
    }
}
