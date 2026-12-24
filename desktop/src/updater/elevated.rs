//! The update of an install for all users (spec S457): the install folder
//! under Program Files refuses the user's own swap, so the running exe
//! starts itself elevated to verify and swap the downloaded zip.

use std::ffi::{OsStr, OsString};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use ed25519_dalek::VerifyingKey;

use super::appcast::{Arch, Update};
use super::archive;
use super::files::{Files, Pause, RealFiles, Retrying, is_blocked};
use super::flow::{self, Env, Installed};
use super::signature;
use super::swap::{self, Rename, StepLog, Swapped};
use super::version::Version;
use crate::debug_log::DebugLog;

/// The elevated copy's first argument; the zip, the version and the
/// signature follow. It installs into its own exe's folder.
pub const MARKER: &str = "--install-update-elevated";

/// What Windows answers when the user declines the consent prompt.
const DECLINED: i32 = 1223;

/// Starts `exe` elevated and waits for its exit code.
pub trait Elevate: Send + Sync {
    fn machine_dirs(&self) -> Vec<PathBuf>;
    fn run(&self, exe: &Path, args: &[OsString]) -> io::Result<u32>;
}

/// The real folder of an `install_dir` whose refused swap goes through one
/// elevation prompt: only one inside one of `machine_dirs`, so an install
/// for one user never prompts.
pub fn elevates(install_dir: &Path, machine_dirs: &[PathBuf]) -> Option<PathBuf> {
    // Real paths, not their text: the running exe's folder carries a `\\?\`
    // prefix the environment's don't, and `..` or a link can leave a folder.
    let dir = install_dir.canonicalize().ok()?;
    machine_dirs
        .iter()
        .filter_map(|machine| machine.canonicalize().ok())
        .any(|machine| dir != machine && dir.starts_with(&machine))
        .then_some(dir)
}

/// `path` without the `\\?\` prefix, which is for file calls, not the shell.
fn for_the_shell(path: &Path) -> PathBuf {
    let plain = path.to_str().and_then(|text| text.strip_prefix(r"\\?\"));
    plain.map_or_else(|| path.to_owned(), PathBuf::from)
}

/// Runs the elevated copy for the verified download `zip` and reads its
/// outcome; a declined prompt counts as Cancel. The exe comes from `dir`,
/// the folder [`elevates`] checked: the path AudioSync was started by may
/// hold a link that leads elsewhere by now.
pub fn install(env: &Env, update: &Update, zip: &Path, dir: &Path) -> Installed {
    let base64 = |text: &str| {
        !text.is_empty()
            && text
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"+/=".contains(&byte))
    };
    // Anything else could carry quotes into the elevated command line.
    if !update.enclosure.signature.as_deref().is_some_and(base64) {
        return Installed::BadSignature;
    }
    let args = [
        OsStr::new(MARKER),
        zip.as_os_str(),
        OsStr::new(&update.version_text),
        OsStr::new(update.enclosure.signature.as_deref().unwrap_or("")),
    ]
    .map(OsStr::to_os_string);
    let exe = for_the_shell(&dir.join(&env.exe_name));
    let ran = env.elevate.run(&exe, &args);
    env.log
        .log(|| format!("updater: the elevated swap ended ({ran:?})"));
    match ran {
        Ok(code) => outcome_of(code, &env.exe_name),
        Err(error) if error.raw_os_error() == Some(DECLINED) => Installed::Cancelled,
        Err(_) => Installed::ReadOnly,
    }
}

const DONE: u32 = 1;
const BAD_SIGNATURE: u32 = 2;
const BROKEN_DOWNLOAD: u32 = 3;
const DISK_FULL: u32 = 4;
const READ_ONLY: u32 = 5;
const IN_USE: u32 = 6;
const FAILED: u32 = 7;
const RESTORE_FAILED: u32 = 8;
const BLOCKED: u32 = 9;
const VANISHED: u32 = 10;

/// The elevated copy's exit code for `installed`: the outcome in the low
/// byte, what the swap renamed or couldn't rename back above it.
pub fn outcome_code(installed: &Installed) -> u32 {
    match installed {
        Installed::Done(swapped) => DONE | swapped.bits() << 8,
        Installed::BadSignature => BAD_SIGNATURE,
        Installed::BrokenDownload => BROKEN_DOWNLOAD,
        Installed::DiskFull => DISK_FULL,
        Installed::ReadOnly => READ_ONLY,
        Installed::InUse => IN_USE,
        Installed::RestoreFailed { renames } => {
            let exe = renames
                .iter()
                .any(|rename| rename.live != archive::NOTICES_NAME);
            let notices = renames
                .iter()
                .any(|rename| rename.live == archive::NOTICES_NAME);
            RESTORE_FAILED | u32::from(exe) << 8 | u32::from(notices) << 9
        }
        Installed::Blocked => BLOCKED,
        Installed::Vanished => VANISHED,
        Installed::Cancelled | Installed::DownloadFailed | Installed::Failed => FAILED,
    }
}

/// Reads [`outcome_code`]; any other code, a crash's included, is a failure.
pub fn outcome_of(code: u32, exe_name: &str) -> Installed {
    let rename = |live: &str| Rename {
        bak: format!("{live}.bak"),
        live: live.to_owned(),
    };
    if code >> 13 != 0 {
        return Installed::Failed;
    }
    match code & 0xff {
        DONE => Installed::Done(Swapped::from_bits(exe_name, code >> 8)),
        BAD_SIGNATURE => Installed::BadSignature,
        BROKEN_DOWNLOAD => Installed::BrokenDownload,
        DISK_FULL => Installed::DiskFull,
        READ_ONLY => Installed::ReadOnly,
        IN_USE => Installed::InUse,
        RESTORE_FAILED => Installed::RestoreFailed {
            renames: [(1 << 8, exe_name), (1 << 9, archive::NOTICES_NAME)]
                .into_iter()
                .filter(|(bit, _)| code & bit != 0)
                .map(|(_, live)| rename(live))
                .collect(),
        },
        BLOCKED => Installed::Blocked,
        VANISHED => Installed::Vanished,
        _ => Installed::Failed,
    }
}

/// Runs the elevated copy's work when this process is one, with the
/// release key and the real files, and answers its exit code.
pub fn from_command_line() -> Option<i32> {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    if args.first().map(OsString::as_os_str) != Some(OsStr::new(MARKER)) {
        return None;
    }
    // No debug log: the user's own %TEMP% may redirect an elevated write.
    let log = DebugLog::default();
    let key = signature::key(signature::RELEASE_KEY);
    let running = Version::parse(env!("CARGO_PKG_VERSION"));
    let exe = std::env::current_exe().ok();
    let install_dir = exe.as_deref().and_then(Path::parent);
    let code = match (key, running, install_dir) {
        (Some(key), Some(running), Some(install_dir)) => run_args(
            &args,
            install_dir,
            &key,
            &running,
            Arch::own(),
            &RealFiles,
            &log,
        )
        .unwrap_or(FAILED),
        _ => FAILED,
    };
    Some(code as i32)
}

/// The elevated copy's work: reads `args` after the exe's own name, and
/// answers the exit code, or nothing when this is no elevated copy.
pub fn run_args(
    args: &[OsString],
    install_dir: &Path,
    key: &VerifyingKey,
    running: &Version,
    arch: Arch,
    files: &dyn Files,
    log: &DebugLog,
) -> Option<u32> {
    let [marker, zip, version, signature] = args else {
        return None;
    };
    if marker != MARKER {
        return None;
    }
    let signature = signature.to_str().filter(|text| !text.is_empty());
    let installed = swap_zip(
        Path::new(zip),
        &version.to_string_lossy(),
        signature,
        install_dir,
        key,
        running,
        arch,
        files,
        log,
    );
    log.log(|| format!("updater: elevated copy: {installed:?}"));
    Some(outcome_code(&installed))
}

/// Verifies the zip again, since the user's own processes could have
/// changed it after the waiting copy did, then swaps it in.
#[allow(clippy::too_many_arguments)]
fn swap_zip(
    zip: &Path,
    version: &str,
    signature: Option<&str>,
    install_dir: &Path,
    key: &VerifyingKey,
    running: &Version,
    arch: Arch,
    files: &dyn Files,
    log: &DebugLog,
) -> Installed {
    let files = Retrying {
        inner: files,
        log,
        pause: &Pause::real(),
    };
    let mut bytes = Vec::new();
    if let Err(error) = files
        .open(zip)
        .and_then(|mut file| file.read_to_end(&mut bytes))
    {
        log.log(|| format!("updater: elevated copy can't read the download ({error})"));
        // The waiting copy just read it, so Windows security removed one that is gone.
        return if is_blocked(&error) || error.kind() == io::ErrorKind::NotFound {
            Installed::Blocked
        } else {
            Installed::Failed
        };
    }
    if !signature::verifies(&bytes, signature, key) {
        return Installed::BadSignature;
    }
    let Ok(unpacked) = archive::unpack(&bytes, arch) else {
        return Installed::BrokenDownload;
    };
    match (
        archive::product_version(&unpacked.exe),
        Version::parse(version),
    ) {
        (Some(reported), Some(offered)) if reported == offered && reported > *running => {}
        _ => return Installed::BrokenDownload,
    }
    let mut steps = StepLog::new();
    let swapped = swap::swap(
        install_dir,
        archive::EXE_NAME,
        &unpacked.exe,
        unpacked.notices.as_deref(),
        &files,
        &mut steps,
    );
    for (step, code) in &steps {
        log.log(|| format!("updater: elevated swap {step} (error {code})"));
    }
    if swapped.is_ok()
        && let Some(setup) = &unpacked.uninstaller
        && let Err(error) = renew_uninstaller(install_dir, setup, &files)
    {
        log.log(|| format!("updater: the old uninstaller stays ({error})"));
    }
    flow::outcome(swapped)
}

/// How long the new uninstaller's program may take: a hundred times its
/// slowest real run, 0.6 s, for a slow disk or a virus scan.
#[cfg(windows)]
const SETUP_WAIT: std::time::Duration =
    std::time::Duration::from_secs(if cfg!(test) { 10 } else { 60 });

/// Runs `setup`, which writes the uninstaller in `install_dir` anew, and puts
/// the old one back when it fails (spec S522).
#[cfg(windows)]
fn renew_uninstaller(install_dir: &Path, setup: &[u8], files: &dyn Files) -> io::Result<()> {
    use std::fs;
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::FILE_SHARE_READ;

    // Inno Setup's names for the program and its list of what to remove.
    const PAIR: [&str; 2] = ["unins000.exe", "unins000.dat"];
    // A copy put there without the installer has none.
    if !install_dir.join(PAIR[1]).exists() {
        return Ok(());
    }
    let work = install_dir.join("uninstaller.new");
    let _ = fs::remove_dir_all(&work);
    let path = work.join("setup.exe");
    let ready = || -> io::Result<fs::File> {
        fs::create_dir(&work)?;
        for name in PAIR {
            fs::copy(install_dir.join(name), work.join(name))?;
        }
        fs::write(&path, setup)?;
        let mut held = fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ.0)
            .open(&path)?;
        let mut written = Vec::new();
        held.read_to_end(&mut written)?;
        if written != setup {
            return Err(io::Error::other("another file took its place"));
        }
        Ok(held)
    };
    let renewed = match ready() {
        // Held while it runs, so nothing takes the place of the checked bytes.
        Ok(_held) => run_setup(&path, install_dir, &work),
        Err(error) => {
            clear(&work);
            return Err(error);
        }
    };
    if renewed.is_err() {
        for name in PAIR {
            // Until it is back, its copy in `work` is the only good one.
            files.replace(&work.join(name), &install_dir.join(name))?;
        }
    }
    clear(&work);
    renewed
}

/// Runs the program at `path` for [`SETUP_WAIT`] at most, then ends it with
/// everything it started.
#[cfg(windows)]
fn run_setup(path: &Path, install_dir: &Path, work: &Path) -> io::Result<()> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::time::{Duration, Instant};
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, TerminateJobObject,
    };

    // SAFETY: a job without a name or attributes, owned at once.
    let job = unsafe {
        OwnedHandle::from_raw_handle(CreateJobObjectW(None, windows::core::PCWSTR::null())?.0)
    };
    let mut dir = OsString::from("/DIR=");
    dir.push(for_the_shell(install_dir));
    // None of the user's variables, and temporary files where only an
    // administrator can write.
    let mut setup = std::process::Command::new(path)
        .args([
            "/ALLUSERS",
            "/VERYSILENT",
            "/SUPPRESSMSGBOXES",
            "/NORESTART",
        ])
        .arg(dir)
        .current_dir(work)
        .env_clear()
        .env("SystemRoot", windows_folder())
        .env("TEMP", work)
        .env("TMP", work)
        .spawn()?;
    let deadline = Instant::now() + SETUP_WAIT;
    // Setup unpacks its second program first, so that one starts in the job.
    // SAFETY: both handles are open.
    let joined = unsafe {
        AssignProcessToJobObject(HANDLE(job.as_raw_handle()), HANDLE(setup.as_raw_handle()))
    };
    loop {
        if let Some(status) = setup.try_wait()? {
            return if status.success() {
                Ok(())
            } else {
                Err(io::Error::other(status.to_string()))
            };
        }
        if joined.is_err() || Instant::now() >= deadline {
            // SAFETY: the job's handle is open.
            let _ = unsafe { TerminateJobObject(HANDLE(job.as_raw_handle()), 1) };
            let _ = setup.kill();
            setup.wait()?;
            joined?;
            return Err(io::ErrorKind::TimedOut.into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Removes `work`. A program ended just now lets go of its file a moment later.
#[cfg(windows)]
fn clear(work: &Path) {
    for _ in 0..50 {
        if std::fs::remove_dir_all(work).is_ok() || !work.exists() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// Linux has no install for all users.
#[cfg(not(windows))]
fn renew_uninstaller(_: &Path, _: &[u8], _: &dyn Files) -> io::Result<()> {
    Ok(())
}

/// Windows' own folder, from Windows and not from a variable.
#[cfg(windows)]
fn windows_folder() -> OsString {
    use std::os::windows::ffi::OsStringExt;
    use windows::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;

    let mut wide = [0u16; 260];
    // SAFETY: a writable buffer, whose length the call is told.
    let length = unsafe { GetSystemWindowsDirectoryW(Some(&mut wide)) } as usize;
    OsString::from_wide(wide.get(..length).unwrap_or_default())
}

/// The program folders of the machine, from the environment.
#[cfg(windows)]
fn program_folders() -> Vec<PathBuf> {
    ["ProgramFiles", "ProgramW6432", "ProgramFiles(x86)"]
        .into_iter()
        .filter_map(std::env::var_os)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .collect()
}

/// One argument for a Windows command line, in quotes.
#[cfg(any(windows, test))]
fn quoted(arg: &OsStr) -> String {
    let text = arg.to_string_lossy();
    // A backslash right before the closing quote would escape it.
    let tail = text.len() - text.trim_end_matches('\\').len();
    format!("\"{text}{}\"", "\\".repeat(tail))
}

/// The consent prompt through ShellExecuteExW's `runas` verb.
#[cfg(windows)]
pub struct RunAs;

#[cfg(windows)]
impl Elevate for RunAs {
    fn machine_dirs(&self) -> Vec<PathBuf> {
        program_folders()
    }

    fn run(&self, exe: &Path, args: &[OsString]) -> io::Result<u32> {
        use std::os::windows::ffi::OsStrExt;
        use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows::Win32::System::Com::{
            COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
        };
        use windows::Win32::System::Threading::{
            GetExitCodeProcess, INFINITE, WaitForSingleObject,
        };
        use windows::Win32::UI::Shell::{
            SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
        };
        use windows::core::PCWSTR;

        let wide = |text: &OsStr| text.encode_wide().chain([0]).collect::<Vec<u16>>();
        let exe = wide(exe.as_os_str());
        let line = args
            .iter()
            .map(|arg| quoted(arg))
            .collect::<Vec<_>>()
            .join(" ");
        let parameters = wide(OsStr::new(&line));
        let verb = wide(OsStr::new("runas"));
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
            lpVerb: PCWSTR(verb.as_ptr()),
            lpFile: PCWSTR(exe.as_ptr()),
            lpParameters: PCWSTR(parameters.as_ptr()),
            ..Default::default()
        };
        // ShellExecuteExW can hand the verb to a shell extension, which needs COM.
        // SAFETY: balanced below on success; a thread already in COM keeps its mode.
        let com =
            unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        // SAFETY: every string outlives the call and is NUL-terminated.
        let executed = unsafe { ShellExecuteExW(&mut info) };
        if com.is_ok() {
            // SAFETY: pairs the successful CoInitializeEx above.
            unsafe { CoUninitialize() };
        }
        executed.map_err(|error| io::Error::from_raw_os_error(error.code().0 & 0xffff))?;
        let process = info.hProcess;
        if process.is_invalid() {
            return Err(io::Error::other("no process handle"));
        }
        // SAFETY: `process` is the handle SEE_MASK_NOCLOSEPROCESS returned.
        let waited = unsafe { WaitForSingleObject(process, INFINITE) };
        let mut code = 0u32;
        let read = unsafe { GetExitCodeProcess(process, &mut code) };
        // SAFETY: closed once, after its last use.
        let _ = unsafe { CloseHandle(process) };
        if waited != WAIT_OBJECT_0 {
            return Err(io::Error::last_os_error());
        }
        read.map_err(|error| io::Error::from_raw_os_error(error.code().0 & 0xffff))?;
        Ok(code)
    }
}

/// Linux has no install for all users.
#[cfg(not(windows))]
pub struct Never;

#[cfg(not(windows))]
impl Elevate for Never {
    fn machine_dirs(&self) -> Vec<PathBuf> {
        Vec::new()
    }

    fn run(&self, _: &Path, _: &[OsString]) -> io::Result<u32> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// No program folders: a refused swap offers the release page.
    #[cfg(windows)]
    pub struct NoElevate;

    #[cfg(windows)]
    impl Elevate for NoElevate {
        fn machine_dirs(&self) -> Vec<PathBuf> {
            Vec::new()
        }

        fn run(&self, _: &Path, _: &[OsString]) -> io::Result<u32> {
            Err(io::Error::other("no elevation in this test"))
        }
    }

    /// A stand-in for the system drive, with an install in each kind of folder.
    #[cfg(windows)]
    fn drive(name: &str) -> PathBuf {
        let drive = crate::updater::tests::test_dir(name);
        for folder in [
            "Program Files",
            "Program Files (x86)",
            "Program Files Extra",
            "Profile",
        ] {
            std::fs::create_dir_all(drive.join(folder).join("AudioSync")).unwrap();
        }
        drive
    }

    #[cfg(windows)]
    fn machine(drive: &Path) -> Vec<PathBuf> {
        ["Program Files", "Program Files (x86)"]
            .map(|folder| drive.join(folder))
            .to_vec()
    }

    #[cfg(windows)]
    fn link_folder(link: &Path, folder: &Path) {
        let made = std::process::Command::new("cmd.exe")
            .args(["/c", "mklink", "/J"])
            .args([link, folder])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
    }

    // covers: S457
    #[cfg(windows)]
    #[test]
    fn an_install_under_program_files_elevates() {
        let drive = drive("elevates");
        for install in [
            r"Program Files\AudioSync",
            r"PROGRAM FILES\AudioSync",
            r"Program Files (x86)\AudioSync",
        ] {
            assert!(
                elevates(&drive.join(install), &machine(&drive)).is_some(),
                "{install}"
            );
        }
    }

    // covers: S457
    #[cfg(windows)]
    #[test]
    fn an_install_for_one_user_never_elevates() {
        let drive = drive("never-elevates");
        for install in [r"Profile\AudioSync", r"Program Files Extra\AudioSync"] {
            assert!(
                elevates(&drive.join(install), &machine(&drive)).is_none(),
                "{install}"
            );
        }
        assert!(elevates(&drive.join(r"Program Files\AudioSync"), &[]).is_none());
    }

    // covers: S457
    #[cfg(windows)]
    #[test]
    fn a_path_that_leaves_its_program_folder_never_elevates() {
        let drive = drive("leaves-program-folder");
        link_folder(&drive.join(r"Program Files\Link"), &drive.join("Profile"));
        for install in [
            r"Program Files\..\Profile\AudioSync",
            r"Program Files\Link\AudioSync",
        ] {
            assert!(
                elevates(&drive.join(install), &machine(&drive)).is_none(),
                "{install}"
            );
        }
    }

    // covers: S457
    #[cfg(windows)]
    #[test]
    fn the_running_exes_folder_is_found_inside_its_program_folder() {
        let dir = crate::updater::install_dir().unwrap();
        let parent = dir.parent().unwrap().to_string_lossy().into_owned();
        // The environment names program folders without the long-path prefix.
        let machine = PathBuf::from(parent.strip_prefix(r"\\?\").unwrap_or(&parent));
        assert!(
            elevates(&dir, std::slice::from_ref(&machine)).is_some(),
            "{dir:?} is inside {machine:?}"
        );
    }

    // covers: S457
    #[test]
    fn the_elevated_exit_code_carries_the_outcome_back() {
        let exe = archive::EXE_NAME;
        for bits in [0b00011, 0b11111, 0b10011, 0b00001] {
            let code = outcome_code(&Installed::Done(Swapped::from_bits(exe, bits)));
            assert_eq!(code >> 8, bits, "{bits:b}");
            assert_eq!(
                outcome_of(code, exe),
                Installed::Done(Swapped::from_bits(exe, bits))
            );
        }
        let rename = |live: &str| Rename {
            bak: format!("{live}.bak"),
            live: live.to_owned(),
        };
        for installed in [
            Installed::BadSignature,
            Installed::BrokenDownload,
            Installed::DiskFull,
            Installed::ReadOnly,
            Installed::InUse,
            Installed::Failed,
            Installed::Blocked,
            Installed::Vanished,
            Installed::RestoreFailed {
                renames: vec![rename(exe), rename(archive::NOTICES_NAME)],
            },
            Installed::RestoreFailed {
                renames: vec![rename(archive::NOTICES_NAME)],
            },
        ] {
            assert_eq!(outcome_of(outcome_code(&installed), exe), installed);
        }
        // A crash or a copy that never ran the swap.
        for code in [0, 101, 0xC000_0005] {
            assert_eq!(outcome_of(code, exe), Installed::Failed, "{code:x}");
        }
    }

    #[test]
    fn a_trailing_backslash_keeps_its_closing_quote() {
        assert_eq!(
            quoted(OsStr::new(r"C:\Program Files\AudioSync")),
            r#""C:\Program Files\AudioSync""#
        );
        assert_eq!(quoted(OsStr::new(r"C:\dir\")), r#""C:\dir\\""#);
    }

    /// Real files, except that no `.new` can be created, as under Program
    /// Files without elevation.
    #[cfg(windows)]
    struct Refusing;

    #[cfg(windows)]
    impl Files for Refusing {
        fn create(
            &self,
            path: &Path,
            exclusive: bool,
        ) -> io::Result<Box<dyn super::super::files::Sink>> {
            if path.extension() == Some(OsStr::new("new")) {
                return Err(io::Error::from(io::ErrorKind::PermissionDenied));
            }
            RealFiles.create(path, exclusive)
        }
        fn remove(&self, path: &Path) -> io::Result<()> {
            RealFiles.remove(path)
        }
        fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
            RealFiles.rename(from, to)
        }
        fn replace(&self, from: &Path, to: &Path) -> io::Result<()> {
            RealFiles.replace(from, to)
        }
    }

    /// The elevated copy run in this process; `declined` answers as a
    /// declined prompt does.
    #[cfg(windows)]
    struct InProcess {
        dirs: Vec<PathBuf>,
        install_dir: PathBuf,
        key: VerifyingKey,
        declined: bool,
    }

    #[cfg(windows)]
    impl Elevate for InProcess {
        fn machine_dirs(&self) -> Vec<PathBuf> {
            self.dirs.clone()
        }

        fn run(&self, _: &Path, args: &[OsString]) -> io::Result<u32> {
            if self.declined {
                return Err(io::Error::from_raw_os_error(DECLINED));
            }
            let running = Version::parse("0.8.0").unwrap();
            let log = DebugLog::default();
            run_args(
                args,
                &self.install_dir,
                &self.key,
                &running,
                Arch::X64,
                &RealFiles,
                &log,
            )
            .ok_or_else(|| io::Error::other("no elevated copy"))
        }
    }

    // covers: S457
    #[cfg(windows)]
    #[test]
    fn a_refused_swap_under_a_program_folder_installs_through_the_elevated_copy() {
        use crate::updater::archive::tests::fake_exe_reporting;
        use crate::updater::flow::tests::{fixture, update_of};
        use std::sync::atomic::AtomicBool;
        use std::sync::{Arc, Mutex};

        let install = |name: &str, elevate: &dyn Fn(&Env) -> Arc<dyn Elevate>| {
            let mut f = fixture(name, false, Arc::new(Refusing), DebugLog::default());
            f.env.elevate = elevate(&f.env);
            let update = update_of(&f.env);
            let installed = flow::install(
                &f.env,
                &update,
                &|_| {},
                &AtomicBool::new(false),
                &Mutex::new(false),
            );
            let exe = std::fs::read(f.env.install_dir.join(archive::EXE_NAME)).unwrap();
            (installed, exe)
        };
        let program_folder = |declined: bool| {
            move |env: &Env| -> Arc<dyn Elevate> {
                Arc::new(InProcess {
                    dirs: vec![env.install_dir.parent().unwrap().to_owned()],
                    install_dir: env.install_dir.clone(),
                    key: env.key,
                    declined,
                })
            }
        };

        let (installed, exe) = install("elevated", &program_folder(false));
        assert!(matches!(installed, Installed::Done(_)), "{installed:?}");
        assert_eq!(exe, fake_exe_reporting([0, 9, 0, 0], b"new exe"));

        let (installed, exe) = install("elevated-declined", &program_folder(true));
        assert_eq!(installed, Installed::Cancelled);
        assert_eq!(exe, b"old exe");

        let (installed, exe) = install("elevated-one-user", &|_| Arc::new(NoElevate));
        assert_eq!(installed, Installed::ReadOnly);
        assert_eq!(exe, b"old exe");
    }

    /// Keeps the exe it was asked to start with admin rights, whose prompt
    /// is declined.
    #[cfg(windows)]
    struct Asked {
        machine: PathBuf,
        exe: std::sync::Mutex<Option<PathBuf>>,
    }

    #[cfg(windows)]
    impl Elevate for Asked {
        fn machine_dirs(&self) -> Vec<PathBuf> {
            vec![self.machine.clone()]
        }

        fn run(&self, exe: &Path, _: &[OsString]) -> io::Result<u32> {
            *self.exe.lock().unwrap() = Some(exe.to_owned());
            Err(io::Error::from_raw_os_error(DECLINED))
        }
    }

    // covers: S457
    #[cfg(windows)]
    #[test]
    fn the_exe_started_with_admin_rights_is_the_one_in_the_checked_folder() {
        use crate::updater::flow::tests::{fixture, update_of};
        use std::sync::atomic::AtomicBool;
        use std::sync::{Arc, Mutex};

        let mut f = fixture(
            "elevated-link",
            false,
            Arc::new(Refusing),
            DebugLog::default(),
        );
        // AudioSync started through a link the user's own programs can point
        // elsewhere while the prompt is up.
        let real = f.env.install_dir.canonicalize().unwrap();
        let link = f.env.temp_root.with_file_name("link");
        link_folder(&link, &f.env.install_dir);
        f.env.install_dir = link;
        let asked = Arc::new(Asked {
            machine: real.parent().unwrap().to_owned(),
            exe: Mutex::new(None),
        });
        f.env.elevate = asked.clone();
        let update = update_of(&f.env);
        let installed = flow::install(
            &f.env,
            &update,
            &|_| {},
            &AtomicBool::new(false),
            &Mutex::new(false),
        );
        assert_eq!(installed, Installed::Cancelled);
        let started = asked.exe.lock().unwrap().clone().unwrap();
        let text = real.join(archive::EXE_NAME).to_string_lossy().into_owned();
        assert_eq!(started, Path::new(text.trim_start_matches(r"\\?\")));
    }

    /// Refuses as [`Refusing`] does, the delete of a `.new` already there too.
    #[cfg(windows)]
    struct RefusingLeftovers;

    #[cfg(windows)]
    impl Files for RefusingLeftovers {
        fn create(
            &self,
            path: &Path,
            exclusive: bool,
        ) -> io::Result<Box<dyn super::super::files::Sink>> {
            Refusing.create(path, exclusive)
        }
        fn remove(&self, path: &Path) -> io::Result<()> {
            if path.extension() == Some(OsStr::new("new")) && path.exists() {
                return Err(io::Error::from(io::ErrorKind::PermissionDenied));
            }
            RealFiles.remove(path)
        }
        fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
            RealFiles.rename(from, to)
        }
        fn replace(&self, from: &Path, to: &Path) -> io::Result<()> {
            RealFiles.replace(from, to)
        }
    }

    // covers: S457
    #[cfg(windows)]
    #[test]
    fn a_leftover_new_under_a_program_folder_still_goes_to_the_elevated_copy() {
        use crate::updater::flow::tests::{fixture, update_of};
        use std::sync::atomic::AtomicBool;
        use std::sync::{Arc, Mutex};

        let mut f = fixture(
            "elevated-leftover",
            false,
            Arc::new(RefusingLeftovers),
            DebugLog::default(),
        );
        let leftover = format!("{}.new", archive::EXE_NAME);
        std::fs::write(f.env.install_dir.join(leftover), b"cut short").unwrap();
        f.env.elevate = Arc::new(InProcess {
            dirs: vec![f.env.install_dir.parent().unwrap().to_owned()],
            install_dir: f.env.install_dir.clone(),
            key: f.env.key,
            declined: false,
        });
        let update = update_of(&f.env);
        let installed = flow::install(
            &f.env,
            &update,
            &|_| {},
            &AtomicBool::new(false),
            &Mutex::new(false),
        );
        assert!(matches!(installed, Installed::Done(_)), "{installed:?}");
    }

    /// Real files, except that the first rename of a `.new` finds it held
    /// by another process, as during a virus scan.
    #[cfg(windows)]
    struct HeldOnce(std::sync::atomic::AtomicBool);

    #[cfg(windows)]
    impl Files for HeldOnce {
        fn create(
            &self,
            path: &Path,
            exclusive: bool,
        ) -> io::Result<Box<dyn super::super::files::Sink>> {
            RealFiles.create(path, exclusive)
        }
        fn remove(&self, path: &Path) -> io::Result<()> {
            RealFiles.remove(path)
        }
        fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
            let held = &self.0;
            if from.extension() == Some(OsStr::new("new"))
                && held.swap(false, std::sync::atomic::Ordering::Relaxed)
            {
                return Err(io::Error::from_raw_os_error(32));
            }
            RealFiles.rename(from, to)
        }
        fn replace(&self, from: &Path, to: &Path) -> io::Result<()> {
            RealFiles.replace(from, to)
        }
    }

    // covers: S457, S315
    #[cfg(windows)]
    #[test]
    fn the_elevated_copy_tries_a_held_file_again() {
        use crate::updater::archive::tests::{fake_exe_reporting, zip_of};
        use std::os::windows::fs::OpenOptionsExt;

        let dir = crate::updater::tests::test_dir("elevated-held");
        let install_dir = dir.join("install");
        std::fs::create_dir_all(&install_dir).unwrap();
        std::fs::write(install_dir.join(archive::EXE_NAME), b"old exe").unwrap();
        let new_exe = fake_exe_reporting([0, 9, 0, 0], b"new exe");
        let bytes = zip_of(&[(archive::EXE_NAME, new_exe.as_slice())]);
        let zip = dir.join("update.zip");
        std::fs::write(&zip, &bytes).unwrap();
        let key = signature::test_key::new();
        let signed = signature::test_key::sign(&key, &bytes);
        let args = [
            OsStr::new(MARKER),
            zip.as_os_str(),
            OsStr::new("0.9.0"),
            OsStr::new(&signed),
        ]
        .map(OsStr::to_os_string);
        // The download, scanned as the elevated copy starts.
        let scan = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&zip)
            .unwrap();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(400));
            drop(scan);
        });

        let code = run_args(
            &args,
            &install_dir,
            &key.verifying_key(),
            &Version::parse("0.8.0").unwrap(),
            Arch::X64,
            &HeldOnce(true.into()),
            &DebugLog::default(),
        )
        .unwrap();

        let installed = outcome_of(code, archive::EXE_NAME);
        assert!(matches!(installed, Installed::Done(_)), "{installed:?}");
        let exe = std::fs::read(install_dir.join(archive::EXE_NAME)).unwrap();
        assert_eq!(exe, new_exe);
    }

    #[cfg(windows)]
    const NEW_UNINSTALLER: &str = r#"
using System.Diagnostics;
using System.IO;
using System.Threading;
class NewUninstaller {
    // As Setup does: a second program, from the folder for temporary files.
    static int Second(string arg) {
        string own = Process.GetCurrentProcess().MainModule.FileName;
        string second = Path.Combine(Path.GetTempPath(), "second.exe");
        File.Copy(own, second);
        var start = new ProcessStartInfo(second, "\"" + arg + "\"");
        start.UseShellExecute = false;
        using (var running = Process.Start(start)) {
            running.WaitForExit();
            return running.ExitCode;
        }
    }
    static int Main(string[] args) {
        foreach (string arg in args) {
            if (!arg.StartsWith("/DIR=")) continue;
            string dir = arg.Substring(5);
            File.WriteAllText(Path.Combine(dir, "unins000.dat"), "new list");
            if (File.Exists(Path.Combine(dir, "hang"))) {
                if (args.Length > 1) return Second(arg);
                Thread.Sleep(25000);
            }
            if (File.Exists(Path.Combine(dir, "refuse"))) return 1;
            File.WriteAllText(Path.Combine(dir, "unins000.exe"), "new uninstaller");
            return 0;
        }
        return 2;
    }
}"#;

    /// An update from a package with a new uninstaller, run by the elevated
    /// copy in an install folder that holds `files` besides the old exe. What
    /// the folder's exe and its uninstaller's two files hold afterwards.
    #[cfg(windows)]
    fn after_an_update(name: &str, files: &[(&str, &str)]) -> [Option<String>; 3] {
        use crate::updater::archive::tests::{fake_exe_reporting, zip_of};

        let dir = crate::updater::tests::test_dir(name);
        let install_dir = dir.join("install for all");
        std::fs::create_dir_all(&install_dir).unwrap();
        for (file, text) in [(archive::EXE_NAME, "old exe")].iter().chain(files) {
            std::fs::write(install_dir.join(file), text).unwrap();
        }
        let new = crate::updater::tests::compile(&dir, "new.exe", NEW_UNINSTALLER);
        let exe = fake_exe_reporting([0, 9, 0, 0], b"new exe");
        let bytes = zip_of(&[
            (archive::EXE_NAME, exe.as_slice()),
            ("uninstaller.bin", std::fs::read(new).unwrap().as_slice()),
        ]);
        let zip = dir.join("update.zip");
        std::fs::write(&zip, &bytes).unwrap();
        let key = signature::test_key::new();
        let signed = signature::test_key::sign(&key, &bytes);
        let args = [
            OsStr::new(MARKER),
            zip.as_os_str(),
            OsStr::new("0.9.0"),
            OsStr::new(&signed),
        ]
        .map(OsStr::to_os_string);
        let code = run_args(
            &args,
            &install_dir,
            &key.verifying_key(),
            &Version::parse("0.8.0").unwrap(),
            Arch::X64,
            &RealFiles,
            &DebugLog::default(),
        )
        .unwrap();
        let installed = outcome_of(code, archive::EXE_NAME);
        assert!(matches!(installed, Installed::Done(_)), "{installed:?}");
        let known = [archive::EXE_NAME, "audiosync.exe.bak", "refuse", "hang"];
        for entry in std::fs::read_dir(&install_dir).unwrap() {
            let name = entry.unwrap().file_name().into_string().unwrap();
            assert!(
                known.contains(&name.as_str()) || name.starts_with("unins000."),
                "{name} stays in the install folder"
            );
        }
        let read = |file: &str| {
            let bytes = std::fs::read(install_dir.join(file)).ok()?;
            Some(String::from_utf8_lossy(&bytes).into_owned())
        };
        let new_exe = std::fs::read(install_dir.join(archive::EXE_NAME)).unwrap() == exe;
        [
            Some(if new_exe { "new exe" } else { "another" }.to_owned()),
            read("unins000.exe"),
            read("unins000.dat"),
        ]
    }

    #[cfg(windows)]
    const UNINSTALLER: [(&str, &str); 2] = [
        ("unins000.exe", "old uninstaller"),
        ("unins000.dat", "old list"),
    ];

    // covers: S522
    #[cfg(windows)]
    #[test]
    fn an_update_for_all_users_brings_its_uninstaller() {
        assert_eq!(
            after_an_update("uninstaller-new", &UNINSTALLER).map(Option::unwrap),
            ["new exe", "new uninstaller", "new list"]
        );
    }

    // covers: S522
    #[cfg(windows)]
    #[test]
    fn a_new_uninstaller_that_fails_leaves_the_old_one_as_it_was() {
        let [refuse, exe, list] = [("refuse", ""), UNINSTALLER[0], UNINSTALLER[1]];
        assert_eq!(
            after_an_update("uninstaller-fails", &[refuse, exe, list]).map(Option::unwrap),
            ["new exe", "old uninstaller", "old list"]
        );
    }

    // covers: S522
    #[cfg(windows)]
    #[test]
    fn a_new_uninstaller_that_never_ends_leaves_the_old_one_as_it_was() {
        let [hang, exe, list] = [("hang", ""), UNINSTALLER[0], UNINSTALLER[1]];
        assert_eq!(
            after_an_update("uninstaller-hangs", &[hang, exe, list]).map(Option::unwrap),
            ["new exe", "old uninstaller", "old list"]
        );
    }

    // covers: S522
    #[cfg(windows)]
    #[test]
    fn an_uninstaller_that_cant_be_kept_aside_leaves_nothing_behind() {
        // Its program is missing, so the copy fails as on a full disk.
        assert_eq!(
            after_an_update("uninstaller-half", &UNINSTALLER[1..]),
            [Some("new exe"), None, Some("old list")].map(|text| text.map(str::to_owned))
        );
    }

    // covers: S522
    #[cfg(windows)]
    #[test]
    fn a_copy_put_there_without_the_installer_gets_no_uninstaller() {
        assert_eq!(
            after_an_update("uninstaller-none", &[]),
            [Some("new exe".to_owned()), None, None]
        );
    }

    // covers: S457, S315
    #[cfg(windows)]
    #[test]
    fn a_download_gone_before_the_elevated_copy_reads_it_counts_as_blocked() {
        let dir = crate::updater::tests::test_dir("elevated-gone");
        let args = [
            OsStr::new(MARKER),
            dir.join("update.zip").as_os_str(),
            OsStr::new("0.9.0"),
            OsStr::new("c2ln"),
        ]
        .map(OsStr::to_os_string);
        let code = run_args(
            &args,
            &dir,
            &signature::test_key::new().verifying_key(),
            &Version::parse("0.8.0").unwrap(),
            Arch::X64,
            &RealFiles,
            &DebugLog::default(),
        );
        assert_eq!(
            code.map(|code| outcome_of(code, archive::EXE_NAME)),
            Some(Installed::Blocked)
        );
    }

    /// Fails the test if the consent prompt would show.
    #[cfg(windows)]
    struct NoPrompt;

    #[cfg(windows)]
    impl Elevate for NoPrompt {
        fn machine_dirs(&self) -> Vec<PathBuf> {
            Vec::new()
        }

        fn run(&self, _: &Path, _: &[OsString]) -> io::Result<u32> {
            panic!("the elevated copy started");
        }
    }

    // covers: S457
    #[cfg(windows)]
    #[test]
    fn a_signature_that_is_not_base64_never_reaches_the_prompt() {
        use crate::updater::flow::tests::{fixture, update_of};
        use std::sync::Arc;

        let mut f = fixture(
            "elevated-quote",
            false,
            Arc::new(RealFiles),
            DebugLog::default(),
        );
        f.env.elevate = Arc::new(NoPrompt);
        let mut update = update_of(&f.env);
        let zip = f.env.temp_root.join("update.zip");
        for planted in [r#"abc" "C:\x"#, "", "abc def"] {
            update.enclosure.signature = Some(planted.to_owned());
            assert_eq!(
                install(&f.env, &update, &zip, &f.env.install_dir),
                Installed::BadSignature,
                "{planted:?}"
            );
        }
    }

    // covers: S457
    #[test]
    fn the_elevated_copy_takes_no_install_folder_from_its_arguments() {
        let key = signature::test_key::new().verifying_key();
        let args = [MARKER, "update.zip", "0.9.0", "c2ln", r"C:\Windows"].map(OsString::from);
        let running = Version::parse("0.8.0").unwrap();
        let log = DebugLog::default();
        assert_eq!(
            run_args(
                &args,
                Path::new("install"),
                &key,
                &running,
                Arch::X64,
                &RealFiles,
                &log
            ),
            None
        );
    }
}
