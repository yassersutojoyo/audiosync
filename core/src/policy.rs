//! Platform-independent host policies: the decisions the host application
//! makes around the audio engine (spec sections 2, 6 to 11 and 17).
//!
//! Everything here is a pure decision or a small state machine driven by the
//! host: no clock, thread, timer, network or OS call. Times are [`Seconds`] on a
//! monotonic clock the host chooses. Speakers are identified by engine output
//! ID (AirPlay) or device UID (local), never by display name (S147). None of
//! this runs on an audio thread, so it may allocate.
//!
//! - [`airplay_groups`]: the host's side of AirPlay rows, stereo pairs and home theater groups, with the switch where the hosts still differ (S222, P176, P177, P229).
//! - [`airplay_latency`]: the host's side of an AirPlay stream's latency estimate E and each row's, held while a speaker sounds (S283, S284).
//! - [`airplay_pairing`]: the host's side of pairing AirPlay speakers, their PIN and password prompts and the pairings file's notices, with the switches where the hosts still differ (S222 to S224, S349).
//! - [`airplay_reconnect`]: the host's side of AirPlay speakers the sender retries or makes wait, of a sender that couldn't start, of the PTP ports notice and of speakers across a sleep (S101, S222, S285, S358, S412).
//! - [`airplay_volume`]: the host's side of an AirPlay speaker's own volume: its reads, their echo window, the held slider, the level kept for the next session and the explicit pause's timing, with the switch where the hosts still differ (S271, S291, P213).
//! - [`auto_connect`]: which speakers auto-connect switches on, at launch and when they appear (S383).
//! - [`delay`]: local output delays and the local delay model (S3, S79, S124, S172 to S179).
//! - [`on_demand`]: lasting sound in the source, yielding a speaker another sender took, and releasing speakers when nothing plays (S481 to S483).
//! - [`device_volume`]: an output device's own volume and mute, and the fix (S192 to S202).
//! - [`source`]: capture sources, the microphone permission and app quits (S12, S15, S164).
//! - [`source_quit`]: stopping or going on with whole-system audio when the source app quits (S227).
//! - [`call_listeners`]: apps listening to a microphone left out of a whole-system stream (S485).
//! - [`capture`]: whether captured audio flows, and capture rate changes (S17 to S19, S157).
//! - [`session`]: starting, stopping, output sync and source switches (S20, S21, S68, S69, S116 to S122, S136, S161 to S163).
//! - [`speakers`]: speaker keys, groups, device lists, layout and notices (S149 to S153).
//! - [`zones`]: zones, their click plan and the migration from groups (S150, S245 to S248).
//! - [`presets`]: speaker presets, their recall plan, the current-preset check and the migration from groups (S251 to S254).
//! - [`remote`]: remote commands from AirPlay speakers (S273 to S279).
//! - [`system_volume`]: the master as the default output's system volume: the offset of the other speakers, the fold, default changes and the mirror (S493 to S507).
//! - [`wake_resume`]: resuming the player after a sleep (S465).
//! - [`master_mute`]: the level the master's mute brings back (S429).

#![forbid(unsafe_code)]

/// Seconds on a monotonic clock chosen by the host.
pub type Seconds = f64;

pub mod airplay_groups;
pub mod airplay_latency;
pub mod airplay_pairing;
pub mod airplay_reconnect;
pub mod airplay_standby;
pub mod airplay_volume;
pub mod auto_connect;
pub mod call_listeners;
pub mod capture;
pub mod delay;
pub mod device_volume;
pub mod master_mute;
pub mod on_demand;
pub mod presets;
pub mod remote;
pub mod session;
pub mod source;
pub mod source_quit;
pub mod speakers;
#[path = "policy/system_volume_next.rs"]
pub mod system_volume;
pub mod wake_resume;
pub mod zones;
