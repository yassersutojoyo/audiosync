//! The restore guard of S474: a second copy of the app that waits on the
//! streaming copy and, when that copy ends without restoring, puts back the
//! outputs S469 and S471 moved.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::OnceLock;
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_TIMEOUT};
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RegDeleteKeyValueW, RegSetKeyValueW,
};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
use windows::core::{PCWSTR, w};

use crate::account_rights::Rights;
use crate::audio::app_output::{AppRecord, AppRecordStore};
use crate::audio::default_output::{Record, RecordStore};
use crate::audio::wasapi::{RunningCopy, running_copies};
use crate::debug_log::DebugLog;
use crate::launch_at_login;
use crate::settings::{AppRecordFile, DefaultRecordFile, SettingsFile};
use crate::single_instance;

/// Followed by the streaming copy's process ID.
const GUARD_ARG: &str = "--restore-guard";
/// What the uninstaller passes, and a sign-in entry written before
/// [`SIGN_IN_ARG`]; [`started_by`] tells them apart.
const RESTORE_ARG: &str = "--restore-outputs";
/// What the sign-in entry passes.
const SIGN_IN_ARG: &str = "--restore-at-sign-in";
/// What the uninstaller passes behind [`RESTORE_ARG`] to end the other copies
/// (S517). An older version, which would open its window for an argument it
/// doesn't know, puts the outputs back and ends.
const STOP_ARG: &str = "--stop-copies";
/// What it passes behind [`STOP_ARG`] when nothing needs the program file any
/// more. The uninstaller of 0.9.5 doesn't: it starts the file once again.
const REMOVE_ARG: &str = "--remove";
/// How long the copies asked to quit have.
const QUIT_WAIT: Duration = Duration::from_secs(10);
/// How long a guard has to restore once its AudioSync was ended.
const RESTORE_WAIT: Duration = Duration::from_secs(5);
/// How often the guard looks for the record while its parent runs.
const LOOK_EVERY_MS: u32 = 1000;
/// How often a waiting guard looks for the closed app when Windows tells of
/// no new audio session.
const APP_LOOK: Duration = Duration::from_secs(3);

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Guard(u32),
    Restore,
    SignIn,
}

/// What the command line asks of this copy, `None` for a normal launch.
pub fn command(args: impl IntoIterator<Item = OsString>) -> Option<Command> {
    let mut args = args.into_iter().skip(1);
    let first = args.next()?;
    if first == RESTORE_ARG {
        Some(Command::Restore)
    } else if first == SIGN_IN_ARG {
        Some(Command::SignIn)
    } else if first == GUARD_ARG {
        args.next()?.to_str()?.parse().ok().map(Command::Guard)
    } else {
        None
    }
}

/// What `command` means when the executable `parent` started it: Windows
/// starts an earlier version's sign-in entry from Explorer, with the same
/// argument as the uninstaller, which waits for the restore to end.
fn started_by(command: Command, parent: Option<&str>) -> Command {
    let explorer = parent.is_some_and(|parent| parent.eq_ignore_ascii_case("explorer.exe"));
    if explorer && command == Command::Restore {
        Command::SignIn
    } else {
        command
    }
}

/// Whether `command` writes the debug log the environment asks for: not for
/// the uninstaller, elevated for an all-users install, since the user's own
/// %TEMP% may redirect an elevated write.
fn logs(command: &Command) -> bool {
    *command != Command::Restore
}

/// Runs `command` with the settings file's records.
pub fn run(command: Command) {
    let command = started_by(
        command,
        crate::audio::wasapi::parent_executable().as_deref(),
    );
    if !logs(&command) {
        // SAFETY: this process has no other thread yet. Without the variable
        // no later part of the run opens the log by itself either.
        unsafe { std::env::remove_var(crate::debug_log::ENV_VAR) };
    }
    let log = DebugLog::appending_from_env();
    let mut records = SettingsRecords {
        path: SettingsFile::default_path(),
        log: log.clone(),
        audio: None,
    };
    match command {
        Command::Guard(parent) => guard(parent, &mut records, &mut ThisSession::new()),
        Command::Restore => restore(&mut records, &mut RunEntry, &mut || {
            let mut store = launch_at_login::system_store();
            launch_at_login::remove_own(&mut *store, launch_at_login::own_exe().as_deref());
        }),
        Command::SignIn => sign_in(&mut records, &mut RunEntry, &mut ThisSession::new()),
    }
    log.flush(crate::LOG_FLUSH_AT_EXIT);
}

/// Whether the uninstaller started this copy to end the others (S517).
pub fn asks_to_stop(args: impl IntoIterator<Item = OsString>) -> bool {
    args.into_iter().skip(1).take(2).eq([RESTORE_ARG, STOP_ARG])
}

/// Ends the other copies that run from this one's folder, does the
/// uninstaller's restore too when its file goes, and takes the entries of the
/// accounts signed in (S388). It writes no log (S517).
pub fn stop_others(args: impl IntoIterator<Item = OsString>) {
    let remove = args.into_iter().nth(3).is_some_and(|arg| arg == REMOVE_ARG);
    crate::audio::wasapi::reach_other_accounts();
    stop_copies(std::process::id(), remove, crate::platform::ask_to_quit);
    if remove {
        run(Command::Restore);
    }
    launch_at_login::remove_from_accounts();
}

/// Ends the other copies that run from process `own`'s folder. One that `ask`
/// doesn't make quit is ended by force, the oldest first: AudioSync ends before
/// its guard, which then restores in the account that streamed. With `remove`
/// the program file is moved aside first, so nothing starts one more (S517).
fn stop_copies(own: u32, remove: bool, ask: impl Fn(&[u32])) {
    let path = crate::audio::wasapi::app_path(own).map(PathBuf::from);
    let Some(folder) = path.as_deref().and_then(Path::parent) else {
        return;
    };
    let wait = |copies: &[RunningCopy], time| {
        let deadline = Instant::now() + time;
        copies.iter().for_each(|copy| copy.wait(deadline));
    };
    let copies = running_copies(folder);
    ask(&copies.iter().map(|copy| copy.pid).collect::<Vec<_>>());
    wait(&copies, QUIT_WAIT);
    if remove {
        // The uninstaller deletes this name too (S301).
        let exe = folder.join("audiosync.exe");
        let _ = std::fs::rename(&exe, exe.with_extension("exe.new"));
    }
    for _ in 0..5 {
        let copies = running_copies(folder);
        let Some(oldest) = copies.first() else {
            return;
        };
        oldest.end();
        wait(&copies, RESTORE_WAIT);
    }
}

/// For [`crate::audio::controller::Controller::set_restore_guard`]: starts
/// a guard on this process unless the last one still runs.
pub fn keeper() -> Box<dyn FnMut() + Send> {
    let mut running: Option<Child> = None;
    Box::new(move || {
        if running
            .as_mut()
            .is_some_and(|child| matches!(child.try_wait(), Ok(None)))
        {
            return;
        }
        running = std::env::current_exe()
            .and_then(|exe| {
                std::process::Command::new(exe)
                    .arg(GUARD_ARG)
                    .arg(std::process::id().to_string())
                    .spawn()
            })
            .ok();
    })
}

/// What the guard reads and does: whether a restore record is on disk, and
/// the restore the next launch would run.
pub trait Records {
    fn on_disk(&mut self) -> bool;
    /// With `waits`, also for a VB-CABLE setup that may still run (VC42).
    fn restore(&mut self, waits: bool);
    /// Puts back a moved app that was closed, once it runs again; true
    /// while one is still worth waiting for.
    fn retry_apps(&mut self) -> bool;
}

/// What a guard that waits for a closed app asks of the Windows session.
pub trait Session {
    /// False when another guard already waits.
    fn claim(&mut self) -> bool;
    /// Whether AudioSync runs, which then restores by itself.
    fn taken_over(&mut self) -> bool;
    fn pause(&mut self);
}

/// Waits on process `parent` and restores when it ends while a record is
/// on disk, then waits for a moved app that was closed; returns early once
/// no record is.
pub fn guard(parent: u32, records: &mut dyn Records, session: &mut dyn Session) {
    let parent = Parent::open(parent);
    loop {
        let ended = parent.as_ref().is_none_or(Parent::ended_within_a_look);
        if !records.on_disk() {
            return;
        }
        if ended {
            records.restore(true);
            wait_for_apps(records, session);
            return;
        }
    }
}

/// Windows keeps an app's output across restarts and takes a change only
/// while the app runs, so an app closed before AudioSync would open silent
/// (S474).
fn wait_for_apps(records: &mut dyn Records, session: &mut dyn Session) {
    if !session.claim() {
        return;
    }
    while !session.taken_over() && records.retry_apps() {
        session.pause();
    }
}

/// The sign-in entry's run (S484): restores, waits as the guard does, and
/// removes the entry once no record is left.
pub fn sign_in(records: &mut dyn Records, entry: &mut dyn SignInEntry, session: &mut dyn Session) {
    records.restore(true);
    wait_for_apps(records, session);
    if !records.on_disk() {
        entry.remove();
    }
}

/// The per-user sign-in entry of S484, which runs the restore argument.
pub trait SignInEntry: Send {
    fn write(&mut self);
    fn remove(&mut self);
}

/// The uninstaller's restore: the sign-in entry goes even with a record left,
/// since the file it runs is about to, and so does Launch at Sign-In.
pub fn restore(
    records: &mut dyn Records,
    entry: &mut dyn SignInEntry,
    remove_launch_at_login: &mut dyn FnMut(),
) {
    records.restore(false);
    entry.remove();
    remove_launch_at_login();
}

/// A restore record store that keeps the sign-in entry while any record is
/// on disk (S484): written before a record, removed once none is left.
pub struct WithSignIn<S> {
    store: S,
    entry: Box<dyn SignInEntry>,
    on_disk: Box<dyn FnMut() -> bool + Send>,
    rights: Rights,
}

impl<S> WithSignIn<S> {
    pub fn new(
        store: S,
        entry: Box<dyn SignInEntry>,
        on_disk: Box<dyn FnMut() -> bool + Send>,
    ) -> Self {
        WithSignIn {
            store,
            entry,
            on_disk,
            rights: Rights::OWN,
        }
    }

    /// `store` with the Run entry, for the records in the settings file at
    /// `path`, read and written with `rights`.
    pub fn in_settings(store: S, path: Option<&Path>, rights: Rights) -> Self {
        let path = path.map(Path::to_path_buf);
        let on_disk = Box::new(move || rights.read(|| records_on_disk(&path)));
        WithSignIn {
            rights,
            ..Self::new(store, Box::new(RunEntry), on_disk)
        }
    }

    // An entry an earlier version wrote runs a restore that doesn't wait.
    fn loaded<R>(&mut self, record: Result<Option<R>, String>) -> Result<Option<R>, String> {
        if matches!(record, Ok(Some(_))) {
            self.entry.write();
        }
        record
    }

    fn saved(
        &mut self,
        writes: bool,
        save: impl FnOnce(&mut S) -> Result<(), String>,
    ) -> Result<(), String> {
        if writes {
            self.entry.write();
        }
        let saved = self.rights.write(|| save(&mut self.store));
        if !(self.on_disk)() {
            self.entry.remove();
        }
        saved
    }
}

impl<S: RecordStore> RecordStore for WithSignIn<S> {
    fn load(&mut self) -> Result<Option<Record>, String> {
        let record = self.rights.read(|| self.store.load());
        self.loaded(record)
    }

    fn save(&mut self, record: Option<&Record>) -> Result<(), String> {
        self.saved(record.is_some(), |store| store.save(record))
    }
}

impl<S: AppRecordStore> AppRecordStore for WithSignIn<S> {
    fn load(&mut self) -> Result<Option<AppRecord>, String> {
        let record = self.rights.read(|| self.store.load());
        self.loaded(record)
    }

    fn save(&mut self, record: Option<&AppRecord>) -> Result<(), String> {
        self.saved(record.is_some(), |store| store.save(record))
    }
}

/// S484's entry: a value under the current user's Run key, which Windows
/// runs at each sign-in until it is removed.
struct RunEntry;

const RUN_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
pub const RUN_VALUE: PCWSTR = w!("AudioSync Restore Outputs");

// A failed write or removal leaves the restore to the guard and the next
// launch, as before S484, so the switch goes ahead either way.
impl SignInEntry for RunEntry {
    fn write(&mut self) {
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        let command = format!("\"{}\" {SIGN_IN_ARG}", exe.display());
        let data: Vec<u16> = command.encode_utf16().chain(Some(0)).collect();
        let Ok(bytes) = u32::try_from(data.len() * 2) else {
            return;
        };
        // SAFETY: `data` is a NUL-terminated UTF-16 string of `bytes` bytes
        // that outlives the call; the names are NUL-terminated literals.
        let _ = unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                RUN_KEY,
                RUN_VALUE,
                REG_SZ.0,
                Some(data.as_ptr().cast()),
                bytes,
            )
        };
    }

    fn remove(&mut self) {
        // SAFETY: the key and value names are NUL-terminated literals.
        let _ = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE) };
    }
}

// A record that can't be read counts as there, so the restore still runs.
fn records_on_disk(path: &Option<PathBuf>) -> bool {
    !matches!(DefaultRecordFile(path.clone()).load(), Ok(None))
        || !matches!(AppRecordFile(path.clone()).load(), Ok(None))
}

/// A process handle that can only be waited on.
struct Parent(HANDLE);

impl Parent {
    // A process that already ended and was reaped can't be opened.
    fn open(pid: u32) -> Option<Parent> {
        unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) }
            .ok()
            .map(Parent)
    }

    fn ended_within_a_look(&self) -> bool {
        let waited = unsafe { WaitForSingleObject(self.0, LOOK_EVERY_MS) };
        waited != WAIT_TIMEOUT
    }
}

impl Drop for Parent {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

struct SettingsRecords {
    path: Option<PathBuf>,
    log: DebugLog,
    /// Kept after a restore, for [`Records::retry_apps`].
    audio: Option<crate::audio::wasapi::WasapiBackend>,
}

impl Records for SettingsRecords {
    fn on_disk(&mut self) -> bool {
        records_on_disk(&self.path) || crate::audio::wasapi::kept_on_disk()
    }

    fn restore(&mut self, waits: bool) {
        match crate::audio::wasapi::open() {
            Ok(mut audio) => {
                audio.set_debug_log(self.log.clone());
                // Only the uninstaller's restore doesn't wait, and only it may
                // run as administrator.
                let rights = if waits { Rights::OWN } else { Rights::ORDINARY };
                crate::os::restore_records(&mut audio, &self.log, self.path.as_deref(), rights);
                crate::audio::wasapi::restore_kept(waits, rights, &self.log);
                self.audio = Some(audio);
            }
            Err(error) => self
                .log
                .log(|| format!("restore guard: the audio backend didn't open: {error}")),
        }
    }

    fn retry_apps(&mut self) -> bool {
        self.audio
            .as_mut()
            .is_some_and(|audio| audio.retry_recorded_apps())
    }
}

/// Waits for a notice, or `every` when none comes.
fn wait_for_notice(notices: &Receiver<()>, every: Duration) {
    if notices.recv_timeout(every) == Err(RecvTimeoutError::Disconnected) {
        std::thread::sleep(every);
    }
}

/// Told on Windows' thread of a new audio session, which it only passes on.
static NOTICE: OnceLock<SyncSender<()>> = OnceLock::new();

fn notice() {
    if let Some(notice) = NOTICE.get() {
        let _ = notice.try_send(());
    }
}

struct ThisSession {
    notices: Receiver<()>,
}

impl ThisSession {
    fn new() -> ThisSession {
        let (sender, notices) = sync_channel(1);
        let _ = NOTICE.set(sender);
        crate::audio::wasapi::on_new_session(notice);
        ThisSession { notices }
    }
}

impl Session for ThisSession {
    fn claim(&mut self) -> bool {
        single_instance::claim_wait(single_instance::GUARD_NAME)
    }

    fn taken_over(&mut self) -> bool {
        single_instance::held()
    }

    fn pause(&mut self) {
        wait_for_notice(&self.notices, APP_LOOK);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    use super::*;

    #[derive(Default)]
    struct Fake {
        present: bool,
        restored: u32,
        /// How many looks find the moved app still closed.
        closed_for: u32,
        log: Log,
    }

    impl Records for Fake {
        fn on_disk(&mut self) -> bool {
            self.present
        }

        fn restore(&mut self, waits: bool) {
            self.restored += 1;
            let restored = if waits {
                "restored, waiting"
            } else {
                "restored"
            };
            self.log.lock().unwrap().push(restored);
        }

        fn retry_apps(&mut self) -> bool {
            if self.closed_for == 0 {
                self.present = false;
                return false;
            }
            self.closed_for -= 1;
            true
        }
    }

    /// A session where another guard waits already when `claimed`, and
    /// AudioSync starts after `starts_after` pauses.
    #[derive(Default)]
    struct Desk {
        claimed: bool,
        starts_after: Option<u32>,
        pauses: u32,
    }

    impl Session for Desk {
        fn claim(&mut self) -> bool {
            !self.claimed
        }

        fn taken_over(&mut self) -> bool {
            self.starts_after.is_some_and(|after| self.pauses >= after)
        }

        fn pause(&mut self) {
            self.pauses += 1;
        }
    }

    /// The moved app was closed before AudioSync and opens after three looks.
    fn closed_app() -> Fake {
        Fake {
            present: true,
            closed_for: 3,
            ..Fake::default()
        }
    }

    type Log = Arc<Mutex<Vec<&'static str>>>;

    struct Entry(Log);

    impl SignInEntry for Entry {
        fn write(&mut self) {
            self.0.lock().unwrap().push("entry written");
        }

        fn remove(&mut self) {
            self.0.lock().unwrap().push("entry removed");
        }
    }

    struct Store {
        log: Log,
        record: Arc<Mutex<Option<Record>>>,
    }

    impl RecordStore for Store {
        fn load(&mut self) -> Result<Option<Record>, String> {
            Ok(self.record.lock().unwrap().clone())
        }

        fn save(&mut self, record: Option<&Record>) -> Result<(), String> {
            let what = if record.is_some() {
                "record written"
            } else {
                "record deleted"
            };
            self.log.lock().unwrap().push(what);
            *self.record.lock().unwrap() = record.cloned();
            Ok(())
        }
    }

    /// A store whose entry also counts the other kind's record as on disk
    /// when `other` is.
    fn signed_in(other: bool) -> (Log, WithSignIn<Store>) {
        let log = Log::default();
        let record = Arc::new(Mutex::new(None));
        let mine = Arc::clone(&record);
        let store = WithSignIn::new(
            Store {
                log: Arc::clone(&log),
                record,
            },
            Box::new(Entry(Arc::clone(&log))),
            Box::new(move || other || mine.lock().unwrap().is_some()),
        );
        (log, store)
    }

    fn a_record() -> Record {
        Record {
            console: "speakers".to_owned(),
            multimedia: "speakers".to_owned(),
            silent: "cable".to_owned(),
            stand_in: None,
            configured: None,
        }
    }

    /// A data folder with a restore record and VC42's file, which only the
    /// accounts in `grants` may use.
    fn data_folder(name: &str, grants: &[&str]) -> PathBuf {
        let dir = crate::debug_log::test_dir(name);
        DefaultRecordFile(Some(dir.join("settings.json")))
            .save(Some(&a_record()))
            .expect("the record is saved");
        std::fs::write(dir.join("kept.json"), "{}").expect("the file is written");
        let granted = std::process::Command::new("icacls")
            .arg(&dir)
            .args(["/inheritance:r", "/grant:r"])
            .args(grants)
            .output()
            .expect("icacls starts");
        assert!(granted.status.success(), "{granted:?}");
        dir
    }

    /// The name and the content of each file in `dir`.
    fn files(dir: &Path) -> Vec<(OsString, Vec<u8>)> {
        let mut files: Vec<_> = std::fs::read_dir(dir)
            .expect("the folder can be listed")
            .map(|entry| entry.expect("an entry"))
            .map(|entry| {
                (
                    entry.file_name(),
                    std::fs::read(entry.path()).expect("read"),
                )
            })
            .collect();
        files.sort();
        files
    }

    /// Gives `dir` its parent's grants, or this account couldn't delete it.
    fn reset(dir: &Path) {
        let reset = std::process::Command::new("icacls")
            .args([dir.as_os_str(), "/reset".as_ref()])
            .output();
        assert!(reset.is_ok_and(|reset| reset.status.success()));
    }

    /// Reads and drops both records in `dir` with `rights`, as the
    /// uninstaller's restore does, and says whether each was dropped.
    fn dropped(dir: &Path, rights: Rights) -> [bool; 2] {
        use crate::audio::silent_output::Platform;

        let mut store = WithSignIn {
            rights,
            ..WithSignIn::new(
                DefaultRecordFile(Some(dir.join("settings.json"))),
                Box::new(Entry(Log::default())),
                Box::new(|| true),
            )
        };
        assert_eq!(store.load(), Ok(Some(a_record())), "read with any rights");
        let kept = crate::audio::wasapi::VbCablePlatform {
            user_agent: String::new(),
            data_folder: None,
            kept: Some(dir.join("kept.json")),
            rights,
        };
        [store.save(None).is_ok(), kept.keep_before(None).is_ok()]
    }

    fn the_account() -> String {
        format!(
            "{}:(OI)(CI)F",
            std::env::var("USERNAME").expect("an account")
        )
    }

    // covers: S474
    #[test]
    fn the_uninstallers_restore_writes_nothing_where_the_account_may_not() {
        let everyone_reads = ["*S-1-5-32-544:(OI)(CI)F", "*S-1-1-0:(OI)(CI)RX"];
        let dir = data_folder("administrators-folder", &everyone_reads);
        let before = files(&dir);
        let dropped = dropped(&dir, Rights::ORDINARY);
        let after = files(&dir);
        reset(&dir);
        assert_eq!(dropped, [false, false]);
        assert_eq!(after, before);
    }

    // covers: S474
    #[test]
    fn the_uninstallers_restore_writes_nothing_without_the_accounts_rights() {
        let dir = data_folder("rights-refused", &[&the_account()]);
        let before = files(&dir);
        assert_eq!(dropped(&dir, Rights::REFUSED), [false, false]);
        assert_eq!(files(&dir), before);
    }

    // covers: S474
    #[test]
    fn the_uninstallers_restore_drops_its_records_in_the_accounts_folder() {
        let dir = data_folder("accounts-folder", &[&the_account()]);
        assert_eq!(dropped(&dir, Rights::ORDINARY), [true, true]);
        let settings = dir.join("settings.json");
        assert_eq!(DefaultRecordFile(Some(settings)).load(), Ok(None));
        assert_eq!(files(&dir).len(), 1, "only the settings file is left");
    }

    /// Writes and deletes VC42's file in `dir` as the installer's step does, and
    /// says whether the record was there in between and gone afterwards.
    fn kept_by_the_step(dir: &Path) -> [bool; 2] {
        use crate::audio::silent_output::{Kept, Platform};
        use crate::audio::wasapi::VbCablePlatform;

        let step = VbCablePlatform {
            kept: Some(dir.join("kept.json")),
            ..VbCablePlatform::for_installer(None)
        };
        let kept = Kept::new(vec![None]);
        let written = step.keep_before(Some(&kept));
        let there = written.is_ok() && step.kept_before() == Ok(Some(kept));
        let deleted = step.keep_before(None);
        [there, deleted.is_ok() && step.kept_before() == Ok(None)]
    }

    // covers: VC25, VC42
    #[test]
    fn the_installers_step_keeps_no_record_where_the_account_may_not() {
        let everyone_reads = ["*S-1-5-32-544:(OI)(CI)F", "*S-1-1-0:(OI)(CI)RX"];
        let dir = data_folder("step-administrators-folder", &everyone_reads);
        let before = files(&dir);
        let kept = kept_by_the_step(&dir);
        let after = files(&dir);
        reset(&dir);
        assert_eq!(kept, [false, false]);
        assert_eq!(after, before);
    }

    // covers: VC25, VC42
    #[test]
    fn the_installers_step_keeps_its_record_in_the_accounts_folder() {
        let dir = data_folder("step-accounts-folder", &[&the_account()]);
        assert_eq!(kept_by_the_step(&dir), [true, true]);
        assert_eq!(files(&dir).len(), 1, "only the settings file is left");
    }

    // A short-lived process stands in for AudioSync; its handle stays open
    // in `Child` until the test ends, so the ID can't be reused meanwhile.
    fn ended_parent() -> std::process::Child {
        std::process::Command::new("cmd")
            .args(["/c", "exit"])
            .spawn()
            .expect("cmd starts")
    }

    // covers: S474
    #[test]
    fn the_guard_restores_when_the_parent_ends_with_a_record_on_disk() {
        let mut parent = ended_parent();
        let mut records = Fake {
            present: true,
            ..Fake::default()
        };
        guard(parent.id(), &mut records, &mut Desk::default());
        assert_eq!(records.restored, 1);
        parent.wait().expect("cmd ended");
    }

    // covers: S474
    #[test]
    fn the_guard_does_nothing_when_no_record_is_on_disk() {
        let mut parent = ended_parent();
        let mut records = Fake::default();
        guard(parent.id(), &mut records, &mut Desk::default());
        assert_eq!(records.restored, 0);
        parent.wait().expect("cmd ended");
    }

    // covers: S474
    #[test]
    fn the_guard_waits_for_a_closed_app_and_ends_once_it_is_put_back() {
        let mut parent = ended_parent();
        let mut records = closed_app();
        let mut desk = Desk::default();
        guard(parent.id(), &mut records, &mut desk);
        assert_eq!((desk.pauses, records.present), (3, false));
        parent.wait().expect("cmd ended");
    }

    // covers: S474
    #[test]
    fn a_new_audio_session_makes_the_guard_look_at_once() {
        let (sender, notices) = sync_channel(1);
        sender.try_send(()).unwrap();
        let started = Instant::now();
        wait_for_notice(&notices, Duration::from_secs(3));
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    // covers: S474
    #[test]
    fn without_notices_the_guard_looks_at_its_interval() {
        let every = Duration::from_millis(50);
        let (sender, notices) = sync_channel(1);
        let started = Instant::now();
        wait_for_notice(&notices, every);
        assert!(started.elapsed() >= every, "nothing came");
        drop(sender);
        let started = Instant::now();
        wait_for_notice(&notices, every);
        assert!(started.elapsed() >= every, "nothing can come");
    }

    // covers: S474
    #[test]
    fn a_waiting_guard_ends_when_audiosync_starts() {
        let mut records = closed_app();
        let mut desk = Desk {
            starts_after: Some(1),
            ..Desk::default()
        };
        wait_for_apps(&mut records, &mut desk);
        assert_eq!((desk.pauses, records.closed_for), (1, 2));
    }

    // covers: S474
    #[test]
    fn a_second_guard_doesnt_wait_beside_the_first() {
        let mut records = closed_app();
        let mut desk = Desk {
            claimed: true,
            ..Desk::default()
        };
        wait_for_apps(&mut records, &mut desk);
        assert_eq!((desk.pauses, records.closed_for), (0, 3));

        let name = format!("Local\\audiosync-guard-test-{}", std::process::id());
        assert!(single_instance::claim_wait(&name));
        assert!(!single_instance::claim_wait(&name));
    }

    // covers: S484
    #[test]
    fn the_sign_in_entry_waits_for_a_closed_app_and_then_goes() {
        let log = Log::default();
        let mut records = closed_app();
        let mut desk = Desk::default();
        sign_in(&mut records, &mut Entry(Arc::clone(&log)), &mut desk);
        assert_eq!(desk.pauses, 3);
        assert_eq!(*log.lock().unwrap(), ["entry removed"]);
    }

    // covers: S484
    #[test]
    fn the_sign_in_entry_is_written_before_the_record_and_removed_after_it() {
        let (log, mut store) = signed_in(false);
        store.save(Some(&a_record())).unwrap();
        store.save(None).unwrap();
        assert_eq!(
            *log.lock().unwrap(),
            [
                "entry written",
                "record written",
                "record deleted",
                "entry removed"
            ]
        );
    }

    // covers: S484
    #[test]
    fn reading_a_record_writes_the_sign_in_entry_anew() {
        let (log, mut store) = signed_in(false);
        store.load().unwrap();
        assert!(log.lock().unwrap().is_empty(), "no record");
        store.save(Some(&a_record())).unwrap();
        log.lock().unwrap().clear();
        store.load().unwrap();
        assert_eq!(*log.lock().unwrap(), ["entry written"]);
    }

    // covers: S484
    #[test]
    fn the_sign_in_entry_stays_while_the_other_record_is_on_disk() {
        let (log, mut store) = signed_in(true);
        store.save(Some(&a_record())).unwrap();
        store.save(None).unwrap();
        assert_eq!(
            *log.lock().unwrap(),
            ["entry written", "record written", "record deleted"]
        );
    }

    // covers: S484
    #[test]
    fn the_uninstallers_restore_never_waits_and_always_removes_the_entry() {
        for present in [false, true] {
            let log = Log::default();
            let mut records = Fake {
                present,
                log: Arc::clone(&log),
                ..Fake::default()
            };
            restore(&mut records, &mut Entry(Arc::clone(&log)), &mut || {
                log.lock().unwrap().push("Launch at Sign-In removed");
            });
            assert_eq!(
                *log.lock().unwrap(),
                ["restored", "entry removed", "Launch at Sign-In removed"]
            );
        }
    }

    // covers: S484
    #[test]
    fn an_earlier_versions_entry_waits_and_the_uninstaller_doesnt() {
        let by = |parent| started_by(Command::Restore, parent);
        assert_eq!(by(Some("Explorer.EXE")), Command::SignIn);
        assert_eq!(by(Some("_iu14D2N.tmp")), Command::Restore);
        assert_eq!(by(None), Command::Restore);
        let guard = started_by(Command::Guard(7), Some("explorer.exe"));
        assert_eq!(guard, Command::Guard(7));
    }

    // covers: S484
    #[test]
    fn the_sign_in_entry_and_the_uninstaller_pass_their_own_argument() {
        let asked = |arg: &str| command(["audiosync".into(), arg.into()]);
        assert_eq!(asked(SIGN_IN_ARG), Some(Command::SignIn));
        assert_eq!(asked(RESTORE_ARG), Some(Command::Restore));
    }

    // covers: S517
    #[test]
    fn the_uninstaller_starts_only_the_app_to_end_its_copies() {
        let script = include_str!("../installer/audiosync.iss");
        let step = &script[script.find("procedure CurUninstallStepChanged").unwrap()..];
        let step = step.split_once("[Messages]").unwrap().0;
        let programs: Vec<&str> = step.split("Exec(ExpandConstant('").skip(1).collect();
        assert_eq!(programs.len(), step.matches("Exec(").count());
        assert!(!programs.is_empty());
        for program in programs {
            assert!(program.starts_with(r"{app}\audiosync.exe'"), "{program}");
        }
    }

    // covers: S517
    #[test]
    fn the_uninstallers_stop_is_told_from_its_restore() {
        let script = include_str!("../installer/audiosync.iss");
        let step = &script[script.find("procedure CurUninstallStepChanged").unwrap()..];
        let args = step.split_once("audiosync.exe'), '").unwrap().1;
        let args = args.split_once('\'').unwrap().0.split(' ');
        let args = std::iter::once("audiosync").chain(args).map(OsString::from);
        assert!(asks_to_stop(args.clone()));
        assert!(!asks_to_stop(args.take(2)));
        assert!(!asks_to_stop(
            ["audiosync", SIGN_IN_ARG].map(OsString::from)
        ));
    }

    // covers: S517
    #[test]
    fn each_version_in_the_folder_gets_the_arguments_it_knows() {
        let script = include_str!("../installer/audiosync.iss");
        let step = &script[script.find("procedure CurUninstallStepChanged").unwrap()..];
        let step = step.split_once("[Messages]").unwrap().0;
        let mut passed = Vec::new();
        for branch in step.split("PackVersionComponents(").skip(1) {
            let since = branch.split_once(')').unwrap().0;
            let args = branch.split_once("'), '").unwrap().1;
            passed.push((since, args.split_once('\'').unwrap().0));
        }
        // 0.9.5 takes the first two and refuses a third.
        assert_eq!(
            passed,
            [
                ("0, 9, 6, 0", "--restore-outputs --stop-copies --remove"),
                ("0, 9, 3, 0", "--restore-outputs --stop-copies"),
            ]
        );
    }

    // covers: S474
    #[test]
    fn the_uninstallers_restore_writes_no_debug_log() {
        let written =
            [Command::Restore, Command::Guard(7), Command::SignIn].map(|command| logs(&command));
        assert_eq!(written, [false, true, true]);
    }

    const STAND_IN: &str = r#"
using System;
using System.Diagnostics;
using System.IO;
using System.Threading;
using System.Windows.Forms;
class StandIn : Form {
    static string role;
    static void Say(string what) {
        File.WriteAllText(Path.ChangeExtension(Application.ExecutablePath, what), what);
    }
    protected override void WndProc(ref Message m) {
        if (m.Msg != 0x10) { base.WndProc(ref m); return; }
        if (role == "quits") { Say("quit"); Environment.Exit(0); }
    }
    static void Main(string[] args) {
        role = args[0];
        string ready = Path.ChangeExtension(Application.ExecutablePath, "ready");
        int parent;
        if (int.TryParse(role, out parent)) {
            try { Process.GetProcessById(parent).WaitForExit(); } catch (ArgumentException) { }
            Thread.Sleep(1000);
            Say("restored");
            return;
        }
        string id = Process.GetCurrentProcess().Id + " " + new StandIn().Handle.ToInt64();
        File.WriteAllText(ready + ".new", id);
        File.Move(ready + ".new", ready);
        Application.Run();
    }
}"#;

    /// Stand-ins for AudioSync in a folder of their own.
    struct Copies {
        exe: PathBuf,
        running: Vec<Child>,
    }

    impl Drop for Copies {
        fn drop(&mut self) {
            for copy in &mut self.running {
                let _ = copy.kill();
                let _ = copy.wait();
            }
        }
    }

    impl Copies {
        fn new(folder: &str) -> Copies {
            let dir = crate::updater::tests::test_dir(folder);
            Copies {
                exe: crate::updater::tests::compile(&dir, "audiosync.exe", STAND_IN),
                running: Vec::new(),
            }
        }

        fn start(&mut self, role: &str) -> u32 {
            let copy = std::process::Command::new(&self.exe)
                .arg(role)
                .spawn()
                .expect("the stand-in starts");
            let id = copy.id();
            self.running.push(copy);
            id
        }

        /// A stand-in for AudioSync itself, once it can be asked to quit.
        fn start_app(&mut self, role: &str) -> u32 {
            let id = self.start(role);
            let deadline = Instant::now() + Duration::from_secs(20);
            while !self.said("ready") {
                assert!(Instant::now() < deadline, "the stand-in has no window");
                std::thread::sleep(Duration::from_millis(20));
            }
            id
        }

        fn said(&self, what: &str) -> bool {
            self.exe.with_extension(what).exists()
        }

        fn uninstall(&mut self) {
            use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
            use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};

            let ready = std::fs::read_to_string(self.exe.with_extension("ready")).unwrap();
            let (id, window) = ready.split_once(' ').unwrap();
            let id: u32 = id.parse().unwrap();
            let window = HWND(window.parse::<isize>().unwrap() as *mut core::ffi::c_void);
            stop_copies(id, true, |ids| {
                assert!(ids.contains(&id), "{ids:?}");
                // SAFETY: a message without pointers; the call fails for a
                // window that is gone.
                unsafe { PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0)) }.unwrap();
            });
            for copy in &mut self.running {
                assert!(copy.try_wait().unwrap().is_some(), "a copy still runs");
            }
        }
    }

    // covers: S517
    #[test]
    fn the_uninstaller_asks_the_running_copy_to_quit() {
        let mut copies = Copies::new("uninstall-asks");
        copies.start_app("quits");
        copies.uninstall();
        assert!(copies.said("quit"), "it was ended without being asked");
    }

    // covers: S517, S474
    #[test]
    fn a_copy_that_wont_quit_leaves_its_guard_the_time_to_restore() {
        let mut copies = Copies::new("uninstall-guard");
        let app = copies.start_app("refuses");
        copies.start(&app.to_string());
        copies.uninstall();
        assert!(copies.said("restored"), "the guard was ended first");
    }

    // covers: S517
    #[test]
    fn the_uninstaller_stops_a_copy_whose_file_an_update_renamed() {
        let mut copies = Copies::new("uninstall-updated");
        copies.start_app("quits");
        let old = copies.exe.with_extension("exe.bak");
        std::fs::rename(&copies.exe, &old).unwrap();
        std::fs::copy(&old, &copies.exe).unwrap();
        copies.uninstall();
        assert!(copies.said("quit"), "it was ended without being asked");
    }

    // covers: S517
    #[test]
    fn an_account_that_keeps_starting_audiosync_leaves_no_copy_behind() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let mut copies = Copies::new("uninstall-restarts");
        copies.start_app("refuses");
        let exe = copies.exe.clone();
        let over = std::sync::Arc::new(AtomicBool::new(false));
        let ended = over.clone();
        let account = std::thread::spawn(move || {
            while !ended.load(Ordering::Relaxed) {
                // It ends with this test, so only the uninstaller ends it before.
                let copy = std::process::Command::new(&exe)
                    .arg(std::process::id().to_string())
                    .spawn();
                if let Ok(mut copy) = copy {
                    let _ = copy.wait();
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        copies.uninstall();
        std::thread::sleep(Duration::from_millis(500));
        let left = running_copies(copies.exe.parent().unwrap());
        over.store(true, Ordering::Relaxed);
        left.iter().for_each(RunningCopy::end);
        account.join().unwrap();
        assert_eq!(left.len(), 0, "a copy still runs");
    }

    // covers: S517
    #[test]
    fn the_install_script_asks_a_running_copy_to_quit_and_stops_when_it_wont() {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{
            DestroyWindow, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW,
        };

        let script = include_str!("../../scripts/install.ps1").replace("\r\n", "\n");
        let start = script
            .find("  function Close-Running")
            .expect("the script asks a running copy to quit");
        let function = script[start..].split_inclusive("\n  }\n").next().unwrap();
        let _alone = crate::platform::ASKS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(crate::platform::counted_quits(), 0);
        let window = crate::platform::on_session_end(Box::new(|| {})).expect("the hidden window");
        let hwnd = HWND(window as *mut core::ffi::c_void);
        // This test stands in for a copy that hears the request and stays.
        let id = std::process::id();
        let script = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command"])
            .arg(format!("{function}\nClose-Running @(Get-Process -Id {id})"))
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("PowerShell starts");
        let done = std::thread::spawn(move || script.wait_with_output().unwrap());
        let mut message = MSG::default();
        while !done.is_finished() {
            // SAFETY: the window belongs to this thread, which handles its messages here.
            unsafe {
                while PeekMessageW(&mut message, Some(hwnd), 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&message);
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        // SAFETY: made on this thread above.
        let _ = unsafe { DestroyWindow(hwnd) };
        let output = done.join().unwrap();
        let said = String::from_utf8_lossy(&output.stderr);
        assert!(said.contains("still running after 10 s"), "{said}");
        assert!(!output.status.success());
        assert_eq!(crate::platform::counted_quits(), 1);
    }
}
