//! Where on the disk the samples were taken.

/// The number of parts that the space is divided into.
pub const SECTORS: usize = 1 << 13;

/// The part of the space that contains `position`, which is less than `total_size`.
pub fn sector(position: u64, total_size: u64) -> usize {
    assert!(position < total_size, "{position} is not less than {total_size}");
    (u128::from(position) * SECTORS as u128 / u128::from(total_size)) as usize
}
