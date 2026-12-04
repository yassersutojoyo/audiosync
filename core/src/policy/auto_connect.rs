//! Which speakers auto-connect switches on, alike for local, AirPlay and Cast
//! speakers (S383): at launch the ones saved as on, later the marked ones that
//! appear. Whether streaming then starts is [`super::session`]'s.
//!
//! Plain data in and out; the Mac host keeps its own copy in Swift for now.

/// Whether auto-connect switches a speaker on (S383): one it `wants` (saved
/// as on, at launch, or marked auto-connect, when it appears), unless Hide
/// Speaker hides it (S360) or this launch skips auto-connect (S170).
pub fn switches_on(wants: bool, hidden: bool, launch_skipped: bool) -> bool {
    wants && !hidden && !launch_skipped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wanted_speaker_switches_on_unless_hidden_or_the_launch_skips_auto_connect() {
        // covers: S383
        assert!(switches_on(true, false, false));
        assert!(!switches_on(false, false, false));
        assert!(!switches_on(true, true, false));
        assert!(!switches_on(true, false, true));
        assert!(!switches_on(true, true, true));
    }
}
