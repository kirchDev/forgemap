//! What forgemap needs from Windows. `unix.rs` has the same functions.

use anyhow::{Context, Result, bail, ensure};
use std::{
    env,
    ffi::{OsStr, OsString, c_void},
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Read},
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::{Component, Path, PathBuf, Prefix},
    process::{Child, Command, ExitStatus, Output, Stdio},
    ptr::{null, null_mut},
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_BROKEN_PIPE, GENERIC_ALL, GENERIC_WRITE, HANDLE, HANDLE_FLAG_INHERIT, LocalFree,
        SetHandleInformation,
    },
    Security::{
        ACCESS_ALLOWED_ACE, ACE_HEADER, ACL,
        Authorization::{ConvertSidToStringSidW, GetSecurityInfo, SE_FILE_OBJECT},
        DACL_SECURITY_INFORMATION, GetAce, GetTokenInformation, INHERIT_ONLY_ACE,
        OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, TOKEN_QUERY, TOKEN_USER, TokenUser,
    },
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ADD_FILE, FILE_APPEND_DATA, FILE_DELETE_CHILD,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_STANDARD_INFO, FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA, FILE_WRITE_EA,
        FileStandardInfo, GetFileInformationByHandle, GetFileInformationByHandleEx, MoveFileExW,
        READ_CONTROL, WRITE_DAC, WRITE_OWNER,
    },
    System::{
        Com::CoTaskMemFree,
        Console::{
            ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, GetStdHandle, STD_ERROR_HANDLE,
            STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetConsoleCtrlHandler, SetConsoleMode,
        },
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
        },
        IO::DeviceIoControl,
        Ioctl::FSCTL_SET_REPARSE_POINT,
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject, TerminateJobObject,
        },
        Pipes::PeekNamedPipe,
        Threading::{
            CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, CREATE_SUSPENDED, GetCurrentProcess,
            OpenProcessToken, OpenThread, ResumeThread, THREAD_SUSPEND_RESUME,
        },
    },
    UI::Shell::{FOLDERID_Documents, KF_FLAG_DONT_VERIFY, SHGetKnownFolderPath},
};

pub const NO_HOME: &str = "Neither HOME nor USERPROFILE is an absolute path";
/// How to take write access away from other users.
pub const PROTECT: &str = "remove the write access of other users and groups with `icacls` from";
/// Whether a package manager can replace forgemap while it runs.
pub const REPLACES_RUNNING_PROGRAM: bool = false;
/// Whether `git worktree remove` deletes links to folders and not what they lead to.
/// Before 2.54, Git for Windows empties the target of a junction. Later versions leave
/// the junction behind and still report success.
pub const GIT_DELETES_LINKS: bool = false;

fn absolute(name: &str) -> Option<PathBuf> {
    env::var_os(name)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

/// Git for Windows sets HOME in its shell. Elsewhere only USERPROFILE is set.
pub fn home() -> Option<PathBuf> {
    absolute("HOME")
        .or_else(|| absolute("USERPROFILE"))
        .map(native)
}

/// The directories in which programs look for hidden settings folders. Git uses HOME, and
/// many other programs use USERPROFILE.
pub fn homes() -> Vec<PathBuf> {
    home()
        .into_iter()
        .chain(absolute("USERPROFILE").map(native))
        .collect()
}

/// What a message about hidden folders has to add on this system.
pub const MORE_SETTINGS: &str = " (including AppData and the PowerShell folders in Documents)";

/// Directories for settings whose name does not start with a dot. APPDATA and LOCALAPPDATA
/// can lie outside the profile, and so can Documents, where PowerShell keeps its profiles.
pub fn settings_dirs() -> Vec<PathBuf> {
    let homes = homes();
    let documents = homes.iter().map(|home| home.join("Documents"));
    let powershell = documents
        .chain(known_documents())
        .flat_map(|dir| ["PowerShell", "WindowsPowerShell"].map(|name| dir.join(name)));
    homes
        .iter()
        .map(|home| home.join("AppData"))
        .chain(["APPDATA", "LOCALAPPDATA"].into_iter().filter_map(absolute))
        .chain(powershell)
        .collect()
}

/// The Documents folder, which OneDrive or a policy can move.
fn known_documents() -> Option<PathBuf> {
    let mut text = null_mut();
    // SAFETY: the function sets the pointer to a text that ends with a null character, or to
    // null. The caller frees it in both cases.
    let path = unsafe {
        let flags = KF_FLAG_DONT_VERIFY as u32;
        let result = SHGetKnownFolderPath(&FOLDERID_Documents, flags, null_mut(), &mut text);
        let path = (result >= 0 && !text.is_null()).then(|| {
            let length = (0..).take_while(|&i| *text.add(i) != 0).count();
            OsString::from_wide(std::slice::from_raw_parts(text, length))
        });
        CoTaskMemFree(text.cast());
        path
    };
    path.map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .map(native)
}

/// `path` without each `..` that the system removes before it follows links.
pub fn without_parents(path: &Path) -> PathBuf {
    std::path::absolute(path).map_or_else(|_| path.to_owned(), native)
}

/// The name in `known` of the same folder, if `path` is another name for it. A share can
/// lead to a folder on this computer.
pub fn known_name(path: PathBuf, known: &[PathBuf]) -> PathBuf {
    let on_disk = |path: &Path| {
        matches!(path.components().next(),
            Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_)))
    };
    // Two paths with drive letters are the same folder only if they are equal.
    let local = on_disk(&path);
    let mut others = known
        .iter()
        .filter(|dir| !local || !on_disk(dir))
        .peekable();
    if others.peek().is_none() {
        return path;
    }
    let Some(id) = folder_id(&path) else {
        return path;
    };
    let same = others.find(|dir| folder_id(dir) == Some(id));
    same.cloned().unwrap_or(path)
}

fn folder_id(path: &Path) -> Option<(u32, u32, u32)> {
    let dir = open_dir(path, FILE_READ_ATTRIBUTES).ok()?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle is open and the buffer has the expected type.
    check(unsafe { GetFileInformationByHandle(dir.as_raw_handle(), &mut info) }).ok()?;
    Some((
        info.dwVolumeSerialNumber,
        info.nFileIndexHigh,
        info.nFileIndexLow,
    ))
}

pub fn fallback_path() -> OsString {
    absolute("SystemRoot")
        .unwrap_or_else(|| r"C:\Windows".into())
        .join("System32")
        .into()
}

/// Take the `\\?\` prefix off a path. Git and many other programs do not accept it.
fn simplified(path: PathBuf) -> io::Result<PathBuf> {
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        return Ok(path);
    };
    let mut plain = match prefix.kind() {
        Prefix::VerbatimDisk(drive) => OsString::from(format!("{}:\\", char::from(drive))),
        Prefix::VerbatimUNC(server, share) => {
            let mut root = OsString::from(r"\\");
            root.push(server);
            root.push(r"\");
            root.push(share);
            root.push(r"\");
            root
        }
        Prefix::Verbatim(_) | Prefix::DeviceNS(_) => {
            return Err(io::Error::other("The path has no drive letter"));
        }
        _ => return Ok(path),
    };
    let rest = parts.as_path();
    // Without the prefix, Windows would read such a name as a device or drop its end.
    check_names(rest).map_err(io::Error::other)?;
    plain.push(rest.strip_prefix(r"\").unwrap_or(rest));
    Ok(plain.into())
}

/// The physical path with the case that is stored on the disk.
pub fn canonicalize(path: &Path) -> io::Result<PathBuf> {
    simplified(path.canonicalize()?)
}

/// A shell can pass on another case than the one on the disk, or a short name.
pub fn current_dir() -> io::Result<PathBuf> {
    canonicalize(&env::current_dir()?)
}

/// Make a console understand escape codes, and tell whether it does. Each stream needs
/// this on its own, because the other one can lead to a file.
pub fn enable_escapes(stream: &impl AsRawHandle) -> bool {
    let console = stream.as_raw_handle();
    let mut mode = 0;
    // SAFETY: the handle belongs to an open stream and the buffer has the expected type.
    unsafe {
        // The terminal of Git Bash is not a console, and it always understands them.
        GetConsoleMode(console, &mut mode) == 0
            || SetConsoleMode(console, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING) != 0
    }
}

/// Whether the current directory `cwd` is `dir` or below it.
pub fn is_within(cwd: &Path, dir: &Path) -> bool {
    match (canonicalize(cwd), canonicalize(dir)) {
        (Ok(cwd), Ok(dir)) => cwd.starts_with(dir),
        _ => false,
    }
}

/// A path with the separators of this system.
pub fn native(path: PathBuf) -> PathBuf {
    let path = simplified(path.clone()).unwrap_or(path);
    path.components().collect()
}

/// A path in the form that compares equal for every spelling the system accepts.
pub fn folded(path: &Path) -> PathBuf {
    path.to_string_lossy().to_lowercase().into()
}

/// A path as Git configuration and patterns write it.
pub fn git_text(path: &str) -> String {
    path.replace('\\', "/")
}

/// The condition of `includeIf` that compares folders like the system does.
pub const GITDIR: &str = "gitdir/i";

/// A path in the output of Git. Git can keep the case in which a user wrote it.
pub fn git_path(bytes: &[u8]) -> PathBuf {
    let path = PathBuf::from(&*String::from_utf8_lossy(bytes));
    if !path.is_absolute() {
        return path;
    }
    canonicalize(&path).unwrap_or_else(|_| native(path))
}

fn storable(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default().trim_end();
    let stem = stem.to_uppercase();
    let numbered = ["COM", "LPT"].iter().any(|device| {
        stem.strip_prefix(device).is_some_and(|rest| {
            let mut rest = rest.chars();
            matches!(rest.next(), Some('1'..='9' | '¹' | '²' | '³')) && rest.next().is_none()
        })
    });
    !numbered
        && !["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&&*stem)
        && !name.ends_with(['.', ' '])
        && !name.contains(|c: char| c < ' ' || r#"<>:"/\|?*"#.contains(c))
}

/// Refuse names that the system cannot store.
pub fn check_names(path: &Path) -> Result<()> {
    // `D:code` depends on the current directory of drive D, and `a:b` is read alike.
    ensure!(
        path.has_root() || !matches!(path.components().next(), Some(Component::Prefix(_))),
        "Windows cannot store the name {:?}. Write a \\ after the drive, or choose another name",
        path.display().to_string()
    );
    for part in path.components() {
        if let Component::Normal(name) = part {
            let name = name.to_string_lossy();
            ensure!(
                storable(&name),
                "Windows cannot store the name {name:?} in {}",
                path.display()
            );
        }
    }
    Ok(())
}

/// Whether a directory entry is a Git marker.
pub fn is_git_marker(name: &OsStr) -> bool {
    name.eq_ignore_ascii_case(".git")
}

/// Whether two texts name the same file or folder.
pub fn same_name(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

/// The spellings in which other programs record a path.
pub fn spellings(path: &str) -> Vec<String> {
    vec![path.to_owned(), git_text(path), format!(r"\\?\{path}")]
}

/// Find a program in the absolute entries of a search path. `Command` would also look
/// next to forgemap and in the relative entries.
fn find(name: &OsStr, search: &OsStr, extensions: &[&str]) -> PathBuf {
    let dirs: Vec<_> = env::split_paths(search)
        .filter(|dir| dir.is_absolute())
        .collect();
    dirs.iter()
        .find_map(|dir| with_extension(&dir.join(name), extensions))
        // Not there, so the start fails and names the program.
        .unwrap_or_else(|| {
            let dir = dirs.first().cloned();
            let mut path = dir.unwrap_or_else(|| fallback_path().into());
            path.push(name);
            path.as_mut_os_string().push(extensions[0]);
            path
        })
}

fn with_extension(path: &Path, extensions: &[&str]) -> Option<PathBuf> {
    let known = path.extension().is_some_and(|extension| {
        extensions
            .iter()
            .any(|known| extension.eq_ignore_ascii_case(&known[1..]))
    });
    known
        .then(|| path.to_owned())
        .into_iter()
        .chain(extensions.iter().map(|extension| {
            let mut path = path.as_os_str().to_owned();
            path.push(extension);
            path.into()
        }))
        .find(|path| is_executable(path))
}

/// The program to start for Git or a forge client.
pub fn tool(name: &str, search: &OsStr) -> PathBuf {
    find(name.as_ref(), search, &[".exe"])
}

/// The program to start for a command of the user. Package managers install scripts.
pub fn program(name: &OsStr, base: &Path, search: &OsStr) -> PathBuf {
    const EXTENSIONS: [&str; 4] = [".exe", ".com", ".cmd", ".bat"];
    if name.as_encoded_bytes().iter().any(|c| b"/\\:".contains(c)) {
        let path = native(base.join(name));
        return with_extension(&path, &EXTENSIONS).unwrap_or(path);
    }
    find(name, search, &EXTENSIONS)
}

/// Settings for a program that runs in a checkout. Without this one, a script for
/// cmd.exe would start programs from the checkout before those on PATH.
pub fn protect_lookup(command: &mut Command) {
    command.env("NoDefaultCurrentDirectoryInExePath", "1");
}

pub fn is_executable(path: &Path) -> bool {
    // Windows cannot follow the links of Store apps, but it can start them.
    path.is_file() || path.symlink_metadata().is_ok_and(|meta| meta.is_file())
}

pub fn signal(_status: &ExitStatus) -> Option<i32> {
    None
}

/// Read what is in a pipe now, without waiting for more.
fn read_available(pipe: &mut (impl Read + AsRawHandle), into: &mut Vec<u8>) -> io::Result<()> {
    let mut ready = 0;
    // SAFETY: the handle is open, and only the number of available bytes is written.
    let peeked = unsafe {
        PeekNamedPipe(
            pipe.as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            &mut ready,
            null_mut(),
        )
    };
    if peeked == 0 {
        let error = io::Error::last_os_error();
        // Every writer is gone and the pipe is empty.
        if error.raw_os_error() == Some(ERROR_BROKEN_PIPE as i32) {
            return Ok(());
        }
        return Err(error);
    }
    pipe.take(ready.into()).read_to_end(into)?;
    Ok(())
}

/// Collect everything a program writes until it exits. A background process can
/// hold the pipes open and keep writing, so the end of the streams is not awaited.
/// A program that writes more than `limit` bytes to stdout is ended.
pub fn collect(command: &mut Command, limit: usize) -> io::Result<Output> {
    keep_streams();
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut out = child.stdout.take().unwrap();
    let mut err = child.stderr.take().unwrap();
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    loop {
        // Checked before reading: what the program wrote is in the pipes by then.
        let status = child.try_wait()?;
        let before = stdout.len() + stderr.len();
        read_available(&mut out, &mut stdout)?;
        read_available(&mut err, &mut stderr)?;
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
        if stdout.len() + stderr.len() == before {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

fn check(result: i32) -> io::Result<()> {
    if result == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Take ownership of a handle that a system call returned.
fn owned(handle: HANDLE) -> io::Result<OwnedHandle> {
    // Some calls fail with a null handle, others with -1.
    if handle.is_null() || handle as isize == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call returned a new handle that nothing else closes.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

/// Start the threads of a process that was created suspended.
fn resume(process: u32) -> io::Result<()> {
    // SAFETY: the snapshot and each thread stay open while they are used, and the entry
    // carries its size.
    unsafe {
        let threads = owned(CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0))?;
        let mut entry = THREADENTRY32 {
            dwSize: size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };
        let mut resumed = false;
        let mut more = Thread32First(threads.as_raw_handle(), &mut entry);
        while more != 0 {
            if entry.th32OwnerProcessID == process {
                let thread = owned(OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID))?;
                if ResumeThread(thread.as_raw_handle()) == u32::MAX {
                    return Err(io::Error::last_os_error());
                }
                resumed = true;
            }
            more = Thread32Next(threads.as_raw_handle(), &mut entry);
        }
        if resumed {
            Ok(())
        } else {
            Err(io::Error::other("The new process has no thread"))
        }
    }
}

/// A program that can be ended together with everything it started.
pub struct Group(pub Child, OwnedHandle);

impl Group {
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        Self::start(command, 0, false)
    }

    /// For a server without a console: no window opens, and the programs do not keep the
    /// streams of the server open.
    pub fn spawn_hidden(command: &mut Command, end_with_server: bool) -> io::Result<Self> {
        keep_streams();
        Self::start(command, CREATE_NO_WINDOW, end_with_server)
    }

    fn start(command: &mut Command, flags: u32, end_with_server: bool) -> io::Result<Self> {
        // SAFETY: both arguments are optional.
        let job = owned(unsafe { CreateJobObjectW(null(), null()) })?;
        if end_with_server {
            // Windows closes the only handle of the job when this process ends.
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            // SAFETY: the job is open, and the structure has the size that is passed.
            check(unsafe {
                SetInformationJobObject(
                    job.as_raw_handle(),
                    JobObjectExtendedLimitInformation,
                    (&raw const limits).cast(),
                    size_of_val(&limits) as u32,
                )
            })?;
        }
        // Suspended, so that it cannot start another program before it is in the job.
        let mut child = command.creation_flags(CREATE_SUSPENDED | flags).spawn()?;
        // SAFETY: both handles are open.
        let started =
            check(unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) })
                .and_then(|()| resume(child.id()));
        if let Err(error) = started {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        Ok(Self(child, job))
    }

    pub fn kill(mut self) -> io::Result<()> {
        // SAFETY: the job is open. It holds the child, including any ssh/credential helper.
        check(unsafe { TerminateJobObject(self.1.as_raw_handle(), 1) })?;
        self.0.wait()?;
        Ok(())
    }
}

/// The job of `Group::spawn_hidden` already ends this process.
pub fn end_with(_parent: u32) {}

/// Let a program outlive this process and its console.
pub fn detach(command: &mut Command) {
    command.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    keep_streams();
}

/// A new process inherits every open handle that allows it. A shell that reads the output
/// of forgemap would then also wait for processes that stay in the background.
fn keep_streams() {
    for stream in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: an invalid handle only makes the call fail.
        unsafe { SetHandleInformation(GetStdHandle(stream), HANDLE_FLAG_INHERIT, 0) };
    }
}

/// Terminal editors can use Ctrl+C themselves. It also reaches forgemap, which must
/// not exit and leave the editor in the background.
pub fn wait_for_editor(editor: &mut Command) -> io::Result<ExitStatus> {
    let mut child = editor.spawn()?;
    // SAFETY: without a handler, the call only switches Ctrl+C off and on. It is
    // switched off only after the start, because a child inherits that.
    unsafe { SetConsoleCtrlHandler(None, 1) };
    let status = child.wait();
    unsafe { SetConsoleCtrlHandler(None, 0) };
    status
}

/// Split the command in VISUAL or EDITOR into words. A backslash separates folders here.
pub fn split_command(value: &str) -> Result<Vec<String>> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut quote = None;
    for c in value.chars() {
        match quote {
            Some(end) if c == end => quote = None,
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            None if c.is_whitespace() => words.extend(word.take()),
            _ => word.get_or_insert_default().push(c),
        }
    }
    ensure!(quote.is_none(), "missing closing quote");
    words.extend(word);
    Ok(words)
}

/// A folder in the form that the opener takes.
pub fn opener_path(path: PathBuf) -> OsString {
    path.into()
}

/// The command that shows a folder in Explorer or a web page in the default browser.
pub fn opener(target: &OsStr) -> Command {
    let search = env::var_os("PATH").unwrap_or_default();
    let mut command = Command::new(tool("explorer", &search));
    // Explorer splits an unquoted argument at commas. Neither a path nor a URL has quotes.
    let mut quoted = OsString::from("\"");
    quoted.push(target);
    quoted.push("\"");
    command.raw_arg(quoted);
    command
}

/// Open a file itself, never the target of a link.
pub fn plain_options(options: &mut OpenOptions) {
    options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
}

/// Every right that changes a file or directory, what is in it, or who may do so.
const CHANGE: u32 = FILE_WRITE_DATA
    | FILE_APPEND_DATA
    | FILE_WRITE_EA
    | FILE_WRITE_ATTRIBUTES
    | REPLACE
    | GENERIC_WRITE;
/// The rights that remove or replace an existing entry of a directory.
const REPLACE: u32 = FILE_DELETE_CHILD | DELETE | WRITE_DAC | WRITE_OWNER | GENERIC_ALL;

/// A security identifier in its text form.
///
/// # Safety
/// `sid` must point to a valid security identifier.
unsafe fn sid_text(sid: PSID) -> io::Result<String> {
    let mut text = null_mut();
    // SAFETY: the caller passes a valid identifier. The text ends with a null character
    // and is freed once.
    unsafe {
        check(ConvertSidToStringSidW(sid, &mut text))?;
        let length = (0..).take_while(|&i| *text.add(i) != 0).count();
        let result = String::from_utf16_lossy(std::slice::from_raw_parts(text, length));
        LocalFree(text.cast());
        Ok(result)
    }
}

/// The user this process runs as.
fn user() -> io::Result<String> {
    // SAFETY: the buffer is aligned for the structure and its size is passed along. The
    // identifier in it points into the same buffer.
    unsafe {
        let mut token = null_mut();
        check(OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_QUERY,
            &mut token,
        ))?;
        let token = owned(token)?;
        let mut buffer = [0u64; 32];
        let mut length = 0;
        check(GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buffer.as_mut_ptr().cast(),
            size_of_val(&buffer) as u32,
            &mut length,
        ))?;
        sid_text((*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid)
    }
}

/// Like root on Unix, these can change every file anyway: the system, the
/// administrators and the Windows installer.
const ADMINISTRATORS: [&str; 3] = [
    "S-1-5-18",
    "S-1-5-32-544",
    "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464",
];
/// Stand-ins for the owner in an access list. The owner is checked separately.
const OWNER: [&str; 2] = ["S-1-3-0", "S-1-3-4"];

struct Descriptor(PSECURITY_DESCRIPTOR);
impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: GetSecurityInfo allocated it, and nothing else frees it.
        unsafe { LocalFree(self.0) };
    }
}

/// Whether someone besides this user and the administrators owns the file, or has one
/// of `rights` to it. `inherited` includes what new entries of a directory will allow.
/// An entry of an unknown kind counts as access.
fn others_have(file: &File, rights: u32, inherited: bool) -> io::Result<bool> {
    let user = user()?;
    let trusted = |sid: &str| sid == user || ADMINISTRATORS.contains(&sid);
    let mut owner: PSID = null_mut();
    let mut list: *mut ACL = null_mut();
    let mut descriptor = null_mut();
    // SAFETY: the handle is open. The owner and the list point into the descriptor, which
    // lives until the end of this function.
    let code = unsafe {
        GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            &mut list,
            null_mut(),
            &mut descriptor,
        )
    };
    if code != 0 {
        return Err(io::Error::from_raw_os_error(code as i32));
    }
    let _descriptor = Descriptor(descriptor);
    // Without a list, everyone has every right. File systems without owners end here too.
    // SAFETY: the owner is valid if it is not null.
    if owner.is_null() || list.is_null() || !trusted(&unsafe { sid_text(owner) }?) {
        return Ok(true);
    }
    // SAFETY: the list is valid.
    for index in 0..u32::from(unsafe { (*list).AceCount }) {
        let mut entry: *mut c_void = null_mut();
        // SAFETY: the index is within the list. Each entry starts with a header, and its
        // type says which structure follows.
        unsafe {
            check(GetAce(list, index, &mut entry))?;
            let header = *entry.cast::<ACE_HEADER>();
            match header.AceType {
                // Entries that only deny something.
                1 | 6 | 10 | 12 => continue,
                // ACCESS_ALLOWED_ACE_TYPE
                0 => {}
                _ => return Ok(true),
            }
            if !inherited && u32::from(header.AceFlags) & INHERIT_ONLY_ACE != 0 {
                continue;
            }
            let allowed = entry.cast::<ACCESS_ALLOWED_ACE>();
            if (*allowed).Mask & rights != 0 {
                let sid = sid_text((&raw mut (*allowed).SidStart).cast())?;
                if !trusted(&sid) && !OWNER.contains(&&*sid) {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

fn open_dir(path: &Path, access: u32) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(access)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
}

/// Whether other users can change an open file.
pub fn file_exposed(file: &File) -> io::Result<bool> {
    others_have(file, CHANGE, true)
}

/// Whether other users can change a directory or the files that will be created in it.
pub fn dir_exposed(path: &Path) -> io::Result<bool> {
    others_have(&open_dir(path, READ_CONTROL)?, CHANGE, true)
}

/// Whether this user owns the open file and no other user can change it.
pub fn is_own_file(file: &File) -> io::Result<bool> {
    Ok(!file_exposed(file)?)
}

/// Whether this user owns a directory and no other user can change it.
pub fn is_own_dir(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|meta| meta.is_dir())
        && dir_exposed(path).is_ok_and(|exposed| !exposed)
}

/// Create a directory and its parents. It inherits the access list of the folder it is
/// in, so callers check the result with `dir_exposed` or `private_dir`.
pub fn create_dir(path: &Path, _mode: u32) -> io::Result<()> {
    fs::create_dir_all(path)
}

/// New files inherit the access list that `dir_exposed` has checked.
pub fn restrict_dir(_path: &Path) -> io::Result<()> {
    Ok(())
}

/// The physical path, if no other user can replace anything on the way to it.
pub fn private_dir(path: &Path) -> Result<PathBuf> {
    let dir = canonicalize(path)?;
    for (depth, ancestor) in dir.ancestors().enumerate() {
        // Everyone may create folders on a drive. That does not touch the existing ones.
        let exposed = if depth == 0 {
            dir_exposed(ancestor)
        } else {
            open_dir(ancestor, READ_CONTROL).and_then(|dir| others_have(&dir, REPLACE, false))
        };
        if exposed.with_context(|| format!("Cannot check access to {}", ancestor.display()))? {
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
    open_dir(dir, FILE_ADD_FILE).is_ok()
}

/// Open something in a directory that `File::lock` can lock. Windows cannot lock the
/// directory itself.
pub fn lock_target(dir: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    plain_options(&mut options);
    options.open(dir.join(".forgemap.lock"))
}

pub fn make_executable(_file: &File) -> io::Result<()> {
    Ok(())
}

/// The receipt of `install.sh`, which does not run on Windows.
pub fn is_hard_link(_a: &Path, _b: &Path) -> bool {
    false
}

/// Put a new program in the place of the one that is running. Windows does not
/// overwrite or delete a running program, but it can be renamed.
pub fn replace_program(staged: tempfile::TempPath, target: &Path) -> Result<()> {
    let old = target.with_extension("exe.old");
    match fs::remove_file(&old) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            return Err(e).with_context(|| {
                format!(
                    "Cannot delete {}, the program before the last update. It may still run",
                    old.display()
                )
            });
        }
        _ => {}
    }
    let replaces = target.symlink_metadata().is_ok();
    if replaces {
        rename_new(target, &old)?;
    }
    if let Err(error) = staged.persist_noclobber(target) {
        if replaces {
            move_back(&old, target).with_context(|| {
                format!(
                    "The update failed ({error}). Rename {} to {} to restore forgemap",
                    old.display(),
                    target.display()
                )
            })?;
        }
        return Err(error.into());
    }
    // Fails while this process runs from it. The next update deletes it.
    let _ = fs::remove_file(old);
    Ok(())
}

/// The allocated space of an entry, and its identity if it has more than one name.
pub fn usage(path: &Path, meta: &Metadata) -> io::Result<(u64, Option<(u64, u64)>)> {
    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let mut size = FILE_STANDARD_INFO::default();
    // SAFETY: the handle is open and the buffer has the size that is passed along.
    check(unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileStandardInfo,
            (&raw mut size).cast(),
            size_of_val(&size) as u32,
        )
    })?;
    let mut link = None;
    if !meta.is_dir() && size.NumberOfLinks > 1 {
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: the handle is open and the buffer is the structure it fills.
        check(unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) })?;
        let index = u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow);
        link = Some((info.dwVolumeSerialNumber.into(), index));
    }
    Ok((size.AllocationSize as u64, link))
}

/// A path for system calls. The prefix lifts the limit of 260 characters.
fn wide(path: &Path) -> io::Result<Vec<u16>> {
    let path = native(std::path::absolute(path)?);
    let prefix = match path.components().next() {
        Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)) => r"\\?\",
        _ => "",
    };
    Ok(prefix
        .encode_utf16()
        .chain(path.as_os_str().encode_wide())
        .chain([0])
        .collect())
}

/// Rename a file or folder, but never replace anything. Windows does not rename the
/// current directory of a process, so this process moves along.
pub fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    let inside = leave(from);
    let (source, target) = (wide(from)?, wide(to)?);
    // SAFETY: both paths end with a null character.
    let result = check(unsafe { MoveFileExW(source.as_ptr(), target.as_ptr(), 0) });
    if let Some(rest) = inside {
        let _ = env::set_current_dir(if result.is_ok() { to } else { from }.join(rest));
    }
    result
}

/// Leave a folder if it holds the current directory, which is returned relative to it.
fn leave(dir: &Path) -> Option<PathBuf> {
    let rest = current_dir()
        .ok()?
        .strip_prefix(canonicalize(dir).ok()?)
        .ok()?
        .to_owned();
    env::set_current_dir(dir.parent()?).ok()?;
    Some(rest)
}

/// Delete a folder with the read-only files that Git creates.
pub fn remove_tree(path: &Path) -> io::Result<()> {
    match fs::remove_dir_all(path) {
        // NTFS can ignore the attribute. Other file systems need it to be cleared.
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            make_deletable(path)?;
            fs::remove_dir_all(path)
        }
        result => result,
    }
}

fn make_deletable(path: &Path) -> io::Result<()> {
    let meta = path.symlink_metadata()?;
    if meta.is_symlink() {
        return Ok(());
    }
    let mut permissions = meta.permissions();
    if permissions.readonly() {
        #[expect(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        fs::set_permissions(path, permissions)?;
    }
    if meta.is_dir() {
        for entry in fs::read_dir(path)? {
            make_deletable(&entry?.path())?;
        }
    }
    Ok(())
}

/// Undo a rename. A virus scanner or an indexer can open a file in a folder just after
/// it got a new name, and lets go of it soon.
fn move_back(from: &Path, to: &Path) -> io::Result<()> {
    let mut tries = 50;
    loop {
        match rename_new(from, to) {
            Err(_) if tries > 0 => tries -= 1,
            result => return result,
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Fail if a program uses the folder in a way that would stop its deletion half way.
/// Windows does not rename such a folder, so this moves it aside and back.
pub fn ensure_unused(path: &Path) -> Result<()> {
    leave(path);
    let stage = tempfile::Builder::new()
        .prefix(".forgemap-delete-")
        .tempdir_in(path.parent().context("Missing parent")?)?
        .keep();
    let staged = stage.join("checkout");
    let result = rename_new(path, &staged)
        .with_context(|| {
            format!(
                "Nothing was deleted. A program may use {}, or a shell may be in it",
                path.display()
            )
        })
        .and_then(|()| {
            move_back(&staged, path)
                .with_context(|| format!("The checkout is now at {}", staged.display()))
        });
    // Fails if the checkout is still in there.
    let _ = fs::remove_dir(stage);
    result
}

/// A path as a word of a command in cmd or PowerShell. A name cannot hold a double quote.
pub fn quoted(path: &Path) -> String {
    format!("\"{}\"", path.display())
}

/// A private SSH program for parallel clones. An error says why it cannot be used.
pub fn ssh_program(command: &str) -> Result<Option<(tempfile::TempDir, PathBuf)>> {
    let dir = tempfile::tempdir()?;
    // Git for Windows starts a script with the shell that comes with it.
    let program = private_dir(dir.path())?.join("ssh");
    fs::write(&program, format!("#!/bin/sh\nexec {command} \"$@\"\n"))?;
    Ok(Some((dir, program)))
}

/// The folder that the active Git rules name, spelled like `current`.
pub fn active_profile_dir(current: &Path) -> io::Result<PathBuf> {
    current.metadata()?;
    let generation = fs::read_link(current)?;
    Ok(current.with_file_name(generation.file_name().unwrap_or_default()))
}

/// Generated Git profile files, ready to become the active ones. `current` is a junction,
/// because symbolic links need a privilege on Windows.
pub struct Activation {
    stage: tempfile::TempDir,
    current: PathBuf,
    /// A new junction, if there is none yet.
    first: Option<tempfile::TempDir>,
}

impl Activation {
    /// Do everything that can fail before the active files change.
    pub fn prepare(stage: tempfile::TempDir, current: &Path) -> io::Result<Self> {
        let parent = current.parent().unwrap();
        // Git ignores an include that it cannot open, so try a junction in the same place.
        let test = tempfile::tempdir_in(parent)?;
        let link = test.path().join("current");
        fs::create_dir(&link)?;
        set_junction(&link, stage.path())
            .and_then(|()| File::open(link.join("rules.inc")))
            .map_err(|e| {
                io::Error::other(format!(
                    "Cannot open files through a junction in {} ({e}). Keep your user-level \
                     config on a local drive. The active profiles did not change",
                    parent.display()
                ))
            })?;
        let first = match current.symlink_metadata() {
            Ok(meta) if meta.is_symlink() => None,
            Ok(_) => {
                return Err(io::Error::other(format!(
                    "{} is not a link. Delete it and try again",
                    current.display()
                )));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Some(test),
            Err(e) => return Err(e),
        };
        Ok(Self {
            stage,
            current: current.to_owned(),
            first,
        })
    }

    /// One system call changes the rules and every profile together.
    pub fn apply(self) -> io::Result<()> {
        match &self.first {
            Some(dir) => rename_new(&dir.path().join("current"), &self.current)?,
            None => set_junction(&self.current, self.stage.path())?,
        }
        let _ = self.stage.keep();
        Ok(())
    }
}

/// Make an empty folder a junction, or give a junction another target.
fn set_junction(link: &Path, target: &Path) -> io::Result<()> {
    let target = std::path::absolute(target)?;
    let shown: Vec<u16> = target.as_os_str().encode_wide().collect();
    let name: Vec<u16> = r"\??\"
        .encode_utf16()
        .chain(shown.iter().copied())
        .collect();
    let bytes = |text: &[u16]| {
        u16::try_from(text.len() * 2).map_err(|_| io::Error::other("The path is too long"))
    };
    let (name_bytes, shown_bytes) = (bytes(&name)?, bytes(&shown)?);
    // Offset and length of both names, which follow with a null character each.
    let mut data = vec![0, name_bytes, name_bytes + 2, shown_bytes];
    data.extend(name);
    data.push(0);
    data.extend(shown);
    data.push(0);
    let tag = 0xA000_0003_u32; // IO_REPARSE_TAG_MOUNT_POINT
    let mut buffer = vec![tag as u16, (tag >> 16) as u16, bytes(&data)?, 0];
    buffer.extend(data);
    let link = OpenOptions::new()
        .access_mode(FILE_WRITE_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(link)?;
    let mut returned = 0;
    // SAFETY: the handle is open, and the buffer has the size that is passed along. It
    // holds a REPARSE_DATA_BUFFER for a mount point.
    check(unsafe {
        DeviceIoControl(
            link.as_raw_handle(),
            FSCTL_SET_REPARSE_POINT,
            buffer.as_ptr().cast(),
            size_of_val(&*buffer) as u32,
            null_mut(),
            0,
            &mut returned,
            null_mut(),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_paths_that_windows_reads_alike_lose_the_verbatim_prefix() {
        let plain = |path: &str| simplified(path.into()).ok();
        assert_eq!(plain(r"\\?\C:\a\b"), Some(r"C:\a\b".into()));
        assert_eq!(plain(r"\\?\C:\"), Some(r"C:\".into()));
        assert_eq!(
            plain(r"\\?\UNC\server\share\a"),
            Some(r"\\server\share\a".into())
        );
        assert_eq!(plain(r"C:\a"), Some(r"C:\a".into()));
        for path in [r"\\?\C:\a\con", r"\\?\C:\a.\b", r"\\?\Volume{1}\a"] {
            assert_eq!(plain(path), None, "{path}");
        }
        assert_eq!(native("C:/a/./b//c/".into()).as_os_str(), r"C:\a\b\c");
    }

    #[test]
    fn a_failed_replacement_brings_the_old_program_back() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("forgemap.exe");
        fs::write(&target, "old").unwrap();
        let mut staged = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
        io::Write::write_all(&mut staged, b"new").unwrap();
        let staged = staged.into_temp_path();
        // Without FILE_SHARE_DELETE the new program cannot be renamed.
        let held = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&staged)
            .unwrap();
        replace_program(staged, &target).unwrap_err();
        assert_eq!(fs::read(&target).unwrap(), b"old");
        assert!(!target.with_extension("exe.old").exists());
        drop(held);
    }

    #[test]
    fn moving_back_waits_for_a_program_that_lets_go() {
        let dir = tempfile::tempdir().unwrap();
        let (from, to) = (dir.path().join("from"), dir.path().join("to"));
        fs::create_dir(&from).unwrap();
        fs::write(from.join("file"), "text").unwrap();
        let held = File::open(from.join("file")).unwrap();
        rename_new(&from, &to).unwrap_err();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(500));
            drop(held);
        });
        move_back(&from, &to).unwrap();
        release.join().unwrap();
        assert!(to.join("file").is_file());
    }

    /// Git reads the rules and the profiles through `current`.
    #[test]
    fn profiles_switch_together_and_without_a_gap() {
        let dir = tempfile::tempdir().unwrap();
        let current = dir.path().join("current");
        let generation = |text: &str| {
            let stage = tempfile::tempdir_in(dir.path()).unwrap();
            fs::create_dir(stage.path().join("profiles")).unwrap();
            for file in ["rules.inc", "profiles/work.inc"] {
                fs::write(stage.path().join(file), text).unwrap();
            }
            Activation::prepare(stage, &current).unwrap()
        };
        let active = |file: &str| fs::read_to_string(current.join(file)).unwrap();

        drop(generation("never"));
        assert!(current.symlink_metadata().is_err());
        generation("0").apply().unwrap();
        // Stopped after everything is written and before the switch.
        drop(generation("never"));
        assert_eq!(active("rules.inc"), "0");

        let done = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let mut last = 0;
                while !done.load(std::sync::atomic::Ordering::Relaxed) {
                    for file in ["rules.inc", "profiles/work.inc"] {
                        let now = active(file).parse::<u32>().unwrap();
                        assert!(now >= last, "{file} is from before the switch");
                        last = now;
                    }
                }
            });
            for number in 1..200 {
                generation(&number.to_string()).apply().unwrap();
            }
            done.store(true, std::sync::atomic::Ordering::Relaxed);
        });
        assert_eq!(active("profiles/work.inc"), "199");
        assert!(active_profile_dir(&current).unwrap().is_dir());
    }

    #[test]
    fn device_names_and_lost_characters_are_not_storable() {
        for name in [
            "con",
            "Aux.txt",
            "nul.tar.gz",
            "COM1",
            "lpt²",
            "con .x",
            "a.",
            "a ",
            "a:b",
            "a?",
            "a|b",
            "a\tb",
            "CONIN$",
        ] {
            assert!(!storable(name), "{name}");
        }
        for name in [
            "console", "com", "com10", "com0", ".github", "a.con", "Größe", "a b",
        ] {
            assert!(storable(name), "{name}");
        }
    }

    #[test]
    fn an_editor_command_keeps_its_backslashes() {
        let words = split_command(r#" "C:\my tools\edit.exe" --wait 'a b'c "" "#).unwrap();
        assert_eq!(words, [r"C:\my tools\edit.exe", "--wait", "a bc", ""]);
        assert!(split_command(r#"edit "open"#).is_err());
    }

    fn icacls(path: &Path, args: &[&str]) {
        let status = Command::new("icacls")
            .arg(path)
            .args(args)
            .output()
            .unwrap();
        assert!(status.status.success(), "{status:?}");
    }

    #[test]
    fn access_of_others_exposes_a_file_or_directory() {
        let temp = tempfile::tempdir().unwrap();
        let dir = canonicalize(temp.path()).unwrap();
        let file = dir.join("file");
        fs::write(&file, "").unwrap();
        let exposed = || {
            let file = file_exposed(&File::open(&file).unwrap()).unwrap();
            (file, dir_exposed(&dir).unwrap(), private_dir(&dir).is_err())
        };
        assert_eq!(exposed(), (false, false, false));
        // Reading is fine, and so is an entry that only denies something.
        icacls(&dir, &["/grant", "*S-1-1-0:(OI)(CI)(RX)"]);
        icacls(&file, &["/deny", "*S-1-5-32-546:(W)"]);
        assert_eq!(exposed(), (false, false, false));
        for right in [
            "(WD)", "(AD)", "(D)", "(DC)", "(WDAC)", "(WO)", "(WA)", "(GA)",
        ] {
            icacls(&dir, &["/grant", &format!("*S-1-1-0:{right}")]);
            assert_eq!(exposed(), (false, true, true), "{right}");
            icacls(&dir, &["/remove:g", "*S-1-1-0"]);
        }
        // What new files will allow counts for the directory.
        icacls(&dir, &["/grant", "*S-1-5-11:(OI)(CI)(IO)(M)"]);
        assert!(exposed().1);
        icacls(&dir, &["/remove:g", "*S-1-5-11"]);
        icacls(&file, &["/grant", "*S-1-5-32-545:(W)"]);
        assert_eq!(exposed(), (true, false, false));
    }

    #[test]
    fn a_replaceable_parent_makes_a_directory_shared() {
        let temp = tempfile::tempdir().unwrap();
        let parent = canonicalize(temp.path()).unwrap();
        let dir = parent.join("dir");
        fs::create_dir(&dir).unwrap();
        assert_eq!(private_dir(&dir).unwrap(), dir);
        // Others may add folders next to it, as in the root of a drive.
        icacls(&parent, &["/grant", "*S-1-1-0:(AD)"]);
        assert!(private_dir(&dir).is_ok());
        icacls(&parent, &["/grant", "*S-1-1-0:(DC)"]);
        assert!(private_dir(&dir).is_err());
    }

    #[test]
    fn a_rename_never_replaces_anything() {
        let temp = tempfile::tempdir().unwrap();
        let [a, b] = ["a", "b"].map(|name| temp.path().join(name));
        fs::write(&a, "a").unwrap();
        fs::write(&b, "b").unwrap();
        assert!(rename_new(&a, &b).is_err());
        assert_eq!(fs::read_to_string(&b).unwrap(), "b");
    }
}
