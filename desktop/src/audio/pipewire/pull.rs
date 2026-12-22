//! What a local output's buffers say: the frames each one is filled with,
//! the period the stream asks for (S206), and an output PipeWire stopped
//! asking for frames (S512). Kept apart from the stream so the tests run on
//! every system.

use std::time::{Duration, Instant};

use crate::audio::render::{Stall, StallSign};

/// How long a streaming output may take no frame before it counts as
/// stalled, as on Windows (S326) and the Mac (S334).
pub const STALL_SPAN: Duration = Duration::from_secs(2);

/// How often the stream's loop checks for a stall.
pub const CHECK_INTERVAL: Duration = Duration::from_millis(500);

/// How one buffer is filled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fill {
    /// Silence, before the stream has said how much it asks for.
    Silence(usize),
    /// This many frames from the render pipeline; `period` is set on the
    /// first buffer whose request says the period.
    Render {
        frames: usize,
        period: Option<usize>,
    },
}

impl Fill {
    /// The frames that count as taken by the sink. Real-time.
    pub fn pulled(self) -> usize {
        match self {
            Fill::Silence(frames) | Fill::Render { frames, .. } => frames,
        }
    }
}

/// The period a stream asks for, learnt from its first buffer that says.
#[derive(Debug, Default)]
pub struct Period {
    frames: Option<usize>,
}

impl Period {
    /// How to fill a buffer with room for `room` frames whose request is
    /// `requested` frames, 0 meaning the stream didn't say. Real-time.
    /// Before the first request, silence of the quantum asked.
    pub fn fill(&mut self, requested: usize, room: usize, quantum: usize) -> Fill {
        if requested > 0 {
            let frames = requested.min(room);
            let period = self.frames.is_none().then_some(frames);
            self.frames.get_or_insert(frames);
            return Fill::Render { frames, period };
        }
        match self.frames {
            Some(period) => Fill::Render {
                frames: period.min(room),
                period: None,
            },
            None => Fill::Silence(quantum.min(room)),
        }
    }
}

/// Watches a streaming output for frames PipeWire stops asking for (S512).
#[derive(Debug, Default)]
pub struct PullWatch {
    /// The frames handed so far at the last check.
    pulled: u64,
    /// Since when the stream, streaming, has taken no frame; `None` before
    /// its first frame and while it isn't streaming.
    since: Option<Instant>,
    /// When the last check was.
    read: Option<Instant>,
}

impl PullWatch {
    /// One check at `now` of the frames handed to PipeWire so far,
    /// `pulled`, while the stream is `streaming` or not; returns the stall
    /// once it counts as one.
    pub fn observe(&mut self, now: Instant, pulled: u64, streaming: bool) -> Option<Stall> {
        // Checks come every 500 ms while the loop runs, so a longer gap is
        // time it didn't run, a sleep of the PC (S332).
        let slept = self
            .read
            .is_some_and(|read| now.saturating_duration_since(read) >= STALL_SPAN);
        self.read = Some(now);
        let moved = pulled != self.pulled;
        self.pulled = pulled;
        if pulled == 0 || !streaming {
            self.since = None;
            return None;
        }
        if moved || slept || self.since.is_none() {
            self.since = Some(now);
            return None;
        }
        let span = now.saturating_duration_since(self.since?);
        (span >= STALL_SPAN).then_some(Stall {
            span,
            sign: StallSign::NoPull,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const QUANTUM: usize = 1024;

    fn at(start: Instant, ms: u64) -> Instant {
        start + Duration::from_millis(ms)
    }

    fn stalled(ms: u64) -> Option<Stall> {
        Some(Stall {
            span: Duration::from_millis(ms),
            sign: StallSign::NoPull,
        })
    }

    /// Checks every 500 ms from `from` to `to` (excluded), the stream
    /// pulling 480 frames a check while `pulling`, and asserts no stall.
    fn quiet(
        watch: &mut PullWatch,
        start: Instant,
        from: u64,
        to: u64,
        pulled: &mut u64,
        pulling: bool,
        streaming: bool,
    ) {
        for ms in (from..to).step_by(500) {
            if pulling {
                *pulled += 480;
            }
            assert_eq!(
                watch.observe(at(start, ms), *pulled, streaming),
                None,
                "{ms} ms"
            );
        }
    }

    // covers: S512
    #[test]
    fn an_output_pipewire_stops_pulling_is_stalled_after_2_s() {
        let start = Instant::now();
        let mut watch = PullWatch::default();
        let mut pulled = 0;
        // A link still coming up takes nothing for 10 s: not checked yet.
        quiet(&mut watch, start, 0, 10_000, &mut pulled, false, true);
        quiet(&mut watch, start, 10_000, 12_000, &mut pulled, true, true);
        // PipeWire stops calling the stream while it still says streaming;
        // the last frames went at 11 500.
        quiet(&mut watch, start, 12_000, 13_500, &mut pulled, false, true);
        assert_eq!(
            watch.observe(at(start, 13_500), pulled, true),
            stalled(2_000)
        );
    }

    // covers: S512
    #[test]
    fn a_link_that_takes_longer_than_2_s_after_the_first_silence_is_not_stalled() {
        let start = Instant::now();
        let mut watch = PullWatch::default();
        let mut period = Period::default();
        let mut pulled = period.fill(0, 8192, QUANTUM).pulled() as u64;
        // The link comes up after 5 s.
        quiet(&mut watch, start, 0, 5_000, &mut pulled, false, true);
        pulled += period.fill(480, 8192, QUANTUM).pulled() as u64;
        quiet(&mut watch, start, 5_000, 7_000, &mut pulled, false, true);
        assert_eq!(
            watch.observe(at(start, 7_000), pulled, true),
            stalled(2_000)
        );
    }

    // covers: S512
    #[test]
    fn an_output_pipewire_suspended_or_paused_is_never_stalled() {
        let start = Instant::now();
        let mut watch = PullWatch::default();
        let mut pulled = 0;
        quiet(&mut watch, start, 0, 1_000, &mut pulled, true, true);
        // Suspended on idle, or paused: the stream leaves streaming and
        // nothing is pulled for a minute.
        quiet(&mut watch, start, 1_000, 61_000, &mut pulled, false, false);
        // Back to streaming: the 2 s start when it does.
        quiet(&mut watch, start, 61_000, 63_000, &mut pulled, false, true);
        assert_eq!(
            watch.observe(at(start, 63_000), pulled, true),
            stalled(2_000)
        );
    }

    // covers: S512
    #[test]
    fn a_quantum_change_or_a_sleep_never_stalls_an_output() {
        let start = Instant::now();
        let mut watch = PullWatch::default();
        let mut pulled = 0;
        quiet(&mut watch, start, 0, 1_000, &mut pulled, true, true);
        // A quantum change: one check finds nothing pulled, the next does.
        quiet(&mut watch, start, 1_000, 1_500, &mut pulled, false, true);
        quiet(&mut watch, start, 1_500, 5_000, &mut pulled, true, true);
        // The PC sleeps an hour between two checks (S332).
        let woke = 3_600_000;
        quiet(
            &mut watch,
            start,
            woke,
            woke + 2_000,
            &mut pulled,
            false,
            true,
        );
        assert_eq!(
            watch.observe(at(start, woke + 2_000), pulled, true),
            stalled(2_000)
        );
    }

    // covers: S206
    #[test]
    fn a_first_buffer_that_asks_for_nothing_leaves_the_period_to_the_first_real_request() {
        let mut period = Period::default();
        // requested 0 is "not told", never the 8192-frame buffer.
        assert_eq!(period.fill(0, 8192, QUANTUM), Fill::Silence(QUANTUM));
        assert_eq!(
            period.fill(480, 8192, QUANTUM),
            Fill::Render {
                frames: 480,
                period: Some(480),
            }
        );
        // Later: the request as asked, the period once it was said.
        assert_eq!(
            period.fill(512, 8192, QUANTUM),
            Fill::Render {
                frames: 512,
                period: None,
            }
        );
        assert_eq!(
            period.fill(0, 8192, QUANTUM),
            Fill::Render {
                frames: 480,
                period: None,
            }
        );
        // Never more than the buffer holds.
        assert_eq!(
            period.fill(0, 256, QUANTUM),
            Fill::Render {
                frames: 256,
                period: None
            }
        );
        let mut small = Period::default();
        assert_eq!(small.fill(0, 256, QUANTUM), Fill::Silence(256));
    }
}
