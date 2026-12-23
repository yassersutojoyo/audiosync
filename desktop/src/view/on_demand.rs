//! A window built when it opens and dropped once it is closed: on the GPU
//! renderer each window shown once holds its own Skia context (about 70 MB of
//! private memory) until the window itself is dropped.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use audiosync_core::eq;
use slint::{ComponentHandle, ModelRc, PhysicalPosition, PhysicalSize, VecModel};

use super::{App, count, with_app};
use crate::{
    AboutDialog, EqualizerWindow, GuideWindow, KeyboardFocus, PasswordDialog, PinDialog,
    ZoneNameDialog,
};

pub(crate) struct OnDemand<T>(RefCell<Option<T>>);

impl<T> Default for OnDemand<T> {
    fn default() -> Self {
        Self(RefCell::new(None))
    }
}

impl<T: ComponentHandle> OnDemand<T> {
    /// The window, if it is built now.
    pub(crate) fn built(&self) -> Option<T> {
        self.0.borrow().as_ref().map(ComponentHandle::clone_strong)
    }

    fn keep(&self, window: &T) {
        *self.0.borrow_mut() = Some(window.clone_strong());
    }

    /// Whether the window is built and shows; a closed window is not built
    /// for the asking.
    pub(crate) fn is_visible(&self) -> bool {
        self.0
            .borrow()
            .as_ref()
            .is_some_and(|window| window.window().is_visible())
    }

    /// Takes the window out when it is built and hidden.
    fn take_hidden(&self) -> Option<T> {
        if self.built().is_some() && !self.is_visible() {
            self.0.borrow_mut().take()
        } else {
            None
        }
    }
}

/// Where a closed window was and its state a rebuild would lose.
#[derive(Default)]
pub(super) struct Kept {
    frames: HashMap<&'static str, (PhysicalPosition, PhysicalSize)>,
    steps_for_iphone: Option<bool>,
}

macro_rules! menu_keys {
    ($app:expr, $window:expr) => {{
        let weak = Rc::downgrade($app);
        let window = $window;
        let w = weak.clone();
        window.on_help_requested(move || with_app(&w, App::show_help));
        let w = weak.clone();
        window.on_new_zone_requested(move || with_app(&w, App::ask_new_zone));
        let w = weak.clone();
        window.on_refresh_devices(move || with_app(&w, |app| app.update(|b| b.refresh_devices())));
        let w = weak.clone();
        window.on_settings_requested(move || with_app(&w, App::show_settings));
        let w = weak.clone();
        window.on_equalizer_requested(move || with_app(&w, App::show_equalizer));
        let w = weak.clone();
        window.on_main_window_requested(move || with_app(&w, App::show_main));
        let w = weak;
        window.on_preset_shortcut(move |n| with_app(&w, |app| app.recall_preset_at(n)));
    }};
}

macro_rules! on_demand_windows {
    ($($name:ident: $ty:ty => $wire:ident;)+) => {
        impl App {$(
            pub(super) fn $name(&self) -> $ty {
                if let Some(window) = self.$name.built() {
                    return window;
                }
                let window = <$ty>::new().expect("a window builds");
                self.$name.keep(&window);
                let frame = self.kept.borrow().frames.get(stringify!($name)).copied();
                if let Some((position, size)) = frame {
                    window.window().set_position(position);
                    window.window().set_size(size);
                }
                let app = self.me.borrow().upgrade();
                if let Some(app) = app {
                    app.dress(&window);
                    app.$wire();
                }
                window
            }
        )+

            pub(super) fn dress_built_windows(&self) {
                $(
                    if let Some(window) = self.$name.built() {
                        self.dress(&window);
                    }
                )+
            }

            pub(super) fn show_focus_ring_in_built_windows(&self, shown: bool) {
                $(
                    if let Some(window) = self.$name.built() {
                        window.global::<KeyboardFocus>().set_shown(shown);
                    }
                )+
            }

            /// Drops every window built on demand that is closed, noting
            /// where each shown one is so its rebuild opens there.
            pub(super) fn drop_closed_windows(&self) {
                if let Some(remote) = self.remote_window.built() {
                    self.kept.borrow_mut().steps_for_iphone = Some(remote.get_steps_for_iphone());
                }
                $(
                    if let Some(window) = self.$name.built()
                        && window.window().is_visible()
                    {
                        let frame = (window.window().position(), window.window().size());
                        self.kept.borrow_mut().frames.insert(stringify!($name), frame);
                    }
                    drop(self.$name.take_hidden());
                )+
            }
        }
    };
}

on_demand_windows! {
    equalizer: EqualizerWindow => wire_equalizer;
    zone_dialog: ZoneNameDialog => connect_zone_dialog;
    pin_dialog: PinDialog => connect_pin_dialog;
    password_dialog: PasswordDialog => connect_password_dialog;
    about: AboutDialog => wire_about;
    guide: GuideWindow => wire_guide;
    help: crate::HelpWindow => wire_help;
    remote_window: crate::RemoteWindow => wire_remote;
    setup: crate::SetupWindow => connect_setup;
    settings: crate::SettingsWindow => wire_settings;
}

pub(super) fn quit() {
    let _ = slint::quit_event_loop();
}

impl App {
    fn wire_equalizer(self: &Rc<Self>) {
        let window = self.equalizer();
        let m = &self.models;
        window.set_gains(ModelRc::from(m.gains.clone()));
        window.set_preset_names(ModelRc::from(m.presets.clone()));
        let band_hz: Vec<f32> = eq::BAND_CENTERS_HZ.iter().map(|&hz| hz as f32).collect();
        window.set_band_hz(ModelRc::new(VecModel::from(band_hz)));
        window.set_max_gain(eq::MAX_GAIN_DB as f32);
        window.set_preset_count(count(eq::PRESETS.len()));
        window.on_exit_requested(quit);
        menu_keys!(self, &window);
        self.connect_equalizer();
        self.show_equalizer_state(&self.snapshot());
    }

    fn wire_guide(self: &Rc<Self>) {
        let window = self.guide();
        window.set_steps(ModelRc::from(self.guide_steps.clone()));
        window.on_exit_requested(quit);
        menu_keys!(self, &window);
        self.connect_guide();
    }

    fn wire_help(self: &Rc<Self>) {
        let window = self.help();
        window.set_updater_available(self.has_updater());
        window.on_exit_requested(quit);
        menu_keys!(self, &window);
        self.connect_help();
        self.refresh_help(&self.snapshot());
    }

    fn wire_remote(self: &Rc<Self>) {
        let window = self.remote_window();
        let iphone = self.kept.borrow().steps_for_iphone;
        if let Some(iphone) = iphone {
            window.set_steps_for_iphone(iphone);
        }
        window.on_exit_requested(quit);
        menu_keys!(self, &window);
        self.connect_remote();
        self.show_remote_state();
    }

    fn wire_about(self: &Rc<Self>) {
        menu_keys!(self, &self.about());
        self.connect_about();
    }

    fn wire_settings(self: &Rc<Self>) {
        menu_keys!(self, &self.settings());
        self.connect_settings();
        self.show_settings_state();
    }
}

#[cfg(test)]
mod tests {
    use i_slint_backend_testing::{ElementHandle, ElementQuery};
    use slint::{ComponentHandle, Model, ModelRc, PhysicalPosition, PhysicalSize, VecModel};

    use super::super::settings_window::{monitor_point, room_in, top_in};
    use super::super::tests::{
        advance_clock, app_over, draw_frames, draw_frames_at, hold_clock, press,
    };
    use crate::ui_model::MockBackend;
    use crate::window_rules::FocusInput;
    use crate::{HiddenItem, KeyboardFocus, SetupMicrophone, SetupNetwork, SetupWindow};

    macro_rules! each_window {
        ($check:ident) => {
            $check!(equalizer);
            $check!(zone_dialog);
            $check!(pin_dialog);
            $check!(password_dialog);
            $check!(about);
            $check!(guide);
            $check!(help);
            $check!(remote_window);
            $check!(setup);
            $check!(settings);
        };
    }

    /// The list hands a window the appearance and the focus ring, so one
    /// added to ui/ must be on it, and among the windows these tests check.
    // covers: S452
    #[test]
    fn every_window_in_the_ui_files_is_on_the_list_and_checked() {
        let source = include_str!("on_demand.rs").replace("\r\n", "\n");
        let list = source
            .split_once("\non_demand_windows! {\n")
            .and_then(|(_, rest)| rest.split_once("\n}\n"))
            .expect("the list")
            .0;
        for file in std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/ui")).unwrap() {
            let ui = std::fs::read_to_string(file.unwrap().path()).unwrap();
            for line in ui.lines() {
                let Some((window, "Window {" | "Dialog {")) = line
                    .strip_prefix("export component ")
                    .and_then(|rest| rest.split_once(" inherits "))
                else {
                    continue;
                };
                // Built with the app, and named in `note_focus_input`.
                if ["MainWindow", "TrayFlyout"].contains(&window) {
                    continue;
                }
                let entry = list
                    .lines()
                    .find(|entry| {
                        entry
                            .replace("crate::", "")
                            .contains(&format!(": {window} =>"))
                    })
                    .unwrap_or_else(|| panic!("{window} is not on the list"));
                let name = entry.trim().split(':').next().unwrap_or_default();
                assert!(source.contains(&format!("$check!({name});")), "{name}");
            }
        }
    }

    #[test]
    fn no_window_is_built_before_it_opens() {
        let app = app_over(MockBackend::new());
        app.refresh();
        app.poll();
        draw_frames();
        macro_rules! unbuilt {
            ($name:ident) => {
                assert!(app.$name.built().is_none(), stringify!($name));
            };
        }
        each_window!(unbuilt);
    }

    #[test]
    fn a_closed_window_is_dropped_and_opens_again_where_it_was() {
        let app = app_over(MockBackend::new());
        macro_rules! reopens_in_place {
            ($name:ident) => {
                let window = app.$name();
                window.show().expect("the window shows");
                window.window().set_position(PhysicalPosition::new(123, 45));
                window.window().set_size(PhysicalSize::new(610, 470));
                app.drop_closed_windows();
                window.hide().expect("the window hides");
                drop(window);
                app.drop_closed_windows();
                assert!(app.$name.built().is_none(), stringify!($name));
                // A headless window has no position: the kept one is what it read.
                let kept = app.kept.borrow().frames.get(stringify!($name)).copied();
                assert_eq!(
                    kept.map(|(_, size)| size),
                    Some(PhysicalSize::new(610, 470)),
                    stringify!($name)
                );
                let again = app.$name();
                assert_eq!(
                    again.window().size(),
                    PhysicalSize::new(610, 470),
                    stringify!($name)
                );
            };
        }
        each_window!(reopens_in_place);
    }

    #[test]
    fn closing_or_refreshing_a_closed_window_builds_nothing() {
        let app = app_over(MockBackend::new());
        app.hide_equalizer();
        app.cancel_pin();
        app.close_pin_preview();
        app.hide_dialog();
        app.cancel_password();
        app.hide_setup();
        app.show_setup_check(None, crate::setup_check::Microphone::Blocked);
        app.refresh();
        macro_rules! unbuilt {
            ($name:ident) => {
                assert!(app.$name.built().is_none(), stringify!($name));
            };
        }
        each_window!(unbuilt);
        app.show_setup();
        assert_eq!(
            app.setup().get_microphone(),
            crate::SetupMicrophone::Blocked,
            "a rebuilt Check Setup shows the last microphone reading"
        );
    }

    #[test]
    fn a_dropped_window_is_freed() {
        let app = app_over(MockBackend::new());
        macro_rules! freed {
            ($name:ident) => {
                let weak = app.$name().as_weak();
                app.$name().show().expect("the window shows");
                draw_frames();
                app.$name().hide().expect("the window hides");
                app.drop_closed_windows();
                assert!(weak.upgrade().is_none(), stringify!($name));
            };
        }
        each_window!(freed);
    }

    /// A window built after a Tab shows the ring as one that was open then.
    // covers: S452
    #[test]
    fn the_focus_ring_follows_the_keyboard_and_the_pointer_in_every_window() {
        let app = app_over(MockBackend::new());
        let mut wrong = Vec::new();
        macro_rules! follows {
            ($name:ident) => {
                app.note_focus_input(FocusInput::Tab);
                let window = app.$name();
                for (input, shown, when) in [
                    (None, true, "built after a Tab"),
                    (Some(FocusInput::Pointer), false, "a press while open"),
                    (Some(FocusInput::Tab), true, "a Tab while open"),
                ] {
                    if let Some(input) = input {
                        app.note_focus_input(input);
                    }
                    if window.global::<KeyboardFocus>().get_shown() != shown {
                        wrong.push(format!("{}: {when}", stringify!($name)));
                    }
                }
            };
        }
        each_window!(follows);
        assert!(wrong.is_empty(), "{wrong:#?}");
        for (input, shown) in [(FocusInput::Pointer, false), (FocusInput::Tab, true)] {
            app.note_focus_input(input);
            assert_eq!(app.main.global::<KeyboardFocus>().get_shown(), shown);
            assert_eq!(app.flyout.global::<KeyboardFocus>().get_shown(), shown);
        }
    }

    /// Each window's own scope for Escape took a Tab and showed nothing. A
    /// window that isn't active draws no focus, so where the two pictures are
    /// the same nothing shows it.
    // covers: S452
    #[test]
    fn every_tab_stop_shows_the_focus_in_every_window() {
        let app = app_over(MockBackend::new());
        app.note_focus_input(FocusInput::Tab);
        let mut wrong = Vec::new();
        let mut check = |name: &str, window: &slint::Window| {
            window.show().expect("the window shows");
            draw_frames();
            let picture = |active: bool| {
                window.dispatch_event(slint::platform::WindowEvent::WindowActiveChanged(active));
                draw_frames();
                let shot = window.take_snapshot().expect("the window draws");
                shot.as_bytes().to_vec()
            };
            picture(true);
            let mut first = None;
            for stop in 1..=40 {
                press(window, slint::platform::Key::Tab);
                let focused = picture(true);
                if focused == picture(false) {
                    wrong.push(format!("{name}: Tab {stop}"));
                }
                picture(true);
                if first.as_ref() == Some(&focused) {
                    break;
                }
                first.get_or_insert(focused);
            }
            window.hide().expect("the window hides");
        };
        macro_rules! shows {
            ($name:ident) => {
                check(stringify!($name), app.$name().window());
            };
        }
        each_window!(shows);
        // Built with the app.
        check("flyout", app.flyout.window());
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// The left, top, right and bottom, in pixels, of what an active `window`,
    /// 480 px wide and `height` px high, draws for the focus after each of 12
    /// Tabs and 12 Shift+Tabs; zeros where nothing shows it.
    fn focus_drawn(window: &slint::Window, height: u32) -> Vec<[i32; 4]> {
        use slint::platform::{Key, WindowEvent};
        let picture = |active: bool| {
            window.dispatch_event(WindowEvent::WindowActiveChanged(active));
            draw_frames_at(480, height);
            window.take_snapshot().expect("the window draws")
        };
        draw_frames_at(480, height);
        picture(true);
        [Key::Tab, Key::Backtab]
            .into_iter()
            .flat_map(|key| std::iter::repeat_n(key, 12))
            .map(|key| {
                let text: slint::SharedString = key.into();
                window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
                window.dispatch_event(WindowEvent::KeyReleased { text });
                draw_frames_at(480, height);
                // The scroll bar shows for a second after the rows move.
                advance_clock(std::time::Duration::from_secs(2));
                draw_frames_at(480, height);
                let on = window.take_snapshot().expect("the window draws");
                let off = picture(false);
                picture(true);
                on.as_slice()
                    .iter()
                    .zip(off.as_slice())
                    .enumerate()
                    .filter(|(_, (on, off))| on != off)
                    .map(|(at, _)| (at as i32 % 480, at as i32 / 480))
                    .fold(None, |drawn, (x, y)| {
                        let [left, top, right, _] = drawn.unwrap_or([x, y, x, y]);
                        Some([left.min(x), top, right.max(x + 1), y + 1])
                    })
                    .unwrap_or_default()
            })
            .collect()
    }

    /// In a window too low for its content each Tab reaches the control it
    /// reaches in one that shows everything and draws its focus as large, and
    /// the view stays where it is when the control already shows.
    // covers: S435, S452
    #[test]
    fn tab_shows_the_whole_control_it_reaches_where_a_window_scrolls() {
        const WHOLE: u32 = 1200;
        const LOW: u32 = 300;
        // The lowest line under the rows is Setup's, with Done.
        const VIEW: i32 = LOW as i32 - 80;
        hold_clock();
        let app = app_over(MockBackend::new());
        app.note_focus_input(FocusInput::Tab);
        app.setup().set_network(SetupNetwork::Public);
        app.setup().set_microphone(SetupMicrophone::Blocked);
        let hidden = ["Desk", "Shelf"].map(|name| HiddenItem {
            id: name.into(),
            name: name.into(),
            ..Default::default()
        });
        app.settings()
            .set_hidden_speakers(ModelRc::new(VecModel::from(hidden.to_vec())));
        app.remote_window().set_remote_on(true);
        app.remote_window().set_listening(true);
        let mut wrong = Vec::new();
        let mut check = |name: &str, window: &slint::Window| {
            window.show().expect("the window shows");
            let [whole, low] = [WHOLE, LOW].map(|height| {
                app.setup().set_room(height as f32);
                app.settings().set_room(height as f32);
                focus_drawn(window, height)
            });
            // Shrinking to LOW already scrolls to the control with the focus.
            let mut scrolled = None;
            let mut scrolls = false;
            for (step, (whole, low)) in whole.iter().zip(&low).enumerate() {
                let stop = format!("{name}, key {}", step + 1);
                let now = whole[1] - low[1];
                let same = [0, 2, 3].map(|side| whole[side] - low[side]);
                if now < 0 || same[0] != 0 || same[1] != 0 || (same[2] - now).abs() > 1 {
                    wrong.push(format!("{stop}: {low:?} shows for {whole:?}"));
                    continue;
                }
                // The buttons under the rows, which stay at the window's end.
                if now == (WHOLE - LOW) as i32 {
                    continue;
                }
                if let Some(before) = scrolled.replace(now)
                    && whole[1] >= before
                    && whole[3] <= before + VIEW
                    && (now - before).abs() > 1
                {
                    wrong.push(format!("{stop}: the view moves from {before} to {now}"));
                }
                scrolls |= now > 0;
            }
            if !scrolls {
                wrong.push(format!("{name} never scrolls"));
            }
            window.hide().expect("the window hides");
        };
        check("Setup", app.setup().window());
        check("Settings", app.settings().window());
        check("Web Remote", app.remote_window().window());
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// A window adapter that sizes a window as slint's winit backend 1.18
    /// does: before the native window exists it holds the layout's minimum
    /// size, and the native window, made later in the event loop, takes the
    /// preferred size unless `set_size` was called.
    struct WinitLike {
        window: slint::Window,
        renderer: slint::platform::software_renderer::SoftwareRenderer,
        size: std::cell::Cell<slint::LogicalSize>,
        preferred: std::cell::Cell<slint::LogicalSize>,
        explicit: std::cell::Cell<bool>,
        pending: std::cell::Cell<bool>,
    }

    thread_local! {
        static WINIT_LIKE: std::cell::RefCell<Vec<std::rc::Weak<WinitLike>>> =
            std::cell::RefCell::default();
    }

    impl WinitLike {
        fn resize(&self, size: slint::LogicalSize) {
            self.size.set(size);
            self.window
                .dispatch_event(slint::platform::WindowEvent::Resized { size });
        }

        /// The event loop's turn: makes the native windows shown since.
        fn make_native_windows() {
            let windows: Vec<_> = WINIT_LIKE.with(|all| {
                all.borrow()
                    .iter()
                    .filter_map(std::rc::Weak::upgrade)
                    .collect()
            });
            for adapter in windows {
                if adapter.pending.replace(false) && !adapter.explicit.get() {
                    adapter.resize(adapter.preferred.get());
                }
            }
        }
    }

    impl slint::platform::WindowAdapter for WinitLike {
        fn window(&self) -> &slint::Window {
            &self.window
        }

        fn size(&self) -> PhysicalSize {
            self.size.get().to_physical(self.window.scale_factor())
        }

        fn set_size(&self, size: slint::WindowSize) {
            self.explicit.set(true);
            self.resize(size.to_logical(self.window.scale_factor()));
        }

        fn set_visible(&self, visible: bool) -> Result<(), slint::PlatformError> {
            self.pending.set(visible);
            Ok(())
        }

        fn renderer(&self) -> &dyn slint::platform::Renderer {
            &self.renderer
        }

        fn update_window_properties(&self, properties: slint::platform::WindowProperties<'_>) {
            let constraints = properties.layout_constraints();
            self.preferred.set(constraints.preferred);
            let mut size = self.size.get();
            if let Some(min) = constraints.min {
                size.width = size.width.max(min.width);
                size.height = size.height.max(min.height);
            }
            if let Some(max) = constraints.max {
                size.width = size.width.min(max.width);
                size.height = size.height.min(max.height);
            }
            if size != self.size.get() {
                self.resize(size);
            }
        }
    }

    struct WinitLikePlatform;

    impl slint::platform::Platform for WinitLikePlatform {
        fn create_window_adapter(
            &self,
        ) -> Result<std::rc::Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
            let adapter = std::rc::Rc::new_cyclic(|me: &std::rc::Weak<WinitLike>| WinitLike {
                window: slint::Window::new(me.clone()),
                renderer: slint::platform::software_renderer::SoftwareRenderer::new(),
                size: std::cell::Cell::default(),
                preferred: std::cell::Cell::default(),
                explicit: std::cell::Cell::new(false),
                pending: std::cell::Cell::new(false),
            });
            WINIT_LIKE.with(|all| all.borrow_mut().push(std::rc::Rc::downgrade(&adapter)));
            Ok(adapter)
        }
    }

    /// The PIN dialog fitted its height before its native window existed,
    /// at the layout's minimum width it held then: it opened 141 px wide,
    /// its message on 6 lines.
    #[test]
    fn the_pin_dialog_opens_at_its_380_px_width() {
        slint::platform::set_platform(Box::new(WinitLikePlatform)).expect("a fresh test thread");
        let app = app_over(MockBackend::new());
        app.preview_pin(false);
        WinitLike::make_native_windows();
        let window = app.pin_dialog();
        assert_eq!(window.window().size().width, 380);
    }

    /// Every window built on open takes the width its .slint file declares.
    #[test]
    fn each_window_built_on_open_opens_at_its_declared_width() {
        slint::platform::set_platform(Box::new(WinitLikePlatform)).expect("a fresh test thread");
        let app = app_over(MockBackend::new());
        macro_rules! opens_at {
            ($name:ident, $width:expr) => {
                let window = app.$name();
                window.show().expect("the window shows");
                WinitLike::make_native_windows();
                assert_eq!(window.window().size().width, $width, stringify!($name));
            };
        }
        opens_at!(equalizer, 520);
        opens_at!(zone_dialog, 380);
        opens_at!(pin_dialog, 380);
        opens_at!(password_dialog, 380);
        opens_at!(about, 360);
        opens_at!(guide, 460);
        opens_at!(help, 640);
        opens_at!(remote_window, 460);
        opens_at!(setup, 480);
        opens_at!(settings, 460);
    }

    /// The rows of Setup that draw into the 14 px they leave free at their
    /// bottom (`SetupRow`, ui/setup.slint), and a Done button cut off by the
    /// window's end.
    fn setup_overlaps(setup: &SetupWindow) -> Vec<String> {
        let shot = setup.window().take_snapshot().expect("Setup draws");
        let scale = setup.window().scale_factor();
        let window_end = shot.height() as f32 / scale;
        let px = |logical: f32| (logical * scale) as usize;
        let pixel = |x: usize, y: usize| shot.as_slice()[y * shot.width() as usize + x];
        let rows = ElementQuery::from_root(setup)
            .match_inherits("SetupRow")
            .find_all();
        assert_eq!(rows.len(), 4, "Setup's rows");
        let mut overlaps = Vec::new();
        for (row, name) in rows
            .iter()
            .zip(["network", "firewall", "capture", "microphone"])
        {
            let (at, size) = (row.absolute_position(), row.size());
            let end = (at.y + size.height).min(window_end);
            let blank = pixel(px(at.x + 6.0), px(at.y + 7.0));
            // From the texts' left edge, clear of the card's border.
            let (left, right) = (px(at.x + 50.0), px(at.x + size.width - 16.0));
            let drawn = (px(end - 12.0)..px(end - 2.0))
                .any(|y| (left..right).any(|x| pixel(x, y) != blank));
            if drawn {
                overlaps.push(format!("the {name} row, {} px high", size.height));
            }
        }
        let done = ElementHandle::find_by_accessible_label(setup, "Done")
            .next()
            .expect("the Done button");
        if done.absolute_position().y + done.size().height > window_end {
            overlaps.push(format!("Done, in a window {window_end} px high"));
        }
        overlaps
    }

    /// On a Public network the state's three lines ran into the next row.
    // covers: S435
    #[test]
    fn setups_rows_hold_their_texts_in_every_state_and_at_every_scale() {
        slint::platform::set_platform(Box::new(WinitLikePlatform)).expect("a fresh test thread");
        let app = app_over(MockBackend::new());
        let mut overlaps = Vec::new();
        for scale_factor in [1.0, 1.25, 1.5, 2.0] {
            for (network, microphone) in [
                (SetupNetwork::Unknown, SetupMicrophone::NotUsed),
                (SetupNetwork::Private, SetupMicrophone::Working),
                (SetupNetwork::Public, SetupMicrophone::Blocked),
                (SetupNetwork::Offline, SetupMicrophone::NotUsed),
            ] {
                let setup = app.setup();
                setup
                    .window()
                    .dispatch_event(slint::platform::WindowEvent::ScaleFactorChanged {
                        scale_factor,
                    });
                app.show_setup();
                WinitLike::make_native_windows();
                // Whatever the test machine's screen is.
                setup.set_room(0.0);
                // As a reading that comes in while the window shows.
                setup.set_network(network);
                setup.set_microphone(microphone);
                // A frame builds the state's lines; the loop's next turn fits
                // the window to them.
                for _ in 0..2 {
                    setup.window().take_snapshot().expect("Setup draws");
                    slint::platform::update_timers_and_animations();
                }
                for overlap in setup_overlaps(&setup) {
                    overlaps.push(format!(
                        "{scale_factor}x, {network:?}, {microphone:?}: {overlap}"
                    ));
                }
                app.hide_setup();
                drop(setup);
                app.drop_closed_windows();
            }
        }
        assert!(overlaps.is_empty(), "{overlaps:#?}");
    }

    /// Setup opened at 130 on an 800 x 600 screen and grew to 472 px, so Done
    /// was under the taskbar.
    // covers: S435
    #[test]
    fn a_window_that_grows_past_the_screens_end_moves_up_by_what_is_missing() {
        let work_area = |scale: f64| crate::placement::Bounds {
            x: 0.0,
            y: 0.0,
            width: 800.0 * scale,
            height: 552.0 * scale,
        };
        for scale in [1.0, 1.5] {
            let top = |top: f64, height: f64| {
                top_in(top * scale, height * scale, work_area(scale), scale) / scale
            };
            assert_eq!(
                top(130.0, 472.0),
                41.0,
                "{scale}: its end is off the screen"
            );
            assert_eq!(top(20.0, 472.0), 20.0, "{scale}: it fits where it is");
            assert_eq!(top(130.0, 600.0), 0.0, "{scale}: taller than the screen");
        }
        // A 1080p screen above the main one, its 48 px taskbar at the top.
        let above = crate::placement::Bounds {
            x: -1920.0,
            y: -1032.0,
            width: 1920.0,
            height: 1032.0,
        };
        let top = |top: f64, height: f64| top_in(top, height, above, 1.0);
        assert_eq!(top(-300.0, 472.0), -511.0, "its end is on the main screen");
        assert_eq!(top(-900.0, 472.0), -900.0, "it fits where it is");
        assert_eq!(
            top(-1070.0, 472.0),
            -1032.0,
            "its title is under the taskbar"
        );
        assert_eq!(top(-300.0, 1200.0), -1032.0, "taller than the screen");
    }

    /// Windows' frame has a resize border nobody sees: at the left edge of a
    /// second screen the window's corner is 7 px into the first one.
    // covers: S435
    #[test]
    fn a_window_at_the_edge_of_a_second_screen_is_fitted_to_that_screen() {
        let screen = |x: f64, height: f64| crate::placement::Bounds {
            x,
            y: 0.0,
            width: 1920.0,
            height,
        };
        let [first, second] = [screen(0.0, 1032.0), screen(1920.0, 2112.0)];
        for (left, on) in [
            (-7, first),
            (700, first),
            (1913, second),
            (1920 + 1920 - 489, second),
        ] {
            let (x, y) = monitor_point(PhysicalPosition::new(left, 700), 480);
            assert_eq!(
                crate::placement::monitor_at(&[first, second], x, y),
                Some(on),
                "a window at {left}"
            );
        }
    }

    /// Both warnings need more height than a 1080p screen has at 175 %.
    // covers: S435
    #[test]
    fn setup_keeps_done_on_a_1080p_screen_and_scrolls_its_rows_only_when_it_must() {
        slint::platform::set_platform(Box::new(WinitLikePlatform)).expect("a fresh test thread");
        let app = app_over(MockBackend::new());
        let mut wrong = Vec::new();
        for (scale_factor, scrolls) in [(1.25, false), (1.75, true), (2.0, true)] {
            let setup = app.setup();
            let window = setup.window();
            window
                .dispatch_event(slint::platform::WindowEvent::ScaleFactorChanged { scale_factor });
            app.show_setup();
            WinitLike::make_native_windows();
            // The work area over Windows' 48 px taskbar.
            let scale = f64::from(scale_factor);
            let room = room_in(1080.0 - 48.0 * scale, scale);
            setup.set_room(room);
            setup.set_network(SetupNetwork::Public);
            setup.set_microphone(SetupMicrophone::Blocked);
            let turns = |count: usize| {
                for _ in 0..count {
                    window.take_snapshot().expect("Setup draws");
                    slint::platform::update_timers_and_animations();
                }
            };
            turns(2);
            // Only the rows that show, at least in part, are found.
            let rows = || -> Vec<f32> {
                ElementQuery::from_root(&setup)
                    .match_inherits("SetupRow")
                    .find_all()
                    .iter()
                    .map(|row| row.absolute_position().y)
                    .collect()
            };
            let done = ElementHandle::find_by_accessible_label(&setup, "Done")
                .next()
                .expect("the Done button");
            let height = window.size().to_logical(scale_factor).height;
            if height > room + 1.0 {
                wrong.push(format!(
                    "{scale_factor}x: {height} px high, with room for {room}"
                ));
            }
            if done.absolute_position().y + done.size().height > height.min(room) {
                wrong.push(format!("{scale_factor}x: Done is off the screen"));
            }
            if done.size().height > 40.0 {
                wrong.push(format!(
                    "{scale_factor}x: Done is {} px high",
                    done.size().height
                ));
            }
            let before = rows();
            let position = slint::LogicalPosition::new(200.0, 150.0);
            window.dispatch_event(slint::platform::WindowEvent::PointerMoved { position });
            for _ in 0..10 {
                window.dispatch_event(slint::platform::WindowEvent::PointerScrolled {
                    position,
                    delta_x: 0.0,
                    delta_y: -120.0,
                });
                // The wheel glides on the real clock here.
                std::thread::sleep(std::time::Duration::from_millis(50));
                turns(1);
            }
            std::thread::sleep(std::time::Duration::from_millis(400));
            turns(1);
            let after = rows();
            let moved = before.len() != after.len()
                || before.iter().zip(&after).any(|(a, b)| (a - b).abs() > 1.0);
            if moved != scrolls {
                wrong.push(format!(
                    "{scale_factor}x: the wheel moves the rows from {before:?} to {after:?}"
                ));
            }
            // The last row's button, above the line with Done once scrolled to.
            let end = ElementHandle::find_by_accessible_label(
                &setup,
                "Open Privacy Settings, Microphone",
            )
            .next()
            .map(|button| button.absolute_position().y + button.size().height);
            if end.is_none_or(|end| end > done.absolute_position().y) {
                wrong.push(format!(
                    "{scale_factor}x: the last row's button ends at {end:?}"
                ));
            }
            app.hide_setup();
            drop(setup);
            app.drop_closed_windows();
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn web_remote_keeps_its_phone_choice_over_a_rebuild() {
        let app = app_over(MockBackend::new());
        app.show_remote();
        app.remote_window().set_steps_for_iphone(false);
        app.remote_window().hide().expect("the window hides");
        app.drop_closed_windows();
        assert!(app.remote_window.built().is_none());
        app.show_remote();
        assert!(!app.remote_window().get_steps_for_iphone());
    }

    #[test]
    fn a_rebuilt_equalizer_and_settings_show_the_current_state() {
        let app = app_over(MockBackend::new());
        let mut on = app.snapshot().equalizer;
        on.enabled = true;
        app.update(|backend| backend.set_equalizer(on));
        app.show_equalizer();
        assert!(app.equalizer().get_enabled());
        assert_eq!(app.equalizer().get_band_hz().row_count(), 10);
        app.show_settings();
        assert_eq!(app.settings().get_appearance(), app.main.get_appearance());
    }
}
