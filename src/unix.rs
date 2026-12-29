//! What forgemap needs from a Unix system. `windows.rs` has the same functions.

use anyhow::{Result, bail};
use std::{
    env,
    ffi::{OsStr, OsString},
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Read},
    os::{
        fd::AsRawFd,
        unix::{
            ffi::{OsStrExt, OsStringExt},
            fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt, symlink},
            process::{CommandExt, ExitStatusExt},
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Output, Stdio},
};

pub const NO_HOME: &str = "HOME is unset or not an absolute path";
/// How to take write access away from other users.
pub const PROTECT: &str = "run `chmod go-w` on";
/// Whether a package manager can replace forgemap while it runs.
pub const REPLACES_RUNNING_PROGRAM: bool = true;
/// Whether `git worktree remove` deletes links to folders and not what they lead to.
pub const GIT_DELETES_LINKS: bool = true;

pub fn home() -> Option<PathBuf> {
    env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

/// The directories in which programs look for hidden settings folders.
pub fn homes() -> Vec<PathBuf> {
    home().into_iter().collect()
}

/// What a message about hidden folders has to add on this system.
pub const MORE_SETTINGS: &str = "";

/// Directories for settings whose name does not start with a dot.
pub fn settings_dirs() -> Vec<PathBuf> {
    Vec::new()
}

/// `path` without each `..` that the system removes before it follows links.
pub fn without_parents(path: &Path) -> PathBuf {
    path.to_owned()
}

/// The name in `known` of the same folder, if `path` is another name for it.
pub fn known_name(path: PathBuf, _known: &[PathBuf]) -> PathBuf {
    path
}

pub fn fallback_path() -> OsString {
    "/usr/bin:/bin".into()
}

pub fn canonicalize(path: &Path) -> io::Result<PathBuf> {
    path.canonicalize()
}

pub fn current_dir() -> io::Result<PathBuf> {
    env::current_dir()
}

/// Make a terminal understand escape codes, and tell whether it does.
pub fn enable_escapes<T>(_stream: &T) -> bool {
    true
}

/// Whether the current directory `cwd` is `dir` or below it.
pub fn is_within(cwd: &Path, dir: &Path) -> bool {
    cwd.starts_with(dir)
}

/// A path with the separators of this system.
pub fn native(path: PathBuf) -> PathBuf {
    path
}

/// A path in the form that compares equal for every spelling the system accepts.
pub fn folded(path: &Path) -> PathBuf {
    path.to_owned()
}

/// A path as Git configuration and patterns write it.
pub fn git_text(path: &str) -> String {
    path.to_owned()
}

/// The condition of `includeIf` that compares folders like the system does.
pub const GITDIR: &str = "gitdir";

/// A path in the output of Git. It can contain arbitrary bytes.
pub fn git_path(bytes: &[u8]) -> PathBuf {
    OsStr::from_bytes(bytes).into()
}

/// Refuse names that the system cannot store.
pub fn check_names(_path: &Path) -> Result<()> {
    Ok(())
}

/// Whether a directory entry is a Git marker.
pub fn is_git_marker(name: &OsStr) -> bool {
    name == ".git"
}

/// Whether two texts name the same file or folder.
pub fn same_name(a: &str, b: &str) -> bool {
    a == b
}

/// The spellings in which other programs record a path.
pub fn spellings(path: &str) -> Vec<String> {
    vec![path.to_owned()]
}

/// The program to start for Git or a forge client. The search uses the PATH of the command.
pub fn tool(name: &str, _search: &OsStr) -> PathBuf {
    name.into()
}

/// The program to start for a command of the user.
pub fn program(name: &OsStr, _base: &Path, _search: &OsStr) -> PathBuf {
    name.into()
}

/// Settings for a program that runs in a checkout.
pub fn protect_lookup(_command: &mut Command) {}

pub fn is_executable(path: &Path) -> bool {
    path.metadata()
        .is_ok_and(|file| file.is_file() && file.permissions().mode() & 0o111 != 0)
}

pub fn signal(status: &ExitStatus) -> Option<i32> {
    status.signal()
}

/// Read what is in a pipe now, without waiting for more. Returns the number of bytes.
fn read_available(pipe: &mut (impl Read + AsRawFd), into: &mut Vec<u8>) -> io::Result<usize> {
    let mut ready: libc::c_int = 0;
    if unsafe { libc::ioctl(pipe.as_raw_fd(), libc::FIONREAD, &mut ready) } == -1 {
        return Err(io::Error::last_os_error());
    }
    pipe.take(ready as u64).read_to_end(into)
}

/// Collect everything a program writes until it exits. A background process can
/// hold the pipes open and keep writing, so the end of the streams is not awaited.
/// A program that writes more than `limit` bytes to stdout is ended.
/// Files would not do: a program that opens /dev/stdout truncates them.
pub fn collect(command: &mut Command, limit: usize) -> io::Result<Output> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut out = child.stdout.take().unwrap();
    let mut err = child.stderr.take().unwrap();
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let mut polled = [out.as_raw_fd(), err.as_raw_fd()].map(|fd| libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    });
    loop {
        // Checked before reading: what the program wrote is in the pipes by then.
        let status = if polled.iter().all(|p| p.fd < 0) {
            Some(child.wait()?)
        } else {
            child.try_wait()?
        };
        let read = [
            read_available(&mut out, &mut stdout)?,
            read_available(&mut err, &mut stderr)?,
        ];
        let status = if status.is_none() && stdout.len() > limit {
            child.kill()?;
            Some(child.wait()?)
        } else {
            status
        };
        if let Some(status) = status {
            return Ok(Output {
                status,
                stdout,
                stderr,
            });
        }
        for (p, read) in polled.iter_mut().zip(read) {
            // poll skips negative descriptors. A closed pipe would always be ready.
            if read == 0 && p.revents & (libc::POLLHUP | libc::POLLERR) != 0 {
                p.fd = -1;
            }
            p.revents = 0;
        }
        // The timeout notices an exit while a background process holds the pipes.
        if unsafe { libc::poll(polled.as_mut_ptr(), polled.len() as libc::nfds_t, 10) } == -1 {
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }
}

/// A program that can be ended together with everything it started.
pub struct Group(pub Child);

impl Group {
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        command.process_group(0).spawn().map(Self)
    }

    /// For a server without a terminal. A forgemap process that should end with the server
    /// calls `end_with`.
    pub fn spawn_hidden(command: &mut Command, _end_with_server: bool) -> io::Result<Self> {
        Self::spawn(command)
    }

    pub fn kill(mut self) -> io::Result<()> {
        // The unreaped child owns this group, including any ssh/credential helper.
        unsafe {
            libc::kill(-(self.0.id() as i32), libc::SIGKILL);
        }
        self.0.wait()?;
        Ok(())
    }
}

/// End this process and everything it started once its parent is gone.
pub fn end_with(parent: u32) {
    // Only in a group of its own, as `Group` makes one.
    if unsafe { libc::getpgrp() } != std::process::id() as i32 {
        return;
    }
    std::thread::spawn(move || {
        while std::os::unix::process::parent_id() == parent {
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        unsafe { libc::kill(0, libc::SIGKILL) };
    });
}

/// Let a program outlive this process and its terminal.
pub fn detach(command: &mut Command) {
    command.process_group(0);
}

/// Terminal editors can use the interrupt and quit keys themselves. Those signals
/// also reach forgemap, which must not exit and leave the editor in the background.
pub fn wait_for_editor(editor: &mut Command) -> io::Result<ExitStatus> {
    let mut child = editor.spawn()?;
    // Ignored only after the start, because a child inherits ignored signals.
    let previous = [libc::SIGINT, libc::SIGQUIT]
        .map(|signal| (signal, unsafe { libc::signal(signal, libc::SIG_IGN) }));
    let status = child.wait();
    for (signal, handler) in previous {
        unsafe { libc::signal(signal, handler) };
    }
    status
}

/// Split the command in VISUAL or EDITOR into words.
pub fn split_command(value: &str) -> Result<Vec<String>> {
    Ok(shell_words::split(value)?)
}

/// A folder in the form that the opener takes.
pub fn opener_path(path: PathBuf) -> OsString {
    let Ok(distro) = env::var("WSL_DISTRO_NAME") else {
        return path.into_os_string();
    };
    let mut bytes = format!(r"\\wsl$\{distro}").into_bytes();
    bytes.extend(
        path.as_os_str()
            .as_bytes()
            .iter()
            .map(|&b| if b == b'/' { b'\\' } else { b }),
    );
    OsString::from_vec(bytes)
}

/// The command that shows a folder or a web page.
pub fn opener(target: &OsStr) -> Command {
    let mut command = Command::new(if env::var("WSL_DISTRO_NAME").is_ok() {
        "explorer.exe"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    });
    command.arg(target);
    command
}

/// Open a file itself, never the target of a link, and never wait for a device.
pub fn plain_options(options: &mut OpenOptions) {
    options
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .mode(0o600);
}

fn exposed(meta: &Metadata) -> bool {
    meta.permissions().mode() & 0o022 != 0
}

/// Whether other users can change an open file.
pub fn file_exposed(file: &File) -> io::Result<bool> {
    Ok(exposed(&file.metadata()?))
}

/// Whether other users can change a directory.
pub fn dir_exposed(path: &Path) -> io::Result<bool> {
    Ok(exposed(&path.metadata()?))
}

/// Whether this user owns the open file and no other user can change it.
pub fn is_own_file(file: &File) -> io::Result<bool> {
    let meta = file.metadata()?;
    // SAFETY: geteuid has no preconditions and cannot fail.
    Ok(meta.uid() == unsafe { libc::geteuid() } && !exposed(&meta))
}

/// Whether this user owns a directory and no other user can change it.
pub fn is_own_dir(path: &Path) -> bool {
    // SAFETY: geteuid has no preconditions and cannot fail.
    path.symlink_metadata()
        .is_ok_and(|meta| meta.uid() == unsafe { libc::geteuid() } && !exposed(&meta))
}

/// Create a directory and its parents with at most the access that `mode` allows.
pub fn create_dir(path: &Path, mode: u32) -> io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(mode)
        .create(path)
}

/// Keep other users out of a directory of this user.
pub fn restrict_dir(path: &Path) -> io::Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
}

/// The physical path, if no other user can replace anything on the way to it.
pub fn private_dir(path: &Path) -> Result<PathBuf> {
    let dir = path.canonicalize()?;
    for (depth, ancestor) in dir.ancestors().enumerate() {
        let meta = ancestor.metadata()?;
        let sticky = depth > 0 && meta.mode() & 0o1000 != 0;
        // SAFETY: geteuid has no preconditions.
        if (meta.uid() != 0 && meta.uid() != unsafe { libc::geteuid() })
            || (meta.mode() & 0o022 != 0 && !sticky)
        {
            bail!(
                "Directory {} is writable by other users",
                ancestor.display()
            );
        }
    }
    Ok(dir)
}

/// Whether this user can create files in a directory.
pub fn writable(dir: &Path) -> bool {
    let Ok(path) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: a valid NUL-terminated path; access only reads it.
    unsafe { libc::access(path.as_ptr(), libc::W_OK | libc::X_OK) == 0 }
}

/// Open something in a directory that `File::lock` can lock.
pub fn lock_target(dir: &Path) -> io::Result<File> {
    File::open(dir)
}

pub fn make_executable(file: &File) -> io::Result<()> {
    file.set_permissions(fs::Permissions::from_mode(0o755))
}

/// Whether two names in one directory stand for the same file. Links do not count.
pub fn is_hard_link(a: &Path, b: &Path) -> bool {
    match (a.symlink_metadata(), b.symlink_metadata()) {
        (Ok(a), Ok(b)) => b.is_file() && a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    }
}

/// Put a new program in the place of the one that is running.
pub fn replace_program(staged: tempfile::TempPath, target: &Path) -> Result<()> {
    staged.persist(target)?;
    Ok(())
}

/// The allocated space of an entry, and its identity if it has more than one name.
pub fn usage(_path: &Path, meta: &Metadata) -> io::Result<(u64, Option<(u64, u64)>)> {
    let link = !meta.is_dir() && meta.nlink() > 1;
    // st_blocks counts 512-byte units whatever the block size of the filesystem.
    Ok((meta.blocks() * 512, link.then(|| (meta.dev(), meta.ino()))))
}

/// Rename a file or folder, but never replace anything.
pub fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use rustix::fs::{CWD, RenameFlags, renameat_with};
        Ok(renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE)?)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        if to.symlink_metadata().is_ok() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        fs::rename(from, to)
    }
}

pub fn remove_tree(path: &Path) -> io::Result<()> {
    fs::remove_dir_all(path)
}

/// Fail if a program uses the folder in a way that would stop its deletion half way.
pub fn ensure_unused(_path: &Path) -> Result<()> {
    Ok(())
}

/// A path as a word of a shell command.
pub fn quoted(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', r"'\''"))
}

/// A private SSH program for parallel clones, or none if it cannot be used.
pub fn ssh_program(command: &str) -> Result<Option<(tempfile::TempDir, PathBuf)>> {
    Ok(ssh_script(command))
}

fn ssh_script(command: &str) -> Option<(tempfile::TempDir, PathBuf)> {
    // Created private: with a permissive umask, others could replace the program.
    let dir = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()
        .ok()?;
    let program = dir.path().join("ssh");
    let script = format!("#!/bin/sh\n[ $# -gt 0 ] || exit 0\nexec {command} \"$@\"\n");
    fs::write(&program, script).ok()?;
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).ok()?;
    // Temporary directories may forbid execution. Plain ssh still works then.
    Command::new(&program)
        .output()
        .is_ok_and(|out| out.status.success())
        .then_some((dir, program))
}

/// The folder that the active Git rules name.
pub fn active_profile_dir(current: &Path) -> io::Result<PathBuf> {
    current.canonicalize()
}

/// Generated Git profile files, ready to become the active ones.
pub struct Activation {
    stage: tempfile::TempDir,
    swap: tempfile::TempDir,
    current: PathBuf,
}

impl Activation {
    /// Do everything that can fail before the active files change.
    pub fn prepare(stage: tempfile::TempDir, current: &Path) -> io::Result<Self> {
        let swap = tempfile::tempdir_in(current.parent().unwrap())?;
        symlink(
            stage.path().file_name().unwrap(),
            swap.path().join("current"),
        )?;
        Ok(Self {
            stage,
            swap,
            current: current.to_owned(),
        })
    }

    pub fn apply(self) -> io::Result<()> {
        fs::rename(self.swap.path().join("current"), &self.current)?;
        let _ = self.stage.keep();
        Ok(())
    }
}
