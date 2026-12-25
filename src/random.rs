//! The same random numbers as the versions of btdu that were written in D, so that `--seed` still
//! chooses the same samples.

use rand_mt::Mt;

pub struct Random(Mt);

impl Random {
    pub fn new(seed: u32) -> Random {
        Random(Mt::new(seed))
    }

    /// A random number between 0 and the largest `u32`.
    pub fn next_u32(&mut self) -> u32 {
        self.0.next_u32()
    }

    /// A random number that is less than `limit`, which can't be 0.
    pub fn below(&mut self, limit: u64) -> u64 {
        loop {
            let high = self.next_u32();
            let low  = self.next_u32();
            let number = u64::from(high) << 32 | u64::from(low);
            let remainder = number % limit;
            // The largest numbers are an incomplete run of remainders if `limit` doesn't divide
            // 2^64. Using them would make small remainders likelier than others.
            if number - remainder <= u64::MAX - (limit - 1) {
                return remainder;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// These numbers come from the D program.
    #[test]
    fn a_seed_gives_the_same_numbers_as_in_d() {
        let mut random = Random::new(0);
        let seeds: [u32; 4] = std::array::from_fn(|_| random.next_u32());
        assert_eq!(seeds, [2357136044, 2546248239, 3071714933, 3626093760]);

        let mut random = Random::new(seeds[0]);
        let positions: [u64; 5] = std::array::from_fn(|_| random.below(1_000_000_000_000));
        assert_eq!(positions, [603952854181, 904490366072, 681835566754, 998487961044, 899807550487]);

        // Almost half of the numbers are rejected here
        let mut random = Random::new(seeds[0]);
        let positions: [u64; 3] = std::array::from_fn(|_| random.below((1 << 63) + 1));
        assert_eq!(positions, [2948243904490366072, 7208752681835566754, 2053719866408104328]);
    }

    #[test]
    fn limits_that_divide_the_range_do_not_reject_anything() {
        for limit in [1, 2, 1 << 63] {
            let mut random = Random::new(1);
            let mut same = Random::new(1);
            for _ in 0..100 {
                let number = u64::from(same.next_u32()) << 32 | u64::from(same.next_u32());
                assert_eq!(random.below(limit), number % limit);
            }
        }
    }
}
