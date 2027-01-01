# Platform differences

AudioSync is meant to behave the same on macOS, Windows and Linux. This page lists the places where it can't, because the system it runs on doesn't offer what the other two do or has its own rules. If you find a difference that isn't here, it's a bug, so please [open an issue](https://github.com/yassersutojoyo/audiosync/issues).

## Hearing the source twice

- **Mac:** the app or system sound AudioSync captures is muted where it used to play, so you only hear AudioSync's delayed copies. macOS can capture and mute an app's sound in one step.
- **Windows:** Windows can't mute an app without also silencing the capture. So while AudioSync streams the whole system, it makes a virtual output (a virtual cable, for example) Windows' default and puts your default back when it stops. With one app as the source, it moves only that app. Windows remembers that move and only takes it back while the app is open, so if you close the app before AudioSync, a small AudioSync process with no window or tray icon stays after you quit, also after a restart, until the app is open again and back on its own output. The Mac and Linux need nothing like it, since they never move the source app's output. With no virtual output on the PC, your default output simply gets no copy from AudioSync, since it already plays the original. Windows has no way for an app to create an output without installing a driver, so the x64 installer adds VB-CABLE by VB-Audio as that output, and Fix It on the double-audio notice adds it on a PC the installer didn't reach. The Mac and Linux need no driver for this. If the PC loses power mid-stream, Windows keeps the virtual output as the default, so while AudioSync has moved something it also adds a startup entry that puts your output back at your next sign-in and then removes itself.
- **Linux:** AudioSync adds its own silent output to PipeWire while it runs and makes it the default while the whole system streams, so no virtual output is needed. That output goes away with AudioSync, so after a power cut PipeWire plays on a real output again without any startup entry. An app you choose as the source keeps playing on its own output too, as in 0.9.4.

With every speaker off, the Mac is silent while AudioSync streams, and Windows and Linux let the computer play. That's how 0.9.4 already worked, not something the systems force. It comes from how each one goes silent:

- **Mac:** AudioSync has macOS mute what it captures for as long as it streams, so nothing moves, and you hear nothing until your first speaker plays.
- **Windows and Linux:** AudioSync moves the default output, and only while a speaker is on. The computer goes silent the moment you switch the first one on, so there's nothing to hear until that speaker plays. It stays silent when a speaker drops out, is away or is held by another app. It plays again only when no speaker is on, or when every speaker that's on is an output of the computer that is unplugged or missing. An output you pick as the system's default while a speaker plays the whole system plays along until you stop. The apps that play follow the move with a gap of about a tenth of a second. A call that's already running is pointed at your own output first, so it doesn't make that move, though the caller can still drop out for a moment.

## Switching the output while music plays

- **Linux with PipeWire 1.0.5** (Ubuntu 24.04 ships it): if you pick another output while the whole system streams, a player that talks to PipeWire directly can go silent until you start it again. In our tests that was `pw-play`, in about 3 of 100 switches; mpv and GStreamer kept playing. With PipeWire 1.4.2 (Debian 13) it didn't happen once in 895 switches.

## Stopping while a speaker you switched off still fades

- **Mac:** a stop waits for that speaker's fade as well, so the computer's own sound comes back once every speaker is silent.
- **Windows and Linux:** the computer's own sound comes back once the speakers that were still on have faded, so it can play beside the last of the other fade. The output's level from before the stream follows when that fade ends. In our tests, on stand-in outputs, an output found at 40% and turned up to 90% played the computer's own sound at 90% for 160 to 960 ms, then at 40%. 0.9.4 does the same.

## When the system doesn't report a new default output

AudioSync moves the default output while the whole system streams, and listens for changes of it.

- **Linux:** PipeWire can keep a change from AudioSync when another program connects to it at that moment. AudioSync then asks PipeWire for the default again. If a speaker drops out at such a moment, the computer's output can still end up on another one, at that output's own volume, and it stays there until you pick one.
- **Windows:** AudioSync reads the default from Windows each time it checks, so there's nothing to ask again.
- **Mac:** AudioSync doesn't move the default. It reads it again every 30 seconds in case macOS didn't report a change. That's from the code; we haven't tested it.

## Plugging in headphones while the whole system streams

- **Mac and Linux:** the system's default can move to the new headphones (macOS does), or stay on AudioSync's silent output (PipeWire does), but either way they stay silent until you switch them on in AudioSync, and then they get its delayed copy like any other output. Unplugging them changes nothing for the other speakers.
- **Windows:** when Windows makes the new headphones its default by itself, AudioSync can't tell that from your own pick, so it leaves the default alone for the rest of the stream. The headphones play the original sound right away, ahead of the network speakers, and get no copy from AudioSync. When you unplug them and Windows goes back to your speakers, the speakers play the original too: they lose AudioSync's copy and run ahead of the network speakers until you stop and start streaming. Headphones that Windows doesn't make its default stay silent until you switch them on, as on the Mac.

## Calls while the whole system streams

An app that's using a microphone, like a call, is left out of a whole-system stream, so you hear the call right away on your own output instead of late on the network speakers. It joins the stream again a few seconds after it stops using the microphone. The whole app leaves, so music playing in the same browser as the call leaves the stream with it.

- **Mac:** the app is left out of what AudioSync captures, so macOS plays it on your output as usual. No app can hold on to a Mac output the way the Windows case below describes, so there's nothing like it here.
- **Windows:** the app's own output is set to the output that was your default before AudioSync switched it. A browser moves with it: Edge on Windows 11 moved a sound it was already playing in under a tenth of a second, and Chrome on a test server played a call's sound on your own output when the call was joined the usual way, microphone first. An app that keeps playing on one output it picked for itself can't be moved this way, and its call stays in the stream. Sometimes AudioSync has to capture everything except itself in one piece, for example when the volume of the silent output AudioSync switched to is nearly at zero; Windows can't leave a second app out of that, so the call is in the stream for as long as it lasts. The same happens for a moment when you unmute the computer during a call on an output AudioSync captures directly. And the first call since AudioSync started, in an app that's already playing something, can be on the network speakers for a few hundredths of a second, because Windows takes that long to open a separate capture of your music. Windows' communications output is never the one AudioSync switches to. When AudioSync can't switch your default at all, for example because your microphone is a virtual cable whose other end would be the silent output, the call stays on your default output, which gets no copy, and AudioSync captures the other apps there one by one instead of that output as a whole; a song that starts during the call can lose its first 10 to 20 milliseconds that way. Zoom and Teams as desktop apps haven't been tested, so how they behave here is unknown. If that output goes away during the call, for example a Bluetooth headset switching to hands-free, the call moves to the output Windows uses for calls. If Windows refuses to move the app at all, its call stays in the stream so you still hear it, and AudioSync keeps trying while the call lasts.
- **Linux:** the app's playback is pointed at the output that was your default before AudioSync's own output took over. PipeWire has no way for an app to hold on to AudioSync's output against that, so there's nothing like the Windows case above. If AudioSync is killed during the call, the app stays pointed at that output, which is a real one, so it isn't silent. A noise filter or an equalizer, such as EasyEffects, doesn't count as a call, though it uses the microphone. When your default output is such an equalizer, AudioSync never captures the equalizer's own playback to your speakers, so a call pointed at it stays out, and AudioSync's copy for that output doesn't come back into the stream. If that output goes away during the call, for example a Bluetooth headset switching to hands-free, the call moves to the output PipeWire ranks first after it, the headset's hands-free output included.
- **Windows and Linux:** apps are told apart by their program's file name, so a voice assistant that runs in Python takes the sound of every other Python app out of the stream with it. The Mac goes by the app itself.

## An equalizer that passes the sound on

- **Windows:** an app that records one output and plays it on another, like an equalizer on a virtual cable, is left out of a whole-system stream, since what it records is captured already. AudioSync also doesn't pick VB-CABLE as its silent output while another app uses that cable, so the equalizer doesn't pass on the sound AudioSync already captures. Windows doesn't say which app records and which plays, so AudioSync goes by the levels Windows reports for each app on each output, and an app counts as a relay only while something else plays on the output it reads, or while it is silent everywhere. An equalizer that records the cable's recording device counts as a call instead (see above).
- **Mac:** not measured yet.

## Another app takes an output for itself

An app can take an output for itself alone. AudioSync keeps that speaker switched on and plays to it again once it's free. What it tells you meanwhile differs.

- **Windows:** a notice says the output is in use by another app, also when it's taken while AudioSync already plays to it.
- **Mac:** the notice shows only when the output is taken before AudioSync starts playing to it. Taken in the middle of a stream, it counts as a speaker that stopped playing: it stays on and is tried again every 10 seconds, with no notice.
- **Linux:** PipeWire shares an output between apps and never tells AudioSync that one holds it, so this notice doesn't come up. An output PipeWire can't open is tried again and gets the disconnected notice after 30 seconds.

## A speaker that can't start with a preset

When you choose a preset and a speaker it switches on turns out not to work, you get a notice on all three. Where it says so differs.

- **Windows and Linux:** for the first 30 seconds the speaker is added to the preset's own notice, as its name followed by "(Couldn't start)". These still get a notice of their own: an AirPlay speaker that needs a password, a PIN, a code again or AirPlay 2, that didn't accept its pairing or that can't get its timing, and a Google Cast speaker another app took over or that didn't prove it's genuine.
- **Mac:** every speaker that can't start gets a notice of its own. The preset's notice only names speakers that were left off from the start, such as one that isn't found.

## Now Playing

- **Mac:** macOS doesn't let apps read its system-wide Now Playing info, so AudioSync talks to Spotify and Music directly, and macOS asks once whether AudioSync may control each of them. Every other player (YouTube in Safari or Chrome, for example) comes through the bundled mediaremote-adapter, which runs under the system's own `/usr/bin/perl`; it shows only the player macOS calls now playing, and only when Spotify and Music aren't playing. The card shows the transport buttons that player reports, so a YouTube video has Play/Pause but no Next. When the adapter is missing or fails, the card shows Spotify and Music only. These rules live in the Mac app, since Windows and Linux read every player from the system already.
- **Windows and Linux:** any player that reports what it plays shows up (Windows' media sessions, MPRIS on Linux), with no permission prompt.

## Where the app lives

- **Mac:** a menu bar item plus a main window. About, Check for Updates and the Guide sit in the app's menus in the macOS menu bar, since every Mac app has them there. Hide Dock Icon When Window Closes is a Mac-only setting, because only macOS has a Dock.
- **Windows and Linux:** a window plus a tray icon. Those menu items sit in the gear menu in the window, since there's no app menu bar at the top of the screen.
- **Linux:** the tray icon needs a desktop that shows StatusNotifier icons. Without one, AudioSync runs as a window only: closing the window quits, and a launch at sign-in opens the window. Clicking the icon opens the tray panel by the pointer, since the desktop doesn't say where the icon is, and on Wayland the desktop places the panel itself. A desktop that only shows the icon's menu keeps Open AudioSync in it.
- **Linux on Wayland:** opening AudioSync while it already runs brings its window up, but maybe without the focus. Wayland only hands the focus over with a token the toolkit can't pass on yet.

## Master and the volume keys

Master is AudioSync's own level on all three, on top of each speaker's own. Moving it leaves the computer's volume alone, and moving the computer's volume leaves Master alone. What differs is who gets the volume keys while AudioSync streams:

- **Mac and Windows:** AudioSync takes them. Each press moves Master by 3, and AudioSync's own pop-up shows the new level. Volume Keys Control AudioSync in Settings turns that off. On the Mac it also needs Accessibility access; without it the keys keep moving the Mac's volume. With every speaker off, the keys move Master on the Mac, which is silent then, and the PC's volume on Windows, where the computer plays. Windows does the same while every speaker that's on is unplugged.
- **Linux:** the desktop keeps the volume keys (Wayland lets no app grab keys for the whole desktop), so they change the desktop's volume and Master stays where you set it. There's no switch for it in Settings.

AudioSync gives each of the computer's own outputs its volume from before you started back when you stop. Where that can still go wrong is on the [known limits](KNOWN_LIMITS.md) page. What differs:

- **An output unplugged while it plays, or around a stop:** Windows and Linux keep the volume it had before you started and give it back once it is plugged in again or at the next stop, also over one you set meanwhile, and also after you restart AudioSync. The Mac doesn't: after 0.6 s it forgets that volume, so nothing is given back. No system forces this difference. While you still stream, an output that comes back at its volume from before you started is set to the one it last played at, and any other volume it comes back with stays. Both are as in 0.9.4, except that 0.9.4 on Windows and Linux also forgot the volume of an output unplugged in the same half second as the end of a stop.
- **An output you unplug while streaming and plug back in, then a stop:** on Linux the computer ends on that output again, at the volume it had, 90% in our test, where 0.9.4 stayed on another one at 64%. Windows does what 0.9.4 did. The Mac's default output is never AudioSync's to move, so macOS decides; that's from the code, we haven't tested it.
- **A volume you set in the half second after a stop:** the Mac keeps it, if you had turned that output up while streaming. Windows and Linux put the volume from before you started back over it, as 0.9.4 did on all three.
- **When the app you stream quits** and AudioSync goes on with the whole system, or a mix loses its apps: on the Mac the volume from before you started can come back for a moment until the stream runs again, as in 0.9.4. Windows and Linux keep the one you stream at.
- **The System slider of an output that's off:** the Mac remembers the volume you set there for the output's next start, also when the output has been unplugged and is back at its older volume. Windows and Linux only set it on the output and don't remember it, so an output that is back at its older volume starts at the one it last played at. Both are as in 0.9.4.

## Permissions and the network

- **Mac:** macOS asks once for Local Network access (to find speakers) and for permission to record system audio, and for the microphone when you pick an input device or calibrate.
- **Windows:** when no speaker is found and the PC is on a network Windows marks Public, the note suggests allowing AudioSync in Windows Firewall or setting the network to Private. Only Windows tells apps a network's profile.
- **Linux:** the Web Remote's `.local` address uses the name Avahi announces, which can differ from the computer's name, for example when another device has it. On the Mac and Windows it's the computer's own local name.

## Motion

AudioSync's animations follow the system's own switch, which has a different name on each: Reduce Motion on the Mac, Animation effects on Windows, and GNOME's animations setting on Linux. Linux reads GNOME's setting; on other desktops the animations stay on.

## Screen readers

- **Mac:** a notice that is closing drops out of VoiceOver at once and takes no clicks (`Sources/AudioSync/NoticeMotion.swift:51-52`).
- **Windows and Linux:** a closing notice takes no clicks, but Narrator or Orca can still reach it during its fade, about a third of a second. The toolkit the app is built with can't hide a control from a screen reader while it is still drawn.
- **Windows:** Narrator says that Move to Zone and Several Apps in a menu can open, but not that they're open, because the toolkit doesn't pass on Narrator's command to close them. The command that opened one closes it.

## Text

The app's text uses the system font on the Mac and Segoe UI Variable on Windows. Linux has no font every distribution ships, so AudioSync brings Inter along and looks the same everywhere.

## Sleep and wake

An AirPlay speaker that drops out while the computer sleeps is tried again by itself after the wake. AudioSync learns of the sleep from macOS, from Windows, and on Linux from systemd-logind.

- **Linux without logind** (another init system, or a sandbox with no system bus): AudioSync can't tell a sleep happened, so a speaker that drops out across it counts as taken over by another device and comes back once music has played for a few seconds.

## A graphics driver reset

- **Mac:** not applicable. The Mac app's windows are AppKit's and don't draw through the renderer the other two use.
- **Windows and Linux:** when a driver reset takes the window's surface away, AudioSync starts itself again and the speakers come back. If that happens three times in ten minutes, Windows switches to drawing in software and carries on, while Linux, which has no software fallback in the app, stops with a message.

## Updates

- **Mac and Windows:** Install Update replaces the app. On Windows, an install for everyone on the PC asks for an administrator once per update, as Windows requires for files in Program Files.
- **Linux:** the AppImage updates itself. The `.deb` and `.rpm` belong to your package manager, so you update them by installing the new package.

## Removing AudioSync

Only the Windows uninstaller takes AudioSync's Launch at Sign-In entry along, and only the entry of the account that runs it; on the Mac you delete the app yourself and a Linux package leaves your home folder alone, so turn off Launch at Login (Mac) or Launch at Sign-In (Linux) before you remove the app, though a Windows or Linux entry left behind starts nothing once the program is gone.

## A speaker's status popover

Every speaker row shows a short status, and the (i) next to it opens the rest. The words, spacing and keys are the same everywhere; only the popover's frame differs.

- **Mac:** a standard macOS popover, with an arrow pointing at the (i).
- **Windows and Linux:** a Windows 11 style flyout with no arrow, since those flyouts don't have one.

## A new Bluetooth output's delay

- **Mac:** Bluetooth headphones or a Bluetooth speaker listed for the first time start with a delay worked out from the latency macOS reports for them, since on the two Bluetooth devices I measured macOS reports part of the delay the ear set, and the rest was about 80 ms on both. You can change it like any other delay, or use Calibrate.
- **Windows and Linux:** they start at 0 ms. How well the latency Windows or PipeWire reports matches what you hear hasn't been measured yet, and a guessed delay in the audio path would do more harm than none, so set it by hand or with Calibrate.

## The output that every delay counts from

When the headphone jack is the only output of its own that a computer lists, the jack is the one without a delay field on the Mac and Linux. On Windows no output is then, since the jack counts as headphones there, so every output has the field.

## A local output's own latency

Only Linux takes the latency a local output reports off its delay: without that, a PC speaker on PipeWire was heard about one PipeWire quantum after the AirPlay speakers on a test run. The Mac and Windows leave it in; how much later that makes a Windows PC's own speaker isn't measured yet.

## The bad-network test switch

`AUDIOSYNC_BAD_NETWORK` makes AirPlay audio lose and delay some of its own packets, to reproduce a bad Wi-Fi day in a test run ([`DEVELOPMENT.md`](DEVELOPMENT.md)). It does the same thing everywhere; only the launches that read it differ.

- **Windows and Linux:** only a named test copy (`AUDIOSYNC_INSTANCE`) with its debug log on.
- **Mac:** there's no test copy, so any launch with the debug log on (`AUDIOSYNC_DEBUG=1`).

## Multichannel outputs

When your default output has more than two channels (a Studio Display has eight), the system folds them into the stereo AudioSync captures, and on the Mac that fold comes out quieter by the channel count: 12 dB on an 8-channel output. AudioSync makes that back up before the equalizer, and lowers it for a while when the made-up sound would pass full scale.

- **Mac:** the make-up follows the default output's channel count. A stacked Multi-Output Device and macOS versions newer than the one it was measured on get none for now.
- **Windows:** no make-up; the shared stage runs at 1. Windows' own fold is the quiet one here: a stereo tone on a 7.1 output came through its loopback 13.5 dB down. So when the output has more than two channels, AudioSync captures all of them and folds them itself by the same rule as Linux below, at full level (`desktop/src/audio/wasapi/loopback.rs`, `heard_layout`; `core/src/channels.rs`, `fold_to_stereo`). Measured on a CI runner with a virtual sound card set to 7.1 (`.github/workflows/win-8ch-fold.yml`): the same -6.02 dBFS on 7.1 as on stereo. Loud surround can sum past full scale, so the shared limiter catches those frames, equalizer on or off, on Linux too.
- **Linux:** no make-up; the shared stage runs at 1, measured on PipeWire 1.0.5 with a 7.1 and a 5.1 null sink: a stereo tone came through at the level it plays. AudioSync doesn't ask PipeWire to fold anything: it links the default output's monitor ports, or each app's stream, into its stereo capture port by port (`desktop/src/audio/pipewire/graph.rs`, `monitor_links` and `channel_links`). Front, side and rear left go to left, the right ones to right, centre and mono to both, and the low-frequency channel is left out (`input_channels`), each at full level. A stereo app on an eight-channel output then comes through at the level it plays; the level can only rise, when PipeWire's upmix copies the sound into the other channels.
