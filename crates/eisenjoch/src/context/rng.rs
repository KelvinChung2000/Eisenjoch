//! Faithful port of nextpnr's `DeterministicRNG`.
//!
//! Source: upstream YosysHQ nextpnr `main` @ `4d235150`,
//! `common/kernel/deterministic_rng.h`.
//!
//! ```text
//!  nextpnr -- Next Generation Place and Route
//!
//!  Copyright (C) 2018  Claire Xenia Wolf <claire@yosyshq.com>
//!  Copyright (C) 2018  Serge Bazanski <q3k@q3k.org>
//!
//!  Permission to use, copy, modify, and/or distribute this software for any
//!  purpose with or without fee is hereby granted, provided that the above
//!  copyright notice and this permission notice appear in all copies.
//!
//!  THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES
//!  WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF
//!  MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR
//!  ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
//!  WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN
//!  ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF
//!  OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.
//! ```
//!
//! xorshift64* with the multiply on the pre-advance state. Every nextpnr placer and router
//! draws from this stream, so any deviation makes seeds incomparable; golden-tested in
//! `tests/rng_golden_tests.rs`.

/// nextpnr's default RNG state, and the value `rngseed` falls back to for a
/// zero seed.
const DEFAULT_STATE: u64 = 0x3141_5926_5358_9793;

const XORSHIFT64STAR_MULTIPLIER: u64 = 0x2545_F491_4F6C_DD1D;

pub struct DeterministicRng {
    /// `rngstate` in nextpnr.
    state: u64,
}

impl Default for DeterministicRng {
    /// nextpnr's default constructor. Not `new(0)`: `rngseed(0)` also burns five draws.
    fn default() -> Self {
        Self {
            state: DEFAULT_STATE,
        }
    }
}

impl DeterministicRng {
    /// Create an RNG seeded with `seed`, equivalent to default-constructing
    /// and calling `rngseed(seed)`.
    pub fn new(seed: u64) -> Self {
        let mut rng = Self::default();
        rng.rngseed(seed);
        rng
    }

    /// `rngseed` -- a zero seed falls back to the default state, then five
    /// draws are discarded to wash out low-entropy seeds.
    pub fn rngseed(&mut self, seed: u64) {
        self.state = if seed != 0 { seed } else { DEFAULT_STATE };
        for _ in 0..5 {
            self.rng64();
        }
    }

    /// `rng64`, xorshift64*: the multiply uses the state before it advances.
    pub fn rng64(&mut self) -> u64 {
        let retval = self.state.wrapping_mul(XORSHIFT64STAR_MULTIPLIER);

        self.state ^= self.state >> 12;
        self.state ^= self.state << 25;
        self.state ^= self.state >> 27;

        retval
    }

    /// `rng` -- the low 30 bits of a draw.
    pub fn rng(&mut self) -> i32 {
        (self.rng64() & 0x3fff_ffff) as i32
    }

    /// `rng(n)`: uniform in `[0, n)` by rejection against the next power of two.
    ///
    /// # Panics
    ///
    /// Panics if `n <= 0`, like nextpnr's `assert(n > 0)`.
    pub fn rng_n(&mut self, n: i32) -> i32 {
        assert!(n > 0, "rng_n requires n > 0, got {n}");

        let mut m = n - 1;
        m |= m >> 1;
        m |= m >> 2;
        m |= m >> 4;
        m |= m >> 8;
        m |= m >> 16;
        m += 1;

        loop {
            let x = (self.rng64() & ((m - 1) as u64)) as i32;
            if x < n {
                return x;
            }
        }
    }

    /// `rngf`: in `[0, n)`, computed in `f32` throughout to match the C++ bit for bit.
    pub fn rngf(&mut self, n: f32) -> f32 {
        let draw = (self.rng64() & 0x3fff_ffff) as f32;
        draw * (n / 0x3fff_ffff_u32 as f32)
    }

    /// `shuffle`: nextpnr's ascending Fisher-Yates, swapping `i` with `i + rng(size - i)`.
    /// The descending variant yields different permutations from the same seed.
    pub fn shuffle<T>(&mut self, slice: &mut [T]) {
        let size = slice.len();
        for i in 0..size {
            let j = i + self.rng_n((size - i) as i32) as usize;
            if j > i {
                slice.swap(i, j);
            }
        }
    }

    /// `sorted_shuffle` -- sort, then shuffle, so the result does not depend
    /// on the caller's input order.
    pub fn sorted_shuffle<T: Ord>(&mut self, slice: &mut [T]) {
        slice.sort();
        self.shuffle(slice);
    }

    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        self.rng64()
    }

    #[inline]
    pub fn next_u32(&mut self) -> u32 {
        self.rng64() as u32
    }

    /// Delegates to [`Self::rng_n`], so unbiased.
    ///
    /// # Panics
    ///
    /// Panics if `max` is 0.
    #[inline]
    pub fn next_range(&mut self, max: u32) -> u32 {
        assert!(max > 0, "next_range requires max > 0");
        self.rng_n(max as i32) as u32
    }
}
