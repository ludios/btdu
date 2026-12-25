//! Sizes and durations: how the interface prints them, and how options write them.

use std::time::Duration;

/// Prefixes of the units of size, each 1000 times the one before.
const PREFIXES: [&str; 9] = ["", "K", "M", "G", "T", "P", "E", "Z", "Y"];

/// Splits a size into a number below 1000 and a prefix.
///
/// Returns the number, with the sign of `size`; how many of its digits after the decimal point to
/// print; and the prefix.
fn scale(size: f64) -> (f64, usize, &'static str) {
    let mut number = size + 0.0; // Don't print the sign of -0.0
    let mut power = 0;
    while number.abs() >= 1000.0 && power + 1 < PREFIXES.len() {
        number /= 1000.0;
        power += 1;
    }
    let digits = match number.abs() {
        0.0            => 1,
        n if n < 10.0  => 3,
        n if n < 100.0 => 2,
        _              => 1,
    };
    (number, digits, PREFIXES[power])
}

/// Prints a size in bytes, for example `1.234 MB`.
pub fn human_size(size: f64) -> String {
    if size == 0.0 {
        return "0".to_string();
    }
    let (number, digits, prefix) = scale(size);
    format!("{number:.digits$} {prefix}B")
}

/// Prints a size in bytes with a fixed width, for a column of a table.
pub fn human_size_aligned(size: f64) -> String {
    let (number, digits, prefix) = scale(size);
    format!("{number:5.digits$} {}B", if prefix.is_empty() { "  " } else { prefix })
}

/// Prints the difference between two sizes in bytes, always with a sign, for example `+1.234 MB`.
pub fn human_size_difference(size: f64) -> String {
    let (number, digits, prefix) = scale(size);
    format!("{number:+.digits$} {prefix}B")
}

/// Like [`human_size_difference`], but with a fixed width, for a column of a table.
pub fn human_size_difference_aligned(size: f64) -> String {
    let (number, digits, prefix) = scale(size);
    format!("{number:+6.digits$} {}B", if prefix.is_empty() { "  " } else { prefix })
}

/// Prints how long something took, for example `5.50s`.
pub fn human_duration(nanoseconds: f64) -> String {
    /// Each unit, and how many of it make one of the next unit.
    const UNITS: [(&str, f64); 7] = [
        ("ns", 1000.0),
        ("µs", 1000.0),
        ("ms", 1000.0),
        ("s",  60.0),
        ("m",  60.0),
        ("h",  24.0),
        ("d",  7.0),
    ];
    if nanoseconds == 0.0 {
        return "0".to_string();
    }
    let mut number = nanoseconds;
    let mut name = "w";
    for (unit, next) in UNITS {
        if number <= next {
            name = unit;
            break;
        }
        number /= next;
    }
    let digits = match number {
        n if n < 1.0  => 3,
        n if n < 10.0 => 2,
        _             => 1,
    };
    format!("{number:4.digits$}{name}")
}

/// Reads a size such as `1500`, `1.5k`, `1.5KB` or `1.5KiB`, rounded to whole bytes.
pub fn parse_size(text: &str) -> Result<u64, String> {
    let upper = text.trim().to_uppercase();
    let (mut number, base) = match upper.strip_suffix("IB") {
        Some(number) => (number, 1024.0f64),
        None         => (upper.strip_suffix('B').unwrap_or(&upper), 1000.0),
    };
    let mut power = 0;
    if let Some(prefix) = number.chars().next_back().filter(|c| c.is_ascii_alphabetic()) {
        number = &number[..number.len() - 1];
        power = PREFIXES
            .iter()
            .position(|p| p.starts_with(prefix))
            .ok_or_else(|| format!("unrecognized size suffix in '{text}'"))?;
    }
    let size = parse_number(number)? * base.powi(power as i32);
    if size >= u64::MAX as f64 {
        return Err(format!("'{text}' is too large"));
    }
    Ok(size.round() as u64)
}

/// Reads a decimal number without a sign or an exponent.
pub fn parse_number(text: &str) -> Result<f64, String> {
    let has_only_digits = text.bytes().all(|byte| byte.is_ascii_digit() || byte == b'.');
    let number = text.parse().ok().filter(|_| has_only_digits);
    number.ok_or_else(|| format!("'{text}' is not a number such as 12 or 3.45"))
}

/// Reads a duration such as `90s`, `1.5 hours` or `1 day, 1 hour and 30 minutes`. Only zero can
/// be written without a unit.
pub fn parse_duration(text: &str) -> Result<Duration, String> {
    let spaced = text.replace(" and ", " ").replace(", ", " ");
    let mut words = spaced.split_whitespace();
    let mut total = Duration::ZERO;
    let mut empty = true;
    while let Some(word) = words.next() {
        empty = false;
        let end = word.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(word.len());
        let (number, mut unit) = word.split_at(end);
        let number = parse_number(number)?;
        if unit.is_empty() {
            match words.next() {
                Some(next)            => unit = next,
                None if number == 0.0 => break,
                None                  => return Err(format!("'{text}' has a number without a unit")),
            }
        }
        let seconds = match unit.to_lowercase().replace('-', "").as_str() {
            "nanoseconds" | "nanosecond" | "nsecs" | "nsec"                                 => 1e-9,
            "hectonanoseconds" | "hectonanosecond" | "hnsecs" | "hns"                       => 1e-7,
            "microseconds" | "microsecond" | "usecs" | "usec" | "us" | "μsecs" | "μsec" | "μs" | "µs" => 1e-6,
            "milliseconds" | "millisecond" | "msecs" | "msec" | "ms"                        => 1e-3,
            "seconds" | "second" | "secs" | "sec" | "s"                                     => 1.0,
            "minutes" | "minute" | "mins" | "min" | "m"                                     => 60.0,
            "hours" | "hour" | "h"                                                          => 3600.0,
            "days" | "day" | "d"                                                            => 86400.0,
            "weeks" | "week" | "w"                                                          => 604800.0,
            _ => return Err(format!("unknown unit '{unit}'")),
        };
        let part = Duration::try_from_secs_f64(number * seconds).map_err(|error| error.to_string())?;
        total = total.checked_add(part).ok_or("the duration is too long")?;
    }
    if empty {
        return Err("no duration given".to_string());
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_are_printed_with_decimal_prefixes() {
        assert_eq!(human_size(0.0), "0");
        assert_eq!(human_size(1000.0), "1.000 KB");
        assert_eq!(human_size(8000.0), "8.000 KB");
        assert_eq!(human_size(8192.0), "8.192 KB");
        assert_eq!(human_size(1_000_000.0), "1.000 MB");
        assert_eq!(human_size(8_000_000.0), "8.000 MB");
        assert_eq!(human_size(8_000_000_000.0), "8.000 GB");
        assert_eq!(human_size(8_000_000_000_000.0), "8.000 TB");
        assert_eq!(human_size(8_000_000_000_100.0), "8.000 TB");
        assert_eq!(human_size(8_000_000_100_000.0), "8.000 TB");
        assert_eq!(human_size(8_000_100_000_000.0), "8.000 TB");
        assert_eq!(human_size(8_001_000_000_000.0), "8.001 TB");
        assert_eq!(human_size_difference(8000.0), "+8.000 KB");
        assert_eq!(human_size_difference(-8000.0), "-8.000 KB");
        assert_eq!(human_size_difference(8192.0), "+8.192 KB");
        assert_eq!(human_size_difference(-8192.0), "-8.192 KB");
        assert_eq!(human_size_difference(-0.0), "+0.0 B");
    }

    #[test]
    fn durations_are_printed_in_the_largest_unit() {
        assert_eq!(human_duration(5.5e9), "5.50s");
        assert_eq!(human_duration(0.0), "0");
    }

    #[test]
    fn sizes_are_read_with_decimal_and_binary_prefixes() {
        for (text, bytes) in [
            ("0",       0),
            ("1",       1),
            ("1b",      1),
            ("1k",      1000),
            ("1m",      1_000_000),
            ("1mib",    1024 * 1024),
            ("1.5k",    1500),
            ("1.5kb",   1500),
            ("1.5kib",  1536),
            ("4.1M",    4_100_000),
        ] {
            assert_eq!(parse_size(text), Ok(bytes), "{text}");
        }
        for text in ["", "k", "1x", "-1", "nan", "1 k b", "1e3", "20ZB"] {
            assert!(parse_size(text).is_err(), "{text}");
        }
    }

    #[test]
    fn durations_are_read_from_words() {
        let minutes = |n: u64| Duration::from_secs(n * 60);
        assert_eq!(parse_duration("1 day, 1 hour and 30 minutes"), Ok(minutes(25 * 60 + 30)));
        assert_eq!(parse_duration("0.5 hours"), Ok(minutes(30)));
        assert_eq!(parse_duration("1h30m"), Err("unknown unit 'h30m'".to_string()));
        assert_eq!(parse_duration("0"), Ok(Duration::ZERO));
        for text in ["", " ", "5", "s", "-5s", "5 parsecs", "1.2.3s"] {
            assert!(parse_duration(text).is_err(), "{text}");
        }
    }
}
