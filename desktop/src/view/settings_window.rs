//! Settings… from the main window's gear (`ui/settings.slint`). It shows the
//! main window's settings and hands each change to the main window's own
//! callback, the one the old File, Speakers, View and Help menus called.

use std::cell::Cell;
use std::rc::Rc;

use slint::ComponentHandle;

use super::{App, FLYOUT_FIRST_FRAME, GUIDE_CHROME, Motion, SETTINGS_OPENING, with_app};
use crate::placement::{Bounds, fit_window};

/// The height a window may take, in logical pixels, on a screen with a work
/// area of `height` physical pixels at `scale`. The margin leaves room for the
/// title bar and a gap above the taskbar.
pub(super) fn room_in(height: f64, scale: f64) -> f32 {
    (height / scale - 80.0).max(200.0) as f32
}

/// The top of a window at `top` whose inner size is `height`, moved as little
/// as needed for its frame to lie in `work_area`; all in physical pixels.
pub(super) fn top_in(top: f64, height: f64, work_area: Bounds, scale: f64) -> f64 {
    let outer = Bounds {
        x: work_area.x,
        y: top,
        width: 0.0,
        height: height + GUIDE_CHROME.1 * scale,
    };
    fit_window(outer, work_area, true).y
}

/// The point of a window at `at`, `width` wide, that says which monitor it is
/// on: the middle of its top, as the corner lies in the resize border nobody
/// sees, past the edge of the screen; all in physical pixels.
pub(super) fn monitor_point(at: slint::PhysicalPosition, width: u32) -> (f64, f64) {
    (f64::from(at.x) + f64::from(width) / 2.0, at.y.into())
}

fn monitor_of(window: &slint::Window) -> Option<(Bounds, f64)> {
    let (x, y) = monitor_point(window.position(), window.size().width);
    crate::platform::monitor_at(x, y)
}

/// Windows leaves a window that sizes itself where its top is, its end under
/// the taskbar or off the screen.
pub(super) fn keep_end_on_screen(window: &slint::Window) {
    let size = window.size();
    if size.height == 0 || window.is_minimized() {
        return;
    }
    let at = window.position();
    if let Some((work_area, scale)) = monitor_of(window) {
        let top = top_in(at.y.into(), size.height.into(), work_area, scale).round() as i32;
        if top != at.y {
            window.set_position(slint::PhysicalPosition::new(at.x, top));
        }
    }
}

impl App {
    pub(super) fn connect_settings(self: &Rc<Self>) {
        self.follow_frame(&self.settings(), "Settings");
        let weak = Rc::downgrade(self);
        let s = &self.settings();
        let main = self.main.as_weak();
        macro_rules! forward {
            ($($on:ident => $invoke:ident($($arg:ident),*)),+ $(,)?) => {$(
                let m = main.clone();
                s.$on(move |$($arg),*| {
                    if let Some(main) = m.upgrade() {
                        main.$invoke($($arg),*);
                    }
                });
            )+};
        }
        forward!(
            on_appearance_chosen => invoke_appearance_chosen(choice),
            on_launch_at_login_toggled => invoke_launch_at_login_toggled(on),
            on_resume_after_sleep_toggled => invoke_resume_after_sleep_toggled(on),
            on_release_when_quiet_changed => invoke_release_when_quiet_changed(on, minutes),
            on_show_virtual_devices_toggled => invoke_show_virtual_devices_toggled(on),
            on_speaker_unhide_requested => invoke_speaker_unhide_requested(id),
            on_check_updates_automatically_toggled => invoke_check_updates_automatically_toggled(on),
            on_check_for_updates_requested => invoke_check_for_updates_requested(),
            on_setup_requested => invoke_setup_requested(),
        );
        let w = weak.clone();
        s.on_close_requested(move || with_app(&w, App::hide_settings));
        s.on_exit_requested(|| {
            let _ = slint::quit_event_loop();
        });
        let w = weak;
        s.window().on_close_requested(move || {
            with_app(&w, App::hide_settings);
            slint::CloseRequestResponse::HideWindow
        });
    }

    /// Opens Settings, or brings it to the front when it is open.
    pub fn show_settings(&self) {
        self.show_settings_state();
        let motion = self.main.global::<Motion>().get_on();
        // With animation effects off it shows at once, never blank first.
        let fading = motion && !self.settings.is_visible();
        self.settings().global::<Motion>().set_on(motion);
        if fading {
            self.settings().set_revealed(false);
            crate::platform::set_cloaked(self.settings().window(), true);
        } else if !self.settings.is_visible() {
            // A fading opening's timer left from just before has nothing to do.
            SETTINGS_OPENING.with(|count| count.set(count.get() + 1));
            crate::platform::set_cloaked(self.settings().window(), false);
            self.settings().set_revealed(true);
        }
        if let Err(error) = self.settings().show() {
            self.show_window_error(&error);
            return;
        }
        if fading {
            // Cloaked again once shown: a first opening has no native window
            // to cloak before it, and would show a black frame.
            crate::platform::set_cloaked(self.settings().window(), true);
            // The fade starts only from a drawn frame, as the flyout's does,
            // and only the latest opening's timer acts.
            let opening = SETTINGS_OPENING.with(|count| {
                count.set(count.get() + 1);
                count.get()
            });
            let settings = self.settings().as_weak();
            slint::Timer::single_shot(FLYOUT_FIRST_FRAME, move || {
                if SETTINGS_OPENING.with(Cell::get) != opening {
                    return;
                }
                if let Some(settings) = settings.upgrade() {
                    crate::platform::set_cloaked(settings.window(), false);
                    settings.set_revealed(true);
                }
            });
        }
        self.fit_rooms();
        self.settings().invoke_take_focus();
        crate::platform::bring_to_front(self.settings().window());
    }

    /// Caps Settings and Setup at the work area of the monitor each is on,
    /// again each time one moves to another monitor or that monitor's scale
    /// changes.
    pub(super) fn fit_rooms(&self) {
        let room = |window: &slint::Window| {
            monitor_of(window).map(|(work_area, scale)| room_in(work_area.height, scale))
        };
        if let Some(settings) = self.settings.built()
            && let Some(room) = room(settings.window())
        {
            settings.set_room(room);
        }
        if let Some(setup) = self.setup.built()
            && let Some(room) = room(setup.window())
        {
            setup.set_room(room);
        }
    }

    fn hide_settings(&self) {
        // A window that fails to hide stays open; the user can still close it.
        let _ = self.settings().hide();
    }

    /// Copies the main window's settings, after each refresh.
    pub(super) fn show_settings_state(&self) {
        let Some(s) = self.settings.built() else {
            return;
        };
        let (m, s) = (&self.main, &s);
        s.set_appearance(m.get_appearance());
        s.set_launch_at_login(m.get_launch_at_login());
        s.set_resume_after_sleep(m.get_resume_after_sleep());
        s.set_release_when_quiet(m.get_release_when_quiet());
        s.set_release_minutes(m.get_release_minutes());
        s.set_show_virtual_devices(m.get_show_virtual_devices());
        s.set_hidden_speakers(m.get_hidden_speakers());
        s.set_updater_available(m.get_updater_available());
        s.set_check_updates_automatically(m.get_check_updates_automatically());
    }
}
