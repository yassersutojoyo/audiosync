//! The Windows and Linux updater (spec section 19): checks the appcast the
//! Mac reads, asks first, then downloads, verifies, unzips and swaps the exe
//! (on Linux the AppImage, spec S424) on a worker thread, and relaunches
//! only on the user's click.

pub mod appcast;
pub mod appimage;
pub mod archive;
pub mod elevated;
pub mod fetch;
pub mod files;
pub mod flow;
pub mod http;
pub mod relaunch;
pub mod signature;
pub mod swap;
pub mod version;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError, TryLockError};

use appcast::{Arch, Os, Update};
use flow::{Checked, Env, Installed};
use relaunch::Start;
use version::Version;

use crate::debug_log::DebugLog;
pub use crate::ui_model::{UpdateRecord, UpdateRecordReason, UpdaterButton, UpdaterNotice};

/// `SUFeedURL` in `Info.plist`.
pub const FEED_URL: &str =
    "https://github.com/yassersutojoyo/audiosync/releases/latest/download/appcast.xml";
/// How long a quit waits for a failed restart's undo (spec S303) or an
/// ended swap's result (spec S301).
pub const QUIT_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

pub const RELEASE_PAGE: &str = "https://github.com/yassersutojoyo/audiosync/releases/latest";

/// Whether this exe updates itself: only a build the release CI job made
/// for a push to main or to a release/ branch, which sets `AUDIOSYNC_RELEASE_BUILD` to `1`,
/// and never one that runs from an MSIX package.
pub fn enabled() -> bool {
    runs(
        marked(option_env!("AUDIOSYNC_RELEASE_BUILD")),
        crate::package::current(),
        crate::test_instance::current(),
    ) && !cfg!(test)
}

/// A package's files are read-only and the Microsoft Store updates them.
fn runs(release: bool, package: Option<&crate::package::Package>, instance: Option<&str>) -> bool {
    release && package.is_none() && instance.is_none()
}

fn marked(value: Option<&str>) -> bool {
    value == Some("1")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    Launch,
    Manual,
}

/// What the view does after a button.
#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Nothing,
    OpenReleasePage,
}

enum Event {
    Checked(Trigger, Checked),
    Progress(Option<u8>),
    Installed(String, Installed),
    /// The new version's start, and the undo of the swap the worker ran
    /// when it didn't signal.
    Started(Start, Option<Undone>),
}

/// The undo of a swap after a failed restart (spec S303).
struct Undone {
    result: Result<(), swap::SwapError>,
    steps: swap::StepLog,
}

/// Undoes `swapped`, each delete and rename with the lock retries of spec
/// S315; on the worker thread after a failed restart, since they can wait.
fn undo(env: &Env, swapped: &swap::Swapped) -> Undone {
    let files = files::Retrying {
        inner: env.files.as_ref(),
        log: &env.log,
        pause: &env.pause,
    };
    let mut steps = swap::StepLog::new();
    let result = swap::undo_completed(&env.install_dir, swapped, &files, &mut steps);
    Undone { result, steps }
}

/// What [`Updater::poll`] saw.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Polled {
    pub changed: bool,
    /// A check fetched and read the appcast, so its time is stored.
    pub checked: bool,
    /// The new version signalled its start: stop streaming, save the
    /// settings and quit (spec S303, S314).
    pub quit: bool,
    /// [`Updater::record`] changed, so the settings keep the new one.
    pub record_changed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Work {
    Idle,
    Checking,
    Installing,
    /// Restart Now waits for the new version's start signal.
    Restarting,
}

pub struct Updater {
    env: Arc<Env>,
    sender: Sender<Event>,
    events: Receiver<Event>,
    notice: Option<UpdaterNotice>,
    /// When the notice was set, as the notice list shows it.
    notice_time: String,
    /// Changes with `notice_time`, as the notice list's repost mark.
    notice_post: u64,
    offered: Option<Update>,
    work: Work,
    /// A manual check asked while a launch check ran; that check answers it.
    manual_waiting: bool,
    cancel: Arc<AtomicBool>,
    swapped: Option<(String, swap::Swapped)>,
    /// Held by a worker through its swap (and that swap's restore) or a
    /// restart's undo; a quit sets it, so no swap or undo starts that the
    /// end of the process could cut in half.
    undo_closed: Arc<Mutex<bool>>,
    /// Runs on the worker right after it releases `undo_closed`.
    #[cfg(test)]
    after_undo: Option<Arc<dyn Fn() + Send + Sync>>,
    /// The version that failed its first start or was blocked (spec S316).
    record: Option<UpdateRecord>,
    /// The version whose `.new` vanished at step 4 once (spec S302).
    vanished: Option<String>,
    /// When this process last started an automatic check (spec S305).
    auto_started: Option<u64>,
}

impl Updater {
    pub fn new(env: Env) -> Updater {
        let (sender, events) = mpsc::channel();
        Updater {
            env: Arc::new(env),
            sender,
            events,
            notice: None,
            notice_time: String::new(),
            notice_post: 0,
            offered: None,
            work: Work::Idle,
            manual_waiting: false,
            cancel: Arc::new(AtomicBool::new(false)),
            swapped: None,
            undo_closed: Arc::new(Mutex::new(false)),
            #[cfg(test)]
            after_undo: None,
            record: None,
            vanished: None,
            auto_started: None,
        }
    }

    /// The record the settings kept, before the launch check.
    pub fn set_record(&mut self, record: Option<UpdateRecord>) {
        self.record = record;
    }

    pub fn record(&self) -> Option<&UpdateRecord> {
        self.record.as_ref()
    }

    pub fn notice(&self) -> Option<&UpdaterNotice> {
        self.notice.as_ref()
    }

    pub fn notice_time(&self) -> &str {
        &self.notice_time
    }

    pub fn notice_post(&self) -> u64 {
        self.notice_post
    }

    /// Stamps the time only when the kind of notice changes, so a download's
    /// percentage doesn't move it.
    fn set_notice(&mut self, notice: Option<UpdaterNotice>) {
        let kind = |notice: &Option<UpdaterNotice>| notice.as_ref().map(std::mem::discriminant);
        if notice.is_some() && kind(&notice) != kind(&self.notice) {
            self.notice_time = crate::platform::notice_time();
            self.notice_post = crate::ui_model::next_post();
        }
        self.notice = notice;
    }

    /// Starts a check on the worker thread; after a swap it fetches nothing
    /// and shows Restart Now again.
    pub fn check(&mut self, trigger: Trigger) {
        self.env.log.log(|| format!("updater: {trigger:?} check"));
        if self.env.not_appimage {
            self.env
                .log
                .log(|| "updater: not started from an AppImage, nothing fetched".to_owned());
            if trigger == Trigger::Manual {
                self.set_notice(Some(UpdaterNotice::NotAppImage));
            }
            return;
        }
        if let Some((version, _)) = &self.swapped {
            self.env
                .log
                .log(|| format!("updater: {version} is installed and waits for a restart"));
            let version = version.clone();
            self.set_notice(Some(UpdaterNotice::Installed { version }));
            return;
        }
        match self.work {
            Work::Idle => {}
            Work::Checking => {
                if trigger == Trigger::Manual {
                    self.env
                        .log
                        .log(|| "updater: a check runs, it answers this one".to_owned());
                    self.manual_waiting = true;
                    self.set_notice(Some(UpdaterNotice::Checking));
                }
                return;
            }
            Work::Installing if self.cancel.load(Ordering::Relaxed) => {
                // The cancelled download's notice is gone; answer once it stops.
                if trigger == Trigger::Manual {
                    self.env.log.log(|| {
                        "updater: a cancelled install stops, then this check runs".to_owned()
                    });
                    self.manual_waiting = true;
                    self.set_notice(Some(UpdaterNotice::Checking));
                }
                return;
            }
            Work::Restarting => {
                self.env
                    .log
                    .log(|| "updater: a restart runs, check skipped".to_owned());
                return;
            }
            Work::Installing => {
                // The download notice already on screen is the answer.
                self.env
                    .log
                    .log(|| "updater: an install runs, check skipped".to_owned());
                return;
            }
        }
        self.work = Work::Checking;
        if trigger == Trigger::Manual {
            self.set_notice(Some(UpdaterNotice::Checking));
        }
        let env = self.env.clone();
        let sender = self.sender.clone();
        self.spawn(move || {
            let _ = sender.send(Event::Checked(trigger, flow::check(&env)));
        });
    }

    /// The launch check of spec S305, from the switch and the stored time.
    pub fn launch_check(&mut self, automatic: bool, last: Option<u64>, now: u64) {
        match flow::launch_check(automatic, last, now) {
            flow::LaunchCheck::Due(why) => {
                self.env
                    .log
                    .log(|| format!("updater: launch check due ({why})"));
                self.auto_started = Some(now);
                self.check(Trigger::Launch);
            }
            skipped => self
                .env
                .log
                .log(|| format!("updater: launch check skipped ({skipped:?})")),
        }
    }

    /// The same check while the app runs (spec S305), asked at every poll;
    /// after a swap it would only bring a dismissed Restart Now back.
    pub fn periodic_check(&mut self, automatic: bool, last: Option<u64>, now: u64) {
        if self.swapped.is_some() {
            return;
        }
        let idle = self.work == Work::Idle;
        if flow::periodic_check(automatic, last, self.auto_started, idle, now) {
            self.env
                .log
                .log(|| "updater: 24 hours passed, checking again".to_owned());
            self.auto_started = Some(now);
            self.check(Trigger::Launch);
        }
    }

    fn spawn(&self, work: impl FnOnce() + Send + 'static) {
        let started = std::thread::Builder::new()
            .name("audiosync-updater".to_owned())
            .spawn(work);
        if let Err(error) = started {
            self.env
                .log
                .log(|| format!("updater: no worker thread ({error})"));
        }
    }

    /// Takes what the worker reported.
    pub fn poll(&mut self) -> Polled {
        let mut polled = Polled::default();
        while let Ok(event) = self.events.try_recv() {
            polled.changed = true;
            self.apply(event, &mut polled);
        }
        polled
    }

    fn apply(&mut self, event: Event, polled: &mut Polled) {
        match event {
            Event::Checked(trigger, checked) => {
                self.work = Work::Idle;
                let waiting = std::mem::take(&mut self.manual_waiting);
                let manual = trigger == Trigger::Manual || waiting;
                match checked {
                    Checked::Update(update) => {
                        polled.checked = true;
                        let last = self.last_time(&update, polled);
                        if let (Some(reason), false) = (last, manual) {
                            self.env.log.log(|| {
                                format!(
                                    "updater: {} not offered at launch ({reason:?} last time)",
                                    update.version_text
                                )
                            });
                        } else {
                            self.set_notice(Some(UpdaterNotice::Available {
                                new: update.version_text.clone(),
                                running: self.env.running.to_string(),
                                last,
                            }));
                            self.offered = Some(update);
                        }
                    }
                    Checked::UpToDate => {
                        polled.checked = true;
                        // A version pulled from the feed after it was offered.
                        self.offered = None;
                        if manual {
                            self.set_notice(Some(UpdaterNotice::UpToDate {
                                running: self.env.running.to_string(),
                            }));
                        } else if matches!(
                            self.notice,
                            Some(
                                UpdaterNotice::Available { .. }
                                    | UpdaterNotice::DownloadFailed
                                    | UpdaterNotice::DiskFull
                                    | UpdaterNotice::InUse
                            )
                        ) {
                            self.set_notice(None);
                        }
                    }
                    Checked::Unreachable if manual => {
                        self.set_notice(Some(UpdaterNotice::Unreachable));
                    }
                    Checked::Unreadable if manual => {
                        self.set_notice(Some(UpdaterNotice::Unreadable));
                    }
                    Checked::Unreachable | Checked::Unreadable => {}
                }
            }
            Event::Progress(percent) => {
                if self.work == Work::Installing && !self.cancel.load(Ordering::Relaxed) {
                    self.set_notice(Some(UpdaterNotice::Downloading { percent }));
                }
            }
            Event::Installed(version, installed) => {
                self.work = Work::Idle;
                let notice = match installed {
                    Installed::Done(swapped) => {
                        self.swapped = Some((version.clone(), swapped));
                        self.keep_record(None, polled);
                        Some(UpdaterNotice::Installed { version })
                    }
                    Installed::Cancelled => None,
                    Installed::DownloadFailed => Some(UpdaterNotice::DownloadFailed),
                    Installed::BadSignature => Some(UpdaterNotice::BadSignature),
                    Installed::BrokenDownload => Some(UpdaterNotice::BrokenDownload),
                    Installed::DiskFull => Some(UpdaterNotice::DiskFull),
                    Installed::ReadOnly => Some(UpdaterNotice::ReadOnly),
                    Installed::InUse => Some(UpdaterNotice::InUse),
                    Installed::Vanished if self.vanished.as_ref() != Some(&version) => {
                        self.vanished = Some(version);
                        Some(UpdaterNotice::InUse)
                    }
                    Installed::Failed => Some(UpdaterNotice::Failed),
                    Installed::RestoreFailed { renames } => Some(UpdaterNotice::RestoreFailed {
                        renames: notice_renames(renames),
                    }),
                    // A `.new` gone a second time is unlikely to be another copy.
                    Installed::Blocked | Installed::Vanished => {
                        self.keep_record(
                            Some(UpdateRecord {
                                version,
                                reason: UpdateRecordReason::Blocked,
                            }),
                            polled,
                        );
                        Some(UpdaterNotice::Blocked)
                    }
                };
                self.set_notice(notice);
                if std::mem::take(&mut self.manual_waiting) {
                    self.check(Trigger::Manual);
                }
            }
            Event::Started(start, undone) => {
                self.work = Work::Idle;
                let Some(undone) = undone else {
                    if let Start::Signalled { pid } = start {
                        self.env.log.log(|| {
                            format!("updater: process {pid} signalled its start, quitting")
                        });
                        polled.quit = true;
                    }
                    return;
                };
                match start {
                    Start::Failed(error)
                        if files::is_blocked(&error)
                            || error.kind() == std::io::ErrorKind::NotFound =>
                    {
                        self.start_failed(
                            &error.to_string(),
                            UpdateRecordReason::Blocked,
                            undone,
                            polled,
                        );
                    }
                    other => {
                        let why = match other {
                            Start::Exited { pid, code } => {
                                format!("process {pid} ended ({code:?}) before its start signal")
                            }
                            Start::TimedOut { pid } => format!(
                                "process {pid} gave no start signal in {} ms and was ended",
                                self.env.start_wait.as_millis()
                            ),
                            Start::Failed(error) => format!("the exe didn't start ({error})"),
                            Start::Signalled { pid } => {
                                format!("process {pid} signalled, yet the swap was undone")
                            }
                        };
                        self.start_failed(&why, UpdateRecordReason::FailedStart, undone, polled);
                    }
                }
            }
        }
    }

    /// A button of the updater's notice was pressed.
    pub fn press(&mut self, button: UpdaterButton) -> Action {
        self.env.log.log(|| format!("updater: {button:?} pressed"));
        match button {
            UpdaterButton::TryAgain
                if matches!(
                    self.notice,
                    Some(UpdaterNotice::Unreachable | UpdaterNotice::Unreadable)
                ) =>
            {
                self.check(Trigger::Manual);
                Action::Nothing
            }
            UpdaterButton::Download | UpdaterButton::TryAgain => {
                self.install();
                Action::Nothing
            }
            UpdaterButton::NotNow => {
                self.notice = None;
                Action::Nothing
            }
            UpdaterButton::SkipThisVersion => {
                // Only a record for this version already quiets the launch check.
                // A higher one stays, since one record can't hold both versions.
                let stored = self
                    .record
                    .as_ref()
                    .and_then(|r| Version::parse(&r.version));
                if let Some(update) = &self.offered
                    && stored.is_none_or(|stored| stored < update.version)
                {
                    self.keep_record(
                        Some(UpdateRecord {
                            version: update.version_text.clone(),
                            reason: UpdateRecordReason::Skipped,
                        }),
                        &mut Polled::default(),
                    );
                }
                self.notice = None;
                Action::Nothing
            }
            UpdaterButton::Cancel => {
                self.cancel_install();
                Action::Nothing
            }
            UpdaterButton::OpenReleasePage => Action::OpenReleasePage,
            UpdaterButton::RestartNow => {
                self.restart();
                Action::Nothing
            }
        }
    }

    /// Answers a Cancel at once; the worker stops at its next byte or step,
    /// and a connect or stall still waiting runs into its timeout unseen.
    fn cancel_install(&mut self) {
        if self.work != Work::Installing {
            return;
        }
        self.cancel.store(true, Ordering::Relaxed);
        self.env
            .log
            .log(|| "updater: install cancelled by the user".to_owned());
        self.notice = None;
    }

    fn install(&mut self) {
        let Some(update) = self.offered.clone() else {
            return;
        };
        if self.work != Work::Idle || self.swapped.is_some() {
            return;
        }
        self.work = Work::Installing;
        self.cancel = Arc::new(AtomicBool::new(false));
        self.set_notice(Some(UpdaterNotice::Downloading { percent: None }));
        let env = self.env.clone();
        let sender = self.sender.clone();
        let cancel = self.cancel.clone();
        let closed = self.undo_closed.clone();
        self.spawn(move || {
            let progress_sender = sender.clone();
            let progress = move |percent| {
                let _ = progress_sender.send(Event::Progress(percent));
            };
            let installed = flow::install(&env, &update, &progress, &cancel, &closed);
            let _ = sender.send(Event::Installed(update.version_text.clone(), installed));
        });
    }

    /// Starts the installed exe on the worker thread, which waits for its
    /// start signal while streaming goes on (spec S303, S314).
    fn restart(&mut self) {
        let Some((_, swapped)) = self.swapped.clone() else {
            return;
        };
        if self.work != Work::Idle {
            return;
        }
        let exe = self.env.install_dir.join(&self.env.exe_name);
        self.work = Work::Restarting;
        let env = self.env.clone();
        let sender = self.sender.clone();
        let undo_closed = self.undo_closed.clone();
        #[cfg(test)]
        let after_undo = self.after_undo.clone();
        self.spawn(move || {
            // An installed exe gone since the swap was removed by Windows
            // security (spec S315).
            let start = if exe.exists() {
                env.launch.start(&exe, env.start_wait)
            } else {
                Start::Failed(std::io::Error::from(std::io::ErrorKind::NotFound))
            };
            if matches!(start, Start::Signalled { .. }) {
                let _ = sender.send(Event::Started(start, None));
                return;
            }
            let closed = undo_closed.lock().unwrap_or_else(PoisonError::into_inner);
            if *closed {
                return;
            }
            let undone = undo(&env, &swapped);
            // Sent before the guard goes, so a quit that takes the guard
            // finds the result.
            let _ = sender.send(Event::Started(start, Some(undone)));
            drop(closed);
            #[cfg(test)]
            if let Some(after_undo) = after_undo {
                after_undo();
            }
        });
    }

    /// Why the stored version didn't install last time, when `update` is
    /// that version; a higher one clears the record (spec S316).
    fn last_time(&mut self, update: &Update, polled: &mut Polled) -> Option<UpdateRecordReason> {
        let record = self.record.as_ref()?;
        match Version::parse(&record.version) {
            Some(stored) if stored == update.version => Some(record.reason),
            Some(stored) if stored > update.version => None,
            _ => {
                self.keep_record(None, polled);
                None
            }
        }
    }

    fn keep_record(&mut self, record: Option<UpdateRecord>, polled: &mut Polled) {
        if self.record != record {
            self.env.log.log(|| format!("updater: record {record:?}"));
            self.record = record;
            polled.record_changed = true;
        }
    }

    /// The new exe couldn't be started or gave no start signal, and `undone`
    /// deleted the new files and renamed each `.bak` back (spec S303).
    fn start_failed(
        &mut self,
        why: &str,
        reason: UpdateRecordReason,
        undone: Undone,
        polled: &mut Polled,
    ) {
        self.env
            .log
            .log(|| format!("updater: restart failed ({why})"));
        let Some((version, _)) = self.swapped.take() else {
            return;
        };
        self.keep_record(Some(UpdateRecord { version, reason }), polled);
        for (step, code) in &undone.steps {
            self.env
                .log
                .log(|| format!("updater: {step} (error {code})"));
        }
        self.set_notice(Some(match undone.result {
            Err(swap::SwapError::RestoreFailed { renames }) => UpdaterNotice::RestoreFailed {
                renames: notice_renames(renames),
            },
            _ if reason == UpdateRecordReason::Blocked => UpdaterNotice::Blocked,
            _ => UpdaterNotice::RelaunchFailed,
        }));
    }

    /// At quit: a swap under way (spec S301) or a failed restart's undo
    /// (spec S303) ends first, and an exe Windows security removed gets the
    /// `.bak` back, so the next start finds one (spec S315). Lock retries
    /// share [`files::QUIT_RETRY_BUDGET`]. True when the record changed.
    pub fn at_quit(&mut self) -> bool {
        self.env.pause.quit();
        let mut polled = Polled::default();
        if self.work == Work::Restarting {
            self.finish_restart(&mut polled);
        } else {
            let swapping = match self.undo_closed.try_lock() {
                Ok(mut closed) => {
                    *closed = true;
                    false
                }
                Err(TryLockError::Poisoned(closed)) => {
                    *closed.into_inner() = true;
                    false
                }
                Err(TryLockError::WouldBlock) => true,
            };
            if swapping {
                // Waits for the swap under way, so an exe is in place (spec S301).
                *self
                    .undo_closed
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = true;
                self.finish_install(&mut polled);
            } else {
                // A swap that ended before the quit may have a result not
                // polled yet; a worker that stopped earlier may send none.
                while let Ok(event) = self.events.try_recv() {
                    self.apply(event, &mut polled);
                }
            }
        }
        let Some((_, swapped)) = &self.swapped else {
            return polled.record_changed;
        };
        if self.env.install_dir.join(&self.env.exe_name).exists() {
            return polled.record_changed;
        }
        let undone = undo(&self.env, swapped);
        self.start_failed(
            "the installed exe is gone at quit",
            UpdateRecordReason::Blocked,
            undone,
            &mut polled,
        );
        polled.record_changed
    }

    /// Waits up to [`QUIT_WAIT`] for the result of a swap that has ended,
    /// which comes once the worker deleted its temp folder.
    fn finish_install(&mut self, polled: &mut Polled) {
        let deadline = std::time::Instant::now() + QUIT_WAIT;
        while self.work == Work::Installing {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            match self.events.recv_timeout(left) {
                Ok(event) => self.apply(event, polled),
                Err(_) => break,
            }
        }
    }

    /// Waits up to [`QUIT_WAIT`] for the restart's worker; past that, a
    /// running undo still ends, but none starts any more.
    fn finish_restart(&mut self, polled: &mut Polled) {
        let deadline = std::time::Instant::now() + QUIT_WAIT;
        while self.work == Work::Restarting {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            match self.events.recv_timeout(left) {
                Ok(event) => self.apply(event, polled),
                Err(_) => break,
            }
        }
        if self.work != Work::Restarting {
            return;
        }
        *self
            .undo_closed
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = true;
        while let Ok(event) = self.events.try_recv() {
            self.apply(event, polled);
        }
        if self.work == Work::Restarting {
            self.env
                .log
                .log(|| "updater: quit while the new version's start was awaited".to_owned());
        }
    }

    /// Closing the notice of a running download (its X or Dismiss All)
    /// cancels the download, so the closed notice doesn't come back.
    pub fn dismiss(&mut self) {
        if matches!(self.notice, Some(UpdaterNotice::Downloading { .. })) {
            self.cancel_install();
        }
        self.notice = None;
    }

    #[cfg(test)]
    fn wait(&mut self) -> Polled {
        let mut polled = Polled::default();
        while self.work != Work::Idle {
            let event = self
                .events
                .recv_timeout(std::time::Duration::from_secs(20))
                .expect("the worker reports");
            polled.changed = true;
            self.apply(event, &mut polled);
        }
        self.let_worker_end();
        polled
    }

    /// The worker drops its `env` just after its last event; only then can
    /// a test change the updater's own.
    #[cfg(test)]
    fn let_worker_end(&self) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while Arc::strong_count(&self.env) > 1 {
            assert!(
                std::time::Instant::now() < deadline,
                "the worker still holds its env"
            );
            std::thread::yield_now();
        }
    }
}

fn notice_renames(renames: Vec<swap::Rename>) -> Vec<(String, String)> {
    renames
        .into_iter()
        .map(|rename| (rename.bak, rename.live))
        .collect()
}

/// The running exe's folder, links followed.
pub fn install_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
    exe.parent().map(PathBuf::from)
}

/// The updater of this exe, or `None` when it doesn't update itself.
pub fn for_this_exe(log: DebugLog) -> Option<Updater> {
    if !enabled() {
        if let Some(package) = crate::package::current() {
            log.log(|| {
                format!(
                    "updater: off: {} is updated by the Microsoft Store",
                    package.full_name
                )
            });
        }
        return None;
    }
    let os = Os::own();
    let arch = Arch::own();
    // A Linux copy updates the AppImage it was started from, in place. The
    // exe's path has its links followed, so APPDIR's are too.
    let appimage = appimage::own_appimage(
        std::env::var_os("APPIMAGE"),
        std::env::var_os("APPDIR")
            .and_then(|dir| std::fs::canonicalize(dir).ok())
            .as_deref(),
        std::env::current_exe().ok().as_deref(),
    );
    let not_appimage = os == Os::Linux && appimage.is_none();
    let (install_dir, exe_name) = match appimage {
        Some(found) if os == Os::Linux => found,
        _ => (install_dir()?, archive::EXE_NAME.to_owned()),
    };
    let running = running_version(env!("CARGO_PKG_VERSION"), &log)?;
    let system = crate::platform::windows_version()
        .map(|v| Version::from_parts(&[v.major.into(), v.minor.into(), v.build.into()]))
        .unwrap_or_else(|| Version::from_parts(&[10, 0, 22000]));
    let temp_root = std::env::temp_dir();
    if !not_appimage {
        flow::remove_leftovers(&install_dir, &exe_name, &temp_root, &log);
    }
    let user_agent = fetch::user_agent(os.name(), env!("CARGO_PKG_VERSION"), arch.name());
    #[cfg(windows)]
    let fetch = Arc::new(fetch::WinHttp {
        user_agent,
        plain_loopback: false,
    });
    #[cfg(not(windows))]
    let fetch = Arc::new(fetch::Tls { user_agent });
    Some(Updater::new(Env {
        feed: FEED_URL.to_owned(),
        fetch,
        files: Arc::new(files::RealFiles),
        temp_root,
        install_dir,
        exe_name,
        not_appimage,
        key: signature::key(signature::RELEASE_KEY)?,
        os,
        arch,
        running,
        system,
        max_download: flow::MAX_DOWNLOAD,
        log,
        launch: Arc::new(relaunch::ProcessLaunch),
        #[cfg(windows)]
        elevate: Arc::new(elevated::RunAs),
        #[cfg(not(windows))]
        elevate: Arc::new(elevated::Never),
        start_wait: relaunch::START_WAIT,
        pause: Arc::new(files::Pause::real()),
    }))
}

fn running_version(text: &str, log: &DebugLog) -> Option<Version> {
    let version = Version::parse(text);
    if version.is_none() {
        log.log(|| format!("updater: off: this exe's version {text:?} is not dotted numbers"));
    }
    version
}

#[cfg(all(test, windows))]
pub mod tests {
    use std::path::{Path, PathBuf};

    use std::sync::Mutex;

    use super::*;
    use crate::updater::fetch::tests::MemoryFetch;
    use crate::updater::fetch::{Fetch, FetchError, Kind, Sink};
    use crate::updater::files::RealFiles;
    use crate::updater::flow::tests::fixture;

    /// A new, empty folder for the updater test `name` in the target folder.
    pub fn test_dir(name: &str) -> PathBuf {
        let exe = std::env::current_exe().expect("the test executable has a path");
        let dir = exe
            .parent()
            .and_then(Path::parent)
            .expect("the test executable is in the target folder")
            .join("updater-tests")
            .join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the test folder can be made");
        dir
    }

    /// Compiles the C# `source` as `dir`'s `exe`, a program without a console.
    #[cfg(windows)]
    pub fn compile(dir: &Path, exe: &str, source: &str) -> PathBuf {
        let exe = dir.join(exe);
        let text = exe.with_extension("cs");
        std::fs::write(&text, source).unwrap();
        let compiled = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command"])
            .arg(
                "Add-Type -Path $env:STAND_IN_SOURCE -OutputAssembly $env:STAND_IN_EXE \
                 -OutputType WindowsApplication -ReferencedAssemblies System.Windows.Forms",
            )
            .env("STAND_IN_SOURCE", &text)
            .env("STAND_IN_EXE", &exe)
            .output()
            .expect("PowerShell starts");
        assert!(exe.exists(), "{compiled:?}");
        exe
    }

    pub(crate) fn updater(name: &str) -> (Updater, Arc<MemoryFetch>) {
        let f = fixture(name, false, Arc::new(RealFiles), DebugLog::default());
        (Updater::new(f.env), f.fetch)
    }

    /// An updater whose download runs, as far as its work and notice tell;
    /// no worker fetches anything.
    pub(crate) fn downloading(name: &str) -> Updater {
        let (mut updater, _) = updater(name);
        updater.work = Work::Installing;
        updater.set_notice(Some(UpdaterNotice::Downloading { percent: Some(40) }));
        updater
    }

    /// An updater that reads the fixture's appcast through WinHTTP from a
    /// server on 127.0.0.1, as a release copy reads the real feed.
    pub(crate) fn loopback_updater(name: &str) -> Updater {
        let mut f = fixture(name, false, Arc::new(RealFiles), DebugLog::default());
        let appcast = f.fetch.files[flow::tests::FEED].clone();
        let files = [("/appcast.xml".to_owned(), appcast)].into_iter().collect();
        let port = flow::tests::serve(files);
        f.env.feed = format!("http://127.0.0.1:{port}/appcast.xml");
        f.env.fetch = Arc::new(fetch::WinHttp {
            user_agent: fetch::user_agent("Windows", "0.8.0", "x64"),
            plain_loopback: true,
        });
        Updater::new(f.env)
    }

    /// Holds the fetch of one kind after its first byte until the test
    /// opens the gate, so the test can act while it runs.
    struct GatedFetch {
        inner: Arc<MemoryFetch>,
        kind: Kind,
        reached: Mutex<mpsc::Sender<()>>,
        gate: Mutex<mpsc::Receiver<()>>,
    }

    impl Fetch for GatedFetch {
        fn get(&self, url: &str, kind: Kind, sink: &mut Sink<'_>) -> Result<(), FetchError> {
            if kind != self.kind {
                return self.inner.get(url, kind, sink);
            }
            let mut first = true;
            self.inner.get(url, kind, &mut |bytes: &[u8]| {
                if !std::mem::take(&mut first) {
                    return sink(bytes);
                }
                let (head, tail) = bytes.split_at(1);
                if !sink(head) {
                    return false;
                }
                let _ = self.reached.lock().unwrap().send(());
                let _ = self.gate.lock().unwrap().recv();
                sink(tail)
            })
        }
    }

    struct Gated {
        updater: Updater,
        fetch: Arc<MemoryFetch>,
        reached: mpsc::Receiver<()>,
        gate: mpsc::Sender<()>,
    }

    fn gated(name: &str, kind: Kind) -> Gated {
        let mut f = fixture(name, false, Arc::new(RealFiles), DebugLog::default());
        let (reached_sender, reached) = mpsc::channel();
        let (gate, gate_receiver) = mpsc::channel();
        f.env.fetch = Arc::new(GatedFetch {
            inner: f.fetch.clone(),
            kind,
            reached: Mutex::new(reached_sender),
            gate: Mutex::new(gate_receiver),
        });
        Gated {
            updater: Updater::new(f.env),
            fetch: f.fetch,
            reached,
            gate,
        }
    }

    const WAIT: std::time::Duration = std::time::Duration::from_secs(20);

    // covers: S298 (Cancel and closing the notice)
    #[test]
    fn cancel_during_the_download_answers_at_once_and_changes_nothing() {
        let Gated {
            mut updater,
            reached,
            gate,
            ..
        } = gated("cancel-download", Kind::Download);
        updater.check(Trigger::Manual);
        updater.wait();
        let dir = updater.env.install_dir.clone();
        let temp_root = updater.env.temp_root.clone();
        let untouched = |updater: &Updater| {
            assert_eq!(updater.notice(), None);
            assert_eq!(
                std::fs::read(dir.join(archive::EXE_NAME)).unwrap(),
                b"old exe"
            );
            let left: Vec<_> = std::fs::read_dir(&dir).unwrap().collect();
            assert_eq!(left.len(), 1, "only the old exe");
            assert_eq!(std::fs::read_dir(&temp_root).unwrap().count(), 0);
        };

        updater.press(UpdaterButton::Download);
        reached.recv_timeout(WAIT).expect("the download starts");
        assert_eq!(updater.press(UpdaterButton::Cancel), Action::Nothing);
        assert_eq!(updater.notice(), None, "Cancel answers before the worker");
        updater.poll();
        assert_eq!(updater.notice(), None, "progress after Cancel stays hidden");
        gate.send(()).unwrap();
        updater.wait();
        untouched(&updater);

        // Closing the download's notice cancels it the same way.
        updater.press(UpdaterButton::Download);
        reached
            .recv_timeout(WAIT)
            .expect("the download starts again");
        updater.poll();
        assert!(matches!(
            updater.notice(),
            Some(UpdaterNotice::Downloading { .. })
        ));
        updater.dismiss();
        gate.send(()).unwrap();
        updater.wait();
        untouched(&updater);
    }

    // covers: S298, S305
    #[test]
    fn a_manual_check_right_after_cancel_is_answered_once_the_download_stops() {
        let Gated {
            mut updater,
            fetch,
            reached,
            gate,
        } = gated("check-after-cancel", Kind::Download);
        updater.check(Trigger::Manual);
        updater.wait();
        updater.press(UpdaterButton::Download);
        reached.recv_timeout(WAIT).expect("the download starts");
        updater.press(UpdaterButton::Cancel);
        updater.check(Trigger::Manual);
        assert_eq!(updater.notice(), Some(&UpdaterNotice::Checking));
        gate.send(()).unwrap();
        updater.wait();
        assert!(matches!(
            updater.notice(),
            Some(UpdaterNotice::Available { .. })
        ));
        let appcasts = fetch
            .asked
            .lock()
            .unwrap()
            .iter()
            .filter(|url| url.ends_with(".xml"))
            .count();
        assert_eq!(appcasts, 2, "the check ran after the download stopped");
        assert_eq!(
            std::fs::read(updater.env.install_dir.join(archive::EXE_NAME)).unwrap(),
            b"old exe"
        );
    }

    // covers: S298
    #[test]
    fn a_download_percentage_keeps_the_notice_time() {
        let (mut updater, _) = updater("notice-time");
        updater.set_notice(Some(UpdaterNotice::Downloading { percent: None }));
        updater.notice_time = "earlier".to_owned();
        updater.set_notice(Some(UpdaterNotice::Downloading { percent: Some(40) }));
        assert_eq!(updater.notice_time(), "earlier");
        updater.set_notice(Some(UpdaterNotice::DownloadFailed));
        assert_ne!(updater.notice_time(), "earlier");
    }

    // covers: S305
    #[test]
    fn a_manual_check_during_the_launch_check_gets_its_answer() {
        let Gated {
            mut updater,
            fetch,
            reached,
            gate,
        } = gated("manual-during-launch", Kind::Appcast);
        Arc::get_mut(&mut updater.env).unwrap().running = Version::parse("0.9.0").unwrap();
        updater.check(Trigger::Launch);
        reached
            .recv_timeout(WAIT)
            .expect("the launch check fetches");
        updater.check(Trigger::Manual);
        gate.send(()).unwrap();
        updater.wait();
        assert_eq!(
            updater.notice(),
            Some(&UpdaterNotice::UpToDate {
                running: "0.9.0".to_owned()
            })
        );
        assert_eq!(
            fetch.asked.lock().unwrap().len(),
            1,
            "one fetch answers both"
        );
    }

    // covers: S293
    #[test]
    fn only_a_release_build_on_windows_checks() {
        assert!(!enabled());
        assert!(marked(Some("1")));
        for other in [None, Some(""), Some("0"), Some("true")] {
            assert!(!marked(other), "{other:?}");
        }
        assert!(for_this_exe(DebugLog::default()).is_none());
        let plist =
            std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../Info.plist"))
                .expect("Info.plist is readable");
        assert!(plist.contains(&format!("<string>{FEED_URL}</string>")));
    }

    #[test]
    fn a_packaged_copy_never_updates_itself() {
        let package = crate::package::Package {
            full_name: "AudioSync_0.8.0.0_x64__test".to_owned(),
            local_folder: None,
            local_cache: None,
        };
        assert!(!runs(true, Some(&package), None));
        assert!(!runs(false, Some(&package), None));
        assert!(runs(true, None, None));
        assert!(!runs(false, None, None));
    }

    // covers: S475
    #[test]
    fn a_test_copy_never_updates_the_installed_exe() {
        assert!(!runs(true, None, Some("test")));
    }

    // covers: S424
    #[test]
    fn a_linux_copy_not_run_from_an_appimage_fetches_nothing_and_offers_the_release_page() {
        let mut f = fixture(
            "not-appimage",
            false,
            Arc::new(RealFiles),
            DebugLog::default(),
        );
        f.env.os = appcast::Os::Linux;
        f.env.not_appimage = true;
        let fetch = f.fetch.clone();
        let mut updater = Updater::new(f.env);
        updater.launch_check(true, None, 1_000);
        updater.periodic_check(true, None, 100_000_000);
        assert_eq!(updater.notice(), None);
        updater.check(Trigger::Manual);
        assert_eq!(updater.notice(), Some(&UpdaterNotice::NotAppImage));
        assert_eq!(
            UpdaterNotice::NotAppImage.buttons(),
            [UpdaterButton::OpenReleasePage]
        );
        assert_eq!(
            updater.press(UpdaterButton::OpenReleasePage),
            Action::OpenReleasePage
        );
        assert!(fetch.asked.lock().unwrap().is_empty());
        assert!(!updater.poll().changed);
    }

    // covers: S296
    #[test]
    fn the_exe_version_is_the_mac_release_version() {
        let plist =
            std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../Info.plist"))
                .expect("Info.plist is readable");
        let short = plist
            .split("<key>CFBundleShortVersionString</key>")
            .nth(1)
            .and_then(|rest| rest.split("<string>").nth(1))
            .and_then(|rest| rest.split("</string>").next());
        assert_eq!(short, Some(env!("CARGO_PKG_VERSION")));
    }

    // covers: S309
    #[test]
    fn a_version_the_updater_cannot_compare_is_logged() {
        let path = crate::debug_log::test_dir("updater-version").join("log.txt");
        let log = DebugLog::new(Some(path.clone()));
        assert!(running_version("0.8.0", &log).is_some());
        assert!(running_version("0.8.0-beta.1", &log).is_none());
        assert!(log.flush(crate::debug_log::TEST_FLUSH));
        assert_eq!(
            crate::debug_log::read_messages(&path),
            ["updater: off: this exe's version \"0.8.0-beta.1\" is not dotted numbers"]
        );
    }

    // covers: S305, S302
    #[test]
    fn offline_at_launch_is_quiet_and_a_manual_check_says_so() {
        let (mut updater, _) = updater("offline-quiet");
        Arc::get_mut(&mut updater.env).unwrap().feed = "https://offline.invalid/a.xml".to_owned();
        updater.check(Trigger::Launch);
        assert_eq!(
            updater.wait(),
            Polled {
                changed: true,
                checked: false,
                ..Polled::default()
            }
        );
        assert_eq!(updater.notice(), None);
        updater.check(Trigger::Manual);
        updater.wait();
        assert_eq!(updater.notice(), Some(&UpdaterNotice::Unreachable));
        assert!(!updater.notice_time().is_empty());
        assert_eq!(
            updater.notice().unwrap().buttons(),
            [UpdaterButton::TryAgain]
        );
        updater.press(UpdaterButton::TryAgain);
        assert_eq!(updater.work, Work::Checking, "Try Again checks again");
        updater.wait();
        assert_eq!(updater.notice(), Some(&UpdaterNotice::Unreachable));
    }

    // covers: S305
    #[test]
    fn a_manual_check_that_reaches_the_server_but_cant_read_the_feed_says_so() {
        let (mut updater, _) = updater("unreadable-feed");
        let env = Arc::get_mut(&mut updater.env).unwrap();
        let mut broken = MemoryFetch::default();
        broken
            .files
            .insert(env.feed.clone(), b"<html>not a feed</html>".to_vec());
        env.fetch = Arc::new(broken);
        updater.check(Trigger::Launch);
        updater.wait();
        assert_eq!(updater.notice(), None, "quiet at launch");
        updater.check(Trigger::Manual);
        updater.wait();
        assert_eq!(updater.notice(), Some(&UpdaterNotice::Unreadable));
        assert_eq!(
            updater.notice().unwrap().buttons(),
            [UpdaterButton::TryAgain]
        );
        updater.press(UpdaterButton::TryAgain);
        assert_eq!(updater.work, Work::Checking, "Try Again checks again");
    }

    // covers: S305
    #[test]
    fn a_manual_check_says_it_is_checking_until_the_answer_replaces_it() {
        let (mut updater, _) = updater("checking");
        Arc::get_mut(&mut updater.env).unwrap().running = Version::parse("0.9.0").unwrap();
        let latest = Some(UpdaterNotice::UpToDate {
            running: "0.9.0".to_owned(),
        });
        updater.check(Trigger::Launch);
        assert_eq!(updater.notice(), None, "the launch check stays quiet");
        updater.wait();
        updater.check(Trigger::Manual);
        assert_eq!(updater.notice(), Some(&UpdaterNotice::Checking));
        assert!(updater.notice().unwrap().buttons().is_empty());
        updater.wait();
        assert_eq!(updater.notice(), latest.as_ref());

        // One asked while the launch check runs says so too.
        updater.dismiss();
        updater.check(Trigger::Launch);
        updater.check(Trigger::Manual);
        assert_eq!(updater.notice(), Some(&UpdaterNotice::Checking));
        updater.wait();
        assert_eq!(updater.notice(), latest.as_ref());
    }

    // covers: S305, S296
    #[test]
    fn a_manual_check_with_nothing_newer_says_the_running_version_is_the_latest() {
        let (mut updater, _) = updater("up-to-date");
        Arc::get_mut(&mut updater.env).unwrap().running = Version::parse("0.9.0").unwrap();
        updater.check(Trigger::Launch);
        assert_eq!(
            updater.wait(),
            Polled {
                changed: true,
                checked: true,
                ..Polled::default()
            }
        );
        assert_eq!(updater.notice(), None);
        updater.check(Trigger::Manual);
        updater.wait();
        assert_eq!(
            updater.notice(),
            Some(&UpdaterNotice::UpToDate {
                running: "0.9.0".to_owned()
            })
        );
    }

    // covers: S297, S303, S305, S306
    #[test]
    fn a_check_after_a_swap_without_a_restart_shows_restart_now_and_touches_no_file() {
        let (mut updater, fetch) = updater("swapped");
        updater.check(Trigger::Launch);
        updater.wait();
        assert_eq!(
            updater.notice(),
            Some(&UpdaterNotice::Available {
                new: "0.9.0".to_owned(),
                running: "0.8.0".to_owned(),
                last: None,
            })
        );
        assert_eq!(
            updater.notice().unwrap().buttons(),
            [
                UpdaterButton::NotNow,
                UpdaterButton::SkipThisVersion,
                UpdaterButton::Download
            ]
        );
        assert_eq!(updater.press(UpdaterButton::Download), Action::Nothing);
        updater.wait();
        let installed = Some(UpdaterNotice::Installed {
            version: "0.9.0".to_owned(),
        });
        assert_eq!(updater.notice(), installed.as_ref());
        let asked = fetch.asked.lock().unwrap().len();
        let exe = updater.env.install_dir.join(archive::EXE_NAME);
        let modified = std::fs::metadata(&exe).unwrap().modified().unwrap();

        updater.press(UpdaterButton::NotNow);
        for trigger in [Trigger::Manual, Trigger::Launch] {
            updater.check(trigger);
            assert_eq!(updater.notice(), installed.as_ref());
        }
        assert_eq!(fetch.asked.lock().unwrap().len(), asked, "nothing fetched");
        assert_eq!(
            std::fs::metadata(&exe).unwrap().modified().unwrap(),
            modified
        );
        // The install worker drops its `env` just after its last event.
        while Arc::strong_count(&updater.env) > 1 {
            std::thread::yield_now();
        }
        Arc::get_mut(&mut updater.env).unwrap().launch = Arc::new(Signals);
        assert_eq!(updater.press(UpdaterButton::RestartNow), Action::Nothing);
        assert!(
            updater.wait().quit,
            "the new version signalled, so this one quits"
        );
        assert!(std::fs::read(&exe).unwrap().ends_with(b"new exe"));
    }

    // covers: S297
    #[test]
    fn not_now_comes_back_at_a_manual_check_and_a_newer_update_replaces_the_notice() {
        use crate::updater::flow::tests::FEED;
        let (mut updater, fetch) = updater("not-now");
        let available = |new: &str| {
            Some(UpdaterNotice::Available {
                new: new.to_owned(),
                running: "0.8.0".to_owned(),
                last: None,
            })
        };
        updater.check(Trigger::Launch);
        updater.wait();
        assert_eq!(updater.notice().cloned(), available("0.9.0"));
        updater.press(UpdaterButton::NotNow);
        assert_eq!(updater.notice(), None);
        updater.check(Trigger::Manual);
        updater.wait();
        assert_eq!(
            updater.notice().cloned(),
            available("0.9.0"),
            "a manual check offers it at once"
        );

        let feed = String::from_utf8(fetch.files[FEED].clone()).unwrap();
        let mut newer = MemoryFetch::default();
        newer
            .files
            .insert(FEED.to_owned(), feed.replace("0.9.0", "0.9.1").into_bytes());
        // The check worker drops its `env` just after its last event.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while Arc::strong_count(&updater.env) > 1 {
            assert!(
                std::time::Instant::now() < deadline,
                "the check worker still holds its env"
            );
            std::thread::yield_now();
        }
        Arc::get_mut(&mut updater.env).unwrap().fetch = Arc::new(newer);
        updater.check(Trigger::Launch);
        updater.wait();
        assert_eq!(updater.notice().cloned(), available("0.9.1"));
    }

    // covers: S297, S316
    #[test]
    fn a_skipped_version_is_quiet_at_launch_offered_on_a_manual_check_and_a_newer_one_is_offered() {
        use crate::updater::flow::tests::FEED;
        let (mut updater, fetch) = updater("skip");
        updater.check(Trigger::Launch);
        updater.wait();
        assert!(matches!(
            updater.notice(),
            Some(UpdaterNotice::Available { .. })
        ));
        updater.press(UpdaterButton::SkipThisVersion);
        assert_eq!(updater.notice(), None);
        assert_eq!(
            updater.record(),
            record("0.9.0", UpdateRecordReason::Skipped).as_ref()
        );
        updater.check(Trigger::Launch);
        assert!(updater.wait().checked, "the appcast was read");
        assert_eq!(updater.notice(), None, "the launch check offers nothing");
        updater.check(Trigger::Manual);
        updater.wait();
        assert!(matches!(
            updater.notice(),
            Some(UpdaterNotice::Available { new, .. }) if new == "0.9.0"
        ));

        let feed = String::from_utf8(fetch.files[FEED].clone()).unwrap();
        let mut newer = MemoryFetch::default();
        newer
            .files
            .insert(FEED.to_owned(), feed.replace("0.9.0", "0.9.1").into_bytes());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while Arc::strong_count(&updater.env) > 1 {
            assert!(
                std::time::Instant::now() < deadline,
                "the check worker still holds its env"
            );
            std::thread::yield_now();
        }
        Arc::get_mut(&mut updater.env).unwrap().fetch = Arc::new(newer);
        updater.check(Trigger::Launch);
        assert!(updater.wait().record_changed);
        assert_eq!(updater.record(), None, "a higher version clears it");
        assert_eq!(
            updater.notice(),
            Some(&UpdaterNotice::Available {
                new: "0.9.1".to_owned(),
                running: "0.8.0".to_owned(),
                last: None,
            })
        );
    }

    // covers: S297, S316
    #[test]
    fn skipping_keeps_a_record_for_the_same_or_a_higher_version() {
        use UpdateRecordReason::{Blocked, FailedStart};
        for (stored, reason) in [
            ("0.9.0", Blocked),
            ("0.9.0", FailedStart),
            ("0.9.1", Blocked),
        ] {
            let (mut updater, _) = updater(&format!("skip-keeps-{stored}-{reason:?}"));
            updater.set_record(record(stored, reason));
            updater.check(Trigger::Manual);
            updater.wait();
            updater.press(UpdaterButton::SkipThisVersion);
            assert_eq!(updater.record(), record(stored, reason).as_ref());
            let same = stored == "0.9.0";
            updater.check(Trigger::Launch);
            updater.wait();
            // A record for a higher version leaves this one to S316's rule.
            assert_eq!(updater.notice().is_none(), same, "{stored} at launch");
            updater.check(Trigger::Manual);
            updater.wait();
            let last = same.then_some(reason);
            assert!(
                matches!(updater.notice(), Some(UpdaterNotice::Available { last: l, .. }) if *l == last),
                "{stored} {reason:?}: the manual check keeps the warning"
            );
        }
    }

    // covers: S305
    #[test]
    fn turning_the_switch_off_stops_the_launch_check_not_the_manual_one() {
        let (mut updater, fetch) = updater("switch-off");
        updater.launch_check(false, None, 1_800_000_000);
        assert_eq!(updater.work, Work::Idle);
        assert!(fetch.asked.lock().unwrap().is_empty());
        updater.check(Trigger::Manual);
        updater.wait();
        assert_eq!(fetch.asked.lock().unwrap().len(), 1);
        assert!(matches!(
            updater.notice(),
            Some(UpdaterNotice::Available { .. })
        ));
    }

    // covers: S305
    #[test]
    fn the_check_while_running_skips_a_swapped_process() {
        let mut updater = swapped("periodic-swapped", Arc::new(Never));
        updater.dismiss();
        let now = 1_800_000_000;
        updater.periodic_check(true, Some(now - 24 * 3600), now);
        assert_eq!(updater.notice(), None, "Restart Now stays dismissed");
        assert_eq!(updater.work, Work::Idle);
    }

    // covers: S305
    /// A version pulled from the feed after it was offered is no longer
    /// offered, nor installed by a Download still on screen.
    #[test]
    fn a_later_check_that_finds_no_update_withdraws_the_offered_one() {
        let (mut updater, fetch) = updater("withdrawn");
        let now = 1_800_000_000;
        updater.launch_check(true, None, now);
        updater.wait();
        assert!(matches!(
            updater.notice(),
            Some(UpdaterNotice::Available { .. })
        ));
        Arc::get_mut(&mut updater.env).unwrap().running = Version::parse("0.9.0").unwrap();
        updater.periodic_check(true, Some(now), now + 24 * 3600);
        updater.wait();
        assert_eq!(fetch.asked.lock().unwrap().len(), 2);
        assert_eq!(updater.notice(), None);
        updater.press(UpdaterButton::Download);
        assert_eq!(updater.work, Work::Idle);
        updater.set_notice(Some(UpdaterNotice::DownloadFailed));
        updater.periodic_check(true, Some(now), now + 48 * 3600);
        updater.wait();
        assert_eq!(
            updater.notice(),
            None,
            "its Try Again has nothing to install"
        );
    }

    #[test]
    fn the_check_while_running_waits_a_day_after_the_launch_check() {
        let (mut updater, fetch) = updater("periodic");
        let now = 1_800_000_000;
        updater.launch_check(true, None, now);
        updater.periodic_check(true, None, now);
        updater.wait();
        assert_eq!(fetch.asked.lock().unwrap().len(), 1);
        updater.dismiss();
        // As if the launch check had failed and stored no time.
        updater.periodic_check(true, None, now + 60);
        updater.periodic_check(true, Some(now), now + 23 * 3600);
        updater.periodic_check(false, Some(now), now + 24 * 3600);
        assert_eq!(updater.work, Work::Idle);
        updater.periodic_check(true, Some(now), now + 24 * 3600);
        updater.wait();
        assert_eq!(fetch.asked.lock().unwrap().len(), 2);
        assert!(matches!(
            updater.notice(),
            Some(UpdaterNotice::Available { .. })
        ));
    }

    // covers: S302, S306
    #[test]
    fn a_failed_install_reports_and_try_again_retries() {
        let mut f = fixture("try-again", false, Arc::new(RealFiles), DebugLog::default());
        // The held file below would otherwise sleep the real S315 backoff, 7.75 s.
        f.env.pause = Arc::new(files::Pause::counted(|_| {
            std::thread::sleep(std::time::Duration::from_millis(1))
        }));
        let mut updater = Updater::new(f.env);
        updater.check(Trigger::Manual);
        updater.wait();
        let exe = updater.env.install_dir.join(archive::EXE_NAME);
        std::fs::write(updater.env.install_dir.join("audiosync.exe.new"), b"").unwrap();
        {
            use std::os::windows::fs::OpenOptionsExt;
            let _held = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(1)
                .open(updater.env.install_dir.join("audiosync.exe.new"))
                .unwrap();
            updater.press(UpdaterButton::Download);
            updater.wait();
            assert_eq!(updater.notice(), Some(&UpdaterNotice::InUse));
            assert_eq!(
                updater.notice().unwrap().buttons(),
                [UpdaterButton::TryAgain]
            );
        }
        updater.press(UpdaterButton::TryAgain);
        updater.wait();
        assert!(matches!(
            updater.notice(),
            Some(UpdaterNotice::Installed { .. })
        ));
        assert!(std::fs::read(exe).unwrap().ends_with(b"new exe"));
    }

    /// Real files, except that `audiosync.exe.new` is gone before step 4
    /// every time, with no error that names Windows security.
    struct NewVanishes;

    impl crate::updater::files::Files for NewVanishes {
        fn create(
            &self,
            path: &Path,
            exclusive: bool,
        ) -> std::io::Result<Box<dyn crate::updater::files::Sink>> {
            RealFiles.create(path, exclusive)
        }
        fn remove(&self, path: &Path) -> std::io::Result<()> {
            RealFiles.remove(path)
        }
        fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
            if to
                .file_name()
                .is_some_and(|name| name == "audiosync.exe.bak")
            {
                std::fs::remove_file(from.with_file_name("audiosync.exe.new"))?;
            }
            RealFiles.rename(from, to)
        }
        fn replace(&self, from: &Path, to: &Path) -> std::io::Result<()> {
            RealFiles.replace(from, to)
        }
    }

    // covers: S302, S315, S316
    #[test]
    fn a_new_exe_that_vanishes_on_two_tries_is_blocked() {
        let f = fixture(
            "new-vanishes",
            false,
            Arc::new(NewVanishes),
            DebugLog::default(),
        );
        let mut updater = Updater::new(f.env);
        updater.check(Trigger::Manual);
        updater.wait();
        updater.press(UpdaterButton::Download);
        updater.wait();
        assert_eq!(updater.notice(), Some(&UpdaterNotice::InUse));
        assert_eq!(updater.record(), None);
        updater.press(UpdaterButton::TryAgain);
        let polled = updater.wait();
        assert_eq!(updater.notice(), Some(&UpdaterNotice::Blocked));
        assert!(polled.record_changed);
        assert_eq!(
            updater.record(),
            record("0.9.0", UpdateRecordReason::Blocked).as_ref()
        );
        assert_eq!(folder(&updater), old_folder());
    }

    /// A new version that signals its start at once.
    struct Signals;

    impl relaunch::Launch for Signals {
        fn start(&self, _: &Path, _: std::time::Duration) -> Start {
            Start::Signalled { pid: 1 }
        }
    }

    /// Runs a stand-in for the new exe through the real wait for its signal.
    struct StandIn {
        command: fn() -> std::process::Command,
        old: u32,
    }

    impl relaunch::Launch for StandIn {
        fn start(&self, _: &Path, wait: std::time::Duration) -> Start {
            relaunch::start_and_wait(&mut (self.command)(), self.old, wait)
        }
    }

    /// A launch the test expects never to run.
    struct Never;

    impl relaunch::Launch for Never {
        fn start(&self, _: &Path, _: std::time::Duration) -> Start {
            panic!("nothing starts");
        }
    }

    /// An updater that has swapped 0.9.0 in and offers Restart Now.
    fn swapped(name: &str, launch: Arc<dyn relaunch::Launch>) -> Updater {
        let (mut updater, _) = updater(name);
        Arc::get_mut(&mut updater.env).unwrap().launch = launch;
        updater.check(Trigger::Manual);
        updater.wait();
        updater.press(UpdaterButton::Download);
        updater.wait();
        assert!(matches!(
            updater.notice(),
            Some(UpdaterNotice::Installed { .. })
        ));
        updater
    }

    /// [`swapped`], then Windows security removed the installed exe, whose
    /// path comes along.
    pub(crate) fn swapped_exe_gone(name: &str) -> (Updater, PathBuf) {
        let updater = swapped(name, Arc::new(Never));
        let exe = updater.env.install_dir.join(archive::EXE_NAME);
        std::fs::remove_file(&exe).unwrap();
        (updater, exe)
    }

    fn folder(updater: &Updater) -> Vec<(String, Vec<u8>)> {
        let mut names: Vec<(String, Vec<u8>)> = std::fs::read_dir(&updater.env.install_dir)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                (
                    entry.file_name().to_string_lossy().into_owned(),
                    std::fs::read(entry.path()).unwrap(),
                )
            })
            .collect();
        names.sort();
        names
    }

    fn old_folder() -> Vec<(String, Vec<u8>)> {
        vec![(archive::EXE_NAME.to_owned(), b"old exe".to_vec())]
    }

    fn record(version: &str, reason: UpdateRecordReason) -> Option<UpdateRecord> {
        Some(UpdateRecord {
            version: version.to_owned(),
            reason,
        })
    }

    // covers: S303, S314, S316
    #[test]
    fn a_new_exe_that_exits_or_never_signals_is_ended_and_the_bak_restored() {
        let exits = || {
            let mut command = std::process::Command::new("cmd.exe");
            command.args(["/c", "exit", "1"]);
            command
        };
        let silent = || relaunch::tests::sleeper(30);
        for (case, command, n) in [
            ("exits", exits as fn() -> std::process::Command, 4),
            ("silent", silent as fn() -> std::process::Command, 5),
        ] {
            let old = relaunch::tests::made_up_old(n);
            let mut updater = swapped(
                &format!("no-start-{case}"),
                Arc::new(StandIn { command, old }),
            );
            let pressed = std::time::Instant::now();
            assert_eq!(updater.press(UpdaterButton::RestartNow), Action::Nothing);
            assert!(
                pressed.elapsed() < std::time::Duration::from_millis(200),
                "{case}: the wait runs on the worker, so streaming goes on"
            );
            let polled = updater.wait();
            assert!(!polled.quit, "{case}");
            assert!(polled.record_changed, "{case}");
            assert_eq!(
                updater.notice(),
                Some(&UpdaterNotice::RelaunchFailed),
                "{case}"
            );
            assert_eq!(folder(&updater), old_folder(), "{case}");
            assert_eq!(
                updater.record(),
                record("0.9.0", UpdateRecordReason::FailedStart).as_ref(),
                "{case}"
            );
        }
    }

    // covers: S303, S315
    #[test]
    fn a_new_exe_gone_before_the_restart_restores_the_bak() {
        let mut updater = swapped("gone-before-restart", Arc::new(Never));
        std::fs::remove_file(updater.env.install_dir.join(archive::EXE_NAME)).unwrap();
        assert_eq!(updater.press(UpdaterButton::RestartNow), Action::Nothing);
        let polled = updater.wait();
        assert!(!polled.quit);
        assert_eq!(updater.notice(), Some(&UpdaterNotice::Blocked));
        assert_eq!(folder(&updater), old_folder());
        assert_eq!(
            updater.record(),
            record("0.9.0", UpdateRecordReason::Blocked).as_ref()
        );
    }

    // covers: S315
    #[test]
    fn quitting_after_a_swap_whose_exe_is_gone_renames_the_bak_back() {
        let mut kept = swapped("quit-exe-kept", Arc::new(Never));
        let before = folder(&kept);
        assert!(!kept.at_quit(), "an exe still there changes nothing");
        assert_eq!(folder(&kept), before);

        let mut updater = swapped("quit-exe-gone", Arc::new(Never));
        std::fs::remove_file(updater.env.install_dir.join(archive::EXE_NAME)).unwrap();
        assert!(updater.at_quit());
        assert_eq!(folder(&updater), old_folder());
        assert_eq!(
            updater.record(),
            record("0.9.0", UpdateRecordReason::Blocked).as_ref()
        );
    }

    // covers: S316
    #[test]
    fn a_failed_or_blocked_version_is_skipped_at_launch_offered_on_a_manual_check_and_cleared_by_a_newer_one()
     {
        for reason in [UpdateRecordReason::Blocked, UpdateRecordReason::FailedStart] {
            let (mut updater, _) = updater(&format!("record-{reason:?}"));
            updater.set_record(record("0.9.0", reason));
            updater.check(Trigger::Launch);
            let polled = updater.wait();
            assert!(polled.checked, "the appcast was read");
            assert_eq!(updater.notice(), None, "the launch check offers nothing");
            updater.check(Trigger::Manual);
            updater.wait();
            assert_eq!(
                updater.notice(),
                Some(&UpdaterNotice::Available {
                    new: "0.9.0".to_owned(),
                    running: "0.8.0".to_owned(),
                    last: Some(reason),
                })
            );
            assert_eq!(updater.record(), record("0.9.0", reason).as_ref());
            updater.press(UpdaterButton::Download);
            let polled = updater.wait();
            assert!(polled.record_changed);
            assert_eq!(updater.record(), None, "a completed install clears it");
        }

        let (mut updater, _) = updater("record-older");
        updater.set_record(record("0.8.5", UpdateRecordReason::Blocked));
        updater.check(Trigger::Launch);
        let polled = updater.wait();
        assert!(polled.record_changed);
        assert_eq!(updater.record(), None, "a higher version clears it");
        assert!(matches!(
            updater.notice(),
            Some(UpdaterNotice::Available { last: None, .. })
        ));

        // A bad signature stores nothing, so the next due check offers it.
        let f = fixture(
            "record-bad-signature",
            true,
            Arc::new(RealFiles),
            DebugLog::default(),
        );
        let mut updater = Updater::new(f.env);
        updater.check(Trigger::Launch);
        updater.wait();
        updater.press(UpdaterButton::Download);
        let polled = updater.wait();
        assert_eq!(updater.notice(), Some(&UpdaterNotice::BadSignature));
        assert!(!polled.record_changed);
        assert_eq!(updater.record(), None);
    }

    // covers: S315, S316
    #[test]
    fn a_download_that_vanishes_before_its_check_is_reported_as_blocked() {
        /// Real files, except that the finished download is gone before
        /// its check reads it.
        struct Vanishing;
        impl crate::updater::files::Files for Vanishing {
            fn create(
                &self,
                path: &Path,
                exclusive: bool,
            ) -> std::io::Result<Box<dyn crate::updater::files::Sink>> {
                RealFiles.create(path, exclusive)
            }
            fn remove(&self, path: &Path) -> std::io::Result<()> {
                RealFiles.remove(path)
            }
            fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
                RealFiles.rename(from, to)
            }
            fn replace(&self, from: &Path, to: &Path) -> std::io::Result<()> {
                RealFiles.replace(from, to)
            }
            fn open(&self, path: &Path) -> std::io::Result<std::fs::File> {
                if path.file_name().is_some_and(|name| name == "update.zip") {
                    let _ = std::fs::remove_file(path);
                }
                std::fs::File::open(path)
            }
        }
        let f = fixture("vanishing", false, Arc::new(Vanishing), DebugLog::default());
        let temp_root = f.env.temp_root.clone();
        let mut updater = Updater::new(f.env);
        updater.check(Trigger::Manual);
        updater.wait();
        updater.press(UpdaterButton::Download);
        let polled = updater.wait();
        assert_eq!(updater.notice(), Some(&UpdaterNotice::Blocked));
        assert!(polled.record_changed);
        assert_eq!(
            updater.record(),
            record("0.9.0", UpdateRecordReason::Blocked).as_ref()
        );
        assert_eq!(folder(&updater), old_folder());
        assert_eq!(std::fs::read_dir(temp_root).unwrap().count(), 0);
    }

    /// Real files, except that moving a `.bak` over `audiosync.exe` meets a
    /// sharing violation `locked` times, as while Defender still scans the
    /// new exe, and each try records the thread it ran on.
    struct Scanned {
        locked: Mutex<u32>,
        threads: Mutex<Vec<Option<String>>>,
    }

    impl crate::updater::files::Files for Scanned {
        fn create(
            &self,
            path: &Path,
            exclusive: bool,
        ) -> std::io::Result<Box<dyn crate::updater::files::Sink>> {
            RealFiles.create(path, exclusive)
        }
        fn remove(&self, path: &Path) -> std::io::Result<()> {
            RealFiles.remove(path)
        }
        fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
            RealFiles.rename(from, to)
        }
        fn replace(&self, from: &Path, to: &Path) -> std::io::Result<()> {
            if to.file_name().is_some_and(|name| name == archive::EXE_NAME) {
                self.threads
                    .lock()
                    .unwrap()
                    .push(std::thread::current().name().map(str::to_owned));
                let mut locked = self.locked.lock().unwrap();
                if *locked > 0 {
                    *locked -= 1;
                    return Err(std::io::Error::from_raw_os_error(32));
                }
            }
            RealFiles.replace(from, to)
        }
    }

    /// A new version that ends before its start signal.
    struct Exits;

    impl relaunch::Launch for Exits {
        fn start(&self, _: &Path, _: std::time::Duration) -> Start {
            Start::Exited {
                pid: 1,
                code: Some(1),
            }
        }
    }

    // covers: S303, S315
    #[test]
    fn a_new_exe_still_scanned_after_a_failed_restart_is_replaced_on_a_retry() {
        let files = Arc::new(Scanned {
            locked: Mutex::new(2),
            threads: Mutex::new(Vec::new()),
        });
        let waits = Arc::new(Mutex::new(Vec::new()));
        let mut f = fixture(
            "scanned-after-restart",
            false,
            files.clone(),
            DebugLog::default(),
        );
        let counted = waits.clone();
        f.env.pause = Arc::new(files::Pause::counted(move |wait| {
            counted.lock().unwrap().push(wait);
        }));
        f.env.launch = Arc::new(Exits);
        let mut updater = Updater::new(f.env);
        updater.check(Trigger::Manual);
        updater.wait();
        updater.press(UpdaterButton::Download);
        updater.wait();
        assert!(matches!(
            updater.notice(),
            Some(UpdaterNotice::Installed { .. })
        ));

        assert_eq!(updater.press(UpdaterButton::RestartNow), Action::Nothing);
        let polled = updater.wait();
        assert!(!polled.quit);
        assert_eq!(updater.notice(), Some(&UpdaterNotice::RelaunchFailed));
        assert_eq!(folder(&updater), old_folder());
        assert_eq!(
            *waits.lock().unwrap(),
            [
                std::time::Duration::from_millis(250),
                std::time::Duration::from_millis(500)
            ]
        );
        let threads = files.threads.lock().unwrap();
        assert_eq!(threads.len(), 3, "two locked tries, then the move");
        assert!(
            threads
                .iter()
                .all(|name| name.as_deref() == Some("audiosync-updater")),
            "the undo runs on the worker, never on the UI thread: {threads:?}"
        );
    }

    /// An updater with `files` and the counting `sleep` that has swapped
    /// 0.9.0 in and offers Restart Now, which a new version that exits
    /// before its signal answers.
    fn swapped_with(
        name: &str,
        files: Arc<dyn crate::updater::files::Files>,
        sleep: impl Fn(std::time::Duration) + Send + Sync + 'static,
    ) -> Updater {
        let mut f = fixture(name, false, files, DebugLog::default());
        f.env.pause = Arc::new(files::Pause::counted(sleep));
        f.env.launch = Arc::new(Exits);
        let mut updater = Updater::new(f.env);
        updater.check(Trigger::Manual);
        updater.wait();
        updater.press(UpdaterButton::Download);
        updater.wait();
        assert!(matches!(
            updater.notice(),
            Some(UpdaterNotice::Installed { .. })
        ));
        updater
    }

    // covers: S303, S315
    #[test]
    fn a_quit_during_the_undo_of_a_failed_restart_waits_for_it_and_keeps_the_record() {
        let files = Arc::new(Scanned {
            locked: Mutex::new(3),
            threads: Mutex::new(Vec::new()),
        });
        let (entered_sender, entered) = mpsc::channel();
        let (release, gate) = mpsc::channel::<()>();
        let (entered_sender, gate) = (Mutex::new(entered_sender), Mutex::new(gate));
        let mut updater = swapped_with("quit-during-undo", files, move |_| {
            let _ = entered_sender.lock().unwrap().send(());
            let _ = gate.lock().unwrap().recv();
        });
        assert_eq!(updater.press(UpdaterButton::RestartNow), Action::Nothing);
        entered
            .recv_timeout(std::time::Duration::from_secs(20))
            .expect("the undo waits to retry the locked exe");
        drop(release);
        assert!(updater.at_quit(), "the quit stores the record");
        assert_eq!(
            updater.record(),
            record("0.9.0", UpdateRecordReason::FailedStart).as_ref()
        );
        assert_eq!(folder(&updater), old_folder());
    }

    /// Real files, except that renaming a `.bak` back always meets a
    /// sharing violation.
    struct LockedBaks;

    impl crate::updater::files::Files for LockedBaks {
        fn create(
            &self,
            path: &Path,
            exclusive: bool,
        ) -> std::io::Result<Box<dyn crate::updater::files::Sink>> {
            RealFiles.create(path, exclusive)
        }
        fn remove(&self, path: &Path) -> std::io::Result<()> {
            RealFiles.remove(path)
        }
        fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
            if from.extension().is_some_and(|extension| extension == "bak") {
                return Err(std::io::Error::from_raw_os_error(32));
            }
            RealFiles.rename(from, to)
        }
        fn replace(&self, from: &Path, to: &Path) -> std::io::Result<()> {
            self.rename(from, to)
        }
    }

    /// [`swapped_exe_gone`] whose `.bak` can't be renamed back.
    pub(crate) fn swapped_exe_gone_bak_held(name: &str) -> Updater {
        let updater = swapped_with(name, Arc::new(LockedBaks), |_| {});
        std::fs::remove_file(updater.env.install_dir.join(archive::EXE_NAME)).unwrap();
        updater
    }

    // covers: S315
    #[test]
    fn the_undo_at_quit_spends_at_most_two_seconds_on_lock_retries() {
        let waits = Arc::new(Mutex::new(Vec::new()));
        let counted = waits.clone();
        let mut updater = swapped_with("quit-retry-budget", Arc::new(LockedBaks), move |wait| {
            counted.lock().unwrap().push(wait);
        });
        std::fs::remove_file(updater.env.install_dir.join(archive::EXE_NAME)).unwrap();
        assert!(updater.at_quit());
        let spent: std::time::Duration = waits.lock().unwrap().iter().sum();
        assert!(
            spent <= std::time::Duration::from_secs(2),
            "one budget for the whole undo at quit, {spent:?}"
        );
        assert_eq!(
            updater.record(),
            record("0.9.0", UpdateRecordReason::Blocked).as_ref()
        );
    }

    // covers: S303, S316
    #[test]
    fn a_quit_right_after_the_undo_still_finds_its_result() {
        let (released_sender, released) = mpsc::channel();
        let (release, gate) = mpsc::channel::<()>();
        let (released_sender, gate) = (Mutex::new(released_sender), Mutex::new(gate));
        let mut updater = swapped_with("quit-after-undo", Arc::new(RealFiles), |_| {});
        updater.after_undo = Some(Arc::new(move || {
            let _ = released_sender.lock().unwrap().send(());
            let _ = gate
                .lock()
                .unwrap()
                .recv_timeout(std::time::Duration::from_secs(20));
        }));
        assert_eq!(updater.press(UpdaterButton::RestartNow), Action::Nothing);
        released
            .recv_timeout(std::time::Duration::from_secs(20))
            .expect("the worker finished its undo");
        let changed = updater.at_quit();
        drop(release);
        assert!(changed, "the undo's result is there once its guard is free");
        assert_eq!(
            updater.record(),
            record("0.9.0", UpdateRecordReason::FailedStart).as_ref()
        );
        assert_eq!(folder(&updater), old_folder());
    }

    /// Real files, except that moving `audiosync.exe.new` meets a sharing
    /// violation, as while Defender scans it: always, or with `then_removed`
    /// once, after which Defender removes the exe moved into place.
    #[derive(Default)]
    struct ScannedNew {
        then_removed: bool,
        tried: AtomicBool,
    }

    impl crate::updater::files::Files for ScannedNew {
        fn create(
            &self,
            path: &Path,
            exclusive: bool,
        ) -> std::io::Result<Box<dyn crate::updater::files::Sink>> {
            RealFiles.create(path, exclusive)
        }
        fn remove(&self, path: &Path) -> std::io::Result<()> {
            RealFiles.remove(path)
        }
        fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
            if !from
                .file_name()
                .is_some_and(|name| name == "audiosync.exe.new")
            {
                return RealFiles.rename(from, to);
            }
            if !self.then_removed || !self.tried.swap(true, Ordering::Relaxed) {
                return Err(std::io::Error::from_raw_os_error(32));
            }
            RealFiles.rename(from, to)?;
            if from == to {
                return Ok(());
            }
            RealFiles.remove(to)
        }
        fn replace(&self, from: &Path, to: &Path) -> std::io::Result<()> {
            RealFiles.replace(from, to)
        }
    }

    /// Install Update over `files`, then a quit during the swap's first
    /// retry wait; the updater and what the quit returned.
    fn quit_during_swap(name: &str, files: ScannedNew) -> (Updater, bool) {
        let (entered_sender, entered) = mpsc::channel();
        let (release, gate) = mpsc::channel::<()>();
        let (entered_sender, gate) = (Mutex::new(entered_sender), Mutex::new(gate));
        let first = AtomicBool::new(true);
        let mut f = fixture(name, false, Arc::new(files), DebugLog::default());
        f.env.pause = Arc::new(files::Pause::counted(move |_| {
            if first.swap(false, Ordering::Relaxed) {
                let _ = entered_sender.lock().unwrap().send(());
                let _ = gate.lock().unwrap().recv();
            } else {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }));
        let mut updater = Updater::new(f.env);
        updater.check(Trigger::Manual);
        updater.wait();
        updater.press(UpdaterButton::Download);
        entered
            .recv_timeout(std::time::Duration::from_secs(20))
            .expect("the swap waits to retry");
        drop(release);
        let changed = updater.at_quit();
        (updater, changed)
    }

    // covers: S301, S315
    #[test]
    fn a_quit_while_the_swap_waits_for_a_scan_leaves_an_exe_in_place() {
        let (updater, _) = quit_during_swap("quit-during-swap", ScannedNew::default());
        assert_eq!(
            std::fs::read(updater.env.install_dir.join(archive::EXE_NAME)).ok(),
            Some(b"old exe".to_vec()),
            "the old exe is in place as the quit goes on"
        );
    }

    // covers: S301, S315
    #[test]
    fn a_swap_that_ends_during_the_quit_still_gets_the_removed_exe_check() {
        let files = ScannedNew {
            then_removed: true,
            ..ScannedNew::default()
        };
        let (updater, changed) = quit_during_swap("swap-ends-in-quit", files);
        assert!(changed, "the quit stores the record");
        assert_eq!(
            updater.record(),
            record("0.9.0", UpdateRecordReason::Blocked).as_ref()
        );
        assert_eq!(folder(&updater), old_folder());
    }

    // covers: S301, S315
    #[test]
    fn a_swap_that_ended_unpolled_before_the_quit_still_gets_the_removed_exe_check() {
        let (mut updater, _) = updater("swap-ended-unpolled");
        updater.check(Trigger::Manual);
        updater.wait();
        updater.press(UpdaterButton::Download);
        // The worker drops its `env` once its result is sent.
        while Arc::strong_count(&updater.env) > 1 {
            std::thread::yield_now();
        }
        std::fs::remove_file(updater.env.install_dir.join(archive::EXE_NAME)).unwrap();
        assert!(updater.at_quit(), "the quit stores the record");
        assert_eq!(
            updater.record(),
            record("0.9.0", UpdateRecordReason::Blocked).as_ref()
        );
        assert_eq!(folder(&updater), old_folder());
    }
}
