//! Seeded PRNG that reproduces upstream `seededRandom` (mulberry32) bit for
//! bit.

/// The mulberry32 generator upstream uses so that a recorded seed reproduces a
/// split.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mulberry32 {
	state: u32,
}

impl Mulberry32 {
	/// Seeds the generator. Upstream truncates its seed to 32 bits (`seed >>>
	/// 0`).
	pub const fn new(seed: u32) -> Self {
		Self { state: seed }
	}

	/// Next value in `[0, 1)`, identical to upstream's for the same seed and
	/// position.
	pub const fn next_f64(&mut self) -> f64 {
		self.state = self.state.wrapping_add(0x6d2b_79f5);
		let mut t = self.state;
		t = (t ^ (t >> 15)).wrapping_mul(t | 1);
		t ^= t.wrapping_add((t ^ (t >> 7)).wrapping_mul(t | 0x3d));
		(t ^ (t >> 14)) as f64 / 4_294_967_296.0
	}
}
