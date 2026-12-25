//! Which kinds of data the samples found in each part of the space.

/// The number of parts that the space is divided into.
pub const SECTORS: usize = 1 << 13;

/// The part of the space that contains `position`, which is less than `total_size`.
pub fn sector(position: u64, total_size: u64) -> usize {
    assert!(position < total_size, "{position} is not less than {total_size}");
    (u128::from(position) * SECTORS as u128 / u128::from(total_size)) as usize
}

/// What a sample found.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Category {
    /// Data that files use.
    Data,
    /// Space of a device that isn't part of a chunk.
    Unallocated,
    /// Space of a device that the filesystem doesn't use at all.
    Slack,
    /// Data that nothing uses.
    Unused,
    System,
    Metadata,
    /// Data that nothing uses, but which btrfs keeps because something uses another part of its extent.
    Unreachable,
    Error,
    /// Data that only deleted subvolumes use.
    Orphan,
}

impl Category {
    const COUNT: usize = Category::Orphan as usize + 1;

    /// All except [`Category::Data`].
    const SPECIAL: [Category; Category::COUNT - 1] = [
        Category::Unallocated,
        Category::Slack,
        Category::Unused,
        Category::System,
        Category::Metadata,
        Category::Unreachable,
        Category::Error,
        Category::Orphan,
    ];
}

#[derive(Clone, Default)]
struct Sector {
    /// The number of samples of each category.
    samples: [u32; Category::COUNT],
    /// How many groups had their first sample here.
    groups: u32,
}

pub struct DiskMap {
    sectors: Vec<Sector>,
}

impl DiskMap {
    pub fn new() -> DiskMap {
        DiskMap { sectors: vec![Sector::default(); SECTORS] }
    }

    /// Adds a sample. `is_new` is whether it is the first one of its group.
    pub fn add(&mut self, sector: usize, category: Category, is_new: bool) {
        self.sectors[sector].samples[category as usize] += 1;
        self.sectors[sector].groups += u32::from(is_new);
    }

    /// Divides the space into `count` parts, and returns for each what most samples found there
    /// and the number of groups, or None if there are no samples. `count` is at most [`SECTORS`].
    pub fn summarize(&self, count: usize) -> Vec<Option<(Category, u32)>> {
        self.sectors
            .chunks_exact(SECTORS / count)
            .take(count)
            .map(|sectors| {
                let samples = |category| -> u64 {
                    sectors.iter().map(|sector| u64::from(sector.samples[category as usize])).sum()
                };
                let special: u64 = Category::SPECIAL.into_iter().map(samples).sum();
                let data = samples(Category::Data);
                if special + data == 0 {
                    return None;
                }
                let mut category = Category::Data;
                if special > data {
                    // The first of those with the most samples
                    let most = Category::SPECIAL.into_iter().rev().max_by_key(|&category| samples(category));
                    category = most.expect("there are special categories");
                }
                Some((category, sectors.iter().map(|sector| sector.groups).sum()))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sectors_have_the_same_size() {
        assert_eq!(sector(0, 1), 0);
        assert_eq!(sector(9, 10), SECTORS * 9 / 10);
        assert_eq!(sector(u64::MAX - 1, u64::MAX), SECTORS - 1);
        let size = SECTORS as u64 * 3;
        assert_eq!([2, 3, size - 1].map(|position| sector(position, size)), [0, 1, SECTORS - 1]);
    }

    #[test]
    fn a_part_shows_what_most_of_its_samples_found() {
        use Category::*;
        let mut map = DiskMap::new();
        let half = SECTORS / 2;
        assert_eq!(map.summarize(2), [None, None]);
        for (sector, category, is_new) in
            [(0, Data, true), (1, Metadata, true), (half - 1, Error, false), (half, Slack, false), (SECTORS - 1, Data, true)]
        {
            map.add(sector, category, is_new);
        }
        // Metadata comes before errors, and a half isn't most
        assert_eq!(map.summarize(2), [Some((Metadata, 2)), Some((Data, 1))]);
        map.add(2, Error, false);
        assert_eq!(map.summarize(2)[0], Some((Error, 2)));
        assert_eq!(map.summarize(SECTORS)[half], Some((Slack, 0)));
    }
}
