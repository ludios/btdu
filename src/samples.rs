//! What btdu remembers about samples.

/// How many of the latest places to remember.
pub const HISTORY: usize = 3;

/// A place on the filesystem from which a sample was taken.
///
/// These numbers are also in `.btdu` files. They are all `u64::MAX` if there is no place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Offset {
    /// The logical address, or [`Offset::HOLE`] or [`Offset::SLACK`].
    pub logical:  u64,
    /// The device, if physical space is sampled.
    pub device:   u64,
    /// The place on the device, if physical space is sampled.
    pub physical: u64,
}

impl Offset {
    pub const NONE: Offset = Offset { logical: u64::MAX, device: u64::MAX, physical: u64::MAX };

    /// Instead of a logical address: a part of a device that isn't allocated to a chunk.
    pub const HOLE: u64 = u64::MAX;

    /// Instead of a logical address: a part of a device after the end of the filesystem.
    pub const SLACK: u64 = u64::MAX - 1;
}

impl Default for Offset {
    fn default() -> Offset {
        Offset::NONE
    }
}

/// Which samples to count for an item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SampleType {
    /// Those that the item was chosen to represent. Each sample counts for one path.
    Represented,
    /// Those of data that nothing else uses.
    Exclusive,
    /// All of data that the item uses, as often as it uses it.
    Shared,
}

impl SampleType {
    pub const ALL: [SampleType; 3] = [SampleType::Represented, SampleType::Exclusive, SampleType::Shared];
}

/// A number of samples, with how long they took and where the latest were.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SampleData {
    pub samples:  u64,
    /// In units of 100 nanoseconds.
    pub duration: u64,
    /// The latest is the last. The first ones are [`Offset::NONE`] if there were fewer.
    pub offsets:  [Offset; HISTORY],
}

impl SampleData {
    /// One sample.
    pub fn one(offset: Offset, duration: u64) -> SampleData {
        SampleData { samples: 1, duration, offsets: [Offset::NONE, Offset::NONE, offset] }
    }

    /// Adds samples that were taken after these.
    pub fn add(&mut self, later: &SampleData) {
        self.samples  += later.samples;
        self.duration += later.duration;
        for offset in later.offsets {
            if offset != Offset::NONE {
                self.offsets.rotate_left(1);
                self.offsets[HISTORY - 1] = offset;
            }
        }
    }

    /// Takes out samples that were added before.
    pub fn remove(&mut self, other: &SampleData) {
        assert!(
            other.samples <= self.samples && other.duration <= self.duration,
            "removing more than there is: {other:?} from {self:?}",
        );
        self.samples  -= other.samples;
        self.duration -= other.duration;
        for i in 0..HISTORY {
            // `other` may have forgotten where its first samples were
            let is_removed = self.samples == 0 || other.offsets.contains(&self.offsets[i]);
            if self.offsets[i] != Offset::NONE && is_removed {
                self.offsets[..=i].rotate_right(1);
                self.offsets[0] = Offset::NONE;
            }
        }
    }
}

/// The latest places, with when they were sampled.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct History {
    /// The latest is the last.
    pub offsets: [Offset; HISTORY],
    /// How many samples there were in total after each of these was taken.
    pub seen:    [u64; HISTORY],
}

impl History {
    /// Adds what is in `other` if it is later than the first of these.
    pub fn merge(&mut self, other: &History) {
        for (&offset, &seen) in other.offsets.iter().zip(&other.seen) {
            if offset == Offset::NONE || seen <= self.seen[0] {
                continue;
            }
            // Find the last one that is earlier, and move it and those before it out of the way
            let last = self.seen.iter().rposition(|&other| seen > other).expect("the first is earlier");
            self.offsets[..=last].rotate_left(1);
            self.seen[..=last].rotate_left(1);
            self.offsets[last] = offset;
            self.seen[last] = seen;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offset(number: u64) -> Offset {
        Offset { logical: number, device: 0, physical: number }
    }

    #[test]
    fn the_latest_places_are_kept() {
        let mut data = SampleData::default();
        for number in 1..=4 {
            data.add(&SampleData::one(offset(number), 10));
        }
        assert_eq!(data, SampleData { samples: 4, duration: 40, offsets: [2, 3, 4].map(offset) });
        data.add(&SampleData { samples: 2, duration: 1, offsets: [Offset::NONE, offset(5), offset(6)] });
        assert_eq!(data.offsets, [4, 5, 6].map(offset));
        data.remove(&SampleData::one(offset(5), 10));
        assert_eq!(data, SampleData { samples: 5, duration: 31, offsets: [Offset::NONE, offset(4), offset(6)] });
        data.remove(&SampleData { samples: 5, duration: 31, offsets: [4, 5, 6].map(offset) });
        assert_eq!(data, SampleData::default());
    }

    #[test]
    fn merging_keeps_the_latest_of_both() {
        let mut target = History { offsets: [100, 200, 300].map(offset), seen: [1, 2, 3] };
        target.merge(&History { offsets: [Offset::NONE, Offset::NONE, offset(400)], seen: [0, 0, 5] });
        assert_eq!(target, History { offsets: [200, 300, 400].map(offset), seen: [2, 3, 5] });
        target.merge(&History { offsets: [1, 2, 350].map(offset), seen: [1, 2, 4] });
        assert_eq!(target, History { offsets: [300, 350, 400].map(offset), seen: [3, 4, 5] });
    }
}
