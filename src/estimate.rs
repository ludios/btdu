//! How exact the results are, and how many items were not found yet.

/// About how many samples something would get, with the limits of the 95% confidence interval.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Estimate {
    pub low:    f64,
    pub center: f64,
    pub high:   f64,
}

impl Estimate {
    /// A number that isn't estimated.
    pub fn exact(number: f64) -> Estimate {
        Estimate { low: number, center: number, high: number }
    }

    /// Estimates the part of an item that got `samples` of `total` samples, as the
    /// [Wilson score interval](https://en.wikipedia.org/wiki/Binomial_proportion_confidence_interval#Wilson_score_interval).
    pub fn new(total: f64, samples: f64) -> Estimate {
        /// The standard score for a confidence of 95%.
        const Z: f64 = 1.96;
        if total == 0.0 || samples == 0.0 {
            return Estimate::exact(samples);
        }
        let part = samples / total;
        let square = Z * Z;
        let denominator = 1.0 + square / total;
        let center = (part + square / (2.0 * total)) / denominator;
        let spread = Z * (part * (1.0 - part) / total + square / (4.0 * total * total)).sqrt() / denominator;
        Estimate {
            low:    (center - spread).clamp(0.0, 1.0) * total,
            center: center * total,
            high:   (center + spread).clamp(0.0, 1.0) * total,
        }
    }

    /// The estimate in another unit, of which `factor` make one of this.
    pub fn times(self, factor: f64) -> Estimate {
        Estimate { low: self.low * factor, center: self.center * factor, high: self.high * factor }
    }

    /// The number after the ± sign.
    pub fn half_width(&self) -> f64 {
        (self.high - self.low) / 2.0
    }
}

/// Says about how many items of a directory don't have samples yet, or returns None if there are
/// probably none.
///
/// `samples` has the number of samples of each item that was found. `directory_samples` is their
/// number in the directory, and `coverage` the part of the groups that were probably found, from 0
/// to 1.
pub fn describe_undiscovered(
    samples: impl Iterator<Item = u64>,
    directory_samples: u64,
    coverage: f64,
) -> Option<String> {
    // How many items have exactly 1, 2, 3 and 4 samples
    let mut with = [0.0f64; 4];
    let mut found = 0;
    for samples in samples.filter(|&samples| samples > 0) {
        found += 1;
        if let 1..=4 = samples {
            with[samples as usize - 1] += 1.0;
        }
    }
    let [with_1, with_2, with_3, with_4] = with;
    if directory_samples == 0 {
        return None;
    }
    let unknown_number = Some(if found == 1 { "and possibly more items" } else { "and likely more items" }.to_string());
    if coverage < 0.3 {
        return unknown_number;
    }
    if with_1 == 0.0 {
        let enough = match found {
            0      => false,
            1      => directory_samples >= 100,
            2..=9  => directory_samples >= 50 * found,
            _      => true,
        };
        return if enough { None } else { unknown_number };
    }

    // https://en.wikipedia.org/wiki/Chao1_estimator
    let missing = if with_2 == 0.0 {
        with_1 * (with_1 - 1.0) / 2.0
    } else {
        with_1 * with_1 / (2.0 * with_2)
    };
    let describe = |qualifier| {
        let count = missing.ceil();
        let noun = if count == 1.0 { "item" } else { "items" };
        (count > 0.0).then(|| format!("and {qualifier}{count} more {noun}"))
    };
    if found >= 20 && (with_1 < 10.0 || with_1 / (found as f64) < 0.05 || missing < 5.0) {
        return describe("about ");
    }
    if with_2 < 5.0 {
        return unknown_number;
    }

    // Compare with a less biased estimate: if they disagree, neither is right
    let mut improved = missing;
    if with_3 > 0.0 && with_4 > 0.0 {
        improved += with_3 / (4.0 * with_4) * (with_1 - with_2 * with_3 / (2.0 * with_4)).max(0.0);
    } else if with_3 > 0.0 {
        improved *= 1.0 + with_3 / (2.0 * with_2);
    }
    if improved > 1.5 * missing {
        return unknown_number;
    }

    let ratio = with_1 / with_2;
    let variance = with_2 * (ratio.powi(4) / 4.0 + ratio.powi(3) + ratio.powi(2) / 2.0);
    let relative_error = 1.96 * variance.sqrt() / missing.max(1.0);
    describe(match relative_error {
        error if error > 0.5  => "roughly at least ",
        error if error > 0.25 => "roughly ",
        _                     => "~",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimates_are_between_nothing_and_everything() {
        assert_eq!(Estimate::new(0.0, 0.0), Estimate::exact(0.0));
        assert_eq!(Estimate::new(10.0, 0.0), Estimate::exact(0.0));
        let all = Estimate::new(10.0, 10.0);
        assert!(all.low > 7.0 && all.center < 10.0 && all.high == 10.0, "{all:?}");
        let half = Estimate::new(100.0, 50.0);
        assert!((half.center - 50.0).abs() < 1e-9 && (half.half_width() - 9.6).abs() < 0.1, "{half:?}");
    }

    #[test]
    fn missing_items_are_estimated_from_items_with_few_samples() {
        /// Items as (their number, the samples of each).
        fn describe(items: &[(usize, u64)], coverage: f64) -> Option<String> {
            let samples: Vec<_> = items.iter().flat_map(|&(count, samples)| vec![samples; count]).collect();
            describe_undiscovered(samples.iter().copied(), samples.iter().sum(), coverage)
        }
        let likely = Some("and likely more items".to_string());
        assert_eq!(describe(&[], 1.0), None);
        assert_eq!(describe(&[(1, 99)], 1.0), Some("and possibly more items".to_string()));
        assert_eq!(describe(&[(1, 100)], 1.0), None);
        assert_eq!(describe(&[(2, 49)], 1.0), likely);
        assert_eq!(describe(&[(2, 50)], 1.0), None);
        assert_eq!(describe(&[(10, 2)], 1.0), None);
        assert_eq!(describe(&[(10, 2)], 0.2), likely);
        assert_eq!(describe(&[(5, 1), (5, 2)], 0.9), Some("and roughly at least 3 more items".to_string()));
        assert_eq!(describe(&[(5, 1), (4, 2)], 0.9), likely);
        assert_eq!(describe(&[(2, 1), (30, 9)], 0.9), Some("and about 1 more item".to_string()));
        assert_eq!(describe(&[(1, 1), (30, 9)], 0.9), None);
        assert_eq!(describe(&[(200, 1), (200, 2), (50, 9)], 0.9), Some("and roughly 100 more items".to_string()));
        assert_eq!(describe(&[(1000, 1), (900, 2)], 0.9), Some("and ~556 more items".to_string()));
        assert_eq!(describe(&[(50, 1), (10, 2), (90, 3)], 0.9), likely);
    }
}
