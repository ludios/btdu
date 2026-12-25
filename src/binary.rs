//! `.btdu` files, which have everything that btdu knows about the samples of a filesystem.
//!
//! Such a file consists of:
//!
//! - the magic bytes `BTDU\0BIN`
//! - the version and the flags, 4 bytes each, with the lowest first
//! - since version 2: the UUID of the filesystem, 16 bytes
//! - the total size of the filesystem: a number
//! - the path at which it was mounted: a string
//! - the names: their number, then a string for each. They are sorted, and all different
//! - the paths inside of subvolumes: a table of (name, parent)
//! - the subvolumes: a table of (id, parent, path inside the parent)
//! - the nodes that other parts of the file refer to: a table of (parent, name). The first is the
//!   root of the tree
//! - the groups: their number, then for each group
//!     - its root: a row of the table of nodes
//!     - its paths: a table of (subvolume, path inside of it)
//!     - the number of its samples, and how long they took
//!     - its latest places: 3 rows of (logical, device, physical)
//!     - when those were sampled: 3 rows of 1 number
//!     - which of its paths represents it
//! - the marks: their number, then for each a row of the table of nodes, and a byte that isn't 0 if
//!   that node is marked
//!
//! A number takes 1 to 10 bytes, which have 7 bits each, the lowest first. The highest bit of each
//! byte says whether another one follows. A string is the number of its bytes, and then these.
//!
//! A table is the number of its rows, and then these. Rows refer to rows of other tables, or to
//! earlier ones of the same table, by their position, which is [`NONE`] for the root. Instead of
//! each number, a row has the difference to the same number in the row before, which can be
//! negative and wraps around. The difference N is stored as the number 2N, or -2N-1 if N is
//! negative.

use std::io::{self, BufRead, Write};
use std::iter;

use crate::arena::{Id, SideTable};
use crate::dataset::{Dataset, Subvolume};
use crate::names::{NameTree, NodeId, is_special};
use crate::paths::GlobalPath;
use crate::samples::{HISTORY, Offset, SampleData};

#[cfg(test)]
mod tests;

const MAGIC: &[u8; 8] = b"BTDU\0BIN";
const LATEST_VERSION: u32 = 2;

/// The flag of samples that were taken with --expert. It says nothing about the file, which always
/// has all metrics.
const EXPERT: u32 = 1;
/// The flag of samples of physical space.
const PHYSICAL: u32 = 2;

/// Instead of a position in a table: the root, which isn't in the table.
const NONE: u64 = u64::MAX;

// Reading

type Result<T> = std::result::Result<T, String>;

struct Reader<R> {
    input: R,
}

impl<R: BufRead> Reader<R> {
    /// The next bytes: at least one, and as many as are available without waiting.
    fn buffer(&mut self) -> Result<&[u8]> {
        let buffer = self.input.fill_buf().map_err(|error| error.to_string())?;
        if buffer.is_empty() {
            return Err("it ends too early".to_string());
        }
        Ok(buffer)
    }

    /// Reads `count` bytes, and appends them to `out`.
    fn bytes(&mut self, mut count: u64, out: &mut Vec<u8>) -> Result<()> {
        while count > 0 {
            let buffer = self.buffer()?;
            let length = count.min(buffer.len() as u64) as usize;
            out.extend(&buffer[..length]);
            self.input.consume(length);
            count -= length as u64;
        }
        Ok(())
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let mut bytes = Vec::new();
        self.bytes(N as u64, &mut bytes)?;
        Ok(bytes.try_into().expect("there are N bytes"))
    }

    fn number(&mut self) -> Result<u64> {
        let mut result = 0;
        for shift in (0..64).step_by(7) {
            let byte = self.buffer()?[0];
            self.input.consume(1);
            // The last byte has only one bit
            if shift == 63 && byte > 1 {
                break;
            }
            result |= u64::from(byte & 0x7f) << shift;
            if byte < 0x80 {
                return Ok(result);
            }
        }
        Err("a number is too large".to_string())
    }

    /// Reads rows of a table, and calls `each` with every row.
    fn rows<const N: usize>(&mut self, count: u64, mut each: impl FnMut([u64; N]) -> Result<()>) -> Result<()> {
        let mut row = [0u64; N];
        for _ in 0..count {
            for value in &mut row {
                let number = self.number()?;
                let difference = (number >> 1) ^ (number & 1).wrapping_neg();
                *value = value.wrapping_add(difference);
            }
            each(row)?;
        }
        Ok(())
    }
}

/// The item at a position that the file says.
fn get<T: Copy>(items: &[T], position: u64) -> Result<T> {
    let item = usize::try_from(position).ok().and_then(|position| items.get(position));
    item.copied().ok_or_else(|| "it refers to something that isn't there".to_string())
}

/// A list of strings that takes less memory than a `Vec<Vec<u8>>`.
struct Strings {
    bytes: Vec<u8>,
    /// Where each string ends in `bytes`.
    ends:  Vec<usize>,
}

impl Strings {
    fn read(input: &mut Reader<impl BufRead>) -> Result<Strings> {
        let mut strings = Strings { bytes: Vec::new(), ends: Vec::new() };
        for _ in 0..input.number()? {
            let length = input.number()?;
            input.bytes(length, &mut strings.bytes)?;
            strings.ends.push(strings.bytes.len());
        }
        Ok(strings)
    }

    fn get(&self, position: u64) -> Result<&[u8]> {
        let end = get(&self.ends, position)?;
        let start = if position == 0 { 0 } else { get(&self.ends, position - 1)? };
        Ok(&self.bytes[start..end])
    }

    /// The string at a position, if it can be the name of a file or of something special.
    ///
    /// Names become paths of files that the user can delete, so the names of other files, such as
    /// `..`, are errors.
    fn name(&self, position: u64) -> Result<&[u8]> {
        let name = self.get(position)?;
        let is_file = !matches!(name, b"" | b"." | b"..") && !name.contains(&0);
        if name.contains(&b'/') || !(is_file || is_special(name)) {
            return Err(format!("it has the impossible name '{}'", name.escape_ascii()));
        }
        Ok(name)
    }
}

/// Whether a node is in the path of an error, which says where the error happened.
fn is_in_error<D, T>(tree: &NameTree<D, T>, node: NodeId<D, T>) -> bool {
    tree.ancestors(node).any(|node| tree.name(node) == b"\0ERROR")
}

/// Reads a `.btdu` file.
///
/// If the filesystem was mounted at `/`, the paths of errors that the D program wrote start with
/// two slashes, with an empty name between them, which this leaves out.
///
/// `expert` is whether to show all metrics. The file has them in any case.
pub fn read<D>(input: impl BufRead, expert: bool) -> Result<Dataset<D>> {
    let mut input = Reader { input };
    let magic: [u8; MAGIC.len()] = input.array()?;
    if magic != *MAGIC {
        return Err("it isn't a .btdu file".to_string());
    }
    let version = u32::from_le_bytes(input.array()?);
    if !(1..=LATEST_VERSION).contains(&version) {
        return Err(format!("this btdu can't read version {version} of the format"));
    }
    let flags = u32::from_le_bytes(input.array()?);

    let mut data = Dataset::new();
    data.expert = expert;
    data.physical = flags & PHYSICAL != 0;
    if version >= 2 {
        data.fs_id = input.array()?;
    }
    data.total_size = input.number()?;
    let length = input.number()?;
    input.bytes(length, &mut data.fs_path)?;
    let strings = Strings::read(&mut input)?;

    let mut sub_paths = Vec::new();
    let top = data.paths.sub_paths.root();
    let count = input.number()?;
    input.rows(count, |[name, parent]| {
        let parent = if parent == NONE { top } else { get(&sub_paths, parent)? };
        if strings.get(name)?.is_empty() && is_in_error(&data.paths.sub_paths, parent) {
            sub_paths.push(parent);
        } else {
            sub_paths.push(data.paths.sub_paths.add_unlisted(parent, strings.name(name)?, ()));
        }
        Ok(())
    })?;
    let sub_path = |position| if position == NONE { Ok(top) } else { get(&sub_paths, position) };

    let mut subvolumes = Vec::new();
    let count = input.number()?;
    input.rows(count, |[id, parent, path]| {
        let parent = if parent == NONE { None } else { Some(get(&subvolumes, parent)?) };
        let path = data.paths.subvolumes.push(GlobalPath { parent, sub_path: sub_path(path)? });
        subvolumes.push(path);
        // The D program writes some subvolumes without their ids
        if id != NONE {
            data.subvolumes.insert(id, Subvolume { path, is_orphan: false });
        }
        Ok(())
    })?;

    let mut nodes = Vec::new();
    let count = input.number()?;
    input.rows(count, |[parent, name]| {
        if nodes.is_empty() {
            if parent != NONE || !strings.get(name)?.is_empty() {
                return Err("its tree doesn't start with the root".to_string());
            }
            nodes.push(data.tree.root());
            return Ok(());
        }
        let parent = get(&nodes, parent)?;
        if strings.get(name)?.is_empty() && is_in_error(&data.tree, parent) {
            nodes.push(parent);
        } else {
            nodes.push(data.tree.find_or_add(parent, strings.name(name)?));
        }
        Ok(())
    })?;
    drop(strings);

    // Only a damaged file has so many samples that adding them up fails
    let mut uses = 0u64;
    let mut duration = 0u64;
    for _ in 0..input.number()? {
        let root = get(&nodes, input.number()?)?;
        let mut paths = Vec::new();
        let count = input.number()?;
        input.rows(count, |[parent, path]| {
            let parent = if parent == NONE { None } else { Some(get(&subvolumes, parent)?) };
            paths.push(GlobalPath { parent, sub_path: sub_path(path)? });
            Ok(())
        })?;
        let mut group = SampleData { samples: input.number()?, duration: input.number()?, ..Default::default() };
        let mut index = 0;
        input.rows(HISTORY as u64, |[logical, device, physical]| {
            group.offsets[index] = Offset { logical, device, physical };
            index += 1;
            Ok(())
        })?;
        let mut seen = Vec::new();
        input.rows(HISTORY as u64, |[number]| {
            seen.push(number);
            Ok(())
        })?;
        let representative = input.number()?;
        get(&paths, representative)?;

        let sum = |sum: u64, number: u64| number.checked_mul(paths.len() as u64)?.checked_add(sum);
        uses     = sum(uses, group.samples).ok_or("it has too many samples")?;
        duration = sum(duration, group.duration).ok_or("its samples took too long")?;
        let seen = seen.try_into().expect("there is one for each offset");
        data.import_group(root, paths, representative as usize, group, seen);
    }

    for _ in 0..input.number()? {
        let node = get(&nodes, input.number()?)?;
        let [marked] = input.array()?;
        data.set_mark(node, marked != 0);
    }
    if !input.input.fill_buf().map_err(|error| error.to_string())?.is_empty() {
        return Err("there is something after its end".to_string());
    }
    Ok(data)
}

// Writing

fn write_number(out: &mut impl Write, mut number: u64) -> io::Result<()> {
    while number >= 0x80 {
        out.write_all(&[number as u8 | 0x80])?;
        number >>= 7;
    }
    out.write_all(&[number as u8])
}

fn write_string(out: &mut impl Write, string: &[u8]) -> io::Result<()> {
    write_number(out, string.len() as u64)?;
    out.write_all(string)
}

/// Writes rows of a table, without their number.
fn write_rows<const N: usize>(out: &mut impl Write, rows: impl Iterator<Item = [u64; N]>) -> io::Result<()> {
    let mut previous = [0; N];
    for row in rows {
        for (value, previous) in row.iter().zip(previous) {
            let difference = value.wrapping_sub(previous) as i64;
            write_number(out, ((difference << 1) ^ (difference >> 63)) as u64)?;
        }
        previous = row;
    }
    Ok(())
}

fn write_table<const N: usize>(out: &mut impl Write, rows: impl ExactSizeIterator<Item = [u64; N]>) -> io::Result<()> {
    write_number(out, rows.len() as u64)?;
    write_rows(out, rows)
}

/// The items of an arena that go into a table of the file.
struct Selection<D, T> {
    /// Where each item is in the table. [`NONE`] if it isn't there. Until [`Self::finish`], all
    /// that will be there have the position 0.
    positions: SideTable<D, T, u64>,
}

impl<D, T> Selection<D, T> {
    /// Makes a selection for an arena with `len` items, without any of them.
    fn new(len: usize) -> Selection<D, T> {
        Selection { positions: SideTable::new(len, NONE) }
    }

    /// Selects an item and those that contain it.
    fn add(&mut self, item_and_ancestors: impl Iterator<Item = Id<D, T>>) {
        for item in item_and_ancestors {
            if self.positions[item] != NONE {
                break;
            }
            self.positions[item] = 0;
        }
    }

    /// Gives a position to each selected item, and returns these in the order of their positions.
    ///
    /// `ids` are all items of the arena, in their order. An item was added to its arena after the
    /// one that contains it, so the file has them in this order too.
    fn finish(&mut self, ids: impl Iterator<Item = Id<D, T>>) -> Vec<Id<D, T>> {
        let selected: Vec<_> = ids.filter(|&id| self.positions[id] != NONE).collect();
        for (position, &id) in selected.iter().enumerate() {
            self.positions[id] = position as u64;
        }
        selected
    }

    fn position(&self, item: Option<Id<D, T>>) -> u64 {
        item.map_or(NONE, |item| self.positions[item])
    }
}

/// Writes a `.btdu` file. It has only names that belong to samples, subvolumes or marks.
pub fn write<D>(data: &Dataset<D>, out: &mut impl Write) -> io::Result<()> {
    let subvolumes = &data.paths.subvolumes;
    let sub_paths  = &data.paths.sub_paths;
    let tree       = &data.tree;
    let marks      = data.marks();

    let mut subvolume_rows = Selection::new(subvolumes.len());
    let paths = data.groups().flat_map(|group| data.group_paths(group));
    for subvolume in data.subvolumes.values().map(|subvolume| Some(subvolume.path)).chain(paths.map(|path| path.parent)) {
        subvolume_rows.add(iter::successors(subvolume, |&subvolume| subvolumes[subvolume].parent));
    }
    let used_subvolumes = subvolume_rows.finish(subvolumes.ids());

    let mut sub_path_rows = Selection::new(sub_paths.len());
    let paths = data.groups().flat_map(|group| data.group_paths(group));
    for path in used_subvolumes.iter().map(|&subvolume| &subvolumes[subvolume]).chain(paths) {
        sub_path_rows.add(sub_paths.ancestors(path.sub_path).take_while(|&path| path != sub_paths.root()));
    }
    let used_sub_paths = sub_path_rows.finish(sub_paths.ids());

    let mut node_rows = Selection::new(tree.len());
    let marked = marks.iter().map(|&(node, _)| node);
    for node in iter::once(tree.root()).chain(data.groups().map(|group| group.root)).chain(marked) {
        node_rows.add(tree.ancestors(node));
    }
    let used_nodes = node_rows.finish(tree.ids());

    let names = used_sub_paths.iter().map(|&path| sub_paths.name(path));
    let mut strings: Vec<_> = names.chain(used_nodes.iter().map(|&node| tree.name(node))).collect();
    strings.sort_unstable();
    strings.dedup();
    let string = |name: &[u8]| strings.binary_search(&name).expect("all names were collected") as u64;

    out.write_all(MAGIC)?;
    out.write_all(&LATEST_VERSION.to_le_bytes())?;
    let flags = if data.expert { EXPERT } else { 0 } | if data.physical { PHYSICAL } else { 0 };
    out.write_all(&flags.to_le_bytes())?;
    out.write_all(&data.fs_id)?;
    write_number(out, data.total_size)?;
    write_string(out, &data.fs_path)?;
    write_number(out, strings.len() as u64)?;
    for name in &strings {
        write_string(out, name)?;
    }

    let rows = used_sub_paths.iter().map(|&path| {
        [string(sub_paths.name(path)), sub_path_rows.position(sub_paths.parent(path))]
    });
    write_table(out, rows)?;
    let mut subvolume_ids = SideTable::new(subvolumes.len(), NONE);
    for (&id, subvolume) in &data.subvolumes {
        subvolume_ids[subvolume.path] = id;
    }
    let rows = used_subvolumes.iter().map(|&subvolume| {
        let GlobalPath { parent, sub_path } = subvolumes[subvolume];
        [subvolume_ids[subvolume], subvolume_rows.position(parent), sub_path_rows.position(Some(sub_path))]
    });
    write_table(out, rows)?;
    let rows = used_nodes.iter().map(|&node| [node_rows.position(tree.parent(node)), string(tree.name(node))]);
    write_table(out, rows)?;

    write_number(out, data.group_count() as u64)?;
    for group in data.groups() {
        write_number(out, node_rows.position(Some(group.root)))?;
        let rows = data.group_paths(group).iter().map(|path| {
            [subvolume_rows.position(path.parent), sub_path_rows.position(Some(path.sub_path))]
        });
        write_table(out, rows)?;
        write_number(out, group.data.samples)?;
        write_number(out, group.data.duration)?;
        write_rows(out, group.data.offsets.iter().map(|offset| [offset.logical, offset.device, offset.physical]))?;
        write_rows(out, group.seen.iter().map(|&seen| [seen]))?;
        write_number(out, u64::from(group.representative))?;
    }

    write_number(out, marks.len() as u64)?;
    for (node, marked) in marks {
        write_number(out, node_rows.position(Some(node)))?;
        out.write_all(&[u8::from(marked)])?;
    }
    Ok(())
}
