//! The transform kernels with AVX-512F intrinsics, sixteen `i32` lanes per vector.
//!
//! Each computes exactly what its `portable.rs` counterpart computes, bit for bit. AVX-512
//! has no 32-bit high multiply, so [`mont`] and [`reduce`] multiply the even and the odd
//! lanes into 64-bit products (`vpmuldq`) and keep the halves they need. The stages with
//! `h <= 16` run on blocks of 32 values in two registers, regrouped between stages by
//! `vpermt2d` (see [`regroup`]); the other stages run two per pass. The forward transform
//! works on pairs of independent vectors throughout (`[V; 2]`).
//!
//! The code is written against [`V16`]: `__m512i` on x86-64, and an emulation in tests
//! that checks the arithmetic and the regrouping on any CPU, so tests build this module
//! on every target.

use super::crt::GARNER;
use super::portable::{self, L1_BLOCK, inv_idx, reduces_x};
use super::tables::{PRIMES, Prime, S, Twiddles};

/// [`super::Kernels`] with the transforms and pointwise products written here, the rest
/// from [`super::x86::avx512_with`], when this CPU has AVX-512F.
#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
pub(crate) fn kernels() -> Option<super::Kernels> {
    if !crate::cpu::avx512f() {
        return None;
    }
    // SAFETY: the AVX-512F check above succeeded.
    Some(unsafe {
        super::x86::avx512_with(
            |a, p, t| z::forward(a, p, t),
            |a, p, t| z::forward_nega(a, p, t),
            |a, p, t| z::inverse(a, p, t),
            |a, p, t| z::inverse_nega(a, p, t),
            |a, b, p| z::pointwise(a, b, p),
            |a, p| z::square(a, p),
        )
    })
}

/// Sixteen `i32` lanes, or eight `i64` ones for the 64-bit operations. For `__m512i` the
/// CPU must have AVX-512F: creating a value is `unsafe` with that contract, so holding one
/// proves it and the other methods are safe.
trait V16: Copy {
    unsafe fn splat(x: i32) -> Self;
    unsafe fn splat64(x: i64) -> Self;
    unsafe fn from_array(x: [i32; 16]) -> Self;
    /// Also requires 16 readable lanes at `p`.
    unsafe fn load(p: *const i32) -> Self;
    /// Load 8 readable lanes at `p` into lanes `0..8` (upper lanes unspecified/zero).
    unsafe fn load8(p: *const i32) -> Self;
    /// Load 4 readable lanes at `p` into lanes `0..4` (upper lanes unspecified/zero).
    unsafe fn load4(p: *const i32) -> Self;
    /// Requires 16 writable lanes at `p`.
    unsafe fn store(self, p: *mut i32);
    fn add(self, b: Self) -> Self;
    fn sub(self, b: Self) -> Self;
    /// The low 32 bits of the products.
    fn mullo(self, b: Self) -> Self;
    /// The products of the even lanes as `i64` lanes: lane `i` is `self[2 i] b[2 i]`.
    fn mul_even(self, b: Self) -> Self;
    fn add64(self, b: Self) -> Self;
    fn sub64(self, b: Self) -> Self;
    /// The `i64` lanes shifted right by `N`, arithmetically.
    fn sra64<const N: u32>(self) -> Self;
    /// The odd lanes moved to the even ones: the `i64` lanes shifted right by 32.
    fn odd(self) -> Self;
    /// The even lanes of `self` and the odd lanes of `odd`.
    fn blend(self, odd: Self) -> Self;
    /// The high halves of the `i64` lanes of `self`, then of `odd`: lane `2 i` is
    /// `self[2 i + 1]`, lane `2 i + 1` is `odd[2 i + 1]`.
    fn highs(self, odd: Self) -> Self;
    /// Lane `i` is lane `idx[i] % 16` of `self`.
    fn permute(self, idx: Self) -> Self;
    /// Lane `i` is lane `idx[i] % 32` of `self` followed by `b`.
    fn permute2(self, idx: Self, b: Self) -> Self;
    /// The lane minima as unsigned values.
    fn min_u32(self, b: Self) -> Self;
    /// Blend lanes from `self` (where bit `i` of `MASK` is 0) and `b` (where bit `i` is 1).
    fn mask_blend<const MASK: u16>(self, b: Self) -> Self;
    /// Maps `(-q, q)` to `[-h, h]` where `h = q / 2` and `neg_h = -h`.
    fn balance(self, q: Self, h: Self, neg_h: Self) -> Self;
    /// Out-of-line factored-chunk forward loop holding the 16 KiB `local` twiddle buffer
    /// off the hot [`forward_v`] stack frame.
    unsafe fn forward_factored_chunks(
        a: &mut [i32],
        start_k: usize,
        h: usize,
        base: usize,
        stage: u32,
        p: Prime,
        tw: &Twiddles,
    ) where
        Self: Sized;
    /// Out-of-line factored-chunk inverse loop holding the 16 KiB `local` twiddle buffer
    /// off the hot [`inverse_v`] stack frame.
    unsafe fn inverse_factored_chunks(
        a: &mut [i32],
        start_k: usize,
        chunk_size: usize,
        top_base: usize,
        shift16: u32,
        p: Prime,
        tw: &Twiddles,
    ) where
        Self: Sized;
}

/// Two vectors as one, each operation applied to each in turn, so that code on them lists
/// the steps of two independent computations together. On Zen 5 a forward transform that
/// did one butterfly after the other took 1.33-1.55x as long with default flags as with
/// `-C target-cpu=native`: the same instructions, in another order. On pairs
/// ([`forward_v`]) the two builds are within 3% of each other, and both faster.
///
/// Code on vectors here uses no closures and no `core` array or iterator adapters: those
/// are separate functions without the kernels' target features, so a copy that LLVM keeps
/// out of line calls each intrinsic in it.
impl<V: V16> V16 for [V; 2] {
    #[inline(always)]
    unsafe fn splat(x: i32) -> Self {
        // SAFETY: the caller permits V creation; both elements use that same V.
        [unsafe { V::splat(x) }; 2]
    }
    #[inline(always)]
    unsafe fn splat64(x: i64) -> Self {
        // SAFETY: the caller permits V creation; both elements use that same V.
        [unsafe { V::splat64(x) }; 2]
    }
    /// The same lanes in each vector.
    #[inline(always)]
    unsafe fn from_array(x: [i32; 16]) -> Self {
        // SAFETY: the caller permits V creation; both elements use that same V.
        [unsafe { V::from_array(x) }; 2]
    }
    /// Two vectors one after the other.
    #[inline(always)]
    unsafe fn load(p: *const i32) -> Self {
        // SAFETY: the caller provides 32 readable lanes and permits V creation.
        unsafe { [V::load(p), V::load(p.add(16))] }
    }
    #[inline(always)]
    unsafe fn load8(p: *const i32) -> Self {
        // SAFETY: the caller provides 16 readable lanes and permits V creation.
        unsafe { [V::load8(p), V::load8(p.add(8))] }
    }
    #[inline(always)]
    unsafe fn load4(p: *const i32) -> Self {
        // SAFETY: the caller provides 8 readable lanes and permits V creation.
        unsafe { [V::load4(p), V::load4(p.add(4))] }
    }
    #[inline(always)]
    unsafe fn store(self, p: *mut i32) {
        // SAFETY: the caller provides 32 writable lanes.
        unsafe {
            self[0].store(p);
            self[1].store(p.add(16));
        }
    }
    #[inline(always)]
    fn add(self, b: Self) -> Self {
        [self[0].add(b[0]), self[1].add(b[1])]
    }
    #[inline(always)]
    fn sub(self, b: Self) -> Self {
        [self[0].sub(b[0]), self[1].sub(b[1])]
    }
    #[inline(always)]
    fn mullo(self, b: Self) -> Self {
        [self[0].mullo(b[0]), self[1].mullo(b[1])]
    }
    #[inline(always)]
    fn mul_even(self, b: Self) -> Self {
        [self[0].mul_even(b[0]), self[1].mul_even(b[1])]
    }
    #[inline(always)]
    fn add64(self, b: Self) -> Self {
        [self[0].add64(b[0]), self[1].add64(b[1])]
    }
    #[inline(always)]
    fn sub64(self, b: Self) -> Self {
        [self[0].sub64(b[0]), self[1].sub64(b[1])]
    }
    #[inline(always)]
    fn sra64<const N: u32>(self) -> Self {
        [self[0].sra64::<N>(), self[1].sra64::<N>()]
    }
    #[inline(always)]
    fn odd(self) -> Self {
        [self[0].odd(), self[1].odd()]
    }
    #[inline(always)]
    fn blend(self, odd: Self) -> Self {
        [self[0].blend(odd[0]), self[1].blend(odd[1])]
    }
    #[inline(always)]
    fn highs(self, odd: Self) -> Self {
        [self[0].highs(odd[0]), self[1].highs(odd[1])]
    }
    #[inline(always)]
    fn permute(self, idx: Self) -> Self {
        [self[0].permute(idx[0]), self[1].permute(idx[1])]
    }
    #[inline(always)]
    fn permute2(self, idx: Self, b: Self) -> Self {
        [
            self[0].permute2(idx[0], b[0]),
            self[1].permute2(idx[1], b[1]),
        ]
    }
    #[inline(always)]
    fn min_u32(self, b: Self) -> Self {
        [self[0].min_u32(b[0]), self[1].min_u32(b[1])]
    }
    #[inline(always)]
    fn mask_blend<const MASK: u16>(self, b: Self) -> Self {
        [
            self[0].mask_blend::<MASK>(b[0]),
            self[1].mask_blend::<MASK>(b[1]),
        ]
    }
    #[inline(always)]
    fn balance(self, q: Self, h: Self, neg_h: Self) -> Self {
        [
            self[0].balance(q[0], h[0], neg_h[0]),
            self[1].balance(q[1], h[1], neg_h[1]),
        ]
    }
    unsafe fn forward_factored_chunks(
        _a: &mut [i32],
        _start_k: usize,
        _h: usize,
        _base: usize,
        _stage: u32,
        _p: Prime,
        _tw: &Twiddles,
    ) {
        unreachable!("factored chunk loops dispatch on V, not [V; 2]")
    }
    unsafe fn inverse_factored_chunks(
        _a: &mut [i32],
        _start_k: usize,
        _chunk_size: usize,
        _top_base: usize,
        _shift16: u32,
        _p: Prime,
        _tw: &Twiddles,
    ) {
        unreachable!("factored chunk loops dispatch on V, not [V; 2]")
    }
}

/// The constants of one prime.
#[derive(Clone, Copy)]
struct Consts<V> {
    q: V,
    qinv: V,
    v: V,
    /// `2^(30 + S)`, which rounds [`reduce`]'s quotient.
    round: V,
}

impl<V: V16> Consts<V> {
    /// Safety: `V` values may be created.
    #[inline(always)]
    unsafe fn new(p: Prime) -> Self {
        // SAFETY: the caller permits creation of V constants.
        unsafe {
            Consts {
                q: V::splat(p.q),
                qinv: V::splat(p.qinv),
                v: V::splat(p.v),
                round: V::splat64(1 << (30 + S)),
            }
        }
    }
}

/// [`Prime::reduce`]. Its quotient `round(floor(x v / 2^31) / 2^S)` is
/// `floor((x v + 2^(30 + S)) / 2^(31 + S))`: adding less than one to `x v / 2^31` before
/// the outer floor changes nothing. So it is the low half of an even lane's product shifted
/// by `31 + S`, and the high half of an odd lane's shifted by `S - 1`.
#[inline(always)]
fn reduce<V: V16>(x: V, c: &Consts<V>) -> V {
    let even = x.mul_even(c.v).add64(c.round).sra64::<{ 31 + S as u32 }>();
    let odd = x
        .odd()
        .mul_even(c.v)
        .add64(c.round)
        .sra64::<{ S as u32 - 1 }>();
    x.sub(even.blend(odd).mullo(c.q))
}

/// [`Prime::mont`]: `(a w - m q) / 2^32` is exact in 64 bits, and its high half is the
/// result.
#[inline(always)]
fn mont<V: V16>(a: V, w: V, wq: V, q: V) -> V {
    let m = a.mullo(wq);
    let even = a.mul_even(w).sub64(m.mul_even(q));
    let odd = a.odd().mul_even(w.odd()).sub64(m.odd().mul_even(q));
    even.highs(odd)
}

/// [`mont`] when every adjacent even/odd lane pair of `w` is equal (`w[2 i] == w[2 i + 1]`,
/// including splatted twiddles and `h >= 2` block twiddles), skipping `w.odd()`.
#[inline(always)]
fn mont_paired<V: V16>(a: V, w: V, wq: V, q: V) -> V {
    let m = a.mullo(wq);
    let even = a.mul_even(w).sub64(m.mul_even(q));
    let odd = a.odd().mul_even(w).sub64(m.odd().mul_even(q));
    even.highs(odd)
}

/// A GS inverse butterfly on one vector of pairs with twiddle `w`:
/// `(reduce(u + v), mont(v - u, w, wq))`. `PAIRED` uses [`mont_paired`].
#[inline(always)]
fn gs<V: V16, const PAIRED: bool>((u, v): (V, V), (w, wq): (V, V), c: &Consts<V>) -> (V, V) {
    let d = v.sub(u);
    let p = if PAIRED {
        mont_paired(d, w, wq, c.q)
    } else {
        mont(d, w, wq, c.q)
    };
    (reduce(u.add(v), c), p)
}

/// A GS inverse butterfly with `w = 1`: `(reduce(u + v), reduce(u - v))`.
#[inline(always)]
fn gs1<V: V16>((u, v): (V, V), c: &Consts<V>) -> (V, V) {
    (reduce(u.add(v), c), reduce(u.sub(v), c))
}

/// A CT forward butterfly on one vector of pairs: `RX` reduces `x` first, `LAST` the
/// outputs (`portable::reduces_x`), and `PAIRED` uses [`mont_paired`].
#[inline(always)]
fn ct<V: V16, const RX: bool, const LAST: bool, const PAIRED: bool>(
    (x, y): (V, V),
    (w, wq): (V, V),
    c: &Consts<V>,
) -> (V, V) {
    let t = if PAIRED {
        mont_paired(y, w, wq, c.q)
    } else {
        mont(y, w, wq, c.q)
    };
    let x = if RX { reduce(x, c) } else { x };
    let (s, d) = (x.add(t), x.sub(t));
    if LAST {
        (reduce(s, c), reduce(d, c))
    } else {
        (s, d)
    }
}

/// A CT forward butterfly with `w = 1`: `RX` reduces both inputs first, `LAST` the outputs.
#[inline(always)]
fn ct1<V: V16, const RX: bool, const LAST: bool>((x, y): (V, V), c: &Consts<V>) -> (V, V) {
    let x = if RX { reduce(x, c) } else { x };
    let y = if RX { reduce(y, c) } else { y };
    let (s, d) = (x.add(y), x.sub(y));
    if LAST {
        (reduce(s, c), reduce(d, c))
    } else {
        (s, d)
    }
}

// A block of 32 values sits in two registers in "layout h", for h = 1, 2, 4, 8, 16: the
// first holds the positions whose bit h is clear, in order, the second their partners in
// a stage of distance h. Layout 16 is the natural order.

/// The position of lane `i` of the first register of layout `h`.
const fn first(i: usize, h: usize) -> usize {
    (i & (h - 1)) | ((i & !(h - 1)) << 1)
}

/// The lane of the two registers (0 to 31) that holds position `pos` in layout `h`.
const fn lane(pos: usize, h: usize) -> usize {
    16 * (pos & h != 0) as usize + ((pos & (h - 1)) | ((pos >> 1) & !(h - 1)))
}

/// [`V16::permute2`] indices from layout `from` to the two registers of layout `to`.
const fn regroup(from: usize, to: usize) -> [[i32; 16]; 2] {
    let mut idx = [[0; 16]; 2];
    let mut i = 0;
    while i < 16 {
        idx[0][i] = lane(first(i, to), from) as i32;
        idx[1][i] = lane(first(i, to) + to, from) as i32;
        i += 1;
    }
    idx
}

/// The forward block's regroupings: after the stages `h = 16, 8, 4, 2`, then back to the
/// natural order after `h = 1`.
const FORWARD: [[[i32; 16]; 2]; 5] = [
    regroup(16, 8),
    regroup(8, 4),
    regroup(4, 2),
    regroup(2, 1),
    regroup(1, 16),
];

/// The inverse block's: from the natural order to layout 1, then after the stages
/// `h = 1, 2, 4, 8`.
const INVERSE: [[[i32; 16]; 2]; 5] = [
    regroup(16, 1),
    regroup(1, 2),
    regroup(2, 4),
    regroup(4, 8),
    regroup(8, 16),
];

/// Both index vectors of a regrouping. Safety: `V` values may be created.
#[inline(always)]
unsafe fn vectors<V: V16>([a, b]: &[[i32; 16]; 2]) -> (V, V) {
    // SAFETY: the caller permits V creation.
    unsafe { (V::from_array(*a), V::from_array(*b)) }
}

/// [`V16::permute2`] of `x` and `y` by both index vectors.
#[inline(always)]
fn regroup2<V: V16>((x, y): (V, V), (i, j): (V, V)) -> (V, V) {
    (x.permute2(i, y), x.permute2(j, y))
}

/// The five regrouping index pairs for a 32-element in-register block.
struct Regroups<V> {
    idx: [(V, V); 5],
}

impl<V: V16> Regroups<V> {
    /// Safety: `V` values may be created.
    #[inline(always)]
    unsafe fn new(idx: &[[[i32; 16]; 2]; 5]) -> Self {
        // SAFETY: the caller permits V creation.
        unsafe {
            Regroups {
                idx: [
                    vectors(&idx[0]),
                    vectors(&idx[1]),
                    vectors(&idx[2]),
                    vectors(&idx[3]),
                    vectors(&idx[4]),
                ],
            }
        }
    }
}

/// Splat a scalar twiddle and its companion. Safety: `V` values may be created.
#[inline(always)]
unsafe fn splat_tw<V: V16>(w: i32, p: Prime) -> (V, V) {
    // SAFETY: the caller permits V creation.
    unsafe { (V::splat(w), V::splat(p.wq(w))) }
}

/// Two (vector, companion) twiddle pairs as one for `[V; 2]`.
#[inline(always)]
fn both<V: V16>((a, aq): (V, V), (b, bq): (V, V)) -> ([V; 2], [V; 2]) {
    ([a, b], [aq, bq])
}

/// Permutation indices expanding 4 and 8 contiguous CT twiddles into 16 lanes.
const DUP4: [i32; 16] = [0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3];
const DUP2: [i32; 16] = [0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7];

/// Permutation indices reversing and expanding 16, 8, and 4 contiguous GS twiddles.
const REV1: [i32; 16] = [15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1, 0];
const REV2: [i32; 16] = [7, 7, 6, 6, 5, 5, 4, 4, 3, 3, 2, 2, 1, 1, 0, 0];
const REV4: [i32; 16] = [3, 3, 3, 3, 2, 2, 2, 2, 1, 1, 1, 1, 0, 0, 0, 0];

struct FwdPerms<V> {
    dup4: V,
    dup2: V,
}

impl<V: V16> FwdPerms<V> {
    /// Safety: `V` values may be created.
    #[inline(always)]
    unsafe fn new() -> Self {
        // SAFETY: the caller permits V creation.
        unsafe {
            FwdPerms {
                dup4: V::from_array(DUP4),
                dup2: V::from_array(DUP2),
            }
        }
    }
}

struct InvPerms<V> {
    rev1: V,
    rev2: V,
    rev4: V,
}

impl<V: V16> InvPerms<V> {
    /// Safety: `V` values may be created.
    #[inline(always)]
    unsafe fn new() -> Self {
        // SAFETY: the caller permits V creation.
        unsafe {
            InvPerms {
                rev1: V::from_array(REV1),
                rev2: V::from_array(REV2),
                rev4: V::from_array(REV4),
            }
        }
    }
}

/// CT block twiddle vector for `h = 8` on one 32-element block `b16`.
/// Safety: `V` values may be created; `2 * b16 + 1 < zeta.len()`.
#[inline(always)]
unsafe fn ct_tw8<V: V16>(zeta: *const i32, b16: usize, qinv: V) -> (V, V) {
    // SAFETY: caller guarantees `2 * b16 + 1` is readable and V creation is permitted.
    let w = unsafe {
        let a = V::splat(*zeta.add(2 * b16));
        let b = V::splat(*zeta.add(2 * b16 + 1));
        a.mask_blend::<0xFF00>(b)
    };
    (w, w.mullo(qinv))
}

/// CT block twiddle vector for `h = 4` on one 32-element block `b16`.
/// Safety: `V` values may be created; `4 * b16 + 4 <= zeta.len()`.
#[inline(always)]
unsafe fn ct_tw4<V: V16>(zeta: *const i32, b16: usize, dup4: V, qinv: V) -> (V, V) {
    // SAFETY: caller guarantees 4 readable entries at `4 * b16` and V creation.
    let w = unsafe { V::load4(zeta.add(4 * b16)) }.permute(dup4);
    (w, w.mullo(qinv))
}

/// CT block twiddle vector for `h = 2` on one 32-element block `b16`.
/// Safety: `V` values may be created; `8 * b16 + 8 <= zeta.len()`.
#[inline(always)]
unsafe fn ct_tw2<V: V16>(zeta: *const i32, b16: usize, dup2: V, qinv: V) -> (V, V) {
    // SAFETY: caller guarantees 8 readable entries at `8 * b16` and V creation.
    let w = unsafe { V::load8(zeta.add(8 * b16)) }.permute(dup2);
    (w, w.mullo(qinv))
}

/// CT block twiddle vector for `h = 1` on one 32-element block `b16`.
/// Safety: `V` values may be created; `16 * b16 + 16 <= zeta.len()`.
#[inline(always)]
unsafe fn ct_tw1<V: V16>(zeta: *const i32, b16: usize, qinv: V) -> (V, V) {
    // SAFETY: caller guarantees 16 readable entries at `16 * b16` and V creation.
    let w = unsafe { V::load(zeta.add(16 * b16)) };
    (w, w.mullo(qinv))
}

/// GS block twiddle vector for `h = 1` on one 32-element block whose inverse block index is
/// `ib = inv_idx(b16)` (`b16 >= 1`): `inv_idx(16 * b16) - 15 == 16 * ib`.
/// Safety: `V` values may be created; `16 * ib + 16 <= zeta.len()`.
#[inline(always)]
unsafe fn gs_tw1<V: V16>(zeta: *const i32, ib: usize, rev1: V, qinv: V) -> (V, V) {
    // SAFETY: `16 * ib + 16 <= zeta.len()` for all valid `ib = inv_idx(b16)`.
    let w = unsafe { V::load(zeta.add(16 * ib)) }.permute(rev1);
    (w, w.mullo(qinv))
}

/// GS block twiddle vector for `h = 2` on one 32-element block with `ib = inv_idx(b16)`.
/// Safety: `V` values may be created; `8 * ib + 8 <= zeta.len()`.
#[inline(always)]
unsafe fn gs_tw2<V: V16>(zeta: *const i32, ib: usize, rev2: V, qinv: V) -> (V, V) {
    // SAFETY: `8 * ib + 8 <= zeta.len()` for all valid `ib = inv_idx(b16)`.
    let w = unsafe { V::load8(zeta.add(8 * ib)) }.permute(rev2);
    (w, w.mullo(qinv))
}

/// GS block twiddle vector for `h = 4` on one 32-element block with `ib = inv_idx(b16)`.
/// Safety: `V` values may be created; `4 * ib + 4 <= zeta.len()`.
#[inline(always)]
unsafe fn gs_tw4<V: V16>(zeta: *const i32, ib: usize, rev4: V, qinv: V) -> (V, V) {
    // SAFETY: `4 * ib + 4 <= zeta.len()` for all valid `ib = inv_idx(b16)`.
    let w = unsafe { V::load4(zeta.add(4 * ib)) }.permute(rev4);
    (w, w.mullo(qinv))
}

/// GS block twiddle vector for `h = 8` on one 32-element block with `ib = inv_idx(b16)`.
/// `inv_idx(2 * b16) == 2 * ib + 1` and `inv_idx(2 * b16 + 1) == 2 * ib`.
/// Safety: `V` values may be created; `2 * ib + 2 <= zeta.len()`.
#[inline(always)]
unsafe fn gs_tw8<V: V16>(zeta: *const i32, ib: usize, qinv: V) -> (V, V) {
    // SAFETY: caller guarantees `2 * ib + 1 < zeta.len()`.
    let w = unsafe {
        let a = V::splat(*zeta.add(2 * ib + 1));
        let b = V::splat(*zeta.add(2 * ib));
        a.mask_blend::<0xFF00>(b)
    };
    (w, w.mullo(qinv))
}

/// Permutation indices for GS inverse block `b16 == 0` (`inv_idx(b)` for `b = 1..16`,
/// lane 0 unused and masked out by `gs_mixed`).
const B0_INV1: [i32; 16] = [0, 1, 3, 2, 7, 6, 5, 4, 15, 14, 13, 12, 11, 10, 9, 8];
const B0_INV2: [i32; 16] = [0, 0, 1, 1, 3, 3, 2, 2, 7, 7, 6, 6, 5, 5, 4, 4];
const B0_INV4: [i32; 16] = [0, 0, 0, 0, 1, 1, 1, 1, 3, 3, 3, 3, 2, 2, 2, 2];

/// Load 16 twiddles for GS inverse stage `h` (`h` in 1, 2, 4, 8) on block `b16 == 0`.
/// Lanes `0..h` are masked out by [`gs_mixed`].
///
/// Safety: `V` values may be created; `zeta` has at least 16 entries.
#[inline(always)]
unsafe fn gs_b0_tw1<V: V16>(zeta: *const i32, qinv: V) -> (V, V) {
    // SAFETY: caller guarantees 16 readable entries at `zeta` and permits V creation.
    let w = unsafe { V::load(zeta).permute(V::from_array(B0_INV1)) };
    (w, w.mullo(qinv))
}

#[inline(always)]
unsafe fn gs_b0_tw2<V: V16>(zeta: *const i32, qinv: V) -> (V, V) {
    // SAFETY: caller guarantees 8 readable entries at `zeta` and permits V creation.
    let w = unsafe { V::load8(zeta).permute(V::from_array(B0_INV2)) };
    (w, w.mullo(qinv))
}

#[inline(always)]
unsafe fn gs_b0_tw4<V: V16>(zeta: *const i32, qinv: V) -> (V, V) {
    // SAFETY: caller guarantees 4 readable entries at `zeta` and permits V creation.
    let w = unsafe { V::load4(zeta).permute(V::from_array(B0_INV4)) };
    (w, w.mullo(qinv))
}

#[inline(always)]
unsafe fn gs_b0_tw8<V: V16>(zeta: *const i32, p: Prime) -> (V, V) {
    // SAFETY: caller guarantees `zeta[1]` is readable and permits V creation.
    unsafe { splat_tw(*zeta.add(1), p) }
}

/// A CT stage on a 32-element block where block 0 (`b == 0`, lanes `0..h`) has `w = 1`
/// (`MASK` has 0 on lanes `0..h` and 1 on lanes `h..16`).
#[inline(always)]
fn ct_mixed<V: V16, const MASK: u16, const RX: bool, const LAST: bool, const PAIRED: bool>(
    (x, y): (V, V),
    (w, wq): (V, V),
    c: &Consts<V>,
) -> (V, V) {
    let x0 = if RX { reduce(x, c) } else { x };
    let y_id = if RX { reduce(y, c) } else { y };
    let y_mul = if PAIRED {
        mont_paired(y, w, wq, c.q)
    } else {
        mont(y, w, wq, c.q)
    };
    let t = y_id.mask_blend::<MASK>(y_mul);
    let (s, d) = (x0.add(t), x0.sub(t));
    if LAST {
        (reduce(s, c), reduce(d, c))
    } else {
        (s, d)
    }
}

/// A GS stage on a 32-element block where block 0 (`b == 0`, lanes `0..h`) has `w = 1`
/// (`MASK` has 0 on lanes `0..h` and 1 on lanes `h..16`).
#[inline(always)]
fn gs_mixed<V: V16, const MASK: u16, const PAIRED: bool>(
    (u, v): (V, V),
    (w, wq): (V, V),
    c: &Consts<V>,
) -> (V, V) {
    let sum = reduce(u.add(v), c);
    let dif_id = reduce(u.sub(v), c);
    let d = v.sub(u);
    let dif_mul = if PAIRED {
        mont_paired(d, w, wq, c.q)
    } else {
        mont(d, w, wq, c.q)
    };
    (sum, dif_id.mask_blend::<MASK>(dif_mul))
}

/// CT forward stages `h = 16, 8, 4, 2, 1` on a single 32-element block at `ptr` with
/// `h = 16` forward block index `b16`. `RX16` is `reduces_x(stage_of_h16)`.
///
/// Safety: `V` values may be created; 32 values at `ptr` are readable and writable, and
/// `zeta` has entries through `16 * b16 + 15`.
#[inline(always)]
unsafe fn forward32<V: V16, const B0: bool, const RX16: bool, const RX8: bool>(
    ptr: *mut i32,
    b16: usize,
    p: Prime,
    zeta: *const i32,
    r: &Regroups<V>,
    perms: &FwdPerms<V>,
    c: &Consts<V>,
) {
    // SAFETY: the caller provides 32 readable lanes and permits V creation.
    let xy = unsafe { (V::load(ptr), V::load(ptr.add(16))) };
    let xy = if B0 {
        ct1::<V, RX16, false>(xy, c)
    } else {
        // SAFETY: `b16` is in bounds of `zeta`.
        let tw16 = unsafe { splat_tw(*zeta.add(b16), p) };
        ct::<V, RX16, false, true>(xy, tw16, c)
    };
    let xy = regroup2(xy, r.idx[0]);
    let xy = if B0 {
        // SAFETY: `zeta[1]` is in bounds (`zeta.len() >= 16`).
        let tw8 = unsafe { splat_tw(*zeta.add(1), p) };
        ct_mixed::<V, 0xFF00, RX8, false, true>(xy, tw8, c)
    } else {
        // SAFETY: `2 * b16 + 1` is in bounds of `zeta`.
        let tw8 = unsafe { ct_tw8(zeta, b16, c.qinv) };
        ct::<V, RX8, false, true>(xy, tw8, c)
    };
    let xy = regroup2(xy, r.idx[1]);
    // SAFETY: `4 * b16 + 4` is in bounds of `zeta`.
    let tw4 = unsafe { ct_tw4(zeta, b16, perms.dup4, c.qinv) };
    let xy = if B0 {
        ct_mixed::<V, 0xFFF0, RX16, false, true>(xy, tw4, c)
    } else {
        ct::<V, RX16, false, true>(xy, tw4, c)
    };
    let xy = regroup2(xy, r.idx[2]);
    // SAFETY: `8 * b16 + 8` is in bounds of `zeta`.
    let tw2 = unsafe { ct_tw2(zeta, b16, perms.dup2, c.qinv) };
    let xy = if B0 {
        ct_mixed::<V, 0xFFFC, RX8, false, true>(xy, tw2, c)
    } else {
        ct::<V, RX8, false, true>(xy, tw2, c)
    };
    let xy = regroup2(xy, r.idx[3]);
    // SAFETY: `16 * b16 + 16` is in bounds of `zeta`.
    let tw1 = unsafe { ct_tw1(zeta, b16, c.qinv) };
    let xy = if B0 {
        ct_mixed::<V, 0xFFFE, RX16, true, false>(xy, tw1, c)
    } else {
        ct::<V, RX16, true, false>(xy, tw1, c)
    };
    let (x, y) = regroup2(xy, r.idx[4]);
    // SAFETY: the caller provides 32 writable lanes.
    unsafe {
        x.store(ptr);
        y.store(ptr.add(16));
    }
}

/// CT forward stages `h = 16, 8, 4, 2, 1` on two consecutive non-zero 32-element blocks
/// at `ptr` (`b16` and `b16 + 1`) processed as `[V; 2]` pairs.
///
/// Safety: `V` values may be created; 64 values at `ptr` are readable and writable, and
/// `zeta` has entries through `16 * (b16 + 1) + 15`.
#[inline(always)]
#[allow(
    clippy::too_many_arguments,
    reason = "inlined paired 32-element block kernel passes preloaded constants and indices"
)]
unsafe fn forward32_pair<V: V16, const RX16: bool, const RX8: bool>(
    ptr: *mut i32,
    b16: usize,
    p: Prime,
    zeta: *const i32,
    r2: &Regroups<[V; 2]>,
    perms2: &FwdPerms<[V; 2]>,
    c2: &Consts<[V; 2]>,
) {
    // SAFETY: the caller provides 64 readable lanes and permits V creation.
    let (x, y) = unsafe {
        (
            [V::load(ptr), V::load(ptr.add(32))],
            [V::load(ptr.add(16)), V::load(ptr.add(48))],
        )
    };
    // SAFETY: `b16 + 1` is in bounds of `zeta`.
    let tw16 = unsafe { both(splat_tw(*zeta.add(b16), p), splat_tw(*zeta.add(b16 + 1), p)) };
    let xy = ct::<[V; 2], RX16, false, true>((x, y), tw16, c2);
    let xy = regroup2(xy, r2.idx[0]);
    // SAFETY: `2 * (b16 + 1) + 1` is in bounds of `zeta`.
    let tw8 = unsafe {
        let qinv = c2.qinv[0];
        both(ct_tw8(zeta, b16, qinv), ct_tw8(zeta, b16 + 1, qinv))
    };
    let xy = ct::<[V; 2], RX8, false, true>(xy, tw8, c2);
    let xy = regroup2(xy, r2.idx[1]);
    // SAFETY: `4 * b16 + 8` is in bounds of `zeta`.
    let w4 = unsafe { <[V; 2]>::load4(zeta.add(4 * b16)) }.permute(perms2.dup4);
    let xy = ct::<[V; 2], RX16, false, true>(xy, (w4, w4.mullo(c2.qinv)), c2);
    let xy = regroup2(xy, r2.idx[2]);
    // SAFETY: `8 * b16 + 16` is in bounds of `zeta`.
    let w2 = unsafe { <[V; 2]>::load8(zeta.add(8 * b16)) }.permute(perms2.dup2);
    let xy = ct::<[V; 2], RX8, false, true>(xy, (w2, w2.mullo(c2.qinv)), c2);
    let xy = regroup2(xy, r2.idx[3]);
    // SAFETY: `16 * b16 + 32` is in bounds of `zeta`.
    let w1 = unsafe { <[V; 2]>::load(zeta.add(16 * b16)) };
    let xy = ct::<[V; 2], RX16, true, false>(xy, (w1, w1.mullo(c2.qinv)), c2);
    let (x, y) = regroup2(xy, r2.idx[4]);
    // SAFETY: the caller provides 64 writable lanes.
    unsafe {
        x[0].store(ptr);
        x[1].store(ptr.add(32));
        y[0].store(ptr.add(16));
        y[1].store(ptr.add(48));
    }
}

/// GS inverse stages `h = 1, 2, 4, 8, 16` on a single 32-element block at `ptr` with
/// `h = 16` forward block index `b16`.
///
/// Safety: `V` values may be created; 32 values at `ptr` are readable and writable, and
/// `zeta` has entries for `b16`.
#[inline(always)]
unsafe fn inverse32<V: V16, const B0: bool>(
    ptr: *mut i32,
    b16: usize,
    p: Prime,
    zeta: &[i32],
    r: &Regroups<V>,
    perms: &InvPerms<V>,
    c: &Consts<V>,
) {
    let zp = zeta.as_ptr();
    let ib = if B0 { 0 } else { inv_idx(b16) };
    // SAFETY: the caller provides 32 readable lanes and permits V creation.
    let xy = unsafe { (V::load(ptr), V::load(ptr.add(16))) };
    let xy = regroup2(xy, r.idx[0]);
    let xy = if B0 {
        // SAFETY: `zeta.len() >= 16`.
        let tw1 = unsafe { gs_b0_tw1(zp, c.qinv) };
        gs_mixed::<V, 0xFFFE, false>(xy, tw1, c)
    } else {
        // SAFETY: `b16 >= 1`, so `16 * ib + 16 <= zeta.len()`.
        let tw1 = unsafe { gs_tw1(zp, ib, perms.rev1, c.qinv) };
        gs::<V, false>(xy, tw1, c)
    };
    let xy = regroup2(xy, r.idx[1]);
    let xy = if B0 {
        // SAFETY: `zeta.len() >= 16`.
        let tw2 = unsafe { gs_b0_tw2(zp, c.qinv) };
        gs_mixed::<V, 0xFFFC, true>(xy, tw2, c)
    } else {
        // SAFETY: `b16 >= 1`, so `8 * ib + 8 <= zeta.len()`.
        let tw2 = unsafe { gs_tw2(zp, ib, perms.rev2, c.qinv) };
        gs::<V, true>(xy, tw2, c)
    };
    let xy = regroup2(xy, r.idx[2]);
    let xy = if B0 {
        // SAFETY: `zeta.len() >= 16`.
        let tw4 = unsafe { gs_b0_tw4(zp, c.qinv) };
        gs_mixed::<V, 0xFFF0, true>(xy, tw4, c)
    } else {
        // SAFETY: `b16 >= 1`, so `4 * ib + 4 <= zeta.len()`.
        let tw4 = unsafe { gs_tw4(zp, ib, perms.rev4, c.qinv) };
        gs::<V, true>(xy, tw4, c)
    };
    let xy = regroup2(xy, r.idx[3]);
    let xy = if B0 {
        // SAFETY: `zeta.len() >= 16`.
        let tw8 = unsafe { gs_b0_tw8(zp, p) };
        gs_mixed::<V, 0xFF00, true>(xy, tw8, c)
    } else {
        // SAFETY: `b16 >= 1`, so `2 * ib + 2 <= zeta.len()`.
        let tw8 = unsafe { gs_tw8(zp, ib, c.qinv) };
        gs::<V, true>(xy, tw8, c)
    };
    let xy = regroup2(xy, r.idx[4]);
    let (x, y) = if B0 {
        gs1(xy, c)
    } else {
        // SAFETY: the caller permits V creation; `ib < zeta.len()`.
        let tw16 = unsafe { splat_tw(*zp.add(ib), p) };
        gs::<V, true>(xy, tw16, c)
    };
    // SAFETY: the caller provides 32 writable lanes.
    unsafe {
        x.store(ptr);
        y.store(ptr.add(16));
    }
}

/// GS inverse stages `h = 1, 2, 4, 8, 16` on two consecutive non-zero 32-element blocks
/// at `ptr` (`b16` and `b16 + 1`, both `>= 1`) processed as `[V; 2]` pairs.
///
/// Safety: `V` values may be created; 64 values at `ptr` are readable and writable,
/// `b16 >= 1`, and `zeta` has entries for `b16 + 1`.
#[inline(always)]
#[allow(
    clippy::too_many_arguments,
    reason = "inlined paired 32-element block kernel passes preloaded constants and indices"
)]
unsafe fn inverse32_pair<V: V16>(
    ptr: *mut i32,
    b16: usize,
    p: Prime,
    zeta: *const i32,
    r2: &Regroups<[V; 2]>,
    perms2: &InvPerms<[V; 2]>,
    c2: &Consts<[V; 2]>,
) {
    let qinv = c2.qinv[0];
    let ib0 = inv_idx(b16);
    let ib1 = inv_idx(b16 + 1);
    // SAFETY: the caller provides 64 readable lanes and permits V creation.
    let (x, y) = unsafe {
        (
            [V::load(ptr), V::load(ptr.add(32))],
            [V::load(ptr.add(16)), V::load(ptr.add(48))],
        )
    };
    let xy = regroup2((x, y), r2.idx[0]);
    // SAFETY: `16 * ib0 + 16` and `16 * ib1 + 16` fit `zeta`.
    let tw1 = unsafe {
        let rev1 = perms2.rev1[0];
        both(gs_tw1(zeta, ib0, rev1, qinv), gs_tw1(zeta, ib1, rev1, qinv))
    };
    let xy = gs::<[V; 2], false>(xy, tw1, c2);
    let xy = regroup2(xy, r2.idx[1]);
    // SAFETY: `8 * ib0 + 8` and `8 * ib1 + 8` fit `zeta`.
    let tw2 = unsafe {
        let rev2 = perms2.rev2[0];
        both(gs_tw2(zeta, ib0, rev2, qinv), gs_tw2(zeta, ib1, rev2, qinv))
    };
    let xy = gs::<[V; 2], true>(xy, tw2, c2);
    let xy = regroup2(xy, r2.idx[2]);
    // SAFETY: `4 * ib0 + 4` and `4 * ib1 + 4` fit `zeta`.
    let tw4 = unsafe {
        let rev4 = perms2.rev4[0];
        both(gs_tw4(zeta, ib0, rev4, qinv), gs_tw4(zeta, ib1, rev4, qinv))
    };
    let xy = gs::<[V; 2], true>(xy, tw4, c2);
    let xy = regroup2(xy, r2.idx[3]);
    // SAFETY: `2 * ib0 + 2` and `2 * ib1 + 2` fit `zeta`.
    let tw8 = unsafe { both(gs_tw8(zeta, ib0, qinv), gs_tw8(zeta, ib1, qinv)) };
    let xy = gs::<[V; 2], true>(xy, tw8, c2);
    let xy = regroup2(xy, r2.idx[4]);
    // SAFETY: `ib0` and `ib1` fit `zeta`.
    let tw16 = unsafe { both(splat_tw(*zeta.add(ib0), p), splat_tw(*zeta.add(ib1), p)) };
    let (x, y) = gs::<[V; 2], true>(xy, tw16, c2);
    // SAFETY: the caller provides 64 writable lanes.
    unsafe {
        x[0].store(ptr);
        x[1].store(ptr.add(32));
        y[0].store(ptr.add(16));
        y[1].store(ptr.add(48));
    }
}

/// Two merged CT forward stages `h` and `g = h / 2` (`g >= 32`, `a.len()` a multiple of
/// `2 h`), halving memory traffic and pairing the two butterflies of each 4-vector group
/// as `[V; 2]`. `RX1` is `reduces_x(stage)` and `RX2 = !RX1`.
///
/// Safety: `V` values may be created.
#[inline(always)]
#[allow(
    clippy::too_many_arguments,
    reason = "inlined radix-4 forward stage passes preloaded constants"
)]
unsafe fn forward4_v<V: V16, const ALL_TWIDDLES: bool, const RX1: bool, const RX2: bool>(
    a: &mut [i32],
    h: usize,
    base: usize,
    p: Prime,
    zeta: &[i32],
    c: &Consts<V>,
    c2: &Consts<[V; 2]>,
) {
    let n = a.len();
    let g = h / 2;
    let blocks = n / (2 * h);
    assert!(
        g >= 32
            && g.is_multiple_of(16)
            && n.is_multiple_of(2 * h)
            && 2 * (base + blocks) <= zeta.len()
    );
    let pa = a.as_mut_ptr();
    let zp = zeta.as_ptr();
    let start = if !ALL_TWIDDLES {
        // Block 0: stage 1 has w0 = 1; stage 2 has w1 = 1 on (x0, x1) and w2 = zeta[1] on (x2, x3).
        // SAFETY: `2 * (base + blocks) <= zeta.len()` and `blocks >= 1`, so index 1 fits.
        let tw2 = unsafe { splat_tw::<V>(*zp.add(1), p) };
        let mut j = 0;
        while j < g {
            // SAFETY: `j + h + g + 16 <= 2 * h <= n`.
            unsafe {
                let q = pa.add(j);
                let ps = [q, q.add(g), q.add(h), q.add(h + g)];
                let x = [
                    V::load(ps[0]),
                    V::load(ps[1]),
                    V::load(ps[2]),
                    V::load(ps[3]),
                ];
                let ([x0, x1], [x2, x3]) =
                    ct1::<[V; 2], RX1, false>(([x[0], x[1]], [x[2], x[3]]), c2);
                let (x0, x1) = ct1::<V, RX2, false>((x0, x1), c);
                let (x2, x3) = ct::<V, RX2, false, true>((x2, x3), tw2, c);
                x0.store(ps[0]);
                x1.store(ps[1]);
                x2.store(ps[2]);
                x3.store(ps[3]);
            }
            j += 16;
        }
        1
    } else {
        0
    };
    let mut b = start;
    while b < blocks {
        let idx = base + b;
        // SAFETY: `2 * idx + 1 < 2 * (base + blocks) <= zeta.len()`.
        let (tw00, tw12) = unsafe {
            let tw0 = splat_tw::<V>(*zp.add(idx), p);
            let tw1 = splat_tw::<V>(*zp.add(2 * idx), p);
            let tw2 = splat_tw::<V>(*zp.add(2 * idx + 1), p);
            (both(tw0, tw0), both(tw1, tw2))
        };
        let s = b * (2 * h);
        let mut j = 0;
        while j < g {
            // SAFETY: `s + j + h + g + 16 <= n`.
            unsafe {
                let q = pa.add(s + j);
                let ps = [q, q.add(g), q.add(h), q.add(h + g)];
                let x = [
                    V::load(ps[0]),
                    V::load(ps[1]),
                    V::load(ps[2]),
                    V::load(ps[3]),
                ];
                let ([x0, x1], [x2, x3]) =
                    ct::<[V; 2], RX1, false, true>(([x[0], x[1]], [x[2], x[3]]), tw00, c2);
                let ([x0, x2], [x1, x3]) =
                    ct::<[V; 2], RX2, false, true>(([x0, x2], [x1, x3]), tw12, c2);
                x0.store(ps[0]);
                x1.store(ps[1]);
                x2.store(ps[2]);
                x3.store(ps[3]);
            }
            j += 16;
        }
        b += 1;
    }
}

#[inline(always)]
#[allow(
    clippy::too_many_arguments,
    reason = "dispatches RX1/RX2 const generics for radix-4 forward stage"
)]
unsafe fn forward4_dispatch_v<V: V16, const ALL_TWIDDLES: bool>(
    a: &mut [i32],
    h: usize,
    base: usize,
    stage: u32,
    p: Prime,
    zeta: &[i32],
    c: &Consts<V>,
    c2: &Consts<[V; 2]>,
) {
    // SAFETY: forwarded from caller.
    unsafe {
        if reduces_x(stage) {
            forward4_v::<V, ALL_TWIDDLES, true, false>(a, h, base, p, zeta, c, c2);
        } else {
            forward4_v::<V, ALL_TWIDDLES, false, true>(a, h, base, p, zeta, c, c2);
        }
    }
}

/// One CT forward stage for `h >= 32` (`h` a multiple of 32, `a.len()` a multiple of `2 h`).
/// Works on pairs of vectors (`[V; 2]`) to keep Zen 5 scheduling consistent across builds.
///
/// Safety: `V` values may be created.
#[inline(always)]
unsafe fn forward_stage_v<V: V16, const ALL_TWIDDLES: bool, const RX: bool>(
    a: &mut [i32],
    h: usize,
    base: usize,
    p: Prime,
    zeta: &[i32],
    c2: &Consts<[V; 2]>,
) {
    let n = a.len();
    let blocks = n / (2 * h);
    assert!(
        h >= 32 && h.is_multiple_of(32) && n.is_multiple_of(2 * h) && base + blocks <= zeta.len()
    );
    let pa = a.as_mut_ptr();
    let start = if !ALL_TWIDDLES {
        let mut j = 0;
        while j < h {
            // SAFETY: `j + h + 32 <= 2 * h <= n`.
            unsafe {
                let (px, py) = (pa.add(j), pa.add(j + h));
                let (x, y) = ct1::<[V; 2], RX, false>((<[V; 2]>::load(px), <[V; 2]>::load(py)), c2);
                x.store(px);
                y.store(py);
            }
            j += 32;
        }
        1
    } else {
        0
    };
    let mut b = start;
    while b < blocks {
        let w_scalar = zeta[base + b];
        // SAFETY: the caller permits V creation.
        let tw = unsafe { splat_tw::<[V; 2]>(w_scalar, p) };
        let s = b * (2 * h);
        let mut j = 0;
        while j < h {
            // SAFETY: `s + j + h + 32 <= n`.
            unsafe {
                let (px, py) = (pa.add(s + j), pa.add(s + j + h));
                let (x, y) =
                    ct::<[V; 2], RX, false, true>((<[V; 2]>::load(px), <[V; 2]>::load(py)), tw, c2);
                x.store(px);
                y.store(py);
            }
            j += 32;
        }
        b += 1;
    }
}

#[inline(always)]
unsafe fn forward_stage_dispatch_v<V: V16, const ALL_TWIDDLES: bool>(
    a: &mut [i32],
    h: usize,
    base: usize,
    stage: u32,
    p: Prime,
    zeta: &[i32],
    c2: &Consts<[V; 2]>,
) {
    // SAFETY: forwarded from caller.
    unsafe {
        if reduces_x(stage) {
            forward_stage_v::<V, ALL_TWIDDLES, true>(a, h, base, p, zeta, c2);
        } else {
            forward_stage_v::<V, ALL_TWIDDLES, false>(a, h, base, p, zeta, c2);
        }
    }
}

/// Materializes chunk-local twiddles `local[(1 << s) + b] = zeta[(g << s) + b]` into
/// `local[1..L1_BLOCK]` for chunk base `g >= 1` (`g < 2^MAX_LOG / L1_BLOCK`).
///
/// Safety: `V` values may be created.
#[inline(always)]
unsafe fn fill_chunk_twiddles_v<V: V16>(
    local: &mut [i32; L1_BLOCK],
    tw: &Twiddles,
    g: usize,
    p: Prime,
    c: &Consts<V>,
) {
    let lo = tw.lo();
    let lp = lo.as_ptr();
    let dp = local.as_mut_ptr();
    // SAFETY: caller permits V creation.
    let (h, neg_h) = unsafe { (V::splat(p.q / 2), V::splat(-(p.q / 2))) };
    let mut s = 0u32;
    let mut m = 1usize;
    while m < L1_BLOCK {
        let base = g << s;
        if base + m <= lo.len() {
            // SAFETY: `base + m <= lo.len()`, `2 * m <= L1_BLOCK`, and buffers are disjoint.
            unsafe { core::ptr::copy_nonoverlapping(lp.add(base), dp.add(m), m) };
        } else {
            // Guaranteed by the `tables.rs` compile-time assert: `(g + 1) * 8 <= FACTOR_LO_LEN`,
            // so `base + m > lo.len()` implies power-of-two `m >= 16`.
            debug_assert!(m >= 16 && m <= lo.len());
            let f = tw.get(base, p);
            let fq = p.wq(f);
            // SAFETY: caller permits V creation.
            let (fv, fqv) = unsafe { (V::splat(f), V::splat(fq)) };
            let mut i = 0;
            while i < m {
                // SAFETY: `m` is a power of two >= 16 and `m <= lo.len()`, so `i + 16 <= m`
                // and `m + i + 16 <= L1_BLOCK`.
                unsafe {
                    let w = V::load(lp.add(i));
                    mont_paired(w, fv, fqv, c.q)
                        .balance(c.q, h, neg_h)
                        .store(dp.add(m + i));
                }
                i += 16;
            }
        }
        s += 1;
        m *= 2;
    }
}

/// Runs all inner forward stages (`ch = chunk.len() / 2` down to `1`) on one L1-sized chunk.
///
/// Safety: `V` values may be created.
#[inline(always)]
#[allow(
    clippy::too_many_arguments,
    reason = "inlined chunk forward helper passes preloaded constants and permutation tables"
)]
unsafe fn forward_chunk_v<V: V16, const ALL_TWIDDLES: bool>(
    chunk: &mut [i32],
    h: usize,
    cbase: usize,
    stage: u32,
    p: Prime,
    zeta: &[i32],
    reg: &Regroups<V>,
    reg2: &Regroups<[V; 2]>,
    perms: &FwdPerms<V>,
    perms2: &FwdPerms<[V; 2]>,
    c: &Consts<V>,
    c2: &Consts<[V; 2]>,
) {
    let chunk_size = chunk.len();
    let zp = zeta.as_ptr();
    let mut ch = h;
    let mut cstage = stage;
    let mut cbase = cbase;
    while ch >= 64 {
        // SAFETY: caller permits V creation; `ch >= 64`.
        unsafe { forward4_dispatch_v::<V, ALL_TWIDDLES>(chunk, ch, cbase, cstage, p, zeta, c, c2) };
        cstage += 2;
        ch /= 4;
        cbase *= 4;
    }
    if ch == 32 {
        // SAFETY: caller permits V creation; `ch == 32`.
        unsafe {
            forward_stage_dispatch_v::<V, ALL_TWIDDLES>(chunk, ch, cbase, cstage, p, zeta, c2)
        };
        cstage += 1;
        cbase *= 2;
    }
    let rx16 = reduces_x(cstage);
    let pa = chunk.as_mut_ptr();
    let n32 = chunk_size / 32;
    let mut bi = 0;
    if !ALL_TWIDDLES {
        // SAFETY: `chunk_size >= 32` and caller permits V creation.
        unsafe {
            if rx16 {
                forward32::<V, true, true, false>(pa, 0, p, zp, reg, perms, c);
            } else {
                forward32::<V, true, false, true>(pa, 0, p, zp, reg, perms, c);
            }
        }
        bi = 1;
        if bi < n32 {
            // Keep the remaining non-zero blocks aligned in pairs of 2.
            // SAFETY: `bi * 32 + 32 <= chunk_size` and caller permits V creation.
            unsafe {
                if rx16 {
                    forward32::<V, false, true, false>(pa.add(32), cbase + 1, p, zp, reg, perms, c);
                } else {
                    forward32::<V, false, false, true>(pa.add(32), cbase + 1, p, zp, reg, perms, c);
                }
            }
            bi = 2;
        }
    }
    if rx16 {
        while bi + 1 < n32 {
            let b16 = cbase + bi;
            // SAFETY: `(bi + 2) * 32 <= chunk_size` and caller permits V creation.
            unsafe {
                forward32_pair::<V, true, false>(pa.add(bi * 32), b16, p, zp, reg2, perms2, c2);
            }
            bi += 2;
        }
    } else {
        while bi + 1 < n32 {
            let b16 = cbase + bi;
            // SAFETY: `(bi + 2) * 32 <= chunk_size` and caller permits V creation.
            unsafe {
                forward32_pair::<V, false, true>(pa.add(bi * 32), b16, p, zp, reg2, perms2, c2);
            }
            bi += 2;
        }
    }
    if bi < n32 {
        let b16 = cbase + bi;
        // SAFETY: `bi * 32 + 32 <= chunk_size` and caller permits V creation.
        unsafe {
            if rx16 {
                forward32::<V, false, true, false>(pa.add(bi * 32), b16, p, zp, reg, perms, c);
            } else {
                forward32::<V, false, false, true>(pa.add(bi * 32), b16, p, zp, reg, perms, c);
            }
        }
    }
}

/// [`portable::forward`] / [`portable::forward_nega`] on `V16`, with L1 cache blocking.
///
/// Safety: `V` values may be created.
#[inline(always)]
unsafe fn forward_v<V: V16, const NEGA: bool>(a: &mut [i32], p: Prime, tw: &Twiddles) {
    let n = a.len();
    let need = if NEGA { n } else { n / 2 };
    assert!(n.is_power_of_two() && tw.len() >= need);
    if n < 32 {
        if NEGA {
            return portable::forward_nega(a, p, tw);
        } else {
            return portable::forward(a, p, tw);
        }
    }
    let lo = tw.lo();
    // SAFETY: the caller permits V creation.
    let c = unsafe { Consts::<V>::new(p) };
    // SAFETY: the caller permits V creation.
    let c2 = unsafe { Consts::<[V; 2]>::new(p) };
    // SAFETY: the caller permits V creation.
    let reg = unsafe { Regroups::<V>::new(&FORWARD) };
    // SAFETY: the caller permits V creation.
    let reg2 = unsafe { Regroups::<[V; 2]>::new(&FORWARD) };
    // SAFETY: the caller permits V creation.
    let perms = unsafe { FwdPerms::<V>::new() };
    // SAFETY: the caller permits V creation.
    let perms2 = unsafe { FwdPerms::<[V; 2]>::new() };
    let mut stage = 0u32;
    let mut h = n / 2;
    let mut base = usize::from(NEGA);
    while 2 * h > L1_BLOCK {
        if h > L1_BLOCK {
            // Both `h` and `h / 2` stay above `L1_BLOCK`.
            // SAFETY: the caller permits V creation; `h > L1_BLOCK >= 64`.
            unsafe { forward4_dispatch_v::<V, NEGA>(a, h, base, stage, p, lo, &c, &c2) };
            stage += 2;
            h /= 4;
            base *= 4;
        } else {
            // SAFETY: the caller permits V creation; `2 * h > L1_BLOCK` implies `h >= 32`.
            unsafe { forward_stage_dispatch_v::<V, NEGA>(a, h, base, stage, p, lo, &c2) };
            stage += 1;
            h /= 2;
            base *= 2;
        }
    }
    let chunk_size = 2 * h;
    let num_chunks = n / chunk_size;
    let start_k = if !NEGA {
        let chunk = &mut a[..chunk_size];
        // SAFETY: caller permits V creation; chunk 0 uses `lo[0..chunk_size/2]` which
        // always fits in `lo` (`chunk_size <= L1_BLOCK <= 2 * FACTOR_LO_LEN`).
        unsafe {
            forward_chunk_v::<V, false>(
                chunk, h, base, stage, p, lo, &reg, &reg2, &perms, &perms2, &c, &c2,
            );
        }
        1
    } else {
        0
    };
    if need <= lo.len() {
        let mut k = start_k;
        while k < num_chunks {
            let chunk = &mut a[k * chunk_size..(k + 1) * chunk_size];
            let g = base + k;
            // SAFETY: caller permits V creation.
            unsafe {
                forward_chunk_v::<V, true>(
                    chunk, h, g, stage, p, lo, &reg, &reg2, &perms, &perms2, &c, &c2,
                );
            }
            k += 1;
        }
    } else {
        // SAFETY: caller permits V creation; `chunk_size == L1_BLOCK`, all remaining
        // chunks have `g >= 1` (`ALL_TWIDDLES == true`).
        unsafe { V::forward_factored_chunks(a, start_k, h, base, stage, p, tw) };
    }
}

/// Shared body for [`V16::forward_factored_chunks`]: keeps the 16 KiB `local` twiddle
/// buffer out of [`forward_v`]'s stack frame and avoids duplicating `forward_chunk_v`.
///
/// Safety: `V` values may be created; `2 * h == L1_BLOCK`, all chunks from `start_k`
/// have `base + k >= 1`.
#[inline(always)]
unsafe fn forward_factored_chunks_v<V: V16>(
    a: &mut [i32],
    start_k: usize,
    h: usize,
    base: usize,
    stage: u32,
    p: Prime,
    tw: &Twiddles,
) {
    let lo = tw.lo();
    let chunk_size = 2 * h;
    let num_chunks = a.len() / chunk_size;
    let shift1 = h.trailing_zeros();
    // SAFETY: the caller permits V creation.
    let c = unsafe { Consts::<V>::new(p) };
    // SAFETY: the caller permits V creation.
    let c2 = unsafe { Consts::<[V; 2]>::new(p) };
    // SAFETY: the caller permits V creation.
    let reg = unsafe { Regroups::<V>::new(&FORWARD) };
    // SAFETY: the caller permits V creation.
    let reg2 = unsafe { Regroups::<[V; 2]>::new(&FORWARD) };
    // SAFETY: the caller permits V creation.
    let perms = unsafe { FwdPerms::<V>::new() };
    // SAFETY: the caller permits V creation.
    let perms2 = unsafe { FwdPerms::<[V; 2]>::new() };
    let mut local = [0i32; L1_BLOCK];
    let mut k = start_k;
    while k < num_chunks {
        let chunk = &mut a[k * chunk_size..(k + 1) * chunk_size];
        let g = base + k;
        // SAFETY: caller permits V creation.
        unsafe {
            let (g_eff, zeta) = if ((g + 1) << shift1) <= lo.len() {
                (g, lo)
            } else {
                fill_chunk_twiddles_v::<V>(&mut local, tw, g, p, &c);
                (1, &local[..])
            };
            forward_chunk_v::<V, true>(
                chunk, h, g_eff, stage, p, zeta, &reg, &reg2, &perms, &perms2, &c, &c2,
            );
        }
        k += 1;
    }
}

/// Two merged GS inverse stages `h` and `2 h` (`h >= 32`, `a.len()` a multiple of `4 h`),
/// where `base_outer` is the forward block base for stage `2 h` (and `2 * base_outer` is
/// the forward block base for stage `h`).
///
/// Safety: `V` values may be created.
#[inline(always)]
unsafe fn inverse4_v<V: V16, const ALL_TWIDDLES: bool>(
    a: &mut [i32],
    h: usize,
    base_outer: usize,
    p: Prime,
    zeta: &[i32],
    c: &Consts<V>,
    c2: &Consts<[V; 2]>,
) {
    let n = a.len();
    let blocks = n / (4 * h);
    assert!(
        h >= 32
            && h.is_multiple_of(16)
            && n.is_multiple_of(4 * h)
            && 2 * (base_outer + blocks) <= zeta.len()
    );
    let pa = a.as_mut_ptr();
    let zp = zeta.as_ptr();
    let start = if !ALL_TWIDDLES {
        // Block 0: stage 1 has w1 = 1 on (x0, x1) and w2 = zeta[inv_idx(1)] = zeta[1] on
        // (x2, x3); stage 2 has w0 = 1 on both pairs.
        // SAFETY: `blocks >= 1`, so `inv_idx(1) == 1 < zeta.len()`.
        let tw2 = unsafe { splat_tw::<V>(*zp.add(inv_idx(1)), p) };
        let mut j = 0;
        while j < h {
            // SAFETY: `j + 3 * h + 16 <= 4 * h <= n`.
            unsafe {
                let q = pa.add(j);
                let ps = [q, q.add(h), q.add(2 * h), q.add(3 * h)];
                let x = [
                    V::load(ps[0]),
                    V::load(ps[1]),
                    V::load(ps[2]),
                    V::load(ps[3]),
                ];
                let (x0, x1) = gs1((x[0], x[1]), c);
                let (x2, x3) = gs::<V, true>((x[2], x[3]), tw2, c);
                let ([x0, x1], [x2, x3]) = gs1(([x0, x1], [x2, x3]), c2);
                x0.store(ps[0]);
                x1.store(ps[1]);
                x2.store(ps[2]);
                x3.store(ps[3]);
            }
            j += 16;
        }
        1
    } else {
        0
    };
    let mut b = start;
    while b < blocks {
        let ib = inv_idx(base_outer + b);
        // SAFETY: `ib >= 1`, so `ib`, `2 * ib`, and `2 * ib + 1` all lie in `zeta`.
        let (tw12, tw00) = unsafe {
            let tw1 = splat_tw::<V>(*zp.add(2 * ib + 1), p);
            let tw2 = splat_tw::<V>(*zp.add(2 * ib), p);
            let tw0 = splat_tw::<V>(*zp.add(ib), p);
            (both(tw1, tw2), both(tw0, tw0))
        };
        let s = b * (4 * h);
        let mut j = 0;
        while j < h {
            // SAFETY: `s + j + 3 * h + 16 <= n`.
            unsafe {
                let q = pa.add(s + j);
                let ps = [q, q.add(h), q.add(2 * h), q.add(3 * h)];
                let x = [
                    V::load(ps[0]),
                    V::load(ps[1]),
                    V::load(ps[2]),
                    V::load(ps[3]),
                ];
                let ([x0, x2], [x1, x3]) =
                    gs::<[V; 2], true>(([x[0], x[2]], [x[1], x[3]]), tw12, c2);
                let ([x0, x1], [x2, x3]) = gs::<[V; 2], true>(([x0, x1], [x2, x3]), tw00, c2);
                x0.store(ps[0]);
                x1.store(ps[1]);
                x2.store(ps[2]);
                x3.store(ps[3]);
            }
            j += 16;
        }
        b += 1;
    }
}

/// One GS inverse stage for `h >= 32` (`h` a multiple of 32, `a.len()` a multiple of `2 h`).
///
/// Safety: `V` values may be created.
#[inline(always)]
unsafe fn inverse_stage_v<V: V16, const ALL_TWIDDLES: bool>(
    a: &mut [i32],
    h: usize,
    base: usize,
    p: Prime,
    zeta: &[i32],
    c2: &Consts<[V; 2]>,
) {
    let n = a.len();
    let blocks = n / (2 * h);
    assert!(
        h >= 32 && h.is_multiple_of(32) && n.is_multiple_of(2 * h) && base + blocks <= zeta.len()
    );
    let pa = a.as_mut_ptr();
    let start = if !ALL_TWIDDLES {
        let mut j = 0;
        while j < h {
            // SAFETY: `j + h + 32 <= 2 * h <= n`.
            unsafe {
                let (px, py) = (pa.add(j), pa.add(j + h));
                let (x, y) = gs1((<[V; 2]>::load(px), <[V; 2]>::load(py)), c2);
                x.store(px);
                y.store(py);
            }
            j += 32;
        }
        1
    } else {
        0
    };
    let mut b = start;
    while b < blocks {
        let w_scalar = zeta[inv_idx(base + b)];
        // SAFETY: the caller permits V creation.
        let tw = unsafe { splat_tw::<[V; 2]>(w_scalar, p) };
        let s = b * (2 * h);
        let mut j = 0;
        while j < h {
            // SAFETY: `s + j + h + 32 <= n`.
            unsafe {
                let (px, py) = (pa.add(s + j), pa.add(s + j + h));
                let (x, y) = gs::<[V; 2], true>((<[V; 2]>::load(px), <[V; 2]>::load(py)), tw, c2);
                x.store(px);
                y.store(py);
            }
            j += 32;
        }
        b += 1;
    }
}

/// Runs all inner inverse stages (`h = 1` up to `chunk.len() / 2`) on one L1-sized chunk.
///
/// Safety: `V` values may be created.
#[inline(always)]
#[allow(
    clippy::too_many_arguments,
    reason = "inlined chunk inverse helper passes preloaded constants and permutation tables"
)]
unsafe fn inverse_chunk_v<V: V16, const ALL_TWIDDLES: bool>(
    chunk: &mut [i32],
    top_g: usize,
    shift16: u32,
    p: Prime,
    zeta: &[i32],
    reg: &Regroups<V>,
    reg2: &Regroups<[V; 2]>,
    perms: &InvPerms<V>,
    perms2: &InvPerms<[V; 2]>,
    c: &Consts<V>,
    c2: &Consts<[V; 2]>,
) {
    let chunk_size = chunk.len();
    let zp = zeta.as_ptr();
    let base16 = top_g << shift16;
    let pa = chunk.as_mut_ptr();
    let n32 = chunk_size / 32;
    let mut bi = 0;
    if !ALL_TWIDDLES {
        // SAFETY: `chunk_size >= 32` and caller permits V creation.
        unsafe { inverse32::<V, true>(pa, 0, p, zeta, reg, perms, c) };
        bi = 1;
        if bi < n32 {
            // SAFETY: `bi * 32 + 32 <= chunk_size` and caller permits V creation.
            unsafe { inverse32::<V, false>(pa.add(32), base16 + 1, p, zeta, reg, perms, c) };
            bi = 2;
        }
    }
    while bi + 1 < n32 {
        let b16 = base16 + bi;
        // SAFETY: `(bi + 2) * 32 <= chunk_size`, `b16 >= 1`, and caller permits V creation.
        unsafe { inverse32_pair(pa.add(bi * 32), b16, p, zp, reg2, perms2, c2) };
        bi += 2;
    }
    if bi < n32 {
        let b16 = base16 + bi;
        // SAFETY: `bi * 32 + 32 <= chunk_size` and caller permits V creation.
        unsafe { inverse32::<V, false>(pa.add(bi * 32), b16, p, zeta, reg, perms, c) };
    }
    let mut h = 32usize;
    let mut shift = shift16;
    while 4 * h <= chunk_size {
        shift -= 2;
        let base_outer = top_g << shift;
        // SAFETY: the caller permits V creation; `h >= 32` and `4 * h <= chunk_size`.
        unsafe { inverse4_v::<V, ALL_TWIDDLES>(chunk, h, base_outer, p, zeta, c, c2) };
        h *= 4;
    }
    if h < chunk_size {
        shift -= 1;
        let cbase = top_g << shift;
        // SAFETY: the caller permits V creation; `h >= 32`.
        unsafe { inverse_stage_v::<V, ALL_TWIDDLES>(chunk, h, cbase, p, zeta, c2) };
    }
}

/// [`portable::inverse`] / [`portable::inverse_nega`] on `V16`, with L1 cache blocking.
///
/// Safety: `V` values may be created.
#[inline(always)]
unsafe fn inverse_v<V: V16, const NEGA: bool>(a: &mut [i32], p: Prime, tw: &Twiddles) {
    let n = a.len();
    let need = if NEGA { n } else { n / 2 };
    assert!(n.is_power_of_two() && tw.len() >= need);
    if n < 32 {
        if NEGA {
            return portable::inverse_nega(a, p, tw);
        } else {
            return portable::inverse(a, p, tw);
        }
    }
    let lo = tw.lo();
    // SAFETY: the caller permits V creation.
    let c = unsafe { Consts::<V>::new(p) };
    // SAFETY: the caller permits V creation.
    let c2 = unsafe { Consts::<[V; 2]>::new(p) };
    // SAFETY: the caller permits V creation.
    let reg = unsafe { Regroups::<V>::new(&INVERSE) };
    // SAFETY: the caller permits V creation.
    let reg2 = unsafe { Regroups::<[V; 2]>::new(&INVERSE) };
    // SAFETY: the caller permits V creation.
    let perms = unsafe { InvPerms::<V>::new() };
    // SAFETY: the caller permits V creation.
    let perms2 = unsafe { InvPerms::<[V; 2]>::new() };
    let chunk_size = n.min(L1_BLOCK);
    let top_blocks = n / chunk_size;
    let top_base = if NEGA { top_blocks } else { 0 };
    let shift16 = (chunk_size / 32).trailing_zeros();
    let start_k = if !NEGA {
        let chunk = &mut a[..chunk_size];
        // SAFETY: caller permits V creation; chunk 0 uses `lo[0..chunk_size/2]`.
        unsafe {
            inverse_chunk_v::<V, false>(
                chunk, top_base, shift16, p, lo, &reg, &reg2, &perms, &perms2, &c, &c2,
            );
        }
        1
    } else {
        0
    };
    if need <= lo.len() {
        let mut k = start_k;
        while k < top_blocks {
            let chunk = &mut a[k * chunk_size..(k + 1) * chunk_size];
            let g = top_base + k;
            // SAFETY: caller permits V creation.
            unsafe {
                inverse_chunk_v::<V, true>(
                    chunk, g, shift16, p, lo, &reg, &reg2, &perms, &perms2, &c, &c2,
                );
            }
            k += 1;
        }
    } else {
        // SAFETY: caller permits V creation; `chunk_size == L1_BLOCK`, all remaining
        // chunks have `top_base + k >= 1`.
        unsafe { V::inverse_factored_chunks(a, start_k, chunk_size, top_base, shift16, p, tw) };
    }
    let mut h = chunk_size;
    let mut blocks = n / (2 * h);
    while 4 * h <= n {
        let base_outer = if NEGA { blocks / 2 } else { 0 };
        // SAFETY: the caller permits V creation; `h >= L1_BLOCK >= 32` and `4 * h <= n`.
        unsafe { inverse4_v::<V, NEGA>(a, h, base_outer, p, lo, &c, &c2) };
        h *= 4;
        blocks /= 4;
    }
    if h < n {
        let base = if NEGA { blocks } else { 0 };
        // SAFETY: the caller permits V creation; `h >= L1_BLOCK >= 32`.
        unsafe { inverse_stage_v::<V, NEGA>(a, h, base, p, lo, &c2) };
    }
}

/// Shared body for [`V16::inverse_factored_chunks`]: keeps the 16 KiB `local` twiddle
/// buffer out of [`inverse_v`]'s stack frame and avoids duplicating `inverse_chunk_v`.
///
/// Safety: `V` values may be created; `chunk_size == L1_BLOCK`, all chunks from `start_k`
/// have `top_base + k >= 1`.
#[inline(always)]
unsafe fn inverse_factored_chunks_v<V: V16>(
    a: &mut [i32],
    start_k: usize,
    chunk_size: usize,
    top_base: usize,
    shift16: u32,
    p: Prime,
    tw: &Twiddles,
) {
    let lo = tw.lo();
    let top_blocks = a.len() / chunk_size;
    let shift1 = (chunk_size / 2).trailing_zeros();
    // SAFETY: the caller permits V creation.
    let c = unsafe { Consts::<V>::new(p) };
    // SAFETY: the caller permits V creation.
    let c2 = unsafe { Consts::<[V; 2]>::new(p) };
    // SAFETY: the caller permits V creation.
    let reg = unsafe { Regroups::<V>::new(&INVERSE) };
    // SAFETY: the caller permits V creation.
    let reg2 = unsafe { Regroups::<[V; 2]>::new(&INVERSE) };
    // SAFETY: the caller permits V creation.
    let perms = unsafe { InvPerms::<V>::new() };
    // SAFETY: the caller permits V creation.
    let perms2 = unsafe { InvPerms::<[V; 2]>::new() };
    let mut local = [0i32; L1_BLOCK];
    let mut k = start_k;
    while k < top_blocks {
        let chunk = &mut a[k * chunk_size..(k + 1) * chunk_size];
        let g = top_base + k;
        // SAFETY: caller permits V creation.
        unsafe {
            let (g_eff, zeta) = if ((g + 1) << shift1) <= lo.len() {
                (g, lo)
            } else {
                fill_chunk_twiddles_v::<V>(&mut local, tw, inv_idx(g), p, &c);
                (1, &local[..])
            };
            inverse_chunk_v::<V, true>(
                chunk, g_eff, shift16, p, zeta, &reg, &reg2, &perms, &perms2, &c, &c2,
            );
        }
        k += 1;
    }
}

/// [`portable::pointwise`].
///
/// Safety: `V` values may be created.
#[inline(always)]
unsafe fn pointwise_v<V: V16>(a: &mut [i32], b: &[i32], p: Prime) {
    let n = a.len();
    assert_eq!(n, b.len());
    if !n.is_multiple_of(16) {
        return portable::pointwise(a, b, p);
    }
    let (k, kq) = p.scale(n);
    // SAFETY: the caller permits V creation.
    let (q, qinv, k, kq) = unsafe { (V::splat(p.q), V::splat(p.qinv), V::splat(k), V::splat(kq)) };
    for i in (0..n).step_by(16) {
        // SAFETY: `i + 16 <= n` for both slices.
        unsafe {
            let (x, y) = (V::load(a.as_ptr().add(i)), V::load(b.as_ptr().add(i)));
            let x = mont(x, y, y.mullo(qinv), q);
            mont_paired(x, k, kq, q).store(a.as_mut_ptr().add(i));
        }
    }
}

/// [`portable::square`].
///
/// Safety: `V` values may be created.
#[inline(always)]
unsafe fn square_v<V: V16>(a: &mut [i32], p: Prime) {
    let n = a.len();
    if !n.is_multiple_of(16) {
        return portable::square(a, p);
    }
    let (k, kq) = p.scale(n);
    // SAFETY: the caller permits V creation.
    let (q, qinv, k, kq) = unsafe { (V::splat(p.q), V::splat(p.qinv), V::splat(k), V::splat(kq)) };
    for i in (0..n).step_by(16) {
        // SAFETY: `i + 16 <= n`.
        unsafe {
            let x = V::load(a.as_ptr().add(i));
            let x = mont(x, x, x.mullo(qinv), q);
            mont_paired(x, k, kq, q).store(a.as_mut_ptr().add(i));
        }
    }
}

/// [`super::radix`]'s two-prime Garner step (`radix::garner_two_portable`).
///
/// Safety: `V` values may be created.
#[inline(always)]
unsafe fn garner_two_v<V: V16>(r1: &mut [i32], r2: &mut [i32]) {
    let n = r1.len();
    assert_eq!(n, r2.len());
    let [p1, p2, _] = PRIMES;
    // SAFETY: the caller permits V creation.
    let (q1, q2, c12, c12q) = unsafe {
        (
            V::splat(p1.q),
            V::splat(p2.q),
            V::splat(GARNER.c12),
            V::splat(GARNER.c12q),
        )
    };
    let full = n / 16 * 16;
    for i in (0..full).step_by(16) {
        // SAFETY: `i + 16 <= n` for both slices.
        unsafe {
            let a = normalize(V::load(r1.as_ptr().add(i)), q1);
            let b = V::load(r2.as_ptr().add(i));
            // As in the portable step: `b - a` fits i32, and mont's result has
            // magnitude below 0.75 q2.
            let v2 = normalize(mont_paired(b.sub(a), c12, c12q, q2), q2);
            a.store(r1.as_mut_ptr().add(i));
            v2.store(r2.as_mut_ptr().add(i));
        }
    }
    super::radix::garner_two_portable(&mut r1[full..], &mut r2[full..]);
}

/// `x` in `[0, q)` for `x` in `(-q, q)`: `x + q` is below 2^31, so the unsigned minimum
/// is `x` for `x >= 0` and `x + q` for `x < 0`.
#[inline(always)]
fn normalize<V: V16>(x: V, q: V) -> V {
    x.min_u32(x.add(q))
}

/// [`garner_two_v`] on AVX-512F.
///
/// # Safety
///
/// The CPU has AVX-512F.
#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
pub(super) unsafe fn garner_two(r1: &mut [i32], r2: &mut [i32]) {
    // SAFETY: the caller guarantees AVX-512F.
    unsafe { z::garner_two(r1, r2) }
}

/// The kernels on `__m512i`.
#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
mod z {
    use super::{Prime, Twiddles, V16};
    use core::arch::x86_64::*;

    // Safety (each): the CPU has AVX-512F.

    #[target_feature(enable = "avx512f")]
    pub(super) unsafe fn garner_two(r1: &mut [i32], r2: &mut [i32]) {
        // SAFETY: this function requires AVX-512F, so Z values may be created.
        unsafe { super::garner_two_v::<Z>(r1, r2) }
    }

    #[target_feature(enable = "avx512f")]
    pub(super) unsafe fn forward(a: &mut [i32], p: Prime, tw: &Twiddles) {
        // SAFETY: this function requires AVX-512F, so Z values may be created.
        unsafe { super::forward_v::<Z, false>(a, p, tw) }
    }

    #[target_feature(enable = "avx512f")]
    pub(super) unsafe fn forward_nega(a: &mut [i32], p: Prime, tw: &Twiddles) {
        // SAFETY: this function requires AVX-512F, so Z values may be created.
        unsafe { super::forward_v::<Z, true>(a, p, tw) }
    }

    #[target_feature(enable = "avx512f")]
    pub(super) unsafe fn inverse(a: &mut [i32], p: Prime, tw: &Twiddles) {
        // SAFETY: this function requires AVX-512F, so Z values may be created.
        unsafe { super::inverse_v::<Z, false>(a, p, tw) }
    }

    #[target_feature(enable = "avx512f")]
    pub(super) unsafe fn inverse_nega(a: &mut [i32], p: Prime, tw: &Twiddles) {
        // SAFETY: this function requires AVX-512F, so Z values may be created.
        unsafe { super::inverse_v::<Z, true>(a, p, tw) }
    }

    #[target_feature(enable = "avx512f")]
    pub(super) unsafe fn pointwise(a: &mut [i32], b: &[i32], p: Prime) {
        // SAFETY: this function requires AVX-512F, so Z values may be created.
        unsafe { super::pointwise_v::<Z>(a, b, p) }
    }

    #[target_feature(enable = "avx512f")]
    pub(super) unsafe fn square(a: &mut [i32], p: Prime) {
        // SAFETY: this function requires AVX-512F, so Z values may be created.
        unsafe { super::square_v::<Z>(a, p) }
    }

    #[cfg(test)]
    #[target_feature(enable = "avx512f")]
    pub(super) unsafe fn fill_chunk_twiddles(
        local: &mut [i32; super::L1_BLOCK],
        tw: &Twiddles,
        g: usize,
        p: Prime,
    ) {
        // SAFETY: this function requires AVX-512F, so Z values may be created.
        unsafe {
            let c = super::Consts::<Z>::new(p);
            super::fill_chunk_twiddles_v::<Z>(local, tw, g, p, &c);
        }
    }

    #[derive(Clone, Copy)]
    struct Z(__m512i);

    impl V16 for Z {
        #[inline(always)]
        unsafe fn splat(x: i32) -> Self {
            // SAFETY: the caller guarantees AVX-512F support.
            Z(unsafe { _mm512_set1_epi32(x) })
        }
        #[inline(always)]
        unsafe fn splat64(x: i64) -> Self {
            // SAFETY: the caller guarantees AVX-512F support.
            Z(unsafe { _mm512_set1_epi64(x) })
        }
        #[inline(always)]
        unsafe fn from_array(x: [i32; 16]) -> Self {
            // SAFETY: both types contain 512 initialized bits; all bit patterns are valid.
            Z(unsafe { core::mem::transmute::<[i32; 16], __m512i>(x) })
        }
        #[inline(always)]
        unsafe fn load(p: *const i32) -> Self {
            // SAFETY: the caller provides 16 readable lanes and AVX-512F support; unaligned load.
            Z(unsafe { _mm512_loadu_epi32(p) })
        }
        #[inline(always)]
        unsafe fn load8(p: *const i32) -> Self {
            // SAFETY: the caller provides 8 readable lanes and AVX-512F (which implies AVX); unaligned load.
            Z(unsafe { _mm512_zextsi256_si512(_mm256_loadu_si256(p.cast())) })
        }
        #[inline(always)]
        unsafe fn load4(p: *const i32) -> Self {
            // SAFETY: the caller provides 4 readable lanes and AVX-512F (which implies SSE2); unaligned load.
            Z(unsafe { _mm512_zextsi128_si512(_mm_loadu_si128(p.cast())) })
        }
        #[inline(always)]
        unsafe fn store(self, p: *mut i32) {
            // SAFETY: Z proves CPU support; the caller provides 16 writable lanes; unaligned store.
            unsafe { _mm512_storeu_epi32(p, self.0) }
        }
        #[inline(always)]
        fn add(self, b: Self) -> Self {
            // SAFETY: holding Z proves AVX-512F support.
            Z(unsafe { _mm512_add_epi32(self.0, b.0) })
        }
        #[inline(always)]
        fn sub(self, b: Self) -> Self {
            // SAFETY: holding Z proves AVX-512F support.
            Z(unsafe { _mm512_sub_epi32(self.0, b.0) })
        }
        #[inline(always)]
        fn mullo(self, b: Self) -> Self {
            // SAFETY: holding Z proves AVX-512F support.
            Z(unsafe { _mm512_mullo_epi32(self.0, b.0) })
        }
        #[inline(always)]
        fn mul_even(self, b: Self) -> Self {
            // SAFETY: holding Z proves AVX-512F support.
            Z(unsafe { _mm512_mul_epi32(self.0, b.0) })
        }
        #[inline(always)]
        fn add64(self, b: Self) -> Self {
            // SAFETY: holding Z proves AVX-512F support.
            Z(unsafe { _mm512_add_epi64(self.0, b.0) })
        }
        #[inline(always)]
        fn sub64(self, b: Self) -> Self {
            // SAFETY: holding Z proves AVX-512F support.
            Z(unsafe { _mm512_sub_epi64(self.0, b.0) })
        }
        #[inline(always)]
        fn sra64<const N: u32>(self) -> Self {
            // SAFETY: holding Z proves AVX-512F support.
            Z(unsafe { _mm512_srai_epi64::<N>(self.0) })
        }
        #[inline(always)]
        fn odd(self) -> Self {
            // SAFETY: holding Z proves AVX-512F support.
            Z(unsafe { _mm512_srli_epi64::<32>(self.0) })
        }
        #[inline(always)]
        fn blend(self, odd: Self) -> Self {
            // SAFETY: holding Z proves AVX-512F support.
            Z(unsafe { _mm512_mask_blend_epi32(0xAAAA, self.0, odd.0) })
        }
        #[inline(always)]
        fn highs(self, odd: Self) -> Self {
            // SAFETY: holding Z proves AVX-512F support.
            Z(unsafe { _mm512_mask_shuffle_epi32::<_MM_PERM_DDBB>(odd.0, 0x5555, self.0) })
        }
        #[inline(always)]
        fn permute(self, idx: Self) -> Self {
            // SAFETY: holding Z proves AVX-512F support.
            Z(unsafe { _mm512_permutexvar_epi32(idx.0, self.0) })
        }
        #[inline(always)]
        fn permute2(self, idx: Self, b: Self) -> Self {
            // SAFETY: holding Z proves AVX-512F support.
            Z(unsafe { _mm512_permutex2var_epi32(self.0, idx.0, b.0) })
        }
        #[inline(always)]
        fn min_u32(self, b: Self) -> Self {
            // SAFETY: holding Z proves AVX-512F support.
            Z(unsafe { _mm512_min_epu32(self.0, b.0) })
        }
        #[inline(always)]
        fn mask_blend<const MASK: u16>(self, b: Self) -> Self {
            // SAFETY: holding Z proves AVX-512F support.
            Z(unsafe { _mm512_mask_blend_epi32(MASK, self.0, b.0) })
        }
        #[inline(always)]
        fn balance(self, q: Self, h: Self, neg_h: Self) -> Self {
            // SAFETY: holding Z proves AVX-512F support.
            unsafe {
                let gt = _mm512_cmpgt_epi32_mask(self.0, h.0);
                let lt = _mm512_cmplt_epi32_mask(self.0, neg_h.0);
                let x = _mm512_mask_sub_epi32(self.0, gt, self.0, q.0);
                Z(_mm512_mask_add_epi32(x, lt, x, q.0))
            }
        }
        #[inline(never)]
        #[target_feature(enable = "avx512f")]
        unsafe fn forward_factored_chunks(
            a: &mut [i32],
            start_k: usize,
            h: usize,
            base: usize,
            stage: u32,
            p: Prime,
            tw: &Twiddles,
        ) {
            // SAFETY: this function requires AVX-512F, so Z values may be created.
            unsafe { super::forward_factored_chunks_v::<Z>(a, start_k, h, base, stage, p, tw) }
        }
        #[inline(never)]
        #[target_feature(enable = "avx512f")]
        unsafe fn inverse_factored_chunks(
            a: &mut [i32],
            start_k: usize,
            chunk_size: usize,
            top_base: usize,
            shift16: u32,
            p: Prime,
            tw: &Twiddles,
        ) {
            // SAFETY: this function requires AVX-512F, so Z values may be created.
            unsafe {
                super::inverse_factored_chunks_v::<Z>(
                    a, start_k, chunk_size, top_base, shift16, p, tw,
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ntt::tables::tests::samples;
    use crate::ntt::tables::{PRIMES, Tables};
    use rand_xoshiro::Xoshiro256PlusPlus;
    use rand_xoshiro::rand_core::{Rng, SeedableRng};

    /// The lanes of [`V16`] in an array, with each operation as the instruction defines it.
    #[derive(Clone, Copy)]
    struct Emu([i32; 16]);

    impl Emu {
        fn map(self, b: Self, f: impl Fn(i32, i32) -> i32) -> Self {
            Emu(core::array::from_fn(|i| f(self.0[i], b.0[i])))
        }

        fn wide(self) -> [i64; 8] {
            core::array::from_fn(|i| {
                (self.0[2 * i] as u32 as i64) | ((self.0[2 * i + 1] as i64) << 32)
            })
        }

        fn narrow(x: [i64; 8]) -> Self {
            Emu(core::array::from_fn(|i| {
                (x[i / 2] >> (32 * (i % 2))) as i32
            }))
        }

        fn map64(self, b: Self, f: impl Fn(i64, i64) -> i64) -> Self {
            let (x, y) = (self.wide(), b.wide());
            Emu::narrow(core::array::from_fn(|i| f(x[i], y[i])))
        }
    }

    impl V16 for Emu {
        unsafe fn splat(x: i32) -> Self {
            Emu([x; 16])
        }
        unsafe fn splat64(x: i64) -> Self {
            Emu::narrow([x; 8])
        }
        unsafe fn from_array(x: [i32; 16]) -> Self {
            Emu(x)
        }
        unsafe fn load(p: *const i32) -> Self {
            // SAFETY: the caller provides 16 readable i32 lanes.
            Emu(core::array::from_fn(|i| unsafe { *p.add(i) }))
        }
        unsafe fn load8(p: *const i32) -> Self {
            Emu(core::array::from_fn(|i| {
                if i < 8 {
                    // SAFETY: `i < 8`, within the caller's 8 readable i32 lanes.
                    unsafe { *p.add(i) }
                } else {
                    0
                }
            }))
        }
        unsafe fn load4(p: *const i32) -> Self {
            Emu(core::array::from_fn(|i| {
                if i < 4 {
                    // SAFETY: `i < 4`, within the caller's 4 readable i32 lanes.
                    unsafe { *p.add(i) }
                } else {
                    0
                }
            }))
        }
        unsafe fn store(self, p: *mut i32) {
            for (i, &x) in self.0.iter().enumerate() {
                // SAFETY: i < 16, within the caller's writable range.
                unsafe { *p.add(i) = x }
            }
        }
        fn add(self, b: Self) -> Self {
            self.map(b, i32::wrapping_add)
        }
        fn sub(self, b: Self) -> Self {
            self.map(b, i32::wrapping_sub)
        }
        fn mullo(self, b: Self) -> Self {
            self.map(b, i32::wrapping_mul)
        }
        fn mul_even(self, b: Self) -> Self {
            Emu::narrow(core::array::from_fn(|i| {
                self.0[2 * i] as i64 * b.0[2 * i] as i64
            }))
        }
        fn add64(self, b: Self) -> Self {
            self.map64(b, i64::wrapping_add)
        }
        fn sub64(self, b: Self) -> Self {
            self.map64(b, i64::wrapping_sub)
        }
        fn sra64<const N: u32>(self) -> Self {
            self.map64(self, |x, _| x >> N)
        }
        fn odd(self) -> Self {
            self.map64(self, |x, _| (x as u64 >> 32) as i64)
        }
        fn blend(self, odd: Self) -> Self {
            Emu(core::array::from_fn(|i| {
                if i % 2 == 0 { self.0[i] } else { odd.0[i] }
            }))
        }
        fn highs(self, odd: Self) -> Self {
            Emu(core::array::from_fn(|i| {
                if i % 2 == 0 { self.0[i + 1] } else { odd.0[i] }
            }))
        }
        fn permute(self, idx: Self) -> Self {
            Emu(idx.0.map(|j| self.0[j as usize % 16]))
        }
        fn permute2(self, idx: Self, b: Self) -> Self {
            Emu(idx.0.map(|j| match j as usize % 32 {
                j @ 0..16 => self.0[j],
                j => b.0[j - 16],
            }))
        }
        fn min_u32(self, b: Self) -> Self {
            self.map(b, |x, y| (x as u32).min(y as u32) as i32)
        }
        fn mask_blend<const MASK: u16>(self, b: Self) -> Self {
            Emu(core::array::from_fn(|i| {
                if (MASK >> i) & 1 != 0 {
                    b.0[i]
                } else {
                    self.0[i]
                }
            }))
        }
        fn balance(self, q: Self, h: Self, neg_h: Self) -> Self {
            Emu(core::array::from_fn(|i| {
                let x = self.0[i];
                if x > h.0[i] {
                    x.wrapping_sub(q.0[i])
                } else if x < neg_h.0[i] {
                    x.wrapping_add(q.0[i])
                } else {
                    x
                }
            }))
        }
        unsafe fn forward_factored_chunks(
            a: &mut [i32],
            start_k: usize,
            h: usize,
            base: usize,
            stage: u32,
            p: Prime,
            tw: &Twiddles,
        ) {
            // SAFETY: Emu has no CPU requirements.
            unsafe { forward_factored_chunks_v::<Emu>(a, start_k, h, base, stage, p, tw) }
        }
        unsafe fn inverse_factored_chunks(
            a: &mut [i32],
            start_k: usize,
            chunk_size: usize,
            top_base: usize,
            shift16: u32,
            p: Prime,
            tw: &Twiddles,
        ) {
            // SAFETY: Emu has no CPU requirements.
            unsafe {
                inverse_factored_chunks_v::<Emu>(a, start_k, chunk_size, top_base, shift16, p, tw)
            }
        }
    }

    /// [`reduce`] and [`mont`] against [`Prime::reduce`] and [`Prime::mont`], on any
    /// `i32`s: both are exact there (`|a w - m q| < 2^63`).
    #[test]
    fn reduce_and_mont_match_scalar() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(44);
        let mut x = vec![
            i32::MIN,
            i32::MIN + 1,
            -2,
            -1,
            0,
            1,
            2,
            i32::MAX - 1,
            i32::MAX,
        ];
        x.extend((0..4000).map(|_| rng.next_u32() as i32));
        x.extend(samples(&mut rng, 1 << 30, 4000));
        let x = x.as_chunks::<16>().0;
        for p in PRIMES {
            // SAFETY: Emu has no CPU requirements.
            let c = unsafe { Consts::<Emu>::new(p) };
            for (&a, &w) in x.iter().zip(x.iter().rev()) {
                let (a, w) = (Emu(a), Emu(w));
                let wq = w.mullo(c.qinv);
                assert_eq!(wq.0, w.0.map(|w| p.wq(w)));
                assert_eq!(
                    reduce(a, &c).0,
                    a.0.map(|a| p.reduce(a)),
                    "reduce {:?}",
                    a.0
                );
                let want: [i32; 16] = core::array::from_fn(|i| p.mont(a.0[i], w.0[i], wq.0[i]));
                assert_eq!(mont(a, w, wq, c.q).0, want, "mont {:?} {:?}", a.0, w.0);
            }
        }
    }

    /// Each regrouping moves every position from where layout `from` holds it to where
    /// layout `to` does.
    #[test]
    fn regroup_moves_positions() {
        let all = [
            (16, 8),
            (8, 4),
            (4, 2),
            (2, 1),
            (1, 16),
            (16, 1),
            (1, 2),
            (2, 4),
            (4, 8),
            (8, 16),
        ];
        for (from, to) in all {
            // The registers of layout `from`, holding their positions.
            let mut held = [0; 32];
            for pos in 0..32 {
                held[lane(pos, from)] = pos;
            }
            for (r, idx) in regroup(from, to).iter().enumerate() {
                for (i, &j) in idx.iter().enumerate() {
                    assert_eq!(
                        held[j as usize],
                        first(i, to) + r * to,
                        "{from} -> {to}, lane {i}"
                    );
                }
            }
        }
    }

    type Forward = unsafe fn(&mut [i32], Prime, &Twiddles);
    type Inverse = unsafe fn(&mut [i32], Prime, &Twiddles);
    type Pointwise = unsafe fn(&mut [i32], &[i32], Prime);
    type Square = unsafe fn(&mut [i32], Prime);

    /// The kernels on `V` give exactly what the portable ones give: on random values in
    /// `(-q, q)` and at its ends, for every transform length up to 2^16.
    fn matches_portable(
        forward: Forward,
        forward_nega: Forward,
        inverse: Inverse,
        inverse_nega: Inverse,
        pointwise: Pointwise,
        square: Square,
    ) {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(43);
        let tables = Tables::new(17);
        for (p, tw) in PRIMES.into_iter().zip(&tables.tw) {
            let m = p.q - 1;
            for log in 3..=16 {
                let n = 1 << log;
                let x = samples(&mut rng, p.q, n)[..n].to_vec();
                let y = samples(&mut rng, p.q, n)[..n].to_vec();
                let ends: Vec<i32> = (0..n).map(|i| if i % 3 == 0 { m } else { -m }).collect();
                for x in [x, ends, vec![m; n], vec![-m; n]] {
                    let (mut a, mut b) = (x.clone(), x.clone());
                    // SAFETY: matches_portable receives Emu or CPU-checked AVX-512F kernels.
                    unsafe { forward(&mut a, p, tw) };
                    portable::forward(&mut b, p, tw);
                    assert!(a == b, "forward, n {n}");
                    let (mut a, mut b) = (x.clone(), x.clone());
                    // SAFETY: matches_portable receives Emu or CPU-checked AVX-512F kernels.
                    unsafe { forward_nega(&mut a, p, tw) };
                    portable::forward_nega(&mut b, p, tw);
                    assert!(a == b, "forward_nega, n {n}");
                    let (mut a, mut b) = (x.clone(), x.clone());
                    // SAFETY: the selected kernel supports this CPU; tw serves n points.
                    unsafe { inverse(&mut a, p, tw) };
                    portable::inverse(&mut b, p, tw);
                    assert!(a == b, "inverse, n {n}");
                    let (mut a, mut b) = (x.clone(), x.clone());
                    // SAFETY: the selected kernel supports this CPU; tw serves 2n points.
                    unsafe { inverse_nega(&mut a, p, tw) };
                    portable::inverse_nega(&mut b, p, tw);
                    assert!(a == b, "inverse_nega, n {n}");
                    let (mut a, mut b) = (x.clone(), x.clone());
                    // SAFETY: the selected kernel supports this CPU; a and y have length n.
                    unsafe { pointwise(&mut a, &y, p) };
                    portable::pointwise(&mut b, &y, p);
                    assert!(a == b, "pointwise, n {n}");
                    let (mut a, mut b) = (x.clone(), x.clone());
                    // SAFETY: the selected kernel supports this CPU; n is a valid transform length.
                    unsafe { square(&mut a, p) };
                    portable::square(&mut b, p);
                    assert!(a == b, "square, n {n}");
                }
            }
        }
    }

    /// Verifies chunk twiddle materialization through `MAX_LOG = 23` (including `g >= 1024`,
    /// where `m == 16` takes the factored path and `m <= 8` copies from `lo`).
    #[test]
    fn fill_chunk_twiddles_matches_get_at_max_log() {
        let tables = Tables::new(crate::ntt::tables::MAX_LOG);
        let max_g = (1usize << (crate::ntt::tables::MAX_LOG - L1_BLOCK.trailing_zeros())) - 1;
        let check = |fill: unsafe fn(&mut [i32; L1_BLOCK], &Twiddles, usize, Prime)| {
            for (p, tw) in PRIMES.into_iter().zip(&tables.tw) {
                for g in [8, 512, 1024, max_g] {
                    let mut local = [i32::MIN; L1_BLOCK];
                    // SAFETY: `fill` is `Emu` or CPU-checked AVX-512F, and `g <= max_g`.
                    unsafe { fill(&mut local, tw, g, p) };
                    let mut s = 0u32;
                    let mut m = 1usize;
                    while m < L1_BLOCK {
                        let base = g << s;
                        for b in 0..m {
                            assert_eq!(local[m + b], tw.get(base + b, p), "g {g}, m {m}, b {b}");
                        }
                        s += 1;
                        m *= 2;
                    }
                }
            }
        };
        check(|local, tw, g, p| {
            // SAFETY: Emu has no CPU requirements.
            let c = unsafe { Consts::<Emu>::new(p) };
            // SAFETY: Emu has no CPU requirements.
            unsafe { fill_chunk_twiddles_v::<Emu>(local, tw, g, p, &c) };
        });
        #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
        if crate::cpu::avx512f() {
            check(z::fill_chunk_twiddles);
        }
    }

    #[test]
    fn emulation_matches_portable() {
        matches_portable(
            forward_v::<Emu, false>,
            forward_v::<Emu, true>,
            inverse_v::<Emu, false>,
            inverse_v::<Emu, true>,
            pointwise_v::<Emu>,
            square_v::<Emu>,
        );
        garner_two_matches_portable(garner_two_v::<Emu>);
    }

    /// The two-prime Garner step gives exactly what the portable one gives, on residues in
    /// `(-q, q)` including both ends, with and without a scalar tail.
    fn garner_two_matches_portable(garner: unsafe fn(&mut [i32], &mut [i32])) {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(45);
        let [p1, p2, _] = PRIMES;
        for n in [0, 4, 12, 16, 20, 64, 100, 1 << 12] {
            let ends = |q: i32| (0..n).map(|i| [q - 1, 1 - q, 0][i % 3]).collect::<Vec<_>>();
            let random = |rng: &mut _, q| samples(rng, q, n)[..n].to_vec();
            let ends2: Vec<i32> = ends(p2.q).into_iter().rev().collect();
            for (x, y) in [
                (random(&mut rng, p1.q), random(&mut rng, p2.q)),
                (ends(p1.q), ends(p2.q)),
                (ends(p1.q), ends2),
            ] {
                let (mut a1, mut a2) = (x.clone(), y.clone());
                // SAFETY: Emu or a CPU-checked AVX-512F kernel; equal lengths.
                unsafe { garner(&mut a1, &mut a2) };
                let (mut b1, mut b2) = (x, y);
                crate::ntt::radix::garner_two_portable(&mut b1, &mut b2);
                assert!(a1 == b1 && a2 == b2, "garner_two, n {n}");
            }
        }
    }

    /// Set `BASE58_REQUIRE_IFMA` to fail instead of skipping on CPUs without AVX-512.
    #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
    #[test]
    fn avx512_matches_portable() {
        if !crate::cpu::avx512f() {
            assert!(
                std::env::var_os("BASE58_REQUIRE_IFMA").is_none(),
                "no AVX-512F"
            );
            eprintln!("skipped: no AVX-512F");
            return;
        }
        matches_portable(
            z::forward,
            z::forward_nega,
            z::inverse,
            z::inverse_nega,
            z::pointwise,
            z::square,
        );
        garner_two_matches_portable(z::garner_two);
    }
}
