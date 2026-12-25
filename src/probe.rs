//! Compares functions with those of the D program: see port/probe.py.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use crate::abbreviate::abbreviate;
use crate::estimate::describe_undiscovered;
use crate::paths::{GlobalPath, Paths};
use crate::random::Random;
use crate::rules::{PathRule, RuleKind, normalize};
use crate::units::*;

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap()).collect()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn text(field: &str) -> String {
    String::from_utf8(unhex(field)).unwrap()
}

/// Adds a path whose parts are separated by `:`.
fn add_path(paths: &mut Paths<()>, field: &str) -> GlobalPath<()> {
    let bytes = unhex(field);
    let mut path = GlobalPath { parent: None, sub_path: paths.sub_paths.root() };
    for (index, part) in bytes.split(|&byte| byte == b':').enumerate() {
        if index > 0 {
            path.parent = Some(paths.subvolumes.push(path));
        }
        let names = part.split(|&byte| byte == b'/').filter(|name| !name.is_empty());
        path.sub_path = paths.sub_paths.find_or_add_path(paths.sub_paths.root(), names);
    }
    path
}

fn parse_rule(kind: RuleKind, pattern: &str) -> PathRule {
    let pattern = [b"/fs/", &unhex(pattern)[..]].concat();
    PathRule::parse(kind, OsStr::from_bytes(&pattern), Path::new("/fs")).unwrap()
}

/// What the port makes of the same input as the D program.
fn run(fields: &[&str]) -> String {
    let number = |i: usize| fields[i].parse::<u64>().unwrap();
    match fields[0] {
        "size" => {
            let size = number(1) as f64 * number(2) as f64 / number(3) as f64;
            [
                human_size(size),
                human_size_aligned(size),
                human_size_difference(size),
                human_size_difference_aligned(0.0 - size),
            ]
            .join("|")
        }
        "duration" => human_duration(number(1) as f64 / number(2) as f64 * 100.0),
        "parse_size" => parse_size(&text(fields[1])).map_or("error".into(), |size| size.to_string()),
        "parse_duration" => {
            parse_duration(&text(fields[1])).map_or("error".into(), |duration| (duration.as_nanos() / 100).to_string())
        }
        "normalize" => hex(normalize(Path::new(OsStr::from_bytes(&unhex(fields[1])))).as_os_str().as_bytes()),
        "rule" => {
            let path = unhex(fields[2]);
            let names: Vec<_> = path.split(|&byte| byte == b'/').filter(|name| !name.is_empty()).collect();
            parse_rule(RuleKind::Prefer, fields[1]).matches(&names).to_string()
        }
        "choose" => {
            let rules: Vec<_> = fields[1]
                .split(',')
                .filter(|rule| !rule.is_empty())
                .map(|rule| {
                    let kind = if rule.starts_with('p') { RuleKind::Prefer } else { RuleKind::Ignore };
                    parse_rule(kind, &rule[1..])
                })
                .collect();
            let mut paths = Paths::new();
            let candidates: Vec<_> = fields[2].split(',').map(|path| add_path(&mut paths, path)).collect();
            paths.choose_representative(&candidates, &rules).to_string()
        }
        "compare" => {
            let mut paths = Paths::new();
            let a = add_path(&mut paths, fields[1]);
            let b = add_path(&mut paths, fields[2]);
            (paths.compare(a, b) as i32).to_string()
        }
        "print" => {
            let mut paths = Paths::new();
            let path = add_path(&mut paths, fields[1]);
            hex(&paths.print(path))
        }
        "abbreviate" => {
            let neighbor = |field: &str| if field == "-" { None } else { Some(text(field)) };
            let above = neighbor(fields[2]);
            let below = neighbor(fields[3]);
            let segments = abbreviate(&text(fields[1]), above.as_deref(), below.as_deref(), number(4) as usize);
            let segments = segments.iter().map(|segment| {
                format!("{}{}", if segment.is_unique { "u" } else { "c" }, hex(segment.text.as_bytes()))
            });
            segments.collect::<Vec<_>>().join(",")
        }
        "sector" => crate::disk_map::sector(number(2), number(1)).to_string(),
        "positions" => {
            let seed = Random::new(number(1) as u32).next_u32();
            let mut random = Random::new(seed);
            let positions: Vec<_> = (0..5).map(|_| random.below(number(2)).to_string()).collect();
            format!("{seed},{}", positions.join(","))
        }
        "undiscovered" => {
            let counts = fields[1].split(',').map(|count| count.parse::<usize>().unwrap());
            let samples: Vec<_> = (0..).zip(counts).flat_map(|(samples, count)| vec![samples; count]).collect();
            let coverage = 1.0 - number(2) as f64 / number(3) as f64;
            describe_undiscovered(samples.iter().copied(), samples.iter().sum(), coverage).unwrap_or_default()
        }
        kind => panic!("unknown kind {kind}"),
    }
}

/// Splits a printed size or duration into the number and what it is a multiple of.
fn split_unit(printed: &str) -> (f64, f64) {
    const UNITS: [(&str, f64); 17] = [
        ("ns", 1.0), ("µs", 1e3), ("ms", 1e6), ("s", 1e9), ("m", 60e9), ("h", 3600e9), ("d", 86400e9), ("w", 604800e9),
        ("KB", 1e3), ("MB", 1e6), ("GB", 1e9), ("TB", 1e12), ("PB", 1e15), ("EB", 1e18), ("ZB", 1e21), ("YB", 1e24), ("B", 1.0),
    ];
    if printed == "0" {
        return (0.0, 1.0);
    }
    let (suffix, unit) = UNITS.iter().find(|(suffix, _)| printed.ends_with(suffix)).unwrap();
    (printed.strip_suffix(suffix).unwrap().trim().parse().unwrap(), *unit)
}

/// Whether both printed numbers are equally far from `exact`, so that it doesn't matter which is
/// printed.
fn are_both_nearest(d: &str, ours: &str, exact: f64) -> bool {
    let (a, unit) = split_unit(d);
    let (b, same) = split_unit(ours);
    let middle = (a + b).abs() / 2.0;
    d == ours || unit == same && d.len() == ours.len() && (exact / unit - middle).abs() < 1e-9 * middle
}

/// Why a different result is fine, or None if it isn't.
///
/// `right` is the right result if port/probe.py knows it, or else `-`.
fn accept(fields: &[&str], d: &str, ours: &str, right: &str) -> Option<&'static str> {
    let number = |i: usize| fields[i].parse::<f64>().unwrap();
    match fields[0] {
        "size" => {
            let exact = number(1) * number(2) / number(3);
            let mut pairs = d.split('|').zip(ours.split('|'));
            pairs.all(|(d, ours)| are_both_nearest(d, ours, exact)).then_some("two numbers are equally near")
        }
        "duration" => {
            are_both_nearest(d, ours, number(1) / number(2) * 100.0).then_some("two numbers are equally near")
        }
        "parse_size" => {
            let d = d.parse::<f64>().ok()?;
            let ours = ours.parse::<f64>().ok()?;
            ((d - ours).abs() < 1.0 + d * 1e-15).then_some("the 16th digit differs")
        }
        "parse_duration" => {
            let difference = d.parse::<i64>().ok()? - ours.parse::<i64>().ok()?;
            (difference.abs() <= 3).then_some("each part was rounded down")
        }
        "rule" => (ours == right && ours == "true").then_some("the D program doesn't match a pattern it should"),
        _ => None,
    }
}

#[test]
#[ignore = "needs the results of the D program, from port/probe.py"]
fn probe() {
    let results = std::fs::read_to_string(std::env::var("PROBE_RESULTS").unwrap()).unwrap();
    let mut counts = BTreeMap::<_, usize>::new();
    let mut shown = BTreeMap::<_, usize>::new();
    for line in results.lines() {
        let fields: Vec<_> = line.split('\t').collect();
        let [input @ .., d, right] = &fields[..] else { panic!("bad line") };
        let ours = run(input);
        assert!(*right == "-" || ours == *right, "{input:?}: {ours}, but {right} is right");
        let result = match ours == *d {
            true  => "same",
            false => accept(input, d, &ours, right).unwrap_or("DIFFERENT"),
        };
        *counts.entry((input[0], result)).or_default() += 1;
        let shown = shown.entry((input[0], result)).or_default();
        if result != "same" && *shown < 5 {
            *shown += 1;
            println!("{result}: {input:?}: D {d}, Rust {ours}");
        }
    }
    println!("{counts:#?}");
    assert!(counts.keys().all(|(_, result)| *result != "DIFFERENT"));
}
