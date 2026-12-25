//! Explains what special items are. The texts have markup for `Wand::write_markup`.

use crate::btrfs::error_name;
use crate::worker::COVERED;

/// What the explanations of ENOENT from BTRFS_IOC_INO_PATHS have in common.
///
/// To see this error: https://gist.github.com/CyberShadow/10c1c1f66ba3808fdaf9497b22f5896c
macro_rules! ino_paths_enoent {
    () => {
        "This node represents samples in files for which btrfs provided an inode, \
         but responded with \"not found\" when attempting to look up filesystem paths for the given inode.\n\n\
         One likely explanation is files which are awaiting deletion, \
         but are still kept alive by an open file descriptor held by some process. \
         This space could be reclaimed by killing the respective tasks or restarting the system.\n\n"
    };
}

/// Explains the item that `names` lead to from the root, or returns None if it doesn't need that.
///
/// `is_open` is whether the item is the directory that the user looks at.
pub fn explain(names: &[&[u8]], is_open: bool) -> Option<String> {
    let (name, above) = names.split_last()?;
    if let Some(special) = name.strip_prefix(b"\0") {
        return explain_special(&String::from_utf8_lossy(special), is_open);
    }
    let text = match (above, *name) {
        ([.., b"\0ERROR"], b"Unresolvable root") => {
            "btdu failed to resolve this tree number to an absolute path."
        }
        ([.., b"\0ERROR"], name) if name == COVERED.as_bytes() => {
            "The path of this subvolume leads to another filesystem or subvolume, which is mounted there. \
             So btdu can't look up its files.\n\n\
             To see them, mount the top-level subvolume a second time, at another path, and run btdu there."
        }
        ([.., b"\0ERROR"], b"logical ino") => {
            "An error occurred while trying to look up which inodes use a particular logical offset.\n\n\
             Children of this node indicate the encountered error code, and may have a more detailed explanation attached."
        }
        ([.., b"\0ERROR"], b"open") => {
            "btdu failed to open the filesystem root containing an inode.\n\n\
             Children of this node indicate the encountered error code, and may have a more detailed explanation attached."
        }
        ([.., b"\0ERROR", b"logical ino"], b"ENOTTY") => {
            "An ENOTTY (\"Inappropriate ioctl for device\") error means that btdu issued an ioctl which the kernel btrfs code does not understand.\n\n\
             The most likely cause is that you are running an old kernel version. \
             If you update your kernel, btdu might be able to show more information instead of this error."
        }
        ([.., b"\0UNREACHABLE", b"\0ERROR", b"ino paths"], b"ENOENT") => concat!(
            ino_paths_enoent!(),
            "Because this node is under <UNREACHABLE>, the space represented by this node is actually in extents which are not used by any file (deleted or not), \
             but are kept because another part of the extent they belong to is actually used by a deleted-but-still-open file.\n\n\
             More precisely, this node represents samples for which BTRFS_IOC_LOGICAL_INO returned zero results, \
             then BTRFS_IOC_LOGICAL_INO_V2 with BTRFS_LOGICAL_INO_ARGS_IGNORE_OFFSET returned one or more inodes, \
             then attempting to resolve these inodes with BTRFS_IOC_INO_PATHS returned ENOENT.",
        ),
        ([.., b"\0ERROR", b"ino paths"], b"ENOENT") => concat!(
            ino_paths_enoent!(),
            "More precisely, this node represents samples for which BTRFS_IOC_INO_PATHS returned ENOENT.",
        ),
        ([.., b"\0ERROR", b"open"], b"ENOENT") => {
            "btdu failed to open the filesystem root containing an inode.\n\n\
             The most likely reason for this is that the subvolume containing this inode has been deleted since btdu was started. \
             You can restart btdu to see accurate results.\n\n\
             You can descend into this node to see the path that btdu failed to open."
        }
        _ => return None,
    };
    Some(text.to_string())
}

/// Explains an item that isn't a file. `name` is its name without the NUL byte.
fn explain_special(name: &str, is_open: bool) -> Option<String> {
    let how_to_open = if is_open { "" } else { "\n\nPress [→] to descend into it and view its contents." };
    let text = match name {
        "DATA" => return Some(format!(
            "This node holds samples from chunks in the *DATA block group*, which mostly contains file data.{how_to_open}"
        )),
        "METADATA" => {
            "This node holds samples from chunks in the *METADATA block group*, \
             which contains btrfs internal metadata arranged in b-trees.\n\n\
             The contents of small files may be stored here, in line with their metadata.\n\n\
             The contents of METADATA chunks are opaque to btdu, so this node only has children if the same chunks \
             also contain file data (mixed block groups)."
        }
        "SYSTEM" => {
            "This node holds samples from chunks in the *SYSTEM block group*, \
             which contains some core btrfs information, such as how to map physical device space to linear logical space or vice-versa.\n\n\
             The contents of SYSTEM chunks are opaque to btdu, so this node does not have children."
        }
        "SINGLE" | "RAID0" | "RAID1" | "DUP" | "RAID10" | "RAID5" | "RAID6" | "RAID1C3" | "RAID1C4" => {
            return Some(format!("This node holds samples from chunks in the *{name} profile*.{how_to_open}"));
        }
        "ERROR" => {
            "This node represents sample points for which btdu encountered an error when attempting to query them.\n\n\
             Children of this node indicate the encountered error, and may have a more detailed explanation attached."
        }
        "ROOT_TREE" => {
            "This node holds samples with inodes contained in the BTRFS_ROOT_TREE_OBJECTID object.\n\n\
             These samples are not resolvable to paths, and most likely indicate some kind of metadata. \
             (If you know, please tell me!)"
        }
        "NO_INODE" => {
            "This node represents sample points for which btrfs successfully completed our request \
             to look up inodes at the given logical offset, but did not actually return any inodes.\n\n\
             One possible cause is data which was deleted recently.\n\n\
             Due to a bug, under Linux versions 6.2.0 to 6.2.15 and 6.3.0 to 6.3.2, \
             samples which would otherwise be classified as <UNREACHABLE> will appear here instead. \
             If your kernel is affected by this bug, try a different version to obtain more information about how this space is used."
        }
        "NO_PATH" => {
            "This node represents sample points for which btrfs successfully completed our request \
             to look up filesystem paths for the given inode, but did not actually return any paths."
        }
        "UNREACHABLE" => {
            "This node represents sample points in parts of extents which are not used by any files.\n\
             Despite not being directly used, these blocks are kept (and cannot be reused) because another part of the extent they belong to is actually used by files.\n\n\
             This can happen if a large file is written in one go, and then later one block is overwritten - \
             btrfs may keep the old extent which still contains the old copy of the overwritten block.\n\n\
             Children of this node indicate the path of files using the extent containing the unreachable samples, \
             or why btdu could not find it. \
             Rewriting these files (e.g. with \"cp --reflink=never\") will create new extents without unreachable blocks; \
             defragmentation may also reduce the amount of such unreachable blocks.\n\n\
             More precisely, this node represents samples for which BTRFS_IOC_LOGICAL_INO returned zero results, \
             but BTRFS_IOC_LOGICAL_INO_V2 with BTRFS_LOGICAL_INO_ARGS_IGNORE_OFFSET returned something else.\n\
             This effect is also referred to as \"bookend extents\"."
        }
        "UNUSED" => {
            "btrfs reports that there is nothing at the random sample location that btdu picked.\n\n\
             This most likely represents allocated but unused space, \
             which could be reduced by running a balance on the DATA block group.\n\n\
             More precisely, this node represents samples for which BTRFS_IOC_LOGICAL_INO returned ENOENT."
        }
        "UNALLOCATED" => {
            "This node represents sample points in physical device space which are not allocated to any block group.\n\
             As such, these samples do not have corresponding logical offsets.\n\n\
             A healthy btrfs filesystem should have at least some unallocated space, in order to allow the metadata block group to grow.\n\
             If you have too little unallocated space, consider running a balance on the DATA block group, to convert unused DATA space to unallocated space.\n\
             (You will find unused DATA space in btdu under a <UNUSED> node.)\n\n\
             More precisely, this node represents samples which are not covered by BTRFS_DEV_EXTENT_KEY entries in BTRFS_DEV_TREE_OBJECTID."
        }
        "SLACK" => {
            "This node represents sample points in physical device space which are beyond the end of the btrfs filesystem.\n\
             As such, these samples do not have corresponding logical offsets.\n\n\
             The presence of this node indicates that the space allocated for the btrfs filesystem \
             is smaller than the underlying block device (usually a disk partition).\n\n\
             To make this space available to the filesystem, the btrfs device can be resized to fill the entire block device \
             with `btrfs filesystem resize`, specifying `max` for the size parameter.\n\n\
             More precisely, this node represents samples in physical device space which are greater than btrfs_ioctl_dev_info_args::total_bytes \
             but less than the size of the file or block device at btrfs_ioctl_dev_info_args::path."
        }
        "DELETED" => {
            "This node holds samples for data that was exclusively owned by a file or directory deleted from within btdu.\n\n\
             On a fresh scan, these samples would likely appear under <UNUSED>."
        }
        _ => {
            let tree = name.strip_prefix("TREE_")?;
            return Some(format!(
                "This node holds samples with inodes contained in the tree #*{tree}*, \
                 but btdu failed to resolve this tree number to an absolute path.\n\n\
                 One possible cause is subvolumes which were deleted recently.\n\n\
                 Another possible cause is \"ghost subvolumes\", a form of corruption which causes some orphan subvolumes to not get cleaned up."
            ));
        }
    };
    Some(text.to_string())
}

/// Finds the number and the message of the error that a directory below `<ERROR>` is named after,
/// for example of `ENOENT`.
pub fn find_error(names: &[&[u8]]) -> Option<(i32, String)> {
    let [.., b"\0ERROR", _, name] = names else {
        return None;
    };
    /// The largest number that Linux uses.
    const LAST: i32 = 133;
    let number = (1..=LAST).find(|&number| error_name(number).as_bytes() == *name)?;
    let message = std::io::Error::from_raw_os_error(number).to_string();
    let message = message.split(" (os error").next().unwrap_or_default().to_string();
    Some((number, message))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_are_found_by_their_names() {
        let find = |name: &[u8]| find_error(&[b"\0SINGLE", b"\0ERROR", b"open", name]);
        assert_eq!(find(b"ENOENT"), Some((2, "No such file or directory".to_string())));
        assert_eq!(find(b"EOPNOTSUPP").map(|(number, _)| number), Some(95));
        assert_eq!(find(b"EAGAIN").map(|(number, _)| number), Some(11));
        assert_eq!(find(b"EDEADLK").map(|(number, _)| number), Some(35));
        assert_eq!(find(b"EHWPOISON").map(|(number, _)| number), Some(133));
        assert_eq!(find(b"UnknownErrno"), None);
        assert_eq!(find_error(&[b"\0SINGLE", b"open", b"ENOENT"]), None);
        assert_eq!(find_error(&[b"\0ERROR", b"open", b"ENOENT", b"mnt"]), None);
    }

    #[test]
    fn explanations_depend_on_what_is_above() {
        let starts = |names: &[&[u8]], start: &str| explain(names, true).is_some_and(|text| text.starts_with(start));
        assert!(starts(&[b"\0ERROR", b"open"], "btdu failed to open"));
        assert!(starts(&[b"home", b"\0ERROR", COVERED.as_bytes()], "The path of this subvolume leads to another"));
        assert!(starts(&[b"\0UNREACHABLE", b"\0ERROR", b"ino paths", b"ENOENT"], "This node represents samples in files"));
        assert!(starts(&[b"\0TREE_123"], "This node holds samples with inodes contained in the tree #*123*"));
        assert_eq!(explain(&[], true), None);
        assert_eq!(explain(&[b"open"], true), None);
        assert_eq!(explain(&[b"\0ERROR", b"x", b"open"], true), None);
        assert_eq!(explain(&[b"\0SOMETHING"], true), None);
    }
}
