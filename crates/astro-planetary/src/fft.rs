//! A small radix-2 complex FFT (Cooley & Tukey 1965), 1-D and 2-D, for phase correlation on
//! power-of-two windows.

use std::f64::consts::PI;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct C32 {
    pub re: f32,
    pub im: f32,
}

impl C32 {
    pub const ZERO: C32 = C32 { re: 0.0, im: 0.0 };

    #[inline]
    pub fn new(re: f32, im: f32) -> Self {
        Self { re, im }
    }
    #[inline]
    pub fn cmul(self, o: C32) -> C32 {
        C32::new(self.re * o.re - self.im * o.im, self.re * o.im + self.im * o.re)
    }
    #[inline]
    pub fn conj(self) -> C32 {
        C32::new(self.re, -self.im)
    }
    #[inline]
    pub fn norm(self) -> f32 {
        self.re.hypot(self.im)
    }
}

/// Precomputed plan for square `n × n` transforms (`n` a power of two).
#[derive(Clone, Debug)]
pub struct Fft2 {
    n: usize,
    twiddles: Vec<C32>,
    rev: Vec<usize>,
}

impl Fft2 {
    pub fn new(n: usize) -> Self {
        assert!(n.is_power_of_two() && n >= 2, "FFT size must be a power of two");
        let twiddles = (0..n / 2)
            .map(|k| {
                let a = -2.0 * PI * k as f64 / n as f64;
                C32::new(a.cos() as f32, a.sin() as f32)
            })
            .collect();
        let bits = n.trailing_zeros();
        let rev = (0..n).map(|i| i.reverse_bits() >> (usize::BITS - bits)).collect();
        Self { n, twiddles, rev }
    }

    pub fn size(&self) -> usize {
        self.n
    }

    /// In-place 1-D transform of `n` values spaced `stride` apart (`inverse` is unscaled).
    fn fft1(&self, buf: &mut [C32], inverse: bool) {
        let n = self.n;
        for (i, &j) in self.rev.iter().enumerate() {
            if i < j {
                buf.swap(i, j);
            }
        }
        let mut len = 2;
        while len <= n {
            let step = n / len;
            for start in (0..n).step_by(len) {
                for k in 0..len / 2 {
                    let mut w = self.twiddles[k * step];
                    if inverse {
                        w = w.conj();
                    }
                    let a = buf[start + k];
                    let b = buf[start + k + len / 2].cmul(w);
                    buf[start + k] = C32::new(a.re + b.re, a.im + b.im);
                    buf[start + k + len / 2] = C32::new(a.re - b.re, a.im - b.im);
                }
            }
            len <<= 1;
        }
    }

    /// In-place 2-D transform of a row-major `n × n` array. The inverse is scaled by `1/n²`.
    pub fn transform(&self, data: &mut [C32], inverse: bool) {
        let n = self.n;
        assert_eq!(data.len(), n * n);
        for row in data.chunks_exact_mut(n) {
            self.fft1(row, inverse);
        }
        let mut col = vec![C32::ZERO; n];
        for x in 0..n {
            for y in 0..n {
                col[y] = data[y * n + x];
            }
            self.fft1(&mut col, inverse);
            for y in 0..n {
                data[y * n + x] = col[y];
            }
        }
        if inverse {
            let s = 1.0 / (n * n) as f32;
            for v in data.iter_mut() {
                v.re *= s;
                v.im *= s;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forward_inverse_and_dc() {
        let f = Fft2::new(8);
        let orig: Vec<C32> = (0..64).map(|i| C32::new((i as f32 * 0.7).sin(), 0.0)).collect();
        let mut d = orig.clone();
        f.transform(&mut d, false);
        let sum: f32 = orig.iter().map(|c| c.re).sum();
        assert!((d[0].re - sum).abs() < 1e-4);
        f.transform(&mut d, true);
        for (a, b) in d.iter().zip(&orig) {
            assert!((a.re - b.re).abs() < 1e-5 && a.im.abs() < 1e-5);
        }
    }

    #[test]
    fn single_frequency() {
        let n = 16;
        let f = Fft2::new(n);
        let mut d: Vec<C32> = (0..n * n)
            .map(|i| {
                let x = (i % n) as f64;
                C32::new((2.0 * PI * 3.0 * x / n as f64).cos() as f32, 0.0)
            })
            .collect();
        f.transform(&mut d, false);
        assert!((d[3].re - (n * n) as f32 / 2.0).abs() < 1e-2);
        assert!((d[n - 3].re - (n * n) as f32 / 2.0).abs() < 1e-2);
        assert!(d[5].norm() < 1e-2);
    }
}
