//! Sorting by the bits of the keys: large buffers scattered into parts
//! the near caches hold, each part then by its digits, the lowest first.
//! No more digits are looked at than tell most keys apart; what they
//! leave equal, and keys that share most of theirs, a comparing sort
//! puts in order.

/// What is sorted: the order of `bits` is that of `Ord`, but for ties.
pub trait Key: Copy + Ord {
    fn bits(self) -> u64;
}

macro_rules! key {
    ($($t:ty: $u:ty, $flip:expr);* $(;)?) => {
        $(impl Key for $t {
            #[inline]
            fn bits(self) -> u64 {
                u64::from((self as $u) ^ $flip)
            }
        })*
    };
}

key! {
    u8: u8, 0;
    u16: u16, 0;
    u32: u32, 0;
    u64: u64, 0;
    i8: u8, 1 << 7;
    i16: u16, 1 << 15;
    i32: u32, 1 << 31;
    i64: u64, 1 << 63;
}

/// A key and where it was.
impl Key for [u64; 2] {
    #[inline]
    fn bits(self) -> u64 {
        self[0]
    }
}

/// Fewer are compared.
const FEW: usize = 1024;

/// Elements of a part sorted by digits.
const PART: usize = 1 << 14;

/// The bits of a digit, at most, and the digits of a part.
const DIGIT: u32 = 8;
const STEPS: usize = 3;

/// The bits a part is scattered by, at most.
const WIDE: u32 = 9;

/// `xs` ascending.
pub fn sort<T: Key>(xs: &mut [T]) {
    let n = xs.len();
    if n < FEW || u32::try_from(n).is_err() {
        xs.sort_unstable();
        return;
    }
    let (mut up, mut down) = (true, true);
    let (mut lo, mut hi, mut last) = (xs[0], xs[0], xs[0]);
    for &x in xs.iter() {
        up &= last <= x;
        down &= last >= x;
        last = x;
        lo = lo.min(x);
        hi = hi.max(x);
    }
    if up {
        return;
    }
    if down {
        xs.reverse();
        return;
    }
    let lo = lo.bits();
    let bits = 64 - (hi.bits() - lo).leading_zeros();
    let (Some(mut spare), Some(mut count)) = (Spare::new(n, xs[0]), Spare::new(COUNTS, 0)) else {
        xs.sort_unstable();
        return;
    };
    split(xs, spare.all(), lo, bits, count.all());
}

/// Counts for the digits of a part, and for each split around it: one
/// takes 5 bits or more.
const COUNTS: usize = (STEPS << DIGIT) + 64usize.div_ceil(5) * (1 << WIDE);

/// Memory outside the heap for a while.
struct Spare<T> {
    p: *mut T,
    n: usize,
}

impl<T: Copy> Spare<T> {
    /// `n` times `x`; none when there is no memory for them.
    fn new(n: usize, x: T) -> Option<Self> {
        let size = n.checked_mul(size_of::<T>())?;
        // SAFETY: plain memory, aligned for what has no larger alignment
        // than a `u64`.
        let p = unsafe { libc::malloc(size) }.cast::<T>();
        if p.is_null() {
            return None;
        }
        huge(p, size);
        for i in 0..n {
            // SAFETY: element `i` of the allocation.
            unsafe { p.add(i).write(x) };
        }
        Some(Self { p, n })
    }

    const fn all(&mut self) -> &mut [T] {
        // SAFETY: `n` elements written by `new`.
        unsafe { core::slice::from_raw_parts_mut(self.p, self.n) }
    }
}

impl<T> Drop for Spare<T> {
    fn drop(&mut self) {
        // SAFETY: from `malloc`, once.
        unsafe { libc::free(self.p.cast()) };
    }
}

/// Ask for large pages behind the `size` bytes at `p`: touching small ones
/// the first time costs as much as the sort.
#[allow(clippy::missing_const_for_fn)] // but where it asks
fn huge<T>(p: *mut T, size: usize) {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    if size >= 4 << 20 {
        const PAGE: usize = 1 << 21;
        let skip = p.addr().wrapping_neg() & (PAGE - 1);
        let len = (size - skip) & !(PAGE - 1);
        // SAFETY: whole pages inside the allocation; advice changes no byte.
        unsafe { libc::madvise(p.byte_add(skip).cast(), len, libc::MADV_HUGEPAGE) };
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let _ = (p, size);
}

/// Sort `a` by the low `bits` of its keys past `lo`, the others equal.
/// `t` is as long.
fn split<T: Key>(a: &mut [T], t: &mut [T], lo: u64, bits: u32, count: &mut [u32]) {
    let len = a.len();
    if bits == 0 {
        return;
    }
    if len <= PART || bits <= 2 * DIGIT {
        digits(a, t, lo, bits, count, false);
        return;
    }
    let wide = (len.ilog2() - 12).clamp(5, WIDE);
    let low = bits - wide;
    let mask = (1usize << wide) - 1;
    let at = |x: T| ((x.bits() - lo) >> low) as usize & mask;
    let (next, count) = count.split_at_mut(mask + 1);
    next.fill(0);
    for &x in a.iter() {
        next[at(x)] += 1;
    }
    let most = next.iter().copied().max().unwrap_or(0) as usize;
    if most == len {
        split(a, t, lo, low, count);
        return;
    }
    if most > len / 4 {
        a.sort_unstable();
        return;
    }
    scatter(a, t, next, at);
    // `next` is where each part ends now.
    let mut from = 0;
    for &mut end in next {
        let part = from..end as usize;
        from = end as usize;
        let (src, dst) = (&mut t[part.clone()], &mut a[part]);
        if src.len() > PART && low > 2 * DIGIT {
            split(src, dst, lo, low, count);
            dst.copy_from_slice(src);
        } else {
            digits(src, dst, lo, low, count, true);
        }
    }
}

/// Sort `a` as `split` does, by its digits; the result in `t` when `over`.
fn digits<T: Key>(a: &mut [T], t: &mut [T], lo: u64, bits: u32, count: &mut [u32], over: bool) {
    let len = a.len();
    if len < 128 {
        a.sort_unstable();
        if over {
            t.copy_from_slice(a);
        }
        return;
    }
    let mut take = (len.ilog2() + 3).min(STEPS as u32 * DIGIT);
    if take % DIGIT == 1 {
        take -= 1;
    }
    if bits <= 2 * DIGIT {
        take = bits;
    }
    let take = take.min(bits);
    let steps = take.div_ceil(DIGIT) as usize;
    let wide = take.div_ceil(steps as u32);
    let base = bits - take;
    let all = (1u64 << take) - 1;
    let mask = (1usize << wide) - 1;
    let digit = |x: T, step: usize| {
        let d = ((x.bits() - lo) >> base) & all;
        (d >> (wide * step as u32)) as usize & mask
    };
    count[..steps << wide].fill(0);
    for &x in a.iter() {
        for step in 0..steps {
            count[(step << wide) + digit(x, step)] += 1;
        }
    }
    // Too much alike, and more bits to tell them apart by.
    if base > 0
        && count[..steps << wide]
            .iter()
            .any(|&many| many as usize > len / 4)
    {
        a.sort_unstable();
        if over {
            t.copy_from_slice(a);
        }
        return;
    }
    let (mut from, mut to) = (a, t);
    for step in 0..steps {
        scatter(from, to, &mut count[step << wide..][..=mask], |x| {
            digit(x, step)
        });
        core::mem::swap(&mut from, &mut to);
    }
    if (steps % 2 == 1) != over {
        to.copy_from_slice(from);
        core::mem::swap(&mut from, &mut to);
    }
    if base == 0 {
        return;
    }
    let top = |x: T| (x.bits() - lo) >> base;
    let mut i = 0;
    while i + 1 < len {
        let key = top(from[i]);
        let mut j = i + 1;
        while j < len && top(from[j]) == key {
            j += 1;
        }
        if j > i + 1 {
            from[i..j].sort_unstable();
        }
        i = j;
    }
}

/// Each of `a`, in turn, to the next place of its part in `b`. `next`:
/// how many go to each part, and after it where each ends.
#[inline]
fn scatter<T: Key>(a: &[T], b: &mut [T], next: &mut [u32], at: impl Fn(T) -> usize) {
    let mut sum = 0;
    for x in next.iter_mut() {
        sum += core::mem::replace(x, sum);
    }
    assert!(sum as usize == a.len() && a.len() == b.len());
    for &x in a {
        // SAFETY: `next` counted each `at`, so there is a place for each
        // element, all below the sum.
        unsafe {
            let p = next.get_unchecked_mut(at(x));
            *b.get_unchecked_mut(*p as usize) = x;
            *p += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(s: &mut u64) -> u64 {
        *s ^= *s << 13;
        *s ^= *s >> 7;
        *s ^= *s << 17;
        *s
    }

    fn check<T: Key + core::fmt::Debug>(f: impl Fn(u64, usize) -> T) {
        let mut s = 88_172_645_463_325_252;
        for n in [0, 1, 1023, 1024, 1500, 4096, 16384, 16385, 40_000, 200_000] {
            let mut a: Vec<T> = (0..n).map(|i| f(step(&mut s), i)).collect();
            let mut b = a.clone();
            sort(&mut a);
            b.sort();
            assert!(a == b, "{n}");
        }
    }

    #[test]
    #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
    fn orders() {
        check(|r, _| r);
        check(|r, _| r as i64);
        check(|r, _| (r % 1000) as i64 - 500);
        check(|r, _| r as u32);
        check(|r, _| (r >> 9) as i32);
        check(|r, _| (r >> 9) as u16);
        check(|r, _| (r >> 9) as i16);
        check(|r, _| (r >> 9) as u8);
        check(|r, _| (r >> 9) as i8);
        check(|_, i| i as u64);
        check(|_, i| !(i as u64));
        check(|_, _| 7u64);
        check(|r, _| [0, u64::MAX, 1 << 63][r as usize % 3]);
        check(|r, _| [i64::MIN, i64::MAX, -1, 0][r as usize % 4]);
        check(|r, i| if r % 100 == 0 { r } else { i as u64 });
        check(|r, _| ((r % 4) << 60) | (r >> 32));
        check(|r, i| ((r % 3) << 56) | ((i as u64 % 7) << 40) | (r >> 44));
        // Ties by place.
        check(|r, i| [r % 50, i as u64]);
        check(|r, i| [r, i as u64]);
        check(|r, i| [(r % 300) << 50, i as u64]);
    }
}
