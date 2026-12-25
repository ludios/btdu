//! The JSON export, for other programs.
//!
//! It isn't always valid JSON: names that aren't UTF-8 are written as they are.

use std::collections::BTreeMap;
use std::io::{self, Write};

use crate::dataset::{Dataset, TreeNodeId};
use crate::samples::{SampleData, SampleType};

fn write_string(out: &mut impl Write, string: &[u8]) -> io::Result<()> {
    out.write_all(b"\"")?;
    // Write what doesn't need an escape sequence in one piece
    let mut rest = string;
    while let Some(position) = rest.iter().position(|b| matches!(b, 0..0x20 | 0x7f | b'"' | b'\\' | b'<' | b'>' | b'&')) {
        out.write_all(&rest[..position])?;
        match rest[position] {
            b'"'  => out.write_all(b"\\\"")?,
            b'\\' => out.write_all(b"\\\\")?,
            0x08  => out.write_all(b"\\b")?,
            0x0c  => out.write_all(b"\\f")?,
            b'\n' => out.write_all(b"\\n")?,
            b'\r' => out.write_all(b"\\r")?,
            b'\t' => out.write_all(b"\\t")?,
            other => write!(out, "\\u{other:04x}")?,
        }
        rest = &rest[position + 1..];
    }
    out.write_all(rest)?;
    out.write_all(b"\"")
}

/// Writes something before each item of a list except the first.
struct Separator(bool);

impl Separator {
    fn write(&mut self, out: &mut impl Write) -> io::Result<()> {
        if self.0 {
            out.write_all(b",")?;
        }
        self.0 = true;
        Ok(())
    }
}

fn write_samples(out: &mut impl Write, data: &SampleData) -> io::Result<()> {
    write!(out, r#"{{"samples":{},"duration":{},"offsets":["#, data.samples, data.duration)?;
    let mut separator = Separator(false);
    for offset in data.offsets {
        separator.write(out)?;
        let logical  = offset.logical;
        let device   = offset.device;
        let physical = offset.physical;
        write!(out, r#"{{"logical":{logical},"devID":{device},"physical":{physical}}}"#)?;
    }
    out.write_all(b"]}")
}

/// Formats a number like `%17e` in C.
fn scientific(number: f64) -> String {
    let text = format!("{number:.6e}");
    let (mantissa, exponent) = text.split_once('e').expect("the format has an exponent");
    let (sign, digits) = match exponent.strip_prefix('-') {
        Some(digits) => ('-', digits),
        None         => ('+', exponent),
    };
    format!("{:>17}", format!("{mantissa}e{sign}{digits:0>2}"))
}

/// Writes an item with everything in it.
fn write_node<D>(out: &mut impl Write, data: &Dataset<D>, node: TreeNodeId<D>, seen_as: bool) -> io::Result<()> {
    out.write_all(b"{\"name\":")?;
    match data.tree.name(node) {
        b""  => out.write_all(b"null")?,
        name => write_string(out, name)?,
    }

    out.write_all(b",\"data\":{")?;
    let totals = data.totals(node);
    let mut separator = Separator(false);
    for (name, kind) in ["represented", "exclusive", "shared"].into_iter().zip(SampleType::ALL) {
        if *totals.get(kind) != SampleData::default() {
            separator.write(out)?;
            write!(out, "\"{name}\":")?;
            write_samples(out, totals.get(kind))?;
        }
    }
    let distributed = [
        ("distributedSamples",  totals.distributed_samples),
        ("distributedDuration", totals.distributed_duration),
    ];
    for (name, number) in distributed {
        if number != 0.0 {
            separator.write(out)?;
            write!(out, "\"{name}\":{}", scientific(number))?;
        }
    }
    out.write_all(b"}")?;

    if let Some(marked) = data.own_mark(node) {
        write!(out, ",\"mark\":{marked}")?;
    }
    if seen_as {
        // Different paths can have the same names
        let mut paths = BTreeMap::<_, u64>::new();
        for (path, samples) in data.seen_as(node) {
            *paths.entry(data.paths.print(path)).or_default() += samples;
        }
        if !paths.is_empty() {
            out.write_all(b",\"seenAs\":{")?;
            let mut separator = Separator(false);
            for (path, samples) in paths {
                separator.write(out)?;
                write_string(out, &path)?;
                write!(out, ":{samples}")?;
            }
            out.write_all(b"}")?;
        }
    }

    out.write_all(b",\"children\":[")?;
    let mut separator = Separator(false);
    for child in data.tree.children(node) {
        separator.write(out)?;
        write_node(out, data, child, seen_as)?;
    }
    out.write_all(b"]}")
}

/// Prints a UUID in the usual form.
pub fn print_uuid(uuid: [u8; 16]) -> String {
    let mut text = String::new();
    for (index, byte) in uuid.iter().enumerate() {
        if matches!(index, 4 | 6 | 8 | 10) {
            text.push('-');
        }
        text += &format!("{byte:02x}");
    }
    text
}

/// Writes the tree with the numbers of all items.
///
/// `seen_as` is whether to include the other paths of the data of each file.
pub fn write<D>(data: &Dataset<D>, seen_as: bool, out: &mut impl Write) -> io::Result<()> {
    write!(out, "{{\"expert\":{},", data.expert)?;
    if data.physical {
        out.write_all(b"\"physical\":true,")?;
    }
    out.write_all(b"\"fsPath\":")?;
    write_string(out, &data.fs_path)?;
    write!(out, ",\"fsid\":\"{}\",\"totalSize\":{},\"root\":", print_uuid(data.fs_id), data.total_size)?;
    write_node(out, data, data.tree.root(), seen_as)?;
    out.write_all(b"}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_have_the_form_that_c_gives_them() {
        assert_eq!(scientific(47.0), "     4.700000e+01");
        assert_eq!(scientific(0.0001234567), "     1.234567e-04");
        assert_eq!(scientific(-1e100), "   -1.000000e+100");
    }

    #[test]
    fn strings_are_escaped() {
        let string = |text: &[u8]| {
            let mut out = Vec::new();
            write_string(&mut out, text).unwrap();
            out
        };
        assert_eq!(string(b"\0A<b>&\x7f\t\r\n\x08\x0c"), br#""\u0000A\u003cb\u003e\u0026\u007f\t\r\n\b\f""#);
        assert_eq!(string(b"a\"b\\\xff/"), b"\"a\\\"b\\\\\xff/\"");
        assert_eq!(string(b""), b"\"\"");
    }

    #[test]
    fn uuids_have_dashes() {
        let uuid = std::array::from_fn(|index| index as u8 * 17);
        assert_eq!(print_uuid(uuid), "00112233-4455-6677-8899-aabbccddeeff");
    }
}
