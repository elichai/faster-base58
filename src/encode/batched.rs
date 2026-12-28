//! Quadratic encoding with one base-58^10 limb update per seven input bytes.

use super::{bits, min_digits, split_zeros, ten_digits};
use crate::BufferTooSmall;
use crate::common::{ALPHABET, BASE, store_low_le};

/// Input bytes per limb update. `2^56 < BASE`, which [`Limbs::step`] relies on.
const STEP: usize = 7;
const _: () = assert!(BASE < 1 << 59 && (1 << (8 * STEP)) + (1 << 54) < BASE);

/// `floor(2^120 / BASE)`, for [`split`]. Below 2^62.
const RECIP: u64 = ((1u128 << 120) / BASE as u128) as u64;

/// Encodes `input` into `output` and returns the number of bytes written.
///
/// Works in place in `output`: no allocation. Writes nothing past the result.
///
/// # Errors
/// Returns [`BufferTooSmall`] if `output` cannot hold the encoded string.
#[inline]
pub fn encode_batched(input: &[u8], output: &mut [u8]) -> Result<usize, BufferTooSmall> {
    match input {
        [] => return Ok(0),
        [byte] => {
            let value = *byte as usize;
            let len = 1 + usize::from(value >= 58);
            let out = output.get_mut(..len).ok_or(BufferTooSmall)?;
            if value < 58 {
                out[0] = ALPHABET[value];
            } else {
                out[0] = ALPHABET[value / 58];
                out[1] = ALPHABET[value % 58];
            }
            return Ok(len);
        }
        _ => {}
    }
    let (zeros, x) = split_zeros(input);
    encode_parts(zeros, x, output)
}

/// Batched conversion after removing the leading zero bytes.
pub(crate) fn encode_parts(
    zeros: usize,
    x: &[u8],
    output: &mut [u8],
) -> Result<usize, BufferTooSmall> {
    debug_assert_ne!(x.first(), Some(&0));
    if x.is_empty() {
        output.get_mut(..zeros).ok_or(BufferTooSmall)?.fill(b'1');
        return Ok(zeros);
    }
    // The limbs are kept right-aligned below `anchor`, a lower bound on the digit count,
    // so they lie inside the result. See `write`.
    let anchor = min_digits(bits(x));
    let (ones, rest) = output.split_at_mut_checked(zeros).ok_or(BufferTooSmall)?;
    let region = rest.get_mut(..anchor).ok_or(BufferTooSmall)?;
    let mut limbs = Limbs {
        slots: region.as_rchunks_mut::<8>().1,
        len: 0,
        top: 0,
    };
    limbs.feed(x);
    let Limbs { len, top, .. } = limbs;
    let n = write(rest, anchor, len, top)?;
    // Most inputs have no leading zeros, and an empty fill is still a `memset` call.
    if zeros != 0 {
        ones.fill(b'1');
    }
    Ok(zeros + n)
}

/// Feeds a frame without joining its borrowed parts into a temporary allocation.
#[cfg(feature = "check")]
pub(crate) fn encode_segments(
    zeros: usize,
    bits: u64,
    parts: &[&[u8]],
    output: &mut [u8],
) -> Result<usize, BufferTooSmall> {
    let (ones, rest) = output.split_at_mut_checked(zeros).ok_or(BufferTooSmall)?;
    if bits == 0 {
        ones.fill(b'1');
        return Ok(zeros);
    }
    let anchor = min_digits(bits);
    let region = rest.get_mut(..anchor).ok_or(BufferTooSmall)?;
    let mut limbs = Limbs {
        slots: region.as_rchunks_mut::<8>().1,
        len: 0,
        top: 0,
    };
    let significant = parts.iter().map(|part| part.len()).sum::<usize>() - zeros;
    let mut skip = zeros;
    let mut pending = [0u8; 2 * STEP];
    let mut plen = 0;
    let head = significant % STEP;
    let mut want = if head != 0 { head } else { 2 * STEP };
    for &part in parts {
        let drop = skip.min(part.len());
        skip -= drop;
        let mut s = &part[drop..];
        if plen != 0 {
            let take = (want - plen).min(s.len());
            pending[plen..plen + take].copy_from_slice(&s[..take]);
            plen += take;
            s = &s[take..];
            if plen == want {
                limbs.feed(&pending[..want]);
                plen = 0;
                want = 2 * STEP;
            }
        }
        if plen == 0 && s.len() >= want {
            if want != 2 * STEP {
                limbs.feed(&s[..want]);
                s = &s[want..];
                want = 2 * STEP;
            }
            let bulk = s.len() / (2 * STEP) * (2 * STEP);
            if bulk != 0 {
                limbs.feed(&s[..bulk]);
                s = &s[bulk..];
            }
        }
        if !s.is_empty() {
            pending[plen..plen + s.len()].copy_from_slice(s);
            plen += s.len();
        }
    }
    if plen != 0 {
        debug_assert!(plen == STEP || plen == 2 * STEP);
        limbs.feed(&pending[..plen]);
    }
    let Limbs { len, top, .. } = limbs;
    let n = write(rest, anchor, len, top)?;
    if zeros != 0 {
        ones.fill(b'1');
    }
    Ok(zeros + n)
}

/// Writes the digits of the value with `len` limbs right-aligned below `anchor` in `buf`
/// and the top limb `top > 0`. Returns their count.
///
/// The text of a limb is written after the limb is read, top first. With `n <= anchor + 2`
/// digits, limb `i` (least significant first) sits at `anchor - 8 (i + 1)` and its text at
/// `n - 10 (i + 1)`, which can reach only limbs at or above `i`: already read.
#[inline(always)]
fn write(buf: &mut [u8], anchor: usize, len: usize, top: u64) -> Result<usize, BufferTooSmall> {
    let top_digits = ten_digits(top);
    let skip = top_digits.iter().take_while(|&&c| c == b'1').count();
    let n = 10 - skip + 10 * len;
    assert!(n <= anchor + 2, "min_digits is too low");
    let out = buf.get_mut(..n).ok_or(BufferTooSmall)?;
    let mut pos = 10 - skip;
    store_last(&mut out[..pos], top_digits);
    for i in (0..len).rev() {
        let at = anchor - 8 * (i + 1);
        let limb = u64::from_ne_bytes(out[at..at + 8].try_into().unwrap());
        out[pos..pos + 10].copy_from_slice(&ten_digits(limb));
        pos += 10;
    }
    Ok(n)
}

/// Writes the last `out.len()` (1 to 10) bytes of `digits` with fixed-width stores. A
/// variable-length copy compiles to a stack spill and a `memcpy` call.
#[inline(always)]
fn store_last(out: &mut [u8], digits: [u8; 10]) {
    let [d0, d1, low @ ..] = digits;
    let low = u64::from_le_bytes(low);
    let len = out.len();
    debug_assert!((1..=10).contains(&len));
    // The last bytes of a little-endian word are its high bytes.
    if len < 8 {
        store_low_le(out, low >> (8 * (8 - len)));
    } else {
        let (high, rest) = out.split_at_mut(len - 8);
        let first = u64::from(u16::from_le_bytes([d0, d1]));
        store_low_le(high, first >> (8 * (10 - len)));
        rest.copy_from_slice(&low.to_le_bytes());
    }
}

/// Split `y * 2^56 = q * BASE + r` for `y < BASE`. Leave `r` unnormalized so the
/// reciprocal error and the incoming carry share one correction in [`reduce`].
#[inline(always)]
pub(super) fn split(y: u64) -> (u64, u64) {
    // Rounding the reciprocal down loses at most y / 2^64 in the quotient.
    // Flooring the product loses less than one more. Thus
    // 0 <= r < BASE + y * BASE / 2^64 < BASE + 2^54 since BASE < 2^59.
    let q = ((y as u128 * RECIP as u128) >> 64) as u64;
    // The difference fits in u64 even when the two terms wrap.
    let r = (y << 56).wrapping_sub(q.wrapping_mul(BASE));
    (q, r)
}

/// `(t % BASE, t / BASE)` for `t < 2 BASE`.
#[inline(always)]
fn reduce(t: u64) -> (u64, u64) {
    let (d, borrow) = t.overflowing_sub(BASE);
    if borrow { (t, 0) } else { (d, 1) }
}

/// A value in base `BASE`: limb `i` (least significant first) in
/// `slots[slots.len() - 1 - i]` for `i < len`, and the top limb in `top`, non-zero unless
/// the value is zero. Holding the top limb back keeps the stored limbs inside the result.
pub(super) struct Limbs<'a> {
    pub slots: &'a mut [[u8; 8]],
    pub len: usize,
    pub top: u64,
}

// Plain and checked encoding both call these kernels and `write`. Inlining a copy into
// each caller keeps plain-path machine code independent of the `check` feature.
impl Limbs<'_> {
    /// `value = value * 2^(8 x.len()) + x` for big-endian `x`.
    #[inline(always)]
    pub fn feed(&mut self, x: &[u8]) {
        let (head, body) = x.as_rchunks::<STEP>();
        let be = |c: &[u8]| c.iter().fold(0u64, |v, &b| (v << 8) | b as u64);
        if !head.is_empty() {
            self.step(be(head));
        }
        let (pairs, last) = body.as_chunks::<2>();
        for [c1, c2] in pairs {
            self.step2(be(c1), be(c2));
        }
        if let [c] = last {
            self.step(be(c));
        }
    }

    /// `value = value * 2^56 + c` for `c < 2^56`.
    ///
    /// Each limb gives `t = y * 2^56 + carry`, new limb `t % BASE` and carry `t / BASE`.
    /// The carry is below `2^56` (as `t < BASE * 2^56`), so with `(q, r)` from [`split`],
    /// `r + carry < 2 BASE`: one compare finishes the division.
    #[inline(always)]
    fn step(&mut self, c: u64) {
        let cap = self.slots.len();
        // The carry into the next limb is `q + k`.
        let (mut q, mut k) = (c, 0);
        for s in self.slots[cap - self.len..].iter_mut().rev() {
            let (qy, r) = split(u64::from_ne_bytes(*s));
            // `r + q` does not wait for the previous limb's compare.
            let (y, ky) = reduce(r + q + k);
            *s = y.to_ne_bytes();
            (q, k) = (qy, ky);
        }
        self.step_top(q + k);
    }

    /// `value = (value * 2^56 + c1) * 2^56 + c2`.
    ///
    /// The second pass runs one limb behind the first, so the CPU overlaps their carry
    /// chains.
    #[inline(always)]
    fn step2(&mut self, c1: u64, c2: u64) {
        let cap = self.slots.len();
        let l = &mut self.slots[cap - self.len..];
        let Some((last, rest)) = l.split_last_mut() else {
            self.step(c1);
            return self.step(c2);
        };
        // `p` is the previous limb after the first pass only.
        let (q, r) = split(u64::from_ne_bytes(*last));
        let (mut p, mut k1) = reduce(r + c1);
        let (mut q1, mut q2, mut k2) = (q, c2, 0);
        let mut previous = last;
        for current in rest.iter_mut().rev() {
            let (qa, ra) = split(u64::from_ne_bytes(*current));
            let (a, ka) = reduce(ra + q1 + k1);
            let (qb, rb) = split(p);
            let (b, kb) = reduce(rb + q2 + k2);
            *previous = b.to_ne_bytes();
            previous = current;
            (p, q1, k1, q2, k2) = (a, qa, ka, qb, kb);
        }
        let (qb, rb) = split(p);
        let (b, kb) = reduce(rb + q2 + k2);
        *previous = b.to_ne_bytes();
        let mut c2 = qb + kb;
        // The first pass on `top`. If it pushes a limb, the second pass handles it too.
        let (t, ct) = step_limb(self.top, q1 + k1);
        if ct == 0 {
            self.top = t;
        } else {
            let (b, cb) = step_limb(t, c2);
            self.push(b);
            (self.top, c2) = (ct, cb);
        }
        self.step_top(c2);
    }

    /// `top = top * 2^56 + c`, pushing the low limb if it overflows.
    #[inline(always)]
    fn step_top(&mut self, c: u64) {
        let (t, ct) = step_limb(self.top, c);
        self.top = t;
        if ct != 0 {
            self.push(t);
            self.top = ct;
        }
    }

    #[inline(always)]
    fn push(&mut self, limb: u64) {
        let i = self.slots.len() - 1 - self.len;
        self.slots[i] = limb.to_ne_bytes();
        self.len += 1;
    }
}

/// `(y * 2^56 + c) % BASE` and the carry `(y * 2^56 + c) / BASE < 2^56`.
#[inline(always)]
fn step_limb(y: u64, c: u64) -> (u64, u64) {
    let (q, r) = split(y);
    let (t, k) = reduce(r + c);
    (t, q + k)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand_xoshiro::Xoshiro256PlusPlus;
    use rand_xoshiro::rand_core::{Rng, SeedableRng};

    #[test]
    fn step_limb_matches_division_at_correction_boundaries() {
        const SHIFT: u64 = 1 << 56;
        // At nonzero multiples of 29^10 the estimate leaves a full BASE
        // to correct. Five steps later, 5*SHIFT < BASE < 6*SHIFT, so
        // a legal incoming carry can cross the next boundary.
        for multiple in 0..=1024 {
            let center = multiple * 29u64.pow(10);
            for y in [center.saturating_sub(1), center, center + 1, center + 5] {
                if y >= BASE {
                    continue;
                }
                let product = y as u128 * SHIFT as u128;
                let boundary = BASE - (product % BASE as u128) as u64;
                for c in [0, 1, SHIFT - 1, boundary - 1, boundary] {
                    if c < SHIFT {
                        let n = product + c as u128;
                        let expected = ((n % BASE as u128) as u64, (n / BASE as u128) as u64);
                        assert_eq!(step_limb(y, c), expected, "y={y}, carry={c}");
                    }
                }
            }
        }
    }

    #[test]
    fn paired_update_matches_sequential() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(73);
        for len in 0..=9 {
            for top in [0, 1, BASE - 1] {
                for c1 in [0, 1, (1 << 56) - 1] {
                    for c2 in [0, 1, (1 << 56) - 1] {
                        let mut paired = core::array::from_fn::<_, 11, _>(|_| {
                            (rng.next_u64() % BASE).to_ne_bytes()
                        });
                        let mut sequential = paired;
                        let mut p = Limbs {
                            slots: &mut paired,
                            len,
                            top,
                        };
                        let mut s = Limbs {
                            slots: &mut sequential,
                            len,
                            top,
                        };
                        p.step2(c1, c2);
                        s.step(c1);
                        s.step(c2);
                        assert_eq!((p.len, p.top), (s.len, s.top), "len {len}");
                        assert_eq!(paired, sequential, "len {len}");
                    }
                }
            }
        }
    }

    #[test]
    fn store_last_writes_only_its_bytes() {
        let digits = *b"0123456789";
        for len in 1..=10 {
            let mut buf = [0xA5; 12];
            store_last(&mut buf[1..1 + len], digits);
            assert_eq!(buf[1..1 + len], digits[10 - len..], "len {len}");
            assert_eq!(buf[0], 0xA5);
            assert!(buf[1 + len..].iter().all(|&b| b == 0xA5), "len {len}");
        }
    }

    #[cfg(feature = "check")]
    #[test]
    fn encode_segments_matches_contiguous_exhaustively() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x5E6_0001);
        let max_payload = 4 * 2 * STEP;
        let mut payload = [0u8; 4 * 2 * STEP];
        let mut joined = [0u8; 1 + 4 * 2 * STEP + 4];
        let mut want = [0u8; 128];
        let mut got = [0u8; 128];

        let sums: [[u8; 4]; 4] = [
            [0, 0, 0, 0],
            [0, 0, 0, 1],
            [0, 1, 2, 3],
            [0xFF, 0xFE, 0xFD, 0xFC],
        ];
        for len in 0..=max_payload {
            rng.fill_bytes(&mut payload[..len]);
            for byte in &mut payload[..len] {
                if *byte == 0 {
                    *byte = 1;
                }
            }
            // Zero-prefix lengths inside the payload: 0, 1, STEP-1, STEP, STEP+1,
            // 2*STEP, len-1, len.
            let mut zero_counts = [
                0,
                1,
                STEP - 1,
                STEP,
                STEP + 1,
                2 * STEP,
                len.saturating_sub(1),
                len,
            ];
            zero_counts.sort_unstable();
            let mut prev_z = usize::MAX;
            for payload_zeros in zero_counts {
                if payload_zeros > len || payload_zeros == prev_z {
                    continue;
                }
                prev_z = payload_zeros;
                let mut data = [0u8; 4 * 2 * STEP];
                data[payload_zeros..len].copy_from_slice(&payload[payload_zeros..len]);
                for version in [None, Some(0), Some(0x42)] {
                    for sum in sums {
                        let parts = [version.as_slice(), &data[..len], sum.as_slice()];
                        let mut total = 0;
                        for part in parts {
                            joined[total..total + part.len()].copy_from_slice(part);
                            total += part.len();
                        }
                        let frame = &joined[..total];
                        let (zeros, rest) = split_zeros(frame);
                        let frame_bits = if rest.is_empty() { 0 } else { bits(rest) };
                        let want_len = encode_batched(frame, &mut want).unwrap();

                        // Exact buffer, plus untouched sentinels on both sides.
                        got.fill(0xA5);
                        let got_len =
                            encode_segments(zeros, frame_bits, &parts, &mut got[1..1 + want_len])
                                .unwrap();
                        assert_eq!(got_len, want_len);
                        assert_eq!(&got[1..1 + got_len], &want[..want_len]);
                        assert_eq!(got[0], 0xA5);
                        assert!(got[1 + want_len..].iter().all(|&b| b == 0xA5));

                        // Oversized buffer leaves tail untouched.
                        got.fill(0x5A);
                        let got_len = encode_segments(
                            zeros,
                            frame_bits,
                            &parts,
                            &mut got[1..1 + want_len + 7],
                        )
                        .unwrap();
                        assert_eq!(got_len, want_len);
                        assert_eq!(&got[1..1 + got_len], &want[..want_len]);
                        assert_eq!(got[0], 0x5A);
                        assert!(got[1 + want_len..].iter().all(|&b| b == 0x5A));

                        // One byte too small returns BufferTooSmall.
                        if want_len > 0 {
                            assert_eq!(
                                encode_segments(
                                    zeros,
                                    frame_bits,
                                    &parts,
                                    &mut got[..want_len - 1]
                                ),
                                Err(BufferTooSmall)
                            );
                        }
                    }
                }
            }
        }
    }
}

#[cfg(kani)]
mod verification {
    use super::*;

    #[kani::proof]
    fn encode_batched_split_is_exact() {
        let y: u64 = kani::any();
        kani::assume(y < BASE);
        let (q, r) = split(y);
        assert!(r < BASE + (1 << 54));
        let (r, k) = reduce(r);
        assert!(r < BASE);
        assert_eq!(
            (q + k) as u128 * BASE as u128 + r as u128,
            (y as u128) << 56
        );
    }

    #[kani::proof]
    fn encode_batched_reduce_is_exact() {
        let t: u64 = kani::any();
        kani::assume(t < 2 * BASE);
        let (r, q) = reduce(t);
        assert!(r < BASE && q <= 1);
        assert_eq!(q * BASE + r, t);
    }

    #[kani::proof]
    fn encode_batched_step_limb_is_exact() {
        let (y, c): (u64, u64) = kani::any();
        kani::assume(y < BASE && c < 1 << 56);
        let (r, q) = step_limb(y, c);
        assert!(r < BASE && q < 1 << 56);
        assert_eq!(
            q as u128 * BASE as u128 + r as u128,
            ((y as u128) << 56) + c as u128
        );
    }
}
