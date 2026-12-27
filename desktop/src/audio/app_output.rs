//! Moving one captured app's own output to a silent endpoint while it
//! streams (S471), so that app goes quiet on the PC while the system default
//! and every other app stay where they are. Process loopback keeps taking the
//! app in at full level on the silent endpoint (hardware test 2), whereas a
//! muted session gives it silence (hardware test 1).
//!
//! Windows keeps this per-app choice per executable and across restarts, so
//! the app's earlier choice goes to a restore record before the first change
//! and comes back per app; nothing here ever clears every app's choice. The
//! decisions run over the [`AppEndpoints`] and [`AppRecordStore`] seams,
//! which tests drive with fakes.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::default_output::{ROLES, Role};

/// The first build with process loopback, below which nothing is redirected.
pub const PROCESS_LOOPBACK_BUILD: u32 = 20_348;
/// From this build the per-app interface has its later IID; both variants
/// take the device as an HSTRING.
pub const LATER_INTERFACE_BUILD: u32 = 21_390;

/// The per-app interface's variant for an OS build.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Variant {
    Earlier,
    Later,
}

/// The variant to use on `build`, or `None` when the build is too old to
/// redirect at all.
pub fn variant(build: u32) -> Option<Variant> {
    match build {
        ..PROCESS_LOOPBACK_BUILD => None,
        PROCESS_LOOPBACK_BUILD..LATER_INTERFACE_BUILD => Some(Variant::Earlier),
        _ => Some(Variant::Later),
    }
}

/// A render endpoint ID in the device-interface form the per-app calls take
/// and return.
pub fn render_interface(endpoint_id: &str) -> String {
    format!(r"\\?\SWD#MMDEVAPI#{endpoint_id}#{{e6327cad-dcec-4949-ae8a-991e976a79d2}}")
}

/// Moves `process`'s app to `target` for every role: `None` once it moved,
/// else whether the roles already moved were undone back to `previous`.
fn applied(
    endpoints: &mut dyn AppEndpoints,
    process: &Process,
    previous: &Previous,
    target: &str,
    lines: &mut Vec<String>,
) -> Option<bool> {
    let exe = &process.exe;
    let failed = ROLES.iter().enumerate().find_map(|(done, &role)| {
        moved(endpoints, process.pid, role, target)
            .err()
            .map(|error| (done, role, error))
    });
    let Some((done, role, error)) = failed else {
        lines.push(format!("app output: {exe} moved to {target}"));
        return None;
    };
    lines.push(format!(
        "app output: {exe} not moved, {role:?} failed: {error}"
    ));
    Some(
        ROLES[..done]
            .iter()
            .all(|&role| moved(endpoints, process.pid, role, previous.get(role)).is_ok()),
    )
}

/// Sets `role` for `pid`'s app and reads it back: a success code alone
/// doesn't prove the change.
fn moved(
    endpoints: &mut dyn AppEndpoints,
    pid: u32,
    role: Role,
    device: &str,
) -> Result<(), String> {
    endpoints.set_app_default(pid, role, device)?;
    match endpoints.app_default(pid, role)? {
        now if now == device => Ok(()),
        now => Err(format!(
            "the call succeeded but the app's output reads {now:?}"
        )),
    }
}

/// One app's own output per role before the redirect; empty is "Default".
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Previous {
    pub exe: String,
    /// The executable's full path; empty in a record written before it, or
    /// where it couldn't be read.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub path: String,
    pub console: String,
    pub multimedia: String,
    /// The endpoint this app was moved to, so a later stream with another
    /// endpoint still restores it; empty in a record written before it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub target: String,
    /// When the move was recorded, in seconds since 1970; 0 in a record
    /// written before it.
    #[serde(default)]
    pub recorded: u64,
}

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// How long S474's guard waits for a closed app after its move.
const WAIT_SECS: u64 = 30 * 24 * 60 * 60;

impl Previous {
    pub fn awaited(&self) -> bool {
        now_secs().saturating_sub(self.recorded) < WAIT_SECS
    }

    /// Whether the app was uninstalled: its file is gone from a drive that
    /// is there. A Store app's update replaces its folder, so it never counts.
    pub fn uninstalled(&self) -> bool {
        let path = Path::new(&self.path);
        matches!(path.try_exists(), Ok(false))
            && path.ancestors().last().is_some_and(Path::exists)
            && !self.path.to_ascii_lowercase().contains(r"\windowsapps\")
    }

    /// Whether `process` runs this app: the recorded executable, or where
    /// either path isn't known or an update replaced it, one with its file
    /// name.
    pub fn runs_as(&self, process: &Process) -> bool {
        self.exe == process.exe
            && (self.path.is_empty()
                || process.path.is_empty()
                || self.path.eq_ignore_ascii_case(&process.path)
                || !Path::new(&self.path).exists())
    }

    fn moved_to<'a>(&'a self, shared: &'a str) -> &'a str {
        if self.target.is_empty() {
            shared
        } else {
            &self.target
        }
    }

    fn get(&self, role: Role) -> &str {
        match role {
            Role::Console => &self.console,
            Role::Multimedia => &self.multimedia,
        }
    }
}

/// What a restore needs: the silent endpoint in device-interface form and
/// each redirected app's earlier choice.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppRecord {
    pub silent: String,
    pub apps: Vec<Previous>,
    /// The device interface the apps in `calls` are pinned to: the default
    /// output before S469's switch (S486).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub original: String,
    /// Each app listening to a microphone pinned to `original`, with its
    /// earlier choice (S486).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub calls: Vec<Previous>,
}

/// Which of a record's lists a move goes to.
#[derive(Clone, Copy)]
enum List {
    Apps,
    Calls,
}

impl AppRecord {
    fn list(&mut self, list: List) -> (&mut String, &mut Vec<Previous>) {
        match list {
            List::Apps => (&mut self.silent, &mut self.apps),
            List::Calls => (&mut self.original, &mut self.calls),
        }
    }
}

/// A running process of the captured tree, or one a restore can reach its
/// executable through.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Process {
    pub pid: u32,
    pub exe: String,
    /// Its full path, empty where it can't be read.
    pub path: String,
}

/// Windows' per-app output, reached through one of the app's processes.
pub trait AppEndpoints: Send {
    /// The app's own output for `role` in device-interface form; empty when
    /// it follows the default.
    fn app_default(&mut self, pid: u32, role: Role) -> Result<String, String>;
    /// Sets the app's own output for `role`; empty puts it back on the
    /// default.
    fn set_app_default(&mut self, pid: u32, role: Role, device: &str) -> Result<(), String>;
}

/// Where the restore record lives: the settings file.
pub trait AppRecordStore: Send {
    fn load(&mut self) -> Result<Option<AppRecord>, String>;
    /// Writes `record`, or deletes the one there with `None`.
    fn save(&mut self, record: Option<&AppRecord>) -> Result<(), String>;
}

/// The redirect across a stream, and the record as on disk.
#[derive(Debug, Default)]
pub struct AppRedirect {
    record: Option<AppRecord>,
    /// Calls recorded whose pin Windows refused: a retry tries the set
    /// alone, with no second write of the record (S510).
    unapplied: Vec<String>,
    /// The launch couldn't read the store, so a record may wait in it.
    unread: bool,
    /// Apps of a record taken over by [`Self::adopt`], until each reads the
    /// endpoint it was moved to: the user may have moved one since.
    taken_over: Vec<String>,
}

impl AppRedirect {
    /// The record the settings file holds.
    pub fn record(&self) -> Option<&AppRecord> {
        self.record.as_ref()
    }

    /// Whether the launch's restore couldn't read the store (S212).
    pub fn unread(&self) -> bool {
        self.unread
    }

    /// Takes in a record the launch couldn't read and leaves its apps where
    /// they are, so no move writes over it (S212, S471).
    pub fn adopt(&mut self, store: &mut dyn AppRecordStore) -> Result<(), String> {
        if self.unread {
            self.record = store.load()?;
            self.unread = false;
            let recorded = self
                .record
                .iter()
                .flat_map(|r| r.apps.iter().chain(&r.calls));
            self.taken_over = recorded.map(|app| app.exe.clone()).collect();
        }
        Ok(())
    }

    /// Whether `process`'s app was taken over and no longer has `target` for
    /// every role; one that can't be read yet is asked again.
    fn left(&mut self, endpoints: &mut dyn AppEndpoints, process: &Process, target: &str) -> bool {
        if !self.taken_over.contains(&process.exe) {
            return false;
        }
        let reads = ROLES.map(|role| endpoints.app_default(process.pid, role));
        if reads.iter().all(|now| now.as_deref() == Ok(target)) {
            self.taken_over.retain(|exe| *exe != process.exe);
        }
        reads.iter().flatten().any(|now| now != target)
    }

    /// Moves every app in `processes` not moved yet to `silent_endpoint`,
    /// for the console and multimedia roles.
    pub fn redirect(
        &mut self,
        endpoints: &mut dyn AppEndpoints,
        store: &mut dyn AppRecordStore,
        silent_endpoint: &str,
        processes: &[Process],
    ) -> Vec<String> {
        self.move_to(endpoints, store, List::Apps, silent_endpoint, processes)
    }

    /// Pins each app in `processes` not pinned yet to `original`, the
    /// default output before S469's switch, while it listens to a
    /// microphone (S486).
    pub fn pin(
        &mut self,
        endpoints: &mut dyn AppEndpoints,
        store: &mut dyn AppRecordStore,
        original: &str,
        processes: &[Process],
    ) -> Vec<String> {
        self.move_to(endpoints, store, List::Calls, original, processes)
    }

    /// Whether `exe` is pinned to `original` itself, not to an earlier
    /// stream's default.
    pub fn pinned_to(&self, exe: &str, original: &str) -> bool {
        let target = render_interface(original);
        !self.unapplied.iter().any(|app| app == exe)
            && !self.taken_over.iter().any(|app| app == exe)
            && self.record.as_ref().is_some_and(|record| {
                record
                    .calls
                    .iter()
                    .any(|app| app.exe == exe && app.moved_to(&record.original) == target)
            })
    }

    /// Whether `exe` is pinned and followed the default before (S486).
    pub fn followed_default(&self, exe: &str) -> bool {
        let mut calls = self.record.iter().flat_map(|record| &record.calls);
        calls.any(|app| app.exe == exe && app.console.is_empty() && app.multimedia.is_empty())
    }

    /// Drops the pin of `process`'s app when no role reads the pinned target
    /// any more and one reads a real endpoint other than `silent`, since the
    /// user moved it during the call, and says so; `None` otherwise, as for
    /// "Default", which Windows leaves when the target goes (S509).
    pub fn release(
        &mut self,
        endpoints: &mut dyn AppEndpoints,
        store: &mut dyn AppRecordStore,
        process: &Process,
        silent: &str,
    ) -> Option<Vec<String>> {
        let mut record = self.record.clone()?;
        let original = record.original.clone();
        let at = record
            .calls
            .iter()
            .position(|app| app.runs_as(process) && !self.unapplied.contains(&app.exe))?;
        let target = record.calls[at].moved_to(&original).to_owned();
        let silent = render_interface(silent);
        let mut reads = Vec::new();
        for role in ROLES {
            reads.push(endpoints.app_default(process.pid, role).ok()?);
        }
        let chosen = |now: &String| !now.is_empty() && *now != silent;
        if reads.contains(&target) || !reads.iter().any(chosen) {
            return None;
        }
        record.calls.remove(at);
        let mut lines = vec![format!(
            "app output: {} was moved during its call, so its pin is dropped",
            process.exe
        )];
        if let Err(error) = self.save(store, &record) {
            lines.push(format!(
                "app output: the restore record couldn't be written: {error}"
            ));
        }
        Some(lines)
    }

    /// Whether neither role of `process`'s app reads one of the `audible`
    /// outputs, so Windows plays it on the default: the output it was moved
    /// to is gone, and the next [`Self::pin`] sets it again (S509).
    pub fn lost(
        &mut self,
        endpoints: &mut dyn AppEndpoints,
        process: &Process,
        audible: &[String],
    ) -> bool {
        let lost = ROLES.iter().all(|&role| {
            endpoints
                .app_default(process.pid, role)
                .is_ok_and(|now| !audible.contains(&now))
        });
        let mut calls = self.record.iter().flat_map(|record| &record.calls);
        if lost
            && let Some(app) = calls.find(|app| app.runs_as(process))
            && !self.unapplied.contains(&app.exe)
        {
            self.unapplied.push(app.exe.clone());
        }
        lost
    }

    /// The first endpoint an app was moved to that isn't `silent` (S471).
    pub fn stale_silent(&self, silent: Option<&str>) -> Option<String> {
        let record = self.record.as_ref()?;
        let current = silent.map(render_interface);
        record
            .apps
            .iter()
            .map(|app| app.moved_to(&record.silent))
            .find(|was| current.as_deref() != Some(*was))
            .map(str::to_owned)
    }

    /// Puts back each app moved to another endpoint than `silent`.
    pub fn put_back_stale(
        &mut self,
        endpoints: &mut dyn AppEndpoints,
        store: &mut dyn AppRecordStore,
        silent: &str,
        running: &[Process],
    ) -> Vec<String> {
        let Some(mut record) = self.record.clone() else {
            return Vec::new();
        };
        let current = render_interface(silent);
        let shared = record.silent.clone();
        let mut lines = Vec::new();
        record.apps.retain(|app| {
            let was = app.moved_to(&shared);
            was == current || put_back(endpoints, app, was, running, &mut lines)
        });
        if let Err(error) = self.save(store, &record) {
            lines.push(format!(
                "app output: the restore record couldn't be written: {error}"
            ));
        }
        lines
    }

    fn move_to(
        &mut self,
        endpoints: &mut dyn AppEndpoints,
        store: &mut dyn AppRecordStore,
        list: List,
        endpoint: &str,
        processes: &[Process],
    ) -> Vec<String> {
        if let Err(error) = self.adopt(store) {
            let line = |process: &Process| {
                let exe = &process.exe;
                format!("app output: {exe} not moved, the restore record couldn't be read: {error}")
            };
            return processes.iter().map(line).collect();
        }
        let mut record = self.record.clone().unwrap_or_default();
        let target = render_interface(endpoint);
        let (shared, apps) = record.list(list);
        if apps.is_empty() {
            *shared = target.clone();
        }
        let shared = shared.clone();
        let mut lines = Vec::new();
        for process in processes {
            let apps = &record.list(list).1;
            if let Some(at) = apps.iter().position(|app| app.runs_as(process)) {
                // Recorded by an earlier stream with another endpoint: put
                // back from there, then moved to this stream's endpoint.
                let app = apps[at].clone();
                let was = app.moved_to(&shared);
                if matches!(list, List::Calls) && was == target && self.unapplied.contains(&app.exe)
                {
                    if applied(endpoints, process, &app, &target, &mut lines).is_none() {
                        self.unapplied.retain(|exe| *exe != app.exe);
                        self.taken_over.retain(|exe| *exe != app.exe);
                    }
                    continue;
                }
                if (was == target && !self.left(endpoints, process, was))
                    || put_back(endpoints, &app, was, processes, &mut lines)
                {
                    continue;
                }
                record.list(list).1.remove(at);
                self.unapplied.retain(|exe| *exe != app.exe);
            }
            let exe = &process.exe;
            let read =
                |endpoints: &mut dyn AppEndpoints, role| endpoints.app_default(process.pid, role);
            let previous = match (
                read(endpoints, Role::Console),
                read(endpoints, Role::Multimedia),
            ) {
                (Ok(console), Ok(multimedia)) => Previous {
                    recorded: now_secs(),
                    exe: exe.clone(),
                    path: process.path.clone(),
                    console,
                    multimedia,
                    target: target.clone(),
                },
                (Err(error), _) | (_, Err(error)) => {
                    lines.push(format!(
                        "app output: {exe} not moved, it can't be read: {error}"
                    ));
                    continue;
                }
            };
            record.list(list).1.push(previous.clone());
            if let Err(error) = self.save(store, &record) {
                record.list(list).1.pop();
                lines.push(format!(
                    "app output: {exe} not moved, the restore record couldn't be written: {error}"
                ));
                continue;
            }
            let Some(undone) = applied(endpoints, process, &previous, &target, &mut lines) else {
                self.taken_over.retain(|app| app != exe);
                continue;
            };
            if undone && matches!(list, List::Calls) {
                // Kept recorded: the retry at the next poll writes nothing.
                self.unapplied.push(exe.clone());
            } else if undone {
                record.list(list).1.pop();
                if let Err(error) = self.save(store, &record) {
                    lines.push(format!(
                        "app output: the restore record couldn't be written: {error}"
                    ));
                }
            } else {
                lines.push(format!(
                    "app output: {exe} couldn't be put back, the record stays for the next launch"
                ));
            }
        }
        lines
    }

    fn save(&mut self, store: &mut dyn AppRecordStore, record: &AppRecord) -> Result<(), String> {
        let kept = (!record.apps.is_empty() || !record.calls.is_empty()).then_some(record);
        store.save(kept)?;
        self.record = kept.cloned();
        self.unapplied
            .retain(|exe| record.calls.iter().any(|app| app.exe == *exe));
        Ok(())
    }

    /// Drops each recorded app that no longer has the output it was moved to
    /// for either role, and leaves the others for the restore.
    pub fn forget_moved(
        &mut self,
        endpoints: &mut dyn AppEndpoints,
        store: &mut dyn AppRecordStore,
        running: &[Process],
    ) -> Vec<String> {
        let Some(mut record) = self.record.clone() else {
            return Vec::new();
        };
        let mut lines = Vec::new();
        for list in [List::Apps, List::Calls] {
            let (shared, apps) = record.list(list);
            apps.retain(|app| {
                let gone = moved_away(endpoints, app, app.moved_to(shared), running);
                if gone {
                    lines.push(format!(
                        "app output: {} left as it is, it was changed meanwhile",
                        app.exe
                    ));
                }
                !gone
            });
        }
        if !lines.is_empty()
            && let Err(error) = self.save(store, &record)
        {
            lines.push(format!(
                "app output: the restore record couldn't be written: {error}"
            ));
        }
        lines
    }

    /// Puts each recorded app back through its `running` processes, trying
    /// them in order until one answers: the calls refuse a process without
    /// an audio session.
    pub fn restore(
        &mut self,
        endpoints: &mut dyn AppEndpoints,
        store: &mut dyn AppRecordStore,
        running: &[Process],
    ) -> Vec<String> {
        self.restore_but(endpoints, store, running, false)
    }

    /// [`Self::restore`]; with `keep`, an app the user has moved since stays
    /// recorded.
    pub fn restore_but(
        &mut self,
        endpoints: &mut dyn AppEndpoints,
        store: &mut dyn AppRecordStore,
        running: &[Process],
        keep: bool,
    ) -> Vec<String> {
        let Some(mut record) = self.record.clone() else {
            return Vec::new();
        };
        let mut lines = Vec::new();
        for app in record.apps.iter_mut().chain(&mut record.calls) {
            if app.recorded == 0 {
                app.recorded = now_secs();
            }
        }
        let silent = record.silent.clone();
        record.apps.retain(|app| {
            let target = app.moved_to(&silent);
            keep && moved_away(endpoints, app, target, running)
                || put_back(endpoints, app, target, running, &mut lines)
        });
        let original = record.original.clone();
        record
            .calls
            .retain(|app| put_back(endpoints, app, app.moved_to(&original), running, &mut lines));
        // An app that stays closed is looked for every few seconds.
        if self.record.as_ref() != Some(&record)
            && let Err(error) = self.save(store, &record)
        {
            lines.push(format!(
                "app output: the restore record couldn't be written: {error}"
            ));
        }
        lines
    }

    /// Puts back each recorded app but `own`, the one captured now, that one
    /// of `running` runs as (S471).
    pub fn put_back_others(
        &mut self,
        endpoints: &mut dyn AppEndpoints,
        store: &mut dyn AppRecordStore,
        own: &Process,
        running: &[Process],
    ) -> Vec<String> {
        let Some(mut record) = self.record.clone() else {
            return Vec::new();
        };
        let others = |app: &Previous| {
            !app.runs_as(own) && running.iter().any(|process| app.runs_as(process))
        };
        if !record.apps.iter().any(others) {
            return Vec::new();
        }
        let silent = record.silent.clone();
        let mut lines = Vec::new();
        record.apps.retain(|app| {
            !others(app) || put_back(endpoints, app, app.moved_to(&silent), running, &mut lines)
        });
        if let Err(error) = self.save(store, &record) {
            lines.push(format!(
                "app output: the restore record couldn't be written: {error}"
            ));
        }
        lines
    }

    /// Puts back the app pinned for a call that rejoins the stream (S486).
    pub fn unpin(
        &mut self,
        endpoints: &mut dyn AppEndpoints,
        store: &mut dyn AppRecordStore,
        exe: &str,
        running: &[Process],
    ) -> Vec<String> {
        let Some(mut record) = self.record.clone() else {
            return Vec::new();
        };
        let mut lines = Vec::new();
        let original = record.original.clone();
        record.calls.retain(|app| {
            app.exe != exe || put_back(endpoints, app, app.moved_to(&original), running, &mut lines)
        });
        if let Err(error) = self.save(store, &record) {
            lines.push(format!(
                "app output: the restore record couldn't be written: {error}"
            ));
        }
        lines
    }

    /// At launch, before streaming: restores what a record on disk says.
    pub fn restore_at_launch(
        &mut self,
        endpoints: &mut dyn AppEndpoints,
        store: &mut dyn AppRecordStore,
        running: &[Process],
    ) -> Vec<String> {
        let loaded = store.load();
        self.unread = loaded.is_err();
        match loaded {
            Ok(None) => Vec::new(),
            Ok(Some(record)) => {
                self.record = Some(record);
                self.restore(endpoints, store, running)
            }
            Err(error) => vec![format!(
                "app output: the restore record couldn't be read: {error}"
            )],
        }
    }
}

/// Whether `app` reads another output than `target` for both roles.
fn moved_away(
    endpoints: &mut dyn AppEndpoints,
    app: &Previous,
    target: &str,
    running: &[Process],
) -> bool {
    let mut away = false;
    for process in running.iter().filter(|process| app.runs_as(process)) {
        let reads = ROLES.map(|role| endpoints.app_default(process.pid, role));
        if reads.iter().any(|now| now.as_deref() == Ok(target)) {
            return false;
        }
        away |= reads.iter().all(Result::is_ok);
    }
    away
}

/// Puts `app` back through one of its `running` processes, for each role
/// still reading `target`; true keeps it in the record. One that reads
/// `target` goes first, since another program may have the same file name,
/// then the first that answers.
fn put_back(
    endpoints: &mut dyn AppEndpoints,
    app: &Previous,
    target: &str,
    running: &[Process],
    lines: &mut Vec<String>,
) -> bool {
    let matching = || running.iter().filter(|process| app.runs_as(process));
    let Some(first) = matching().next() else {
        if app.uninstalled() {
            lines.push(format!("app output: {} was uninstalled", app.exe));
            return false;
        }
        lines.push(format!(
            "app output: {} isn't running, it is put back when it runs again",
            app.exe
        ));
        return true;
    };
    let on_target = matching().find(|process| {
        ROLES.iter().any(|&role| {
            endpoints
                .app_default(process.pid, role)
                .is_ok_and(|now| now == target)
        })
    });
    let process = on_target
        .or_else(|| matching().find(|p| endpoints.app_default(p.pid, Role::Console).is_ok()))
        .unwrap_or(first);
    let mut kept = false;
    for role in ROLES {
        match endpoints.app_default(process.pid, role) {
            Ok(now) if now == target => {
                if let Err(error) = moved(endpoints, process.pid, role, app.get(role)) {
                    kept = true;
                    lines.push(format!(
                        "app output: {} {role:?} couldn't be put back: {error}",
                        app.exe
                    ));
                }
            }
            Ok(_) => lines.push(format!(
                "app output: {} {role:?} left as it is, it was changed meanwhile",
                app.exe
            )),
            Err(error) => {
                kept = true;
                lines.push(format!(
                    "app output: {} {role:?} can't be read: {error}",
                    app.exe
                ));
            }
        }
    }
    if !kept {
        lines.push(format!("app output: {} put back", app.exe));
    }
    kept
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use super::*;
    use crate::audio::test_cells::SyncRefCell;

    const SILENT: &str = "{0.0.0.00000000}.{silent}";

    pub(crate) type Calls = Arc<SyncRefCell<Vec<String>>>;

    /// Windows' per-app outputs, keyed by executable and role.
    pub(crate) struct Fake {
        calls: Calls,
        exes: BTreeMap<u32, String>,
        outputs: BTreeMap<(String, &'static str), String>,
        pub(crate) failing: Option<Role>,
        ignored: Option<Role>,
        /// Processes without an audio session, which the calls refuse.
        pub(crate) sessionless: Vec<u32>,
    }

    fn key(role: Role) -> &'static str {
        match role {
            Role::Console => "console",
            Role::Multimedia => "multimedia",
        }
    }

    impl Fake {
        pub(crate) fn new(calls: &Calls, processes: &[Process]) -> Fake {
            Fake {
                calls: Arc::clone(calls),
                exes: processes
                    .iter()
                    .map(|p| (p.pid, if p.path.is_empty() { &p.exe } else { &p.path }))
                    .map(|(pid, app)| (pid, app.clone()))
                    .collect(),
                outputs: BTreeMap::new(),
                failing: None,
                ignored: None,
                sessionless: Vec::new(),
            }
        }

        fn exe(&self, pid: u32) -> Result<String, String> {
            if self.sessionless.contains(&pid) {
                return Err("E_INVALIDARG".into());
            }
            self.exes.get(&pid).cloned().ok_or("no such process".into())
        }

        pub(crate) fn output(&self, exe: &str, role: Role) -> String {
            let key = (exe.to_owned(), key(role));
            self.outputs.get(&key).cloned().unwrap_or_default()
        }

        pub(crate) fn put(&mut self, exe: &str, role: Role, device: &str) {
            self.outputs
                .insert((exe.to_owned(), key(role)), device.to_owned());
        }
    }

    impl AppEndpoints for Fake {
        fn app_default(&mut self, pid: u32, role: Role) -> Result<String, String> {
            let exe = self.exe(pid)?;
            Ok(self.output(&exe, role))
        }

        fn set_app_default(&mut self, pid: u32, role: Role, device: &str) -> Result<(), String> {
            let exe = self.exe(pid)?;
            self.calls
                .borrow_mut()
                .push(format!("set {exe} {} {device}", key(role)));
            if self.failing == Some(role) {
                return Err("E_FAIL".into());
            }
            if self.ignored != Some(role) {
                self.put(&exe, role, device);
            }
            Ok(())
        }
    }

    pub(crate) struct Store {
        pub(crate) calls: Calls,
        pub(crate) record: Option<AppRecord>,
        /// The file can be neither read nor written.
        pub(crate) failing: bool,
    }

    impl AppRecordStore for Store {
        fn load(&mut self) -> Result<Option<AppRecord>, String> {
            if self.failing {
                return Err("another program holds it".into());
            }
            Ok(self.record.clone())
        }

        fn save(&mut self, record: Option<&AppRecord>) -> Result<(), String> {
            self.calls.borrow_mut().push(format!(
                "save {}",
                record.map_or(0, |record| record.apps.len())
            ));
            if self.failing {
                return Err("disk full".into());
            }
            self.record = record.cloned();
            Ok(())
        }
    }

    pub(crate) fn process(pid: u32, exe: &str) -> Process {
        Process {
            pid,
            exe: exe.to_owned(),
            path: String::new(),
        }
    }

    /// A process of the executable at `path`, named `player.exe`.
    fn player_at(pid: u32, path: &str) -> Process {
        Process {
            path: path.to_owned(),
            ..process(pid, "player.exe")
        }
    }

    fn spotify() -> Vec<Process> {
        vec![
            process(10, "C:/Apps/Spotify.exe"),
            process(11, "C:/Apps/Spotify.exe"),
        ]
    }

    fn world(processes: &[Process]) -> (Calls, Fake, Store) {
        let calls = Calls::default();
        let fake = Fake::new(&calls, processes);
        let store = Store {
            calls: Arc::clone(&calls),
            record: None,
            failing: false,
        };
        (calls, fake, store)
    }

    fn silent() -> String {
        render_interface(SILENT)
    }

    #[test]
    fn the_device_is_wrapped_as_a_render_interface_path() {
        assert_eq!(
            render_interface("{0.0.0.00000000}.{abc}"),
            r"\\?\SWD#MMDEVAPI#{0.0.0.00000000}.{abc}#{e6327cad-dcec-4949-ae8a-991e976a79d2}"
        );
    }

    #[test]
    fn the_variant_follows_the_build_and_old_builds_never_redirect() {
        assert_eq!(variant(19_045), None);
        assert_eq!(variant(PROCESS_LOOPBACK_BUILD), Some(Variant::Earlier));
        assert_eq!(variant(21_389), Some(Variant::Earlier));
        assert_eq!(variant(LATER_INTERFACE_BUILD), Some(Variant::Later));
        assert_eq!(variant(26_300), Some(Variant::Later));
    }

    // covers: S471
    #[test]
    fn the_record_is_written_before_the_first_change_and_one_exe_moves_once() {
        let (calls, mut fake, mut store) = world(&spotify());
        let mut redirect = AppRedirect::default();
        redirect.redirect(&mut fake, &mut store, SILENT, &spotify());
        let silent = silent();
        assert_eq!(
            *calls.borrow(),
            vec![
                "save 1".to_owned(),
                format!("set C:/Apps/Spotify.exe console {silent}"),
                format!("set C:/Apps/Spotify.exe multimedia {silent}"),
            ]
        );
        assert_eq!(fake.output("C:/Apps/Spotify.exe", Role::Console), silent);
        let record = store.record.clone().expect("a record");
        assert_eq!(record.silent, silent);
        assert_eq!(
            record.apps,
            vec![Previous {
                recorded: record.apps[0].recorded,
                exe: "C:/Apps/Spotify.exe".into(),
                path: String::new(),
                console: String::new(),
                multimedia: String::new(),
                target: silent.clone(),
            }]
        );
    }

    #[test]
    fn a_record_that_cant_be_written_moves_nothing() {
        let (calls, mut fake, mut store) = world(&spotify());
        store.failing = true;
        let lines = AppRedirect::default().redirect(&mut fake, &mut store, SILENT, &spotify());
        assert!(!calls.borrow().iter().any(|call| call.starts_with("set")));
        assert!(lines.iter().any(|line| line.contains("record")));
    }

    #[test]
    fn a_stop_puts_back_the_apps_own_earlier_choice() {
        let (_, mut fake, mut store) = world(&spotify());
        fake.put("C:/Apps/Spotify.exe", Role::Console, "headphones");
        let mut redirect = AppRedirect::default();
        redirect.redirect(&mut fake, &mut store, SILENT, &spotify());
        redirect.restore(&mut fake, &mut store, &spotify());
        assert_eq!(
            fake.output("C:/Apps/Spotify.exe", Role::Console),
            "headphones"
        );
        assert_eq!(fake.output("C:/Apps/Spotify.exe", Role::Multimedia), "");
        assert_eq!(store.record, None);
        assert_eq!(redirect.record(), None);
    }

    // covers: S471
    #[test]
    fn an_app_the_user_moved_is_kept_on_its_output_and_forgotten_only_when_the_stream_leaves_it() {
        let (_, mut fake, mut store) = world(&spotify());
        let mut redirect = AppRedirect::default();
        redirect.redirect(&mut fake, &mut store, SILENT, &spotify());
        redirect.forget_moved(&mut fake, &mut store, &spotify());
        assert!(
            redirect.record().is_some(),
            "it is still where it was moved"
        );
        for role in ROLES {
            fake.put("C:/Apps/Spotify.exe", role, "headphones");
        }
        redirect.restore_but(&mut fake, &mut store, &spotify(), true);
        assert!(redirect.record().is_some());
        redirect.forget_moved(&mut fake, &mut store, &spotify());
        assert_eq!(redirect.record(), None);
        assert_eq!(store.record, None);
        for role in ROLES {
            assert_eq!(fake.output("C:/Apps/Spotify.exe", role), "headphones");
        }
    }

    // covers: S471
    #[test]
    fn another_apps_choice_is_the_same_before_start_and_after_stop() {
        let mut running = spotify();
        running.push(process(20, "C:/Games/Game.exe"));
        let (_, mut fake, mut store) = world(&running);
        fake.put("C:/Games/Game.exe", Role::Console, "headphones");
        let before = fake.outputs.clone();
        let mut redirect = AppRedirect::default();
        redirect.redirect(&mut fake, &mut store, SILENT, &spotify());
        redirect.restore(&mut fake, &mut store, &running);
        assert_eq!(
            fake.outputs.get(&("C:/Games/Game.exe".into(), "console")),
            before.get(&("C:/Games/Game.exe".into(), "console"))
        );
        assert_eq!(fake.output("C:/Games/Game.exe", Role::Multimedia), "");
    }

    #[test]
    fn a_change_that_doesnt_read_back_is_undone() {
        let (_, mut fake, mut store) = world(&spotify());
        fake.ignored = Some(Role::Multimedia);
        let mut redirect = AppRedirect::default();
        let lines = redirect.redirect(&mut fake, &mut store, SILENT, &spotify());
        assert_eq!(fake.output("C:/Apps/Spotify.exe", Role::Console), "");
        assert_eq!(store.record, None);
        assert!(lines.iter().any(|line| line.contains("Multimedia")));
    }

    #[test]
    fn a_child_that_starts_later_is_moved_too() {
        let mut running = spotify();
        running.push(process(12, "C:/Apps/SpotifyHelper.exe"));
        let (_, mut fake, mut store) = world(&running);
        let mut redirect = AppRedirect::default();
        redirect.redirect(&mut fake, &mut store, SILENT, &spotify());
        redirect.redirect(&mut fake, &mut store, SILENT, &running);
        assert_eq!(
            fake.output("C:/Apps/SpotifyHelper.exe", Role::Multimedia),
            silent()
        );
        assert_eq!(
            store.record.as_ref().map(|record| record.apps.len()),
            Some(2)
        );
    }

    #[test]
    fn a_role_the_user_changed_meanwhile_is_left_alone() {
        let (_, mut fake, mut store) = world(&spotify());
        let mut redirect = AppRedirect::default();
        redirect.redirect(&mut fake, &mut store, SILENT, &spotify());
        fake.put("C:/Apps/Spotify.exe", Role::Console, "speakers");
        redirect.restore(&mut fake, &mut store, &spotify());
        assert_eq!(
            fake.output("C:/Apps/Spotify.exe", Role::Console),
            "speakers"
        );
        assert_eq!(fake.output("C:/Apps/Spotify.exe", Role::Multimedia), "");
        assert_eq!(store.record, None);
    }

    #[test]
    fn an_app_that_isnt_running_stays_recorded_until_it_runs_again() {
        let (_, mut fake, mut store) = world(&spotify());
        let mut redirect = AppRedirect::default();
        redirect.redirect(&mut fake, &mut store, SILENT, &spotify());
        redirect.restore(&mut fake, &mut store, &[]);
        assert_eq!(
            store.record.as_ref().map(|record| record.apps.len()),
            Some(1)
        );
        redirect.restore(&mut fake, &mut store, &spotify());
        assert_eq!(fake.output("C:/Apps/Spotify.exe", Role::Console), "");
        assert_eq!(store.record, None);
    }

    #[test]
    fn the_next_launch_restores_a_record_left_on_disk() {
        let (_, mut fake, mut store) = world(&spotify());
        AppRedirect::default().redirect(&mut fake, &mut store, SILENT, &spotify());
        let mut relaunched = AppRedirect::default();
        relaunched.restore_at_launch(&mut fake, &mut store, &spotify());
        assert_eq!(fake.output("C:/Apps/Spotify.exe", Role::Console), "");
        assert_eq!(fake.output("C:/Apps/Spotify.exe", Role::Multimedia), "");
        assert_eq!(store.record, None);
    }

    // covers: S212, S471
    #[test]
    fn a_move_before_the_late_read_keeps_the_record_a_crash_left() {
        let app = "C:/Apps/Spotify.exe";
        let (_, mut fake, mut store) = world(&spotify());
        fake.put(app, Role::Console, "headset");
        AppRedirect::default().redirect(&mut fake, &mut store, SILENT, &spotify());
        let left = store.record.clone();
        store.failing = true;
        let mut relaunched = AppRedirect::default();
        relaunched.restore_at_launch(&mut fake, &mut store, &spotify());
        relaunched.redirect(&mut fake, &mut store, SILENT, &spotify());
        assert!(relaunched.unread(), "the late read is still to come");
        store.failing = false;
        relaunched.redirect(&mut fake, &mut store, SILENT, &spotify());
        assert_eq!(store.record, left);
        assert_eq!(fake.output(app, Role::Console), silent());
        relaunched.restore(&mut fake, &mut store, &spotify());
        assert_eq!(fake.output(app, Role::Console), "headset");
        assert_eq!(fake.output(app, Role::Multimedia), "");
        assert_eq!(store.record, None);
    }

    // covers: S212, S471
    #[test]
    fn a_record_taken_over_while_streaming_moves_an_app_that_left_the_silent_endpoint_again() {
        let app = "C:/Apps/Spotify.exe";
        // The user gave the silent app their headset, for one role or both.
        for left in [&ROLES[..], &ROLES[1..]] {
            let (_, mut fake, mut store) = world(&spotify());
            AppRedirect::default().redirect(&mut fake, &mut store, SILENT, &spotify());
            store.failing = true;
            let mut relaunched = AppRedirect::default();
            relaunched.restore_at_launch(&mut fake, &mut store, &spotify());
            store.failing = false;
            for &role in left {
                fake.put(app, role, "headset");
            }
            // Paused since it opened, so Windows refuses it at first.
            fake.sessionless = vec![10, 11];
            relaunched.redirect(&mut fake, &mut store, SILENT, &spotify());
            fake.sessionless.clear();
            relaunched.redirect(&mut fake, &mut store, SILENT, &spotify());
            for role in ROLES {
                assert_eq!(fake.output(app, role), silent(), "{role:?} plays twice");
            }
            relaunched.restore(&mut fake, &mut store, &spotify());
            for role in ROLES {
                let own = if left.contains(&role) { "headset" } else { "" };
                assert_eq!(fake.output(app, role), own, "{role:?}");
            }
            assert_eq!(store.record, None);
        }
    }

    // covers: S471, S486
    #[test]
    fn a_call_taken_over_and_pinned_again_counts_as_pinned_at_once() {
        let app = "C:/Apps/Zoom.exe";
        let call = [process(10, app)];
        for refused in [None, Some(Role::Console)] {
            let (_, mut fake, mut store) = world(&call);
            AppRedirect::default().pin(&mut fake, &mut store, "speakers", &call);
            store.failing = true;
            let mut relaunched = AppRedirect::default();
            relaunched.restore_at_launch(&mut fake, &mut store, &call);
            store.failing = false;
            for role in ROLES {
                fake.put(app, role, "headset");
            }
            fake.failing = refused;
            relaunched.pin(&mut fake, &mut store, "speakers", &call);
            if refused.is_some() {
                assert!(!relaunched.pinned_to(app, "speakers"));
                fake.failing = None;
                relaunched.pin(&mut fake, &mut store, "speakers", &call);
            }
            assert!(relaunched.pinned_to(app, "speakers"), "{refused:?}");
        }
    }

    // covers: S471
    #[test]
    fn a_restore_tries_each_running_process_of_the_app() {
        let (_, mut fake, mut store) = world(&spotify());
        let mut redirect = AppRedirect::default();
        redirect.redirect(&mut fake, &mut store, SILENT, &spotify()[1..]);
        fake.sessionless.push(10);
        redirect.restore(&mut fake, &mut store, &spotify());
        assert_eq!(fake.output("C:/Apps/Spotify.exe", Role::Console), "");
        assert_eq!(store.record, None);
    }

    // covers: S471
    #[test]
    fn another_program_with_the_same_file_name_leaves_the_record_alone() {
        let here = std::env::current_exe().unwrap();
        let moved = player_at(10, &here.to_string_lossy());
        let other = player_at(20, "C:/Other/player.exe");
        let (_, mut fake, mut store) = world(&[moved.clone(), other.clone()]);
        let mut redirect = AppRedirect::default();
        redirect.redirect(&mut fake, &mut store, SILENT, std::slice::from_ref(&moved));
        redirect.restore(&mut fake, &mut store, &[other]);
        assert!(store.record.is_some(), "the moved app isn't running");
        redirect.restore(&mut fake, &mut store, std::slice::from_ref(&moved));
        assert_eq!(fake.output(&moved.path, Role::Console), "");
        assert_eq!(store.record, None);
    }

    // covers: S471
    #[test]
    fn an_app_updated_into_another_folder_is_still_put_back() {
        let old = player_at(10, "C:/Apps/player-1/player.exe");
        let new = player_at(20, "C:/Apps/player-2/player.exe");
        let (_, mut fake, mut store) = world(&[old.clone(), new.clone()]);
        let mut redirect = AppRedirect::default();
        redirect.redirect(&mut fake, &mut store, SILENT, &[old]);
        redirect.restore(&mut fake, &mut store, &[new]);
        assert_eq!(store.record, None);
    }

    #[test]
    fn a_record_without_paths_is_read_and_matched_by_name() {
        let record: AppRecord = serde_json::from_str(
            r#"{"silent":"s","apps":[{"exe":"player.exe","console":"","multimedia":""}]}"#,
        )
        .unwrap();
        let running = player_at(10, "C:/Apps/player.exe");
        let (_, mut fake, mut store) = world(std::slice::from_ref(&running));
        fake.put(&running.path, Role::Console, "s");
        store.record = Some(record);
        AppRedirect::default().restore_at_launch(
            &mut fake,
            &mut store,
            std::slice::from_ref(&running),
        );
        assert_eq!(fake.output(&running.path, Role::Console), "");
        assert_eq!(store.record, None);
    }

    // covers: S471
    #[test]
    fn a_record_without_paths_tries_the_process_still_on_the_silent_endpoint_first() {
        let moved = player_at(10, "C:/Apps/player.exe");
        let other = player_at(20, "C:/Other/player.exe");
        let (_, mut fake, mut store) = world(&[moved.clone(), other.clone()]);
        let mut redirect = AppRedirect::default();
        redirect.redirect(&mut fake, &mut store, SILENT, std::slice::from_ref(&moved));
        store.record.as_mut().unwrap().apps[0].path.clear();
        AppRedirect::default().restore_at_launch(&mut fake, &mut store, &[other, moved.clone()]);
        assert_eq!(fake.output(&moved.path, Role::Console), "");
        assert_eq!(store.record, None);
    }

    // covers: S471
    #[test]
    fn an_app_whose_path_cant_be_read_any_more_is_put_back() {
        let here = std::env::current_exe().unwrap();
        let moved = player_at(10, &here.to_string_lossy());
        let (_, mut fake, mut store) = world(std::slice::from_ref(&moved));
        let mut redirect = AppRedirect::default();
        redirect.redirect(&mut fake, &mut store, SILENT, std::slice::from_ref(&moved));
        redirect.restore(&mut fake, &mut store, &[process(10, "player.exe")]);
        assert_eq!(fake.output(&moved.path, Role::Console), "");
        assert_eq!(store.record, None);
    }

    /// Whether the record of an app moved from `path` is kept once it is
    /// closed.
    fn kept_when_closed(path: &str) -> bool {
        let moved = player_at(10, path);
        let (_, mut fake, mut store) = world(std::slice::from_ref(&moved));
        let mut redirect = AppRedirect::default();
        redirect.redirect(&mut fake, &mut store, SILENT, &[moved]);
        redirect.restore(&mut fake, &mut store, &[]);
        store.record.is_some()
    }

    // covers: S471
    #[test]
    fn an_uninstalled_app_leaves_the_record() {
        let here = std::env::current_exe().unwrap();
        let drive = here.ancestors().last().unwrap().to_string_lossy();
        assert!(kept_when_closed(&here.to_string_lossy()));
        assert!(!kept_when_closed(&format!(
            "{drive}no-such-folder/player.exe"
        )));
        let absent = r"\\?\Volume{00000000-0000-0000-0000-000000000000}\player.exe";
        assert!(kept_when_closed(absent), "its drive isn't there");
        let store_app = format!(r"{drive}Program Files\WindowsApps\Gone_1.0_x64\player.exe");
        assert!(
            kept_when_closed(&store_app),
            "an update replaced its folder"
        );
    }

    #[test]
    fn a_failed_restore_keeps_the_record() {
        let (_, mut fake, mut store) = world(&spotify());
        let mut redirect = AppRedirect::default();
        redirect.redirect(&mut fake, &mut store, SILENT, &spotify());
        fake.failing = Some(Role::Multimedia);
        redirect.restore(&mut fake, &mut store, &spotify());
        assert_eq!(
            store.record.as_ref().map(|record| record.apps.len()),
            Some(1)
        );
    }

    /// A fake shared with the test once the controller holds it.
    pub(crate) struct Shared<T>(pub(crate) Arc<SyncRefCell<T>>);

    impl<T> Clone for Shared<T> {
        fn clone(&self) -> Self {
            Shared(Arc::clone(&self.0))
        }
    }

    impl<T: AppEndpoints> AppEndpoints for Shared<T> {
        fn app_default(&mut self, pid: u32, role: Role) -> Result<String, String> {
            self.0.borrow_mut().app_default(pid, role)
        }

        fn set_app_default(&mut self, pid: u32, role: Role, device: &str) -> Result<(), String> {
            self.0.borrow_mut().set_app_default(pid, role, device)
        }
    }

    impl<T: AppRecordStore> AppRecordStore for Shared<T> {
        fn load(&mut self) -> Result<Option<AppRecord>, String> {
            self.0.borrow_mut().load()
        }

        fn save(&mut self, record: Option<&AppRecord>) -> Result<(), String> {
            self.0.borrow_mut().save(record)
        }
    }
}
