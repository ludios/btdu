//! Checks that btdu can sample the filesystem at a path, and explains what to do otherwise.

use std::env;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use nix::errno::Errno;
use nix::fcntl::OFlag;
use nix::mount::{MsFlags, mount};
use nix::sched::{CloneFlags, unshare};

use crate::btrfs::{self, TOP_LEVEL};
use crate::json::print_uuid;

/// A line of `/proc/self/mountinfo`.
#[derive(Clone, Debug, PartialEq)]
struct Mount {
    id: Vec<u8>,
    /// The number of the filesystem.
    filesystem: Vec<u8>,
    /// The directory of the filesystem that is mounted. On btrfs, this starts in the top-level
    /// subvolume.
    root: PathBuf,
    path: PathBuf,
    /// The device, or for some filesystems, something else.
    source: OsString,
}

impl Mount {
    fn parse(line: &[u8]) -> Option<Mount> {
        let mut fields = line.split(|&byte| byte == b' ').map(unescape);
        let id = fields.next()?;
        let filesystem = fields.nth(1)?;
        let root = PathBuf::from(OsString::from_vec(fields.next()?));
        let path = PathBuf::from(OsString::from_vec(fields.next()?));
        // The number of the fields before the hyphen isn't fixed. After it is the type
        fields.find(|field| field == b"-")?;
        let source = OsString::from_vec(fields.nth(1)?);
        Some(Mount { id, filesystem, root, path, source })
    }
}

/// Undoes what the kernel does with spaces and backslashes, which it writes as `\040` and `\134`.
/// `/etc/fstab` has them in the same way.
fn unescape(field: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut rest = field;
    while let Some((&byte, after)) = rest.split_first() {
        out.push(byte);
        rest = after;
        if let (b'\\', &[a @ b'0'..=b'3', b @ b'0'..=b'7', c @ b'0'..=b'7', ref after @ ..]) = (byte, after) {
            *out.last_mut().expect("it was just added") = (a - b'0') << 6 | (b - b'0') << 3 | (c - b'0');
            rest = after;
        }
    }
    out
}

/// Lists what is mounted. Without `/proc`, the list is empty, and the explanations say less.
fn mounts() -> Vec<Mount> {
    let content = fs::read("/proc/self/mountinfo").unwrap_or_default();
    content.split(|&byte| byte == b'\n').filter_map(Mount::parse).collect()
}

/// Finds the mount that a file was opened through.
fn find_mount<'a>(mounts: &'a [Mount], file: &File) -> Option<&'a Mount> {
    let info = fs::read_to_string(format!("/proc/self/fdinfo/{}", file.as_raw_fd())).ok()?;
    let id = info.lines().find_map(|line| line.strip_prefix("mnt_id:"))?.trim();
    mounts.iter().find(|mount| mount.id == id.as_bytes())
}

/// Finds where the top-level subvolume of a mounted btrfs filesystem is, if it is mounted too.
fn find_top_level_mount<'a>(mounts: &'a [Mount], mount: &Mount) -> Option<&'a Mount> {
    mounts.iter().find(|other| other.filesystem == mount.filesystem && other.root == Path::new("/"))
}

/// Writes a command so that a shell understands it.
fn print_command(arguments: &[&OsStr]) -> String {
    let print = |argument: &&OsStr| match argument.to_str() {
        Some(text) if text.chars().all(|c| c.is_ascii_alphanumeric() || "-_/.=:@%".contains(c)) => text.to_string(),
        Some(text) if !text.contains(char::is_control) => format!("'{}'", text.replace('\'', r"'\''")),
        _ => format!("$'{}'", argument.as_bytes().escape_ascii()),
    };
    arguments.iter().map(print).collect::<Vec<_>>().join(" ")
}

/// Prints a command that starts btdu again with other arguments.
fn print_btdu(arguments: &[&OsStr]) -> String {
    let program = env::args_os().next().unwrap_or("btdu".into());
    print_command(&[&[program.as_os_str()], arguments].concat())
}

/// Proposes a directory to mount the top-level subvolume at.
fn propose_directory(mounts: &[Mount]) -> PathBuf {
    let is_free = |path: &Path| path.exists() && !mounts.iter().any(|mount| mount.path == path);
    let parent = if !is_free(Path::new("/mnt")) && Path::new("/media").exists() { "/media" } else { "/mnt" };
    Path::new(parent).join("btrfs-root")
}

/// What is at a path.
enum Target {
    /// A device, which btdu could mount.
    Device,
    /// The top-level subvolume of a filesystem.
    TopLevel(File),
    /// Another subvolume.
    Subvolume(File),
}

/// Finds out what is at a path. Fails with a message for the user if that isn't on btrfs, or not
/// the root of a subvolume.
fn examine(path: &Path) -> Result<Target, String> {
    let metadata = path.metadata().map_err(|error| format!("Can't open '{}': {error}", path.display()))?;
    if metadata.file_type().is_block_device() {
        return Ok(Target::Device);
    }
    // Otherwise this waits if it is a FIFO
    let file = File::options().read(true).custom_flags(OFlag::O_NONBLOCK.bits()).open(path);
    let file = file.map_err(|error| format!("Can't open '{}': {error}", path.display()))?;
    if !btrfs::is_btrfs(&file).map_err(|error| format!("Can't examine '{}': {error}", path.display()))? {
        return Err(format!("{} is not a btrfs filesystem", path.display()));
    }
    match btrfs::subvolume_id(&file).map_err(|error| format!("Can't examine '{}': {error}", path.display()))? {
        Some(TOP_LEVEL) => Ok(Target::TopLevel(file)),
        Some(_)         => Ok(Target::Subvolume(file)),
        None => {
            let mut message = format!(
                "{} is not the root of a btrfs subvolume - please specify the path to the subvolume root",
                path.display(),
            );
            let mounts = mounts();
            let mount = find_mount(&mounts, &file).map(|mount| find_top_level_mount(&mounts, mount).unwrap_or(mount));
            // A directory can be mounted by itself too
            if let Some(mount) = mount.filter(|mount| mount.path != path) {
                message += &format!("\nE.g.: {}", print_btdu(&[mount.path.as_os_str()]));
            }
            Err(message)
        }
    }
}

/// Says how to sample the filesystem on a device.
fn explain_device(device: &Path, mounts: &[Mount]) -> String {
    let directory = propose_directory(mounts);
    let directory = directory.as_os_str();
    format!(
        "'{}' is a block device, not a mounted filesystem.\n\n\
         To analyze this device, either:\n\n  \
         1. Mount it first and run btdu on the mount point:\n\n     \
         sudo {}\n     sudo {}\n     sudo {}\n\n  \
         2. Or use --auto-mount to let btdu mount it temporarily\n     \
         (some features will be disabled):\n\n     \
         sudo {}\n",
        device.display(),
        print_command(&["mkdir".as_ref(), "-p".as_ref(), directory]),
        print_command(&["mount".as_ref(), "-o".as_ref(), "subvol=/".as_ref(), device.as_os_str(), directory]),
        print_btdu(&[directory]),
        print_btdu(&["--auto-mount".as_ref(), device.as_os_str()]),
    )
}

/// Whether something is mounted at `path` when the system starts. `content` is that of `/etc/fstab`.
fn is_in_fstab(content: &[u8], path: &Path) -> bool {
    content.split(|&byte| byte == b'\n').any(|line| {
        let mut fields = line.split(u8::is_ascii_whitespace).filter(|field| !field.is_empty());
        let first = fields.next().unwrap_or_default();
        !first.starts_with(b"#") && fields.next().is_some_and(|field| unescape(field) == path.as_os_str().as_bytes())
    })
}

/// Says why btdu needs the top-level subvolume, and how to get it. `path` is another subvolume, and
/// `mount` the one of `mounts` that it is in.
fn explain_subvolume(path: &Path, mount: &Mount, mounts: &[Mount]) -> String {
    let shown_path = path.display();
    if let Some(top_level) = find_top_level_mount(mounts, mount) {
        return format!(
            "The specified path is not the top-level subvolume of its btrfs filesystem.\n\n\
             > WHAT WENT WRONG:\n\n  \
             The path you specified (\"{shown_path}\") is located inside a nested\n  \
             subvolume, not the top-level subvolume.\n\n  \
             btdu must be given the mount point of the top-level subvolume itself,\n  \
             not a path within it.\n\n\
             > WHY THIS MATTERS:\n\n  \
             btdu analyzes the entire filesystem and needs the top-level subvolume\n  \
             to reach all subvolumes and snapshots.\n\n\
             > WHAT TO DO:\n\n  \
             The top-level subvolume of this filesystem is already mounted at\n  \
             \"{}\". Run btdu there instead:\n\n     \
             sudo {}",
            top_level.path.display(),
            print_btdu(&[top_level.path.as_os_str()]),
        );
    }
    let subvolume = mount.root.display().to_string();

    let mut text = "The specified path is not mounted from the btrfs top-level subvolume.\n\n\
                    > WHAT WENT WRONG:\n\n"
        .to_string();
    if path == Path::new("/") {
        text += "  Your root filesystem \"/\" is a btrfs subvolume, but not the top-level one.\n";
    } else {
        text += &format!("  The path you specified (\"{shown_path}\") is a btrfs subvolume, but not the top-level one.\n");
    }
    text += &format!(
        "  It is mounted from the \"{subvolume}\" subvolume (subvol={subvolume}), but\n  \
         btdu requires the top-level subvolume (subvol=/).\n\n\
         > WHY THIS MATTERS:\n\n  \
         btdu needs access to the top-level subvolume to analyze all subvolumes\n  \
         and snapshots. Your current path only shows part of the filesystem.\n\n\
         > HOW THIS HAPPENED:\n\n",
    );
    let has_at_layout = subvolume.contains('@');
    text += if has_at_layout {
        "  Your system uses the common \"@\" subvolume layout (Ubuntu, Fedora, etc.).\n  \
         This layout was probably created automatically during installation.\n"
    } else {
        "  Your system was configured to mount a subvolume rather than the\n  \
         top-level filesystem. This is common for systems using btrfs snapshots.\n"
    };
    if is_in_fstab(&fs::read("/etc/fstab").unwrap_or_default(), &mount.path) {
        text += "  This configuration is set in /etc/fstab.\n";
    }

    let directory = propose_directory(mounts);
    let directory = directory.as_os_str();
    text += &format!(
        "\n> WHAT TO DO:\n\n  \
         Mount the top-level subvolume and run btdu there:\n\n  \
         1. Create a mount point:\n     sudo {}\n\n  \
         2. Mount the top-level subvolume:\n     sudo {}\n\n  \
         3. Run btdu:\n     sudo {}\n\n  \
         This is safe: mounting the same filesystem at a second location is a normal\n  \
         operation and won't affect your existing mounts or data.\n\n",
        print_command(&["mkdir".as_ref(), "-p".as_ref(), directory]),
        print_command(&["mount".as_ref(), "-o".as_ref(), "subvol=/".as_ref(), &mount.source, directory]),
        print_btdu(&[directory]),
    );
    text += if has_at_layout {
        "  From there, you'll see all subvolumes such as @, @home, snapshots, etc.\n\n"
    } else {
        "  From there, you'll see all subvolumes and snapshots on this filesystem.\n\n"
    };
    text += &format!(
        "  Alternatively, use --auto-mount to let btdu handle this automatically\n  \
         (some features will be disabled):\n\n     sudo {}",
        print_btdu(&["--auto-mount".as_ref(), path.as_os_str()]),
    );
    text
}

/// Mounts the top-level subvolume of the filesystem on `device` where only this process, and those
/// that it starts from now on, can see it. Returns where. Call this before starting threads.
fn mount_top_level(device: &OsStr) -> Result<PathBuf, String> {
    unshare(CloneFlags::CLONE_NEWNS).map_err(|error| match error {
        Errno::EPERM => "Cannot create mount namespace: permission denied.\nTry running with sudo.".to_string(),
        error        => format!("Can't create a mount namespace: {error}"),
    })?;
    // Otherwise the others would see it too
    let none = None::<&str>;
    mount(none, "/", none, MsFlags::MS_REC | MsFlags::MS_PRIVATE, none)
        .map_err(|error| format!("Can't separate the mounts from those of other processes: {error}"))?;

    // Other btdu processes can mount something else at the same place. This is never removed, because
    // that would also remove what they have mounted
    let directory = env::temp_dir().join("btdu-auto-mount");
    fs::create_dir_all(&directory).map_err(|error| format!("Can't create '{}': {error}", directory.display()))?;
    mount(Some(device), &directory, Some("btrfs"), MsFlags::empty(), Some("subvol=/")).map_err(|error| {
        let device = device.display();
        match error {
            Errno::EPERM  => format!("Cannot mount {device}: permission denied."),
            Errno::EINVAL => format!("{device} does not appear to be a valid btrfs filesystem."),
            error         => format!("Can't mount {device} at '{}': {error}", directory.display()),
        }
    })?;
    Ok(directory)
}

/// Finds the top-level subvolume to sample.
///
/// `path` is what the user wrote: a mounted filesystem or a device. If the top-level subvolume
/// isn't there, this mounts it if `auto_mount`, and otherwise fails with an explanation. Returns
/// its path, and whether it was mounted here.
pub fn find_top_level(path: &Path, auto_mount: bool) -> Result<(PathBuf, bool), String> {
    let target = examine(path)?;
    // Looking at the path can mount something there, so this comes after that
    let mounts = mounts();
    let (device, explanation) = match target {
        Target::TopLevel(_) => return Ok((path.to_path_buf(), false)),
        Target::Device      => (path.as_os_str(), explain_device(path, &mounts)),
        Target::Subvolume(directory) => {
            let mount = find_mount(&mounts, &directory).ok_or_else(|| {
                let path = path.display();
                format!("{path} is not the top-level subvolume of its btrfs filesystem, and /proc doesn't say where it is mounted from")
            })?;
            (&*mount.source, explain_subvolume(path, mount, &mounts))
        }
    };
    if !auto_mount {
        return Err(explanation);
    }
    Ok((mount_top_level(device)?, true))
}

/// Opens the top-level subvolume of a filesystem, and checks that it is at `path`. `expected_id` is
/// the UUID of the filesystem, or all zero if that isn't known.
///
/// This is for a filesystem that btdu knows from before, for example from an import: another one
/// could be mounted there now, or none.
pub fn open_top_level(path: &Path, expected_id: [u8; 16]) -> Result<File, String> {
    let file = match examine(path)? {
        Target::TopLevel(file) => file,
        Target::Device         => return Err(format!("{} is a block device, not a mounted filesystem", path.display())),
        Target::Subvolume(_)   => {
            return Err(format!("{} is not the top-level subvolume of its btrfs filesystem", path.display()));
        }
    };
    let id = btrfs::filesystem_id(&file).map_err(|error| format!("Can't examine '{}': {error}", path.display()))?;
    if expected_id != [0; 16] && id != expected_id {
        return Err(format!(
            "{} is a different filesystem (UUID {}) than the one that the samples are from (UUID {})",
            path.display(),
            print_uuid(id),
            print_uuid(expected_id),
        ));
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(lines: &[&str]) -> Vec<Mount> {
        lines.iter().filter_map(|line| Mount::parse(line.as_bytes())).collect()
    }

    #[test]
    fn mounts_have_escaped_paths() {
        let mounts = parse(&[
            r"36 1 0:32 /@home /mnt/a\040b\134 rw,noatime shared:1 master:2 - btrfs /dev/sda1 rw,subvolid=256,subvol=/@home",
            r"40 36 0:50 / /mnt/c rw - 9p C:\x rw,aname=drvfs;path=C:\;uid=1000",
            "",
            "one two",
        ]);
        let mount = |id: &str, filesystem: &str, root: &str, path: &str, source: &str| Mount {
            id:         id.into(),
            filesystem: filesystem.into(),
            root:       root.into(),
            path:       path.into(),
            source:     source.into(),
        };
        let expected =
            [mount("36", "0:32", "/@home", r"/mnt/a b\", "/dev/sda1"), mount("40", "0:50", "/", "/mnt/c", r"C:\x")];
        assert_eq!(mounts, expected);
        assert_eq!(unescape(br"\040\377\400\04"), b" \xff\\400\\04");
    }

    #[test]
    fn the_mount_of_a_file_is_found() {
        let file = File::open("/proc/self/../version").unwrap();
        assert_eq!(find_mount(&mounts(), &file).map(|mount| &*mount.path), Some(Path::new("/proc")));
        assert_eq!(find_mount(&[], &file), None);
    }

    #[test]
    fn fstab_has_escaped_paths_and_comments() {
        let content = b"# /dev/a /old btrfs\n\n  /dev/a\t/mnt/a\\040b  btrfs subvol=/x 0 0\nnone";
        assert!(is_in_fstab(content, Path::new("/mnt/a b")));
        assert!(!is_in_fstab(content, Path::new("/old")) && !is_in_fstab(content, Path::new("/mnt/a")));
    }

    #[test]
    fn a_shell_understands_the_printed_commands() {
        let print = |arguments: &[&str]| print_command(&arguments.iter().map(OsStr::new).collect::<Vec<_>>());
        assert_eq!(print(&["mount", "-o", "subvol=/", "/dev/a:b@c%d"]), "mount -o subvol=/ /dev/a:b@c%d");
        assert_eq!(print(&["btdu", "it's a $file"]), r"btdu 'it'\''s a $file'");
        assert_eq!(print(&["btdu", "it's\n"]), r"btdu $'it\'s\n'");
        assert_eq!(print_command(&[OsStr::from_bytes(b"/mnt/\xe4 1\\")]), r"$'/mnt/\xe4 1\\'");
    }

    #[test]
    fn the_explanation_depends_on_the_mounts() {
        let explain = |lines: &[&str]| {
            let mounts = parse(lines);
            explain_subvolume(Path::new("/home"), &mounts[0], &mounts)
        };
        let is_mounted = |text: &str| text.contains("already mounted at\n  \"/top\"") && text.contains(" /top");
        let nested = explain(&["1 0 0:1 / /top rw - btrfs /dev/x rw"]);
        assert!(is_mounted(&nested), "{nested}");
        let elsewhere = ["1 0 0:1 /@home /home rw - btrfs /dev/x rw", "2 0 0:2 / / rw - ext4 /dev/y rw"];
        let at = explain(&elsewhere);
        assert!(at.contains("the common \"@\" subvolume layout") && at.contains("such as @, @home"), "{at}");
        assert!(at.contains("from the \"/@home\" subvolume (subvol=/@home)"), "{at}");
        assert!(at.contains("-o subvol=/ /dev/x "), "{at}");
        let others = ["3 0 0:1 /dir /a rw - btrfs /dev/x rw", "4 0 0:1 / /top rw - btrfs /dev/x rw"];
        let both = explain(&[elsewhere, others].concat());
        assert!(is_mounted(&both), "{both}");
        let other = explain(&["1 0 0:1 /root / rw - btrfs /dev/x rw"]);
        assert!(other.contains("configured to mount a subvolume") && !other.contains("@home"), "{other}");
    }

    #[test]
    fn the_top_level_subvolume_must_be_there() {
        let error = |path| open_top_level(Path::new(path), [0; 16]).unwrap_err();
        assert!(error("/nonexistent/btdu-test").starts_with("Can't open '/nonexistent/btdu-test': "));
        assert_eq!(error("/proc"), "/proc is not a btrfs filesystem");

        let fifo = env::temp_dir().join(format!("btdu-test-fifo-{}", std::process::id()));
        nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::S_IRWXU).unwrap();
        let result = open_top_level(&fifo, [0; 16]);
        fs::remove_file(&fifo).unwrap();
        assert!(result.unwrap_err().starts_with(fifo.to_str().unwrap()));
    }
}
