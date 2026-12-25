use super::*;
use crate::dataset::Main;
use crate::random::Random;

/// Makes a dataset that has something in each part of a file.
fn example() -> Dataset<Main> {
    let mut data = Dataset::new();
    data.fs_path = b"/mnt/x".to_vec();
    data.fs_id = std::array::from_fn(|index| index as u8);
    data.total_size = 1 << 40;
    data.physical = true;
    let sub_paths = &mut data.paths.sub_paths;
    let top = sub_paths.root();
    let file = sub_paths.find_or_add_path(top, [&b"d"[..], b"a name that is longer than 23 bytes"]);
    let snapshot = sub_paths.find_or_add(top, b"snapshot");
    sub_paths.find_or_add(top, b"unused");
    let subvolumes = &mut data.paths.subvolumes;
    let root = subvolumes.push(GlobalPath { parent: None, sub_path: top });
    let inner = subvolumes.push(GlobalPath { parent: Some(root), sub_path: snapshot });
    subvolumes.push(GlobalPath { parent: Some(root), sub_path: file });
    data.subvolumes.insert(5, Subvolume { path: root, is_orphan: false });
    data.subvolumes.insert(256, Subvolume { path: inner, is_orphan: false });

    let node = data.tree.find_or_add_path(data.tree.root(), [&b"\0DATA"[..], b"\0SINGLE"]);
    let offset = |logical| Offset { logical, device: 1, physical: 1 << 30 };
    for number in 0..5 {
        let mut paths = vec![GlobalPath { parent: Some(root), sub_path: file }];
        if number % 2 == 0 {
            paths.push(GlobalPath { parent: Some(inner), sub_path: file });
        }
        data.add_sample(node, &mut paths, offset(number * 1000), 300, &[]);
    }
    data.add_sample(data.tree.root(), &mut [GlobalPath { parent: None, sub_path: top }], offset(Offset::HOLE), 1, &[]);
    data.set_mark(node, true);
    let directory = data.tree.find(node, b"d").unwrap();
    data.set_mark(directory, false);
    data
}

fn written<D>(data: &Dataset<D>) -> Vec<u8> {
    let mut file = Vec::new();
    write(data, &mut file).unwrap();
    file
}

#[test]
fn a_file_has_everything_that_is_used() {
    let mut data = example();
    let file = written(&data);
    let read_again: Dataset<Main> = read(&file[..], true).unwrap();
    data.expert = true;
    // Only the flag for --expert differs
    assert_eq!(written(&data), written(&read_again));
    assert_eq!(read_again.fs_path, b"/mnt/x");
    assert_eq!((read_again.fs_id, read_again.total_size, read_again.physical), (data.fs_id, 1 << 40, true));
    assert_eq!((read_again.group_count(), read_again.total_samples()), (3, 6));
    assert_eq!(read_again.subvolumes.keys().collect::<Vec<_>>(), [&5, &256]);
    assert_eq!(read_again.marks().iter().map(|mark| mark.1).collect::<Vec<_>>(), [true, false]);

    let has = |name: &[u8]| file.windows(name.len()).any(|bytes| bytes == name);
    assert!(has(b"snapshot") && !has(b"unused"));
    assert_eq!(read_again.paths.subvolumes.len(), 2);
}

#[test]
fn numbers_use_as_few_bytes_as_they_need() {
    for (number, length) in [(0, 1), (127, 1), (128, 2), (1 << 14, 3), (1 << 62, 9), (u64::MAX, 10)] {
        let mut file = Vec::new();
        write_number(&mut file, number).unwrap();
        assert_eq!(file.len(), length);
        assert_eq!(Reader { input: &file[..] }.number(), Ok(number));
    }
    // 2^64
    let too_large = [&[0x80; 9][..], &[2]].concat();
    assert_eq!(Reader { input: &too_large[..] }.number(), Err("a number is too large".to_string()));
    let rows = [[0, u64::MAX], [u64::MAX, 0], [1 << 63, 5], [0, 5]];
    let mut file = Vec::new();
    write_rows(&mut file, rows.into_iter()).unwrap();
    let mut read = Vec::new();
    let result = Reader { input: &file[..] }.rows(4, |row| {
        read.push(row);
        Ok(())
    });
    assert_eq!((result, &read[..]), (Ok(()), &rows[..]));
    assert_eq!(&file[..4], [0, 1, 1, 2]);
}

/// Replaces a name in a file.
fn renamed(file: &[u8], old: &[u8], new: &[u8]) -> Vec<u8> {
    let position = file.windows(old.len()).position(|bytes| bytes == old).unwrap();
    let mut changed = file[..position - 1].to_vec();
    write_string(&mut changed, new).unwrap();
    changed.extend(&file[position + old.len()..]);
    changed
}

/// Names lead to files that the user can delete.
#[test]
fn names_that_lead_elsewhere_are_refused() {
    let file = written(&example());
    for name in [&b".."[..], b".", b"", b"a/b", b"a\0b", b"\0a/b"] {
        let error = read::<Main>(&renamed(&file, b"snapshot", name)[..], false).err().unwrap();
        assert_eq!(error, format!("it has the impossible name '{}'", name.escape_ascii()));
    }
}

/// The D program writes `//home` like this.
#[test]
fn empty_names_are_left_out_of_errors() {
    let mut data = Dataset::<Main>::new();
    let error = [&b"\0ERROR"[..], b"open", b"ENOENT", b"(empty)", b"home"];
    let sub_path = data.paths.sub_paths.find_or_add_path(data.paths.sub_paths.root(), error);
    let place = Offset { logical: 0, device: 0, physical: 0 };
    data.add_sample(data.tree.root(), &mut [GlobalPath { parent: None, sub_path }], place, 1, &[]);
    let node = data.tree.find_or_add_path(data.tree.root(), error);
    data.set_mark(node, true);

    let read: Dataset<Main> = read(&renamed(&written(&data), b"(empty)", b"")[..], false).unwrap();
    let path = [&b"\0ERROR"[..], b"open", b"ENOENT", b"home"];
    assert_eq!(read.paths.names(read.group_paths(read.groups().next().unwrap())[0]), path);
    assert_eq!(read.tree.path(read.marks()[0].0), path);
}

#[test]
fn damaged_files_are_errors() {
    let file = written(&example());
    for length in 0..file.len() {
        assert!(read::<Main>(&file[..length], false).is_err(), "{length}");
    }
    let error = |file: &[u8]| read::<Main>(file, false).err().unwrap();
    assert_eq!(error(&[&file[..], &[0]].concat()), "there is something after its end");
    assert_eq!(error(b"BTDU\0BIM\x02\0\0\0"), "it isn't a .btdu file");
    // A tree has at least the root, which has no parent. After it are the numbers of groups and marks
    let empty = written(&Dataset::<Main>::new());
    let tree = empty.len() - 5;
    assert_eq!(empty[tree..], [1, 1, 0, 0, 0]);
    assert_eq!(error(&[&empty[..tree], &[1, 0, 0, 0, 0]].concat()), "its tree doesn't start with the root");
    let mut random = Random::new(0);
    let mut readable = 0;
    for _ in 0..20_000 {
        let mut damaged = file.clone();
        for _ in 0..1 + random.below(3) {
            let position = random.below(file.len() as u64) as usize;
            damaged[position] = random.next_u32() as u8 >> random.below(8);
        }
        // It must not panic, whatever it returns
        for expert in [false, true] {
            if let Ok(data) = read::<Main>(&damaged[..], expert) {
                readable += 1;
                assert!(read::<Main>(&written(&data)[..], expert).is_ok());
            }
        }
    }
    assert!(readable > 1000, "{readable}");
}
