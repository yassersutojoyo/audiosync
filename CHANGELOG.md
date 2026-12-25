# Changelog

User-visible changes in each version. Loosely follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and [Semantic Versioning](https://semver.org/). Downloads are on the [Releases](https://github.com/yassersutojoyo/audiosync/releases) page.

## [Unreleased]

### Fixed

- On the Mac, Windows and Linux, a film you opened on a Google Cast TV with its own remote keeps playing when your computer makes a sound. When AudioSync starts on a TV by itself, for example because music starts again after a quiet while, it now looks first and leaves a TV alone that runs an app, shows another input or is in standby. The speaker stays switched on, its row says In use or Standby, and new sound asks the TV again. To take the TV right away, switch the speaker off and on.
- On the Mac, Windows and Linux, a Google Cast TV stays on in AudioSync when somebody opens a film or switches to another input on it while your sound plays. It used to go off. Its row says In use by another device, and after the film it plays again by itself once something new has played for about 5 seconds. While somebody else uses your only speaker, Cast or AirPlay, you hear your computer itself; with an AirPlay speaker it was silent before. An app the TV doesn't report to AudioSync still switches the speaker off. When the TV is your only speaker and waits after standby, or after it dropped off the network, new music plays on your computer first.
- On the Mac, Windows and Linux, a Google Cast speaker you added by address that got a new address is still found there after you quit and open AudioSync again.
- On the Mac, Windows and Linux, a Google Cast speaker that leaves the network while nothing plays, such as a TV that goes to sleep, stays on and plays with your music again once it's back. It used to go off. Until it's back its row says Not on the network, and you can switch on another Cast speaker instead. The same goes for one that comes back later than your computer after the router restarts: it joins the music that's playing once it answers, unless something else is on it.
- On the Mac, Windows and Linux, a Google Cast speaker you switch on while your computer's own network is down is no longer switched off as not responding: it plays once the network is back, or with your next sound when the music has ended by then.
- On the Mac, Windows and Linux, when you turn the volume down and press Stop or quit AudioSync right away, the other speakers keep the lower level, also when you switch to another output before the next start. They could come back at the level from before.
- On the Mac, Windows and Linux, when you turn the volume down and start streaming right away, an output AudioSync plays through for the first time stays as quiet as you set it. It could play louder until your next move.
- On the Mac, Windows and Linux, the name of the preset you picked is still under Presets after you quit and open AudioSync again.
- On Windows and Linux, the check in the tray panel's preset menu stays with the preset you picked when another one holds the same, as on the Mac.
- On the Mac, Windows and Linux, when you play on your headphones and the computer's speaker together, turn the volume down and pull the headphones out, the speaker plays on as quiet as it was, also after you press Stop or quit AudioSync. It used to get louder by as much as you had turned the volume down.
- On Windows and Linux, every window shows where you are when you move with Tab, as the main window does, and Tab no longer stops where nothing shows it. On Windows, when a window is too tall for the screen and scrolls, Tab brings the whole control into view.
- On Windows and Linux, in a tray panel too tall for the screen, Tab reaches a notice's buttons again after the panel has scrolled.
- On Windows and Linux, Tab no longer passes over the speakers of an open zone that are scrolled out of view, in the main window or the tray panel. Each one gets its turn and scrolls into view, and so does the button under a speaker whose device volume is low.
- On Windows and Linux, when Tab scrolls a list in the main window, the control it comes to stops clear of the faded edge, so you see its whole focus ring. In the tray panel, the ring around a notice's X no longer misses its top and right side.
- On the Mac, when Tab scrolls a column of the main window, the control it comes to stops clear of the faded edge, and the focus ring around Dismiss All is no longer cut off.
- On Windows, a row in Setup is as tall as its text. On a network set to Public, the lines ran into the row below. On a small screen the rows scroll, and Done stays under them. Setup and Settings move up if their end would be off the screen, so Done stays on it.
- On Windows, uninstalling AudioSync takes along the Launch at Sign-In entry of every account signed in at that moment, also when someone else's account or administrator password starts it, and also an entry you turned on right after an update inside the app. The entry of an account that isn't signed in stays, and starts nothing.

## [0.9.5] - 2026-12-25

On Windows, AudioSync 0.9.3 or 0.9.4 installed for everyone on the PC (in Program Files) can't install this update by itself. Download the installer from the [release page](https://github.com/yassersutojoyo/audiosync/releases/latest) and run it; your settings stay.

### Added

- On the Mac, the Now Playing card shows what any player is playing, such as a YouTube video in Chrome, not only Spotify and Music. Those two come first when they play, and for other players the card shows only the buttons the player takes.
- On the Mac, Windows and Linux, when you start AudioSync with the debug log on, the log of the run before stays next to the new one with `.prev` in its name, so you can still send it after a restart.
- On the Mac, Windows and Linux, a Denon or Marantz receiver that turns its network off in standby shows Standby on its row, with a popover that tells you which receiver setting keeps it reachable. Its row and last name stay in the list when it's asleep when AudioSync starts.

### Changed

- On the Mac, Windows and Linux, turning on the equalizer no longer makes the music quieter at or near full volume. AudioSync used to turn everything down to make room for a boost; now it lowers only the peaks that would distort.
- On the Mac, Windows and Linux, the Now Playing card shows a cover that isn't square whole, on a blur of its own colors, instead of cropping it.
- On the Mac, Windows and Linux, when a Google Cast device plays more than 1.5 seconds later than it normally does, AudioSync loads the stream on it again, which takes a short gap and starts from the newest sound. If the device keeps falling behind, AudioSync waits longer before each new try, up to 30 minutes. This may help with a device that lags more and more.
- On the Mac, Windows and Linux, when your computer's own network drops, AudioSync waits at most 5 seconds between tries to reach an AirPlay or Google Cast speaker, instead of up to 30.
- On the Mac, Windows and Linux, Refresh Devices takes an AirPlay or Google Cast speaker that doesn't answer within 10 seconds off the list, unless it's on, you added it by address, or a zone or preset uses it. It used to stay in the list.
- On the Mac, Windows and Linux, a Google Cast speaker you added by address, and that AudioSync can't find on the network by itself, goes off when it can't show it's the same speaker as before. The notice says to remove it and add it again if you trust it. AudioSync used to play to any genuine Cast speaker that answered there.
- On Windows and Linux, the arrow keys and the Web Remote move a Google Cast speaker's volume by 5 when the device names no step of its own, as on the Mac.
- On the Mac, Windows and Linux, Master is now your computer's own volume, so the slider in AudioSync, the volume keys and the system's own slider all move the same thing and every speaker follows. After the update the computer's volume may read a lower number once, because AudioSync's old Master level moves into it. On an output without its own volume, such as some HDMI displays, Master stays AudioSync's own.
- On the Mac, Windows and Linux, muting the computer or turning its volume down to 0 silences every speaker, and a line under Master says why.
- On the Mac, Windows and Linux, a preset no longer brings back an overall loudness while Master is the computer's volume. It sets each speaker's own volume only. The update raises no speaker's volume in a preset you saved in 0.9.4. One saved with a different Master than AudioSync had at the update can play quieter, and one saved with a much lower Master can leave a network speaker at 0. If a speaker is too quiet in an old preset, turn its row up and choose Update to Current Settings once; it stays that way.
- On Windows, the Volume Keys Control AudioSync switch is gone from Settings, since the volume keys move the computer's volume, which is Master now.
- On the Mac, the volume keys need Accessibility access only for an output without its own volume. Settings and Setup say so.
- On the Mac, Windows and Linux, each speaker row shows its status as a short word, like Waiting, Needs password or In use, and an info button next to it opens a popover with the rest.
- On Windows and Linux, the About dialog's text sizes and copyright color, the Guide's headings and list spacing, the Save Curve item's indent, the Add by Address item's position, a missing group member's badge, and the AirPlay Delay row's padding and timer size now match the Mac.
- On the Mac, Windows and Linux, the note shown when no speaker is found names one fix: on Windows, setting a Public network to Private, otherwise checking that the computer is on the same network as your speakers; on the Mac, allowing Local Network access.
- On Windows and Linux, when the window's graphics are lost after the app has been running, as after a graphics driver reset, AudioSync starts again in place with your window as it was, instead of quitting with an error box. After a third loss within ten minutes, Windows switches AudioSync to software drawing for good, and on Linux it stops with a message.

### Fixed

- On the Mac, Windows and Linux, when you turn the first speaker on while AudioSync streams, the computer's own output keeps playing until you hear that speaker. Turn the computer down meanwhile, and the speaker comes in that much quieter too. On the Mac, streaming with every speaker off no longer silences the computer either.
- On the Mac, Windows and Linux, the computer plays on by itself as soon as no speaker that's on can be heard, because the only one is unplugged, used by another app or reconnecting, until one plays again.
- On Linux, when your default output is an equalizer such as EasyEffects, streaming the whole system no longer plays every sound a second time, quieter, on the other speakers.
- On Windows, an equalizer app that records your default output, such as one on a virtual cable, and plays it on to your speakers no longer makes every sound play twice on your other speakers while the whole system streams. When you start the equalizer after AudioSync, that takes about 3 seconds.
- On Windows and Linux, a long name that scrolls now rests two seconds and starts from its beginning after a slow launch too.
- On the Mac, when the default output has more than two channels, such as a Studio Display, your speakers play as loud as they do with a stereo output; macOS hands AudioSync that sound much quieter, and AudioSync now makes up for it. A Multi-Output Device doesn't get this yet.
- On Windows, when the default output is set to more than two channels, such as 5.1 or 7.1, your speakers play as loud as they do with a stereo output, because AudioSync now captures every channel and mixes them to stereo itself. That also holds when you change the output's speaker setup or switch to another output while music plays, with All System Audio and with one or several apps.
- On the Mac, Windows and Linux, several loud apps at once no longer distort. On Windows and Linux the same goes for loud surround sound.
- On the Mac, Windows and Linux, a Master you muted before quitting goes back to its earlier level when you unmute it after a restart, and a second press on mute brings back the exact level, also one below 5.
- On the Mac, Windows and Linux, moving the volume slider of an output that is muted no longer plays its old volume for a moment before the new one.
- On the Mac, Windows and Linux, when you stop streaming or quit, each local output gets its own volume back before the original sound returns, so an output you turned up while streaming no longer plays loud for a moment. The computer's default output keeps the level you set, since that is Master.
- On the Mac, AirPods and other outputs that disconnect while they play, or are away when you quit, get back the macOS volume they had before AudioSync used them, unless they were the Mac's default output, whose volume is Master.
- On the Mac, Windows and Linux, a local output that comes back under a new ID, such as a USB DAC plugged into another port, keeps the volume it last played at through AudioSync. As the computer's default output it plays at the volume the system gives it.
- On Windows, muting an output that AudioSync captures directly no longer makes the sound reach your other speakers louder than it should, also for a moment when you unmute after switching outputs, and the sound comes back on them at one steady level.
- On Windows, holding the volume-down key while the whole system streams lowers the other speakers step by step, instead of dropping them too far and bringing them back up.
- On Linux, AudioSync now notices an app that's using the microphone, like a call, and leaves it out while the whole system streams. It never did before, so the call also played late on your other speakers.
- On Linux, calls stay off your other speakers from their first sound, also when you pick another output during the call.
- On the Mac, when you start streaming during a call, the call is left out from its first sound, instead of playing on your other speakers for up to half a second.
- On the Mac, Windows and Linux, an AirPlay speaker that closes its connection while the computer sleeps is tried again after the wake, instead of showing In use until you switch it off and on or play something. Linux without systemd-logind can't tell AudioSync about a sleep, so there it still shows In use.
- On the Mac, Windows and Linux, AirPlay speakers play again right away after a sleep or a stall; in some cases they stayed silent for a while although they were connected.
- On the Mac, Windows and Linux, pressing mute twice on an AirPlay TV's remote brings back the exact volume, also when the speaker reconnected in between or was playing very quietly.
- On the Mac, Windows and Linux, an AirPlay speaker that leaves its volume to AudioSync no longer clicks when you change its volume or mute it.
- On the Mac, Windows and Linux, with Auto-disconnect AirPlay and Cast on, a speaker you switch on after the others were let go is let go too after the same silence, and AudioSync no longer lets go of speakers just as sound starts.
- On Windows and Linux, the Now Playing card no longer keeps the last browser video's cover when the next video starts.
- On the Mac, Windows and Linux, a paired phone can open the Web Remote page even when other paired devices hold all of its connections open.
- On the Mac, a trackpad tap on the menu bar icon opens the closed panel on the first tap instead of being ignored.
- On Windows and Linux, the Presets and Equalizer rows stay tall enough for their second line when the left column scrolls, so the curve or preset name no longer runs into the next row, and the dot under Shuffle and Repeat slides with its icon on hover, as on the Mac.
- On Windows, Narrator can open Move to Zone and Several Apps in a menu. Its command used to do nothing there.
- On Windows and Linux, a screen reader reads out the menu row you pick with the arrow keys, and tells you in a preset's name field that Enter applies the name and Escape cancels, as on the Mac.
- On Windows and Linux, Escape, Tab and the window's Ctrl shortcuts keep working after the control you were on goes away, such as the name field in the equalizer or a speaker's System slider.
- On Windows and Linux, when you open the Presets list, a zone, a speaker's delay or System slider, or the AirPlay delay with the keyboard, Tab takes you into it right away. While it was still unfolding, Tab used to skip it, or the next key did nothing.
- On the Mac, VoiceOver reads the right name on the close button of two notices: the one about a hands-free microphone, which had none, and the one after a preset that changed nothing, which it called "some speakers stayed off".
- On the Mac, Windows and Linux, when another device takes over an AirPlay speaker, AudioSync lets it keep the speaker whichever of the speaker's connections closes first, instead of sometimes taking it back after a second.
- On the Mac, Windows and Linux, when you start streaming with a zone or a preset, an AirPlay speaker another device had taken over joins right away. It used to wait for a few seconds of new sound, or for you to switch it off and on.
- On the Mac, Windows and Linux, when one speaker of an AirPlay stereo pair or home theater group closes its connection without saying why, the others keep playing while AudioSync reconnects that one. Before, it started the whole group again.
- On the Mac, Windows and Linux, when another device takes over one speaker of a stereo pair or home theater group, AudioSync lets the whole group go instead of asking for that speaker over and over. A change inside the group no longer counts as another device either.
- On the Mac, Windows and Linux, a home theater group you switch on while a stereo pair with the same speakers is still on plays once that pair goes off, instead of staying silent.
- On the Mac, Windows and Linux, an AirPlay speaker that closes its connection while it pairs, or that turns down AirPlay 1 and wants AirPlay 2, is tried again instead of being switched off.
- On the Mac, Windows and Linux, an older AirPlay speaker that hangs up when AudioSync asks it to play gets a second try in the encrypted form of AirPlay 1, if it lists that form. This may help; nobody has confirmed it on a real speaker yet. One that restarts after hanging up is tried within 5 seconds of being back, not up to 30, and the debug log now says at which request such a speaker stopped.
- On Windows and Linux, AirPlay speakers that were on when you quit AudioSync come on again the next time it starts, and they keep their volume when AirPlay itself starts late, instead of coming on at 60.
- On Windows and Linux, Resume Playback After Sleep waits for an AirPlay speaker that isn't back on the network yet, instead of starting the music without it.
- On the Mac, Windows and Linux, an AirPlay speaker that was on and left the network for a few minutes reconnects as soon as it's back, instead of after up to 30 seconds.
- On the Mac, Windows and Linux, when your router gives the address of an AirPlay or Google Cast speaker to another one that AudioSync has found, the music no longer goes to that other one.
- On Windows and Linux, a speaker that was reset but kept its password pairs again with the password you typed since you opened AudioSync, instead of saying it was wrong. On the Mac, Windows and Linux the same goes for a speaker in a stereo pair, and switching the pair on again brings both back.
- On Windows and Linux, AudioSync no longer asks for a password or PIN the speaker's owner removed, Forget Pairing closes an open password prompt, and a wrong password from a pairing you cancelled isn't sent again.
- On Windows and Linux, an AirPlay speaker that asks for a pairing only once AudioSync connects can be paired, as on the Mac, instead of going off because AudioSync can't pair with it.
- On the Mac, Windows and Linux, a speaker that leaves the network while you type its password goes off with a notice, instead of staying on without a sound.
- On the Mac, Windows and Linux, a stereo pair with a speaker that turned its pairing down stays off for your phone and for auto-connect until you turn it on at the computer, instead of playing on the other speaker for a moment.
- On the Mac, Windows and Linux, when you cancel the password or code of an AirPlay speaker or stereo pair, it stays off until you turn it on. Before, auto-connect tried it again each time it came back to the network, and on Windows and Linux a stereo pair could ask again. After you restart AudioSync, auto-connect tries the speaker again.
- On the Mac, Windows and Linux, a pairing you forgot no longer comes back when the speaker answers just after.
- On the Mac, typing a speaker's password or PIN after streaming stopped starts it again, as on Windows and Linux.
- On the Mac, Windows and Linux, a speaker keeps the level you hear when you take it out of its zone or delete the zone, also when you choose a preset you saved before that. It used to jump to its own volume, which could be much louder. A speaker you add to a zone keeps its level too, or plays quieter when the zone is turned down too far, so the number on its row can change.
- On the Mac, Windows and Linux, a preset gives a speaker that is playing its new level in one step, and switches off the speakers it leaves out first.
- On the Mac, Windows and Linux, a virtual output that only a preset uses stays in the speaker list after a restart, so the preset can switch it on.
- On the Mac, a speaker that isn't found right now keeps its name and icon when you move it to another zone or make a new one with it. On Windows and Linux, New Zone from Active Speakers lists the speakers in the window's order, as on the Mac.
- On the Mac, Windows and Linux, a Google Cast speaker that was on when you quit no longer turns itself on later after you removed it while it was offline. On the Mac the same goes for one you hid.
- On the Mac, Windows and Linux, a Google Cast speaker that restarts while it plays comes back by itself, muted if it was muted and no louder than before. It used to come back at the volume it started up with, or to go off when it took too long to answer.
- On the Mac, Windows and Linux, a TV or other Google Cast speaker that wakes up louder than you left it is turned down to the volume its slider shows before AudioSync's sound starts. It used to start at its own volume.
- On the Mac, Windows and Linux, a TV or other Google Cast speaker that shows as muted in AudioSync stays muted when music starts on it again. It used to play aloud when it woke up with its sound on.
- On the Mac, Windows and Linux, a TV or other Google Cast speaker you turn down with its own remote while AudioSync starts on it stays at that volume. AudioSync used to turn it back up to its slider.
- On the Mac, Windows and Linux, when a Google Cast speaker's connection drops, a mute you press just then isn't lost, and a volume someone turned down on the speaker itself meanwhile stays down.
- On the Mac, Windows and Linux, a Google Cast speaker that has played for a minute stays on when it reports playback errors shortly after each other, and AudioSync loads the stream on it again. It used to go off at the second error.
- On the Mac, Windows and Linux, a Google Cast speaker whose connection drops twice in its first minute comes back by itself, instead of going off.
- On the Mac, Windows and Linux, when a Google Cast speaker's connection comes back, AudioSync leaves a film or song alone that another app started on it meanwhile. It used to play over it when that app used the same Google player on the speaker.
- On the Mac, Windows and Linux, when someone casts a film or song to a Google Cast speaker just as AudioSync starts on it, AudioSync lets it play and goes off there with a notice. It used to stop it or play over it when the other app used the same Google player on the speaker.
- On the Mac, Windows and Linux, a Google Cast speaker you added by address is found again after it gets a new address, if it also shows up on your network by itself or you added it by its host name. AudioSync used to keep trying the old address.
- On the Mac, Windows and Linux, a Google Cast speaker that got a new address no longer shows twice in the list after you add it by that address.
- On the Mac, a Google Cast speaker that plays in a zone keeps its volume when you add its new address by hand. Its row used to jump, and the next change of the zone's volume made it louder than you chose.
- On Windows and Linux, a Google Cast speaker that's on and that you added by address keeps the volume its row shows when AudioSync finds it on the network while nothing plays, as on the Mac. It used to go back to an older volume, which could be louder.
- On the Mac, Windows and Linux, a Google Cast group you added by address shows which speakers are in it once it plays, and AudioSync still finds it after it moves to another speaker's address. On Windows and Linux, the notice that a group went off names the group instead of showing a long code.
- On Windows and Linux, a Google Cast speaker that leaves the network while nothing plays goes off once its connection ends. It used to stay on without a row in the list, so you couldn't switch on another Cast speaker.
- On Linux, streaming goes on after PipeWire restarts, with your computer's outputs still switched on.
- On Linux, a Bluetooth headset that switches to hands-free for a call stays in the stream. It used to drop out, and the other speakers were lined up again 10 seconds later and once more when it came back.
- On Linux, an output PipeWire stops asking for sound is opened again after 2 seconds, instead of staying silent.
- On Linux, if you never picked a default output, headphones you plug in after AudioSync quit become the default again.
- On Windows and Linux, streaming goes on when the input you stream is unplugged again within 5 seconds of coming back.
- On Windows, an output that can't be opened after another app had it gets its notice again, instead of staying silent without one. On the Mac, so does an output that leaves the list right after it couldn't be opened, and the notice that another app is using an output goes away once streaming starts over.
- On Windows and Linux, after a crash AudioSync puts your default output back also when another program was using the settings file at that moment. On Windows, the app you were streaming gets its output back too.
- On the Mac, and on Linux computers where AudioSync recognizes the built-in speaker, delays count from your computer's own speaker also when the system lists the headphone jack first, so the jack has a delay setting too. AudioSync could count from the jack then, which gave the speaker the setting instead. The delays you set before keep their timing.
- On the Mac, Calibrate waits until the last test sound has played out on every speaker, also one with a long delay and headphones that sit out, before it goes on or gives you the music back. While Calibrate All measures one AirPlay speaker, another one that is still connecting stays silent.
- On Windows and Linux, Calibrate All waits long enough for a Google Cast speaker at its longest delay and ends as soon as you switch another speaker on, also while that one still connects. Calibrate Zone first shows which speakers sit out, as on the Mac.
- On the Mac and Windows, unplugging a speaker that another app is using now tells you it was disconnected. Before, its notice just went away.
- On the Mac, Windows and Linux, a speaker whose device never answers gets a notice after about 30 seconds instead of staying silent with nothing to tell you why. On the Mac, it also no longer keeps your other speakers from starting.
- On the Mac, Windows and Linux, pressing Enter on the Web Remote's port without changing it no longer disconnects your phones and changes the code.
- On Linux, the Web Remote shows your Wi-Fi or Ethernet address also while a VPN is on, and follows a new computer name right away.
- On the Mac, a phone can no longer switch on a stereo pair or home theater group when none of its speakers can play, and the Web Remote no longer counts a phone whose pairing ran out after a year.
- On the Mac, Windows and Linux, the notice that a source couldn't start goes away once you pick another source, and so does the warning that a Google Cast speaker didn't prove it's genuine once a zone or a preset switches it off. On Windows and Linux, the notice that a Cast speaker you added by address isn't responding goes away once it plays.
- On Windows, AudioSync picks VB-CABLE's two-channel speakers output as the silent output, never its 16-channel one, which played nothing.
- On Linux, switching streaming on and off no longer leaves some music players silent or makes them crash, as happened with PipeWire 1.0.5 on Ubuntu 24.04.
- On Windows, when the app that started AudioSync plays on an output other than the default one, AudioSync no longer captures its own sound along with that app, which could make the speakers too loud.
- On Windows, an app that plays alone on an output other than the default one is heard on every speaker; AudioSync took it for a recorder and left it out, so the other speakers stayed silent.
- On Windows, when you plug in headphones or pick another output while the whole system streams, the other speakers keep playing; they could stay silent for up to 3 seconds, or for as long as the new output was the default.
- On Windows and Linux, when you pick another default output while the whole system streams, the output you leave plays again without a gap of up to half a second, and the one you pick plays everything twice for a much shorter moment than before. Going back to the output you came from can still double the sound, for almost half a second on Windows and about a tenth of a second on Linux.
- On Windows, when you switch the source from one app to another, the first app plays on your PC again instead of staying silent until you stop streaming.
- On Windows, an app AudioSync moved gets its own output back even when another program with the same file name is running.
- On Windows, when you close the app you were streaming and then quit AudioSync, the app plays where you had set it the next time you open it, also after a restart, instead of staying silent until AudioSync runs again. It can stay silent for a moment first, and for up to about 3 seconds if Windows doesn't report that it started playing.
- On Linux, when AudioSync can't start because the system is too old, OpenSSL 3 is missing or PipeWire isn't running, a desktop notification says so, also when you open it from the app menu. The install script looks for an old system, missing libraries and missing FUSE, which an AppImage needs to open, before it installs anything.
- On Linux, the `.deb` and `.rpm` now bring the X11 libraries AudioSync needs, so it also opens on a system that didn't have them yet.
- On Linux, removing the `.deb` or `.rpm` while AudioSync streams asks it to quit first, so the sound goes back to the computer's default output, at the volume Master last gave it, and every other output AudioSync used gets its own volume back.
- On Linux, clicks in the window keep working after you move or resize it, or click its empty top row. In 0.9.4 they could stop after that. Until you update, quit AudioSync with Ctrl+Q and open it again to get them back.
- On Linux, closing the window keeps AudioSync in the tray again after your desktop's tray went away and came back, and a window you closed to the tray stays closed after a screen lock.
- On Linux, Install Update no longer replaces another app's AppImage when that app started AudioSync.
- On Linux, running the install script again also quits the running copy when your home folder is behind a link, and the menu entry works when the folder's name has a quote, `$` or `%` in it.
- On Windows, when AudioSync is installed for everyone on the PC, Install Update asks for an administrator once and installs the new version, instead of only offering the release page. This starts with the update after this one.
- On Windows, uninstalling AudioSync while it streams asks it to quit first, so the sound goes back to the computer's default output, at the volume Master last gave it, and every other output AudioSync used gets its own volume back. This also works when someone else's administrator password starts the uninstall. A folder name with a curly apostrophe no longer keeps the uninstaller from stopping the running copy. If the installer of 0.9.4 or older set up your AudioSync, run the new installer once to get this, since Install Update leaves the old uninstaller in place.
- On Windows, uninstalling AudioSync takes along the Launch at Sign-In entry of the account that runs the uninstaller. If someone else's account or administrator password starts it, the entry of the account that used AudioSync stays, and starts nothing. Uninstalling also no longer waits up to 10 minutes when a VB-CABLE install ended early.
- On Windows, the PowerShell install line asks a running AudioSync to quit instead of ending it, so the sound goes back to the computer's default output and every other output AudioSync used gets its own volume back. If AudioSync is still running after 10 seconds, it installs nothing and tells you to quit it from its tray icon. Version 0.9.4 and older don't hear that request, so quit those yourself first.
- On the Mac, Windows and Linux, the debug log no longer gives the folder of a player or of a file it couldn't read or save, because that folder can hold your account name.

### Security

- On the Mac, Windows and Linux, the curve25519-dalek library is updated to 5.1.0, which clears advisory RUSTSEC-2026-0620. AudioSync never used the affected code, so nothing changes in how it works.
- On the Mac, Windows and Linux, the serde_json library is updated to 1.0.157, which clears advisories RUSTSEC-2026-0649 and RUSTSEC-2026-0650. AudioSync doesn't turn on the feature they concern, so nothing changes in how it works.

## [0.9.4] - 2026-11-25

### Added

- On Windows, the x64 installer, when it installs for everyone, adds VB-CABLE by VB-Audio, a free audio driver, as the silent output AudioSync moves your PC's sound to while it streams, so you hear it once and not twice. On a PC the installer didn't reach, Fix It on the "You may hear your PC's sound twice" notice adds it, and Windows asks once. Uninstalling AudioSync removes a cable its installer added, and the About dialog credits VB-CABLE.
- On the Mac, Windows and Linux, an app that's using the microphone, like a call, is left out of a whole-system stream, so you hear the call right away on your own output instead of late on the network speakers. It joins the stream again a few seconds after it stops using the microphone. On Windows, an app that keeps playing on an output it picked for itself can't be moved, so its call stays in the stream.
- On the Mac, Windows and Linux, Settings > Speakers has an Auto-disconnect AirPlay and Cast switch, off by default. When it's on, AudioSync lets go of its AirPlay and Google Cast speakers after the minutes of silence you set in After 15 min of silence (1 to 240), and connects them again when sound plays.

### Changed

- On the Mac, Windows and Linux, when another phone or computer takes over an AirPlay or Google Cast speaker you're streaming to, AudioSync lets it have the speaker instead of taking it back. The speaker stays switched on in your list, and AudioSync plays to it again when you switch it off and on, or when sound starts again after a short silence and keeps going for about 5 seconds, so a notification sound doesn't bring it back. A Cast speaker that dropped while nothing played waits for sound the same way instead of reconnecting to an idle device.
- On the Mac, Windows and Linux, AudioSync answers each AirPlay speaker's request for lost audio twice, the second copy 20 ms after the first, so the audio still gets there when one copy is lost on a bad network.
- On the Mac, Windows and Linux, AudioSync no longer encodes AirPlay audio while no speaker is in the stream.
- On the Mac, the open main window uses less CPU: Now Playing asks the player once a second, the logo and the strands behind Now Playing animate without redrawing the whole window, and a scrolling title moves 30 times a second.
- On Windows and Linux, a long name scrolls 30 times a second and stops redrawing once it fits, so an open, idle window no longer redraws at the display's rate, as on the Mac.
- On Linux, AudioSync always switches to All System Audio when the app you capture quits, as on the Mac and Windows, and the Switch to All System Audio When the Source App Quits switch is gone from Settings. If you had it off, streaming now goes on with All System Audio instead of stopping.
- On Windows and Linux, AirPlay pairing and passwords work as on the Mac: the PIN prompt takes 4 digits, speakers that play together and each need a password are all asked at once, and one Cancel closes their prompts. An AirPlay speaker's volume slider no longer moves while you hold it.
- On the Mac, Windows and Linux, an AirPlay speaker that doesn't report its latency starts with 0.2 s of extra room, and a speaker that needed more room earlier starts its next stream at that level.
- The AirPlay Delay field now shows only the extra delay you set, so a TV that read 278 ms now reads 78 ms; the part AudioSync sets on its own is no longer shown, the main window's status line no longer names it, and the hints under the delay fields are shorter. What you hear stays the same.
- When an AirPlay speaker keeps asking for lost audio on a bad network, AudioSync now gives it 0.3 s more room in one step instead of 0.1 s, which ended the cut-outs in our bad-network tests. After a bad stretch that speaker stays about a third of a second later for a while. On a good network nothing changes. The help now says AirPlay adds at most 0.4 s.
- On the Mac, Windows and Linux, an AirPlay speaker that got that extra room tries to come back down to where it started once it has gone 10 minutes without asking for much lost audio. It steps down only at a quiet moment: a pause, a new stream, or a silent stretch in the music. If it starts asking again within the next 10 minutes, it goes straight back to the larger room, even when the step down hadn't been heard yet, and waits twice as long before the next try, up to an hour.
- On the Mac, Windows and Linux, an AirPlay speaker whose few requests for lost audio come in with too little time left to answer them also gets the 0.3 s step, so a speaker that asks rarely no longer stays at its start level. It stops at the same 0.4 s.
- On the Mac, Windows and Linux, a speaker another phone or computer took over says In use by another device on its row and shows as not playing, and its notice reads "<name> is in use by another device."
- On the Mac, Windows and Linux, an empty Connected Speakers list says "No speakers found yet." and, in the main window, the one fix most likely to help on the line below, such as checking that the computer and the speakers are on the same network. The menu bar panel and the tray flyout show the first line only, and the empty list no longer says that virtual devices are hidden.
- On the Mac, Windows and Linux, long notices, hints and prompts are shorter: one line says what's wrong and the next says how to fix it, in the same words on all three.

### Fixed

- On Linux, each preset's … button stays visible while Orca runs, as on the Mac with VoiceOver and on Windows with Narrator.
- On Windows and Linux, a notice that is closing no longer takes clicks, as on the Mac.
- On the Mac, Windows and Linux, an AirPlay speaker on a jittery network keeps the extra room it asked for while it stays in the stream, instead of dropping back and cutting out every minute.
- On the Mac, Windows and Linux, a song no longer loses its first moments on AirPlay speakers when the player reopens its stream between tracks or the capture stalls for a moment. On Windows, the first song after you start streaming keeps its start too.
- On Windows, All System Audio is now captured from the default output itself, and on Linux from that output's monitor, so a player that closes its stream between tracks no longer loses the start of the next song. On Windows, apps playing on other outputs are still captured.
- On Windows and Linux, switching the default output mid-song moves the capture at once, so AirPlay and Google Cast speakers no longer go quiet for a few seconds.
- On Windows, if the PC loses power while AudioSync has moved your output, your default and app outputs are put back at your next sign-in.
- On the Mac, Windows and Linux, an AirPlay speaker that refuses to show a pairing code now says so and turns off, and tells you what to set on a receiving Mac, instead of reading as a pairing that didn't finish.
- On the Mac, an AirPlay speaker lost in the middle of pairing turns off with its PIN notice, and an Apple TV that refuses AudioSync shows its notice once, as on Windows and Linux.
- On the Mac, Windows and Linux, a Google Cast device or group whose only fault is an expired Google intermediate certificate, which some older Chromecasts ran into in March 2025, plays again with a one-time notice instead of being refused.
- On the Mac, Previous on Spotify slides the new cover in from the left the whole way, even when Spotify reports the same song again with another album.
- On the Mac, Windows and Linux, Previous more than 3 seconds into a song restarts it with the Now Playing card standing still, instead of sliding as if the song changed.
- On the Mac, the Calibrate All Speakers row no longer lights up for a moment when you press the power switch to turn streaming on.

## [0.9.3] - 2026-11-20

### Added

- On the Mac, Windows and Linux, a network speaker's row shows what kind of device it is: a TV, a streaming box, a smart speaker, or a soundbar or receiver. A speaker in a zone keeps its icon while it is out of view.
- On the Mac, Windows and Linux, a new Settings switch, Resume Playback After Sleep, off by default. Turn it on and the song that was playing when your computer went to sleep plays again after it wakes, once your speakers are back. It stays paused if you pressed play or pause, picked another song, or the speakers took longer than 30 seconds.
- On the Mac, Windows and Linux, the speaker rows show AudioSync's own device icons, in the round on/off icon and as small badges after the name.
- On the Mac, the built-in speakers' row shows a System value where other local rows show their delay. It opens a panel with the macOS volume slider and follows changes you make in macOS.
- On the Mac, a new Settings switch, Hide Dock Icon When Window Closes, off by default: turned on, AudioSync leaves the Dock when its last window closes and keeps running in the menu bar. Opening a window brings the icon back.
- On Windows, there's an installer, `AudioSync-Setup.exe` for x64 and `AudioSync-Setup-arm64.exe` for Arm, next to the zips. It installs for everyone on the PC by default, or only for you, with a Start menu shortcut and an uninstall entry in Settings > Apps, and a page before the install says what AudioSync sends and what stays on the PC. An install for everyone updates from Install Update after one administrator prompt per update.
- On Windows, the This PC row shows the Windows volume as System and its level where other rows show their delay, with a panel whose slider sets it, as the Mac's built-in speakers' row does.
- On Windows, the source menu lists running apps that have a window, each with its own icon, so you can pick an app before it plays, as on the Mac. Input devices sit under their own heading.
- On Linux, there's an `.rpm` for Fedora on x86_64.

### Changed

- On the Mac, Windows and Linux, the master volume speaker shows one, two or three waves as the level goes up.
- On the Mac and Windows, each volume key press moves the master volume by 3.
- On the Mac, Windows and Linux, Next and Previous in Now Playing slide the new cover in from the side while the old one shrinks and fades in place, in the main window, where the cover crosses the speaker list on its way in, and in the menu bar or tray panel. The old cover starts shrinking as soon as you press, and if the song doesn't change it eases back after a moment. A cover that comes late fades in, and with Reduce Motion on the Mac, or animations turned off in Windows or Linux, the songs simply cross-fade. On the Mac, the keyboard's media keys do the same while Volume Keys Control AudioSync is on.
- On the Mac, Windows and Linux, after Next or Previous the card waits for the new cover, for 4 seconds at most, before the new song slides in, and slides at once when the cover can't be fetched.
- On the Mac, Windows and Linux, the Play/Pause button in the main window turns from play to pause and back with a quick shrink and grow instead of swapping in one frame, whether you click it, press a media key or the player changes on its own. With Reduce Motion on the Mac, or animations turned off in Windows or Linux, it swaps at once.
- On the Mac, Windows and Linux, the Presets row in the main window folds open into a list: one click recalls a preset, each row's options button renames, updates or deletes it, and Save as Preset is the last row. On Windows and Linux, Enter or Space recalls a preset too, each row says how many speakers the preset holds and its master volume, Escape folds the list shut, past five presets it scrolls, and it stays open or folded after a restart.
- On Windows, each preset's … button in that list stays visible while Narrator or another screen reader runs, as the Mac shows it with VoiceOver on.
- On the Mac, Windows and Linux, the preset and the equalizer curve you picked show on a grey second line under Presets and Equalizer, in the main window and the menu bar or tray panel. On the Mac, the Edited mark and the dots for the preset in use are gone. On Windows and Linux, the Presets rows keep naming the preset you used last until you delete it.
- On the Mac, a new zone and a saved equalizer curve are named in place instead of in an alert. On Windows and Linux, so are a new zone, a saved preset and a saved equalizer curve.
- On the Mac, Windows and Linux, the strands under the cover art follow the sound while streaming. On the Mac, they follow bass, mid and treble, and rest as a slow breath when no sound drives them, so a quiet or paused song no longer leaves an empty gap under the cover. With Reduce Motion they hold one still line.
- On the Mac, Windows and Linux, a notice fades in as its room opens. On the Mac, a notice opening or closing in the main window eases the columns along with it, the Waiting for audio notice included. Before, they jumped in one frame. An opening notice moves a little quicker than a closing one, and a notice that is closing no longer takes clicks or VoiceOver.
- On the Mac, AudioSync remembers the macOS volume each local output last played at through it, sets it again before the output's first audio, and puts back the level it found when the output stops or AudioSync quits. A level you set in macOS in between wins and becomes the remembered one.
- On the Mac, Check for Updates, Check Setup, Open Settings, Unhide, Open Local Network Settings and Add by Address share one teal-tinted button look.
- On the Mac, the equalizer's Reset button, Add by Address and the Web Remote settings use the same buttons and fields as the rest of the app, with the brand color around a focused field. Forget All Remote Devices is red.
- On the Mac, the menu bar panel got a pass: folding a zone no longer shakes the panel, Open AudioSync is back next to Quit, Add by Address is in the main window only, the source name lines up with the title and artist, the volume slider is shorter and shows its number, and the gaps between rows are even. A click anywhere on its Presets row opens its menu.
- On the Mac, the main window's left column lines up: Presets, Equalizer and Calibrate start on the volume icon's column, Add by Address is a plain row like its neighbours, and the zone label reads In a zone, with its two rules on one line.
- On the Mac, the speaker rows put both kinds of volume slider on one column, and the badge stays beside the name when a hint line makes a row taller.
- On the Mac, the master volume row matches the rows around it, in the main window and the menu bar panel: the speaker icon sits in the other rows' icon spot, the slider is drawn to match the app, and the number lines up with the chevrons.
- On the Mac, the line between zones runs from the zone name to its options button and hides beside the zone under the pointer, whose highlight sits a little inside the card.
- On the Mac, a long title, artist or curve name scrolls with a softer fade at its edges, and a long Equalizer curve name scrolls again instead of ending in "…".
- On the Mac, zones and the delay panes fold open and shut in one quarter-second motion, in the main window and the menu bar panel, with the rows below following along.
- On the Mac, Now Playing reads the player every quarter second while the card or the menu bar panel shows a track, so a play/pause key shows sooner, and drops a track that's gone after about 4 seconds of empty readings. When a player says it played or paused, Now Playing shows the change sooner still.
- On the Mac, the next Spotify song from the same album shows its cover at once, and with shuffle off, Apple Music's next few playlist covers load ahead, so Next shows the cover at once.
- On the Mac, Delete Zone asks first, with Cancel as the default button.
- On the Mac, scrolling over the master volume slider moves it by the volume keys' step.
- On the Mac, a click on the master volume slider or an equalizer band lets the arrow keys move it, and their focus ring shows only when you move around with the keyboard.
- On Windows and Linux, the main window draws its own top row, with the window buttons and the drag area, in place of the system frame and menu bar. The menus move into a gear menu next to the streaming switch, as on the Mac, and Alt or F10 puts the focus on it. It holds the Mac's items plus About and Check for Updates. Settings… opens a Settings window with the Mac's General, Speakers and Updates boxes and Check Setup.
- On Windows and Linux, every menu follows the app's light or dark theme, opens one at a time, stays inside the window and closes on a second click of its button.
- On Windows and Linux, Calibrate All runs and shows its results in a sheet over the main window, as on the Mac, with Undo and Apply only when they apply.
- On Windows and Linux, Add by Address opens as a sheet over the main window, as on the Mac.
- On Windows and Linux, notices look like the Mac's: an orange box for a warning and a teal one for information, each with its icon, and an AirPlay speaker's name as the heading.
- On Windows and Linux, the header matches the Mac's: the real mark, which breathes while no network speaker has been found, the wordmark in the sync teal and the Mac's speaker badges. Focus rings show only after you press Tab.
- On Windows and Linux, the tray panel's top block is laid out like the Mac panel's: the cover or the source's icon beside the source menu, with the song under it. Its rows line up with the Mac panel's: the preset icon sits on the volume icon's column, Open AudioSync is back next to Exit, and Add by Address is in the main window only.
- On Windows and Linux, switches, sliders and scroll bars look and work like the Mac's: clicking a switch's label flips it, the arrow keys, Page Up, Page Down, Home and End move a slider, and scroll bars show only while you scroll or point at the edge. The text uses the Mac's text sizes.
- On Windows and Linux, the master volume row has the Mac's look: the speaker, the drawn slider and the number on the right edge, in the window and the tray panel.
- On Windows and Linux, the main window's section titles are small grey capitals, a zone's speakers hang from a thin line under the zone instead of sitting in a tinted box, and a zone's header lights up only under the pointer, as on the Mac. Speaker and zone rows are spaced like the Mac's, and small controls in a row keep a 24 px click area.
- On Windows and Linux, the speaker list's note, Looking for speakers included, is set in smaller text with a little more room around it, as in the Mac window.
- On Windows and Linux, zones, Several Apps and the AirPlay delay fold open and shut over a quarter second, Escape folds Several Apps, and long names fade at their edges.
- On Windows, the app's text is set in Segoe UI Variable, Windows' own font, as the Mac uses its own, and drawn sharper than before. On Linux, it's set in Inter, built into the app, so it looks the same on every PC.
- On Windows, the app icon is a teal tile with the white AudioSync mark, in the taskbar, Alt+Tab and the title bar.
- On Windows, the title bar and the tray icon's menu turn dark or light with the app's appearance.
- On Windows, AudioSync remembers the Windows volume each local output last played at, sets it again when you switch the output on and puts back the level it found when the output stops, as on the Mac.
- On Windows, Settings fades in as it opens, as the Mac's does.
- On Windows, Narrator's Increment and Decrement move a speaker's or the master volume by a tenth, as VoiceOver does on the Mac.
- On Linux, clicking the tray icon opens the tray panel by the pointer, as on Windows. Where the desktop only shows the tray menu, Open AudioSync stays in it.

### Fixed

- On Windows and Linux, Bluetooth headphones show a headphones icon as on the Mac, and on Linux the settings button shows a gear instead of a sun-like shape.
- On Windows, Settings and Web Remote show the app icon tile like the other windows, also after About was opened first.
- On Windows and Linux, the Equalizer's curve menu shows every curve and Save Curve at once instead of cutting the list at the window's edge.
- On Windows and Linux, the Guide, About and Equalizer windows use the Mac's background colours, and the Now Playing transport buttons draw no box on hover, as on the Mac.
- On the Mac, Windows and Linux, Next right after Previous slides the new cover in from the right again, and a second song change or a quick second Next during a slide joins that slide instead of sliding a cover in twice. On Windows and Linux, the incoming cover stays inside the left column while the speaker list is scrolled.
- On Windows and Linux, the Master Volume divider sits the same distance below the row as on the Mac, without the gap above it.
- HomePods on software 27 play again over AirPlay 2. They turned AudioSync away before the first sound because of the name it sent with its requests. Thanks to [emosheeep](https://github.com/emosheeep) for the report and the fix.
- When the captured sound stalls for a moment, AirPlay speakers fill the gap with silence instead of restarting their stream, and a gap longer than a second restarts it once instead of over and over.
- A Cast speaker that reports itself idle for a moment while it starts a stream no longer makes the stream fail; AudioSync keeps waiting for it to start playing.
- On the Mac, every press of the streaming switch counts. Before, a press during the switch's motion was dropped, so quick presses could leave streaming the wrong way round.
- On the Mac, switching streaming on or off no longer freezes the app while the speakers start or stop, and turning it on no longer holds up the app while the capture opens, after a wake too.
- On the Mac, a Bluetooth speaker that drops and comes back while streaming plays in time with the others again, without switching it off and on.
- On the Mac, pressing Caps Lock no longer quits AudioSync on macOS 27 while it controls the volume keys.
- On the Mac, Now Playing reads Spotify 1.3.9, which left AudioSync's permission request unanswered, and reads Spotify again when AudioSync is allowed to but the macOS permission check never answers.
- On the Mac, Now Playing keeps a playing track when its player looks quit for a moment, instead of dropping the artwork, and keeps a paused Spotify track instead of dropping it as if Spotify had quit.
- On the Mac, a Music song change no longer shows another song's cover.
- On the Mac, opening the main window or the menu bar panel no longer puts a focus ring on the master volume slider.
- On the Mac, the strands under the cover art move from the moment you pause, instead of lying flat first.
- On the Mac, the Settings window opens at its full height again, in one smooth motion. Before, it could open with only its title bar showing, and its switches and pickers shook against the text as it appeared.
- On the Mac, the cover, title and artist slide smoothly on Next and Previous, within one album too. Before, the slide skipped frames while the new song loaded. A Spotify Next fetches the new cover once and sends it to AirPlay and Cast speakers after the slide ends, so the slide has less work competing with it.
- On Windows, with All System Audio, the PC's default output no longer plays the sound a second time. While AudioSync streams, it moves Windows' default output to a silent output when there is one and puts it back when you stop, change the source or quit; with none to use, the default output gets no copy from AudioSync.
- On Windows, with an app as the source, that app alone is moved to a silent output while it streams and put back when you stop, so it no longer plays twice and the other apps keep playing where they were.
- On Windows, the Now Playing card no longer hides and comes back when a player drops its media session for a moment.
- On Windows, the focus ring stays hidden after Alt+Tab, a second click on the source menu's button closes it, and the tray panel shows every speaker on a tall screen.
- On Windows, reopening Settings or the tray panel no longer flashes what it showed the last time.
- On Windows, the status line under the streaming switch shows a long speaker name cut short instead of clipping the bottoms of its letters.
- On Windows, a new song no longer shows the last song's cover while the player is still sending the old one.
- On Windows, the uninstaller stops a running AudioSync before it removes its files, so a silent uninstall no longer leaves it running.
- On Windows and Linux, the Now Playing cover is decoded at its own size, up to 640 px a side, away from the window's thread, so it looks sharper and a song change has less to do.
- On Windows and Linux, Rename in a speaker's menu or the Curve menu opens the name field with the focus in it.
- On Windows and Linux, folding a zone no longer shakes the bottom edge of the tray panel.

## [0.9.2] - 2026-11-08

### Added

- On the Mac, hovering over the menu bar icon shows whether streaming is on, how many speakers are on and how many notices wait, as the tray icon's tooltip does on Windows.
- On the Mac, right-clicking the menu bar icon opens a menu with Open AudioSync, Turn Streaming On or Off, Launch at Login and Quit AudioSync, as right-clicking the tray icon does on Windows. A left click still opens the panel.
- On the Mac, while an AirPlay speaker plays, the status line in the main window ends with the AirPlay delay in use, such as "AirPlay delay 2.0 s", so you can see when AudioSync changes it by itself.
- On the Mac, a Bluetooth speaker or headphones you connect for the first time start with a delay worked out from the latency macOS reports for them, instead of 0 ms. You still fine-tune it, and a delay you already set is never changed.
- On Windows, File > Check Setup… shows what AudioSync needs from Windows and whether anything needs your attention: whether the network is set to Private, whether Windows blocks the microphone once an input device is used, and that Windows Firewall isn't checked. The rows update by themselves while the window is open.
- The volume keys on your keyboard change AudioSync's master volume while it streams, on the Mac and on Windows, and a level pop-up shows the new level, which VoiceOver on the Mac and Narrator on Windows read out. It's on unless you turn off Volume Keys Control AudioSync, in Settings on the Mac or under Speakers on Windows. On the Mac it needs Accessibility access.
- The Web Remote page shows the app's notices above Now Playing, from the Mac and from Windows, with a Mac notice's title before its text. A screen reader reads a new one once, and it goes away when the app clears it; the phone has no button to dismiss it.

### Changed

- On the Mac, AudioSync always switches to All System Audio when the app you capture quits, and the Switch to All System Audio When the Source App Quits switch is gone from Settings. If you had turned it off, streaming now goes on with All System Audio instead of stopping. Windows keeps its File menu item, off unless you turn it on.
- On the Mac, the Permissions window is now called Setup, and Check Setup… in Settings opens it with a heading that says whether AudioSync is ready to stream and what is still missing. Ready to stream needs Local Network allowed and audio capture asked, and the first sound AudioSync hears confirms capture. Each row shows its state with an icon and updates when you come back from System Settings; the Now Playing row shows Music and Spotify separately, and the volume keys row shows only while Volume Keys Control AudioSync is on. VoiceOver reads each change.
- On the Mac, the Guide says that Bluetooth speakers and headphones often need a delay below 0, and explains the line under a local speaker's slider when macOS has it turned down or muted. The notice that AirPlay stopped or couldn't start now says AudioSync tries again every 10 seconds when it couldn't start.
- On the Mac, the Guide names the keyboard shortcuts for New Zone from Active Speakers (Command-N), the equalizer (Option-Command-E) and Refresh Devices (Command-R), as the Windows Guide names its own.
- On the Mac, the Guide's line on updates also says that AudioSync asks once whether it may check by itself, about once a day, that Settings turns this on or off, and that nothing downloads until you click Install Update, with Skip This Version for an update you don't want.
- On the Mac, the Guide's Calibration topic says how to calibrate one zone with Calibrate Zone.
- On the Mac, the Guide says where to rename, update or delete a preset (under its name in the Presets menu in the window), and that a speaker's tooltip shows the device's own name only while the speaker is renamed. The Windows and Linux Guide says the same about the tooltip.
- On the Mac, the Guide names Several Apps' two modes, Only the Checked Apps and All Apps Except the Checked Ones, and says Now Playing shows no track while an input device is the source.
- On the Mac, the Guide's Zones line says each zone has its own volume and that you can right-click a speaker to move it to a zone.
- On the Mac, the Guide says headphones and virtual outputs have no button to calibrate them alone.
- On the Mac, the Guide lists everything AudioSync keeps between launches: the source, each speaker's switch, delay, volume and name, the speakers you hid, your zones and the equalizer.
- On the Mac, the Guide names the Now Playing buttons: Previous Track, Play or Pause and Next Track, plus Shuffle and Repeat when the app offers them.
- On the Mac, the Guide no longer says the speakers in a Google Cast group are busy while the group plays; they keep their own rows, as the Windows Guide says.
- On the Mac, VoiceOver tells you on a speaker's or zone's name field that Return applies the name and Escape cancels, and on a speaker's that an empty name brings back the device's own, as on Windows.
- On the Mac and Windows, Measure Again on a row whose delay changed after Calibrate All measured it now says "This speaker's delay changed after it was measured. Calibrate All again." instead of saying something changed during the measurement.
- On the Mac, turning streaming on while none of the apps chosen in Several Apps is running now names every one of them ("Music and Safari are not running"), as on Windows. Before, it named only the first.
- On the Mac, a stereo pair or home theater group none of whose speakers can play now stays in the speaker list with the reason next to its name, as on Windows, instead of being hidden. Turned on, it stays off and says AudioSync can't play to it.
- On the Mac, a stereo pair's or home theater group's row names its speakers by the names you gave them, as a Google Cast group's row does.
- On the Mac, the message that asks you to turn speakers on before saving or updating a preset is titled Save Preset or Update to Current Settings, as on Windows, instead of AudioSync.
- On the Mac, the Web Remote window says under the address where to allow AudioSync when the phone can't open the page: System Settings → Network → Firewall.
- On the Mac, the arrows on the Equalizer and Calibrate All rows in the window are as dark as the other arrows that open or fold something, so they are easier to see.
- On the Mac, a speaker's row under In zones keeps its name whole when the window is narrow, and the zone's name beside it is shortened with "…" instead. A zone name cut short in the window shows in full when you hold the pointer over it, as on Windows.
- On the Mac, each zone in the menu bar panel shows how many of its speakers are on, such as "2 of 3 on", as the window and the Windows tray flyout do.
- On the Mac, a zone speaker that isn't found right now has the ⋯ menu too, so you can move it to another zone or take it out of the zone without waiting for it to come back, as on Windows.
- On the Mac, when Connected Speakers is empty only because its outputs are virtual devices, which are hidden, it says so and how to show them (Show Virtual Devices in Settings), as on Windows.
- On Windows, the Guide says Forget Password in a speaker's … menu drops its password and turns it off, so AudioSync asks for the password again the next time you turn the speaker on.
- On Windows, the notice that AirPlay stopped or couldn't start now says AudioSync tries again every 10 seconds when it couldn't start, as on the Mac.
- On Windows, the Guide names the AirPlay Delay row in Connected Speakers, where it is, instead of a card under them.
- On Windows and Linux, the Guide's AirPlay topic says where to let AudioSync use a HomePod: in the Home app, Home Settings → Speakers & TV → Allow Speaker & TV Access → “Anyone on the Same Network”, as the Mac Guide does.
- On Windows and Linux, the Guide's Calibration topic says how to calibrate one zone with Calibrate Zone, as the Mac Guide does.
- On Windows, the notice for a speaker that needs pairing with a code says to turn it on again on this PC, where the code is entered, as the Mac says "on this Mac".
- On Windows and Linux, pointing at a zone's name shows a tooltip that says to double-click it to rename, as a speaker's name does.
- On Windows, the Web Remote window says under the address to allow AudioSync in Windows Firewall when the phone can't open the page.
- On Windows and Linux, the Calibrate All results' Close button reads Done once you've applied the new delays, as on the Mac.
- On Windows, the tray panel has a new look: the AudioSync mark at the top opens the window, what's playing and the source sit together in one block, each speaker shows a round mark that fills while it plays, and the bottom has only Exit.
- On Windows, a click anywhere on a speaker's row in the tray panel switches it on or off, and the row lights up under the pointer, as on the Mac.
- On Windows, the tray panel shows the input picker above the note about live input, so the note reads after the choice it explains.
- On Windows, the tray icon gets a small orange badge while a notice is up, and in a contrast theme it picks the light or dark icon by the theme's background.
- On Windows, the keyboard focus ring is Windows' two-tone ring everywhere, black and white, and the volume sliders and the equalizer's bands show it too while they have the focus. Before, AudioSync's own controls drew a teal ring and a focused slider only shrank its thumb's dot.
- On Windows, an equalizer band fills from 0 dB to its thumb, with a tick at 0 dB, as on the Mac, so a flat curve looks empty. Before, every band filled from −12 dB. "Custom" in the curve picker is in the normal text color.
- On Windows, AirPlay speakers that AudioSync can't play to are no longer listed, as on the Mac. Before, they showed with a note such as "Not supported".
- On Windows, a manual update check that reaches the server but gets no update information it can read now says so, instead of saying AudioSync couldn't reach the update server.
- On Windows, the notice for a source switch that couldn't start no longer tells you to pick the new source again to retry, as on the Mac.
- On the Mac, a new track's cover is now prepared for AirPlay speakers apart from their volume and pause, so a large cover can't hold up a volume change or a pause.
- On the Mac, turning on Launch at Login while AudioSync runs from its disk image or from Downloads now says to move it to the Applications folder first, instead of adding a login item that stops working once that copy is gone.
- On Windows, the main window has a new look: the speaker list sits on the window itself, the source and what's playing share one block, and presets are one Presets row with a menu. A speaker row shows its state note and its code note together, Add by Address… shows whenever Google Cast runs, the AirPlay Delay row shows only while an AirPlay speaker is listed, an In zones link and a focused speaker show their whole name in a tooltip, the source picker marks an input device with a microphone, and Web Remote… moves to the View menu.
- On the Mac, Check for Updates installs an update only from an update list signed with AudioSync's release key, and refuses one that isn't signed or was changed.

### Fixed

- On Windows, Home and End on a focused equalizer band no longer throw it to −12 or +12 dB.
- On the Mac, adding a Google Cast speaker by address when it's already in the list now keeps the address, as on Windows: its row has Remove, and the address comes back at the next launch, so the speaker still shows up if your network later stops finding it on its own.
- A saved zone without a name now loads as a numbered zone ("Zone 2" and so on). Before, the Mac could drop it and Windows showed it with a blank name.
- On the Mac, when a speaker set to auto-connect appears but can't be turned on and no other speaker is on, the app no longer posts a notice asking you to choose a speaker, as on Windows.
- On the Mac, a speaker set to auto-connect that appears but can't play (it needs AirPlay 2 while that's off, AudioSync doesn't support it, or it needs another kind of pairing) now stays off with a notice each time it shows up, even while streaming is stopped, as on Windows.
- On the Mac, when calibration can't use the microphone's sample rate, it says to set the microphone to 48 kHz in Audio MIDI Setup, as on Windows. When it's the streamed audio's rate it can't use, it says so and says to set the Mac's output device or the input you stream from to 48 kHz, instead of blaming the microphone.
- On the Mac, a menu bar panel with no speakers says "Looking for speakers…" for the first 20 seconds of the AirPlay search and "No speakers found" only after that, as on Windows. Before, it said "No speakers found" right away.
- The help no longer says AirPlay adds about 2 seconds. It now says AirPlay adds at most 0.2 s on top of what the speaker needs, as it has since 0.9.1.
- On the Mac, a speaker another app is using now says at once that it's in use by another app, as on Windows. Before, it stayed quiet for 30 seconds and then said the speaker was disconnected while it was still plugged in.
- On the Mac, when the AirPlay pairings file can't be read at startup, a notice now says the speakers you paired will ask for a code again, as on Windows. Before, an Apple TV just asked for its code with no explanation.
- On the Mac, the notice for a source switch that couldn't start no longer tells you to pick the new source again to retry, which doesn't help while another app holds that input.
- On Windows, a Bluetooth headset's hands-free microphone that you picked as the input now shows under its name in the source list, and starting says AudioSync doesn't record from it, as on the Mac. Before, it showed as not connected even while plugged in.
- On Windows, a delay you're typing for a speaker now stays in its field when the phone remote or a calibration changes that delay, and Enter applies it, as on the Mac. Before, the typing was dropped.
- On Windows, when the apps of an "only these apps" mix have all quit, the notice names the app that ran last, as on the Mac. Before, it named every app in the mix, even ones that never ran.
- On Windows, a stereo pair's or home theater group's note now names its speakers by the names you gave them.
- On Windows, a speaker whose name can't be read now shows as "Unknown device", as on the Mac, instead of a long device ID.
- On Windows, Narrator now says which speaker Calibrate All is measuring as each one starts. Before, it stayed silent until the run ended.
- On Windows, the tray panel shows the newest notice without its time, cut to three lines while others wait; hovering over it shows the whole text, as on the Mac.
- On Windows, a paused Google Cast speaker no longer looks like it's playing in the window and the tray panel.
- On Windows, a long speaker or zone name in the tray panel ends in "…" inside its row instead of scrolling past the row's edge; hovering over the row shows the whole name.
- On the Mac, when the audio AudioSync captures turns to pure silence for 15 seconds while Music or Spotify keeps playing, or while you stream from an input AudioSync is no longer allowed to use, a notice now says so. It names the source, says to turn its own volume up if it's at zero, and says how to turn the permission back on. Before, every speaker went silent with no notice, as happens when audio recording or the microphone is turned off for AudioSync in System Settings while it streams.
- On the Mac, Update to Current Settings in the Presets menu can now be used. Every preset has Rename…, Update to Current Settings and Delete under its name, as on Windows. Before, they showed only under the preset in use, where Update to Current Settings is always greyed out because nothing differs from it.
- On the Mac, if the audio core hits an internal error while resampling or setting a volume, that part plays silence from then on, as the other audio steps already did, instead of failing again on every call.
- Calibration now times a speaker right when the echo off a wall is 0.7 to 0.9 times as loud as its direct sound, as it already did when the echo was the louder one.

## [0.9.1] - 2026-11-08

### Changed

- AirPlay no longer creeps up to a long delay. AudioSync adds at most 0.2 s on AirPlay on top of what the speaker asks for, and comes back to 0.1 s by itself. It steps up only after a speaker had to skip a bit of audio, during a quiet moment such as the pause between two songs, and nothing carries over to the next time you play.
- On the Mac, the logo in the main window and the menu bar panel breathes slowly while no network speaker has been found, the input meter glides down, and the volume number brightens while you drag its slider.

### Fixed

- On Windows, the Web Remote shows your Wi-Fi or Ethernet address while a VPN is on, so your phone can reach it.
- On the Mac, calibration's ± figure rounds up to whole milliseconds, at least 1 ms, and a microphone is timed from its first timestamped buffer, as on Windows.
- Calibration now measures a speaker whose direct sound is a bit quieter than its echo off a wall, instead of refusing it as an ambiguous echo.
- A Google Cast speaker that was waiting to come back on no longer turns on by itself once it's online, when a preset left it out or its zone was switched without it.
- AirPlay: when the app falls behind, speaker updates no longer pile up in memory, and each speaker still shows its latest state.
- On the Mac, an internal error in the audio core now fails that one action instead of quitting the app.
- On the Mac, the scrolling song title in the menu bar panel no longer stalls when the panel opens.
- On the Mac, a main window column that fits no longer scrolls a little the first time you scroll it.
- On Windows, an output device that stops responding no longer makes the app start another audio thread each time it reopens.

## [0.9.0] - 2026-11-07

### Changed

- AirPlay now starts with a buffer as low as 0.1 s and raises it only when packets get lost or arrive late, or the stream stalls. The hidden latency setting from 0.8.8 is gone.
- The busy moment when a speaker starts, joins or resumes no longer counts as late packets, so it doesn't raise the AirPlay buffer. Each AirPlay speaker starts its next stream at the buffer it last needed, until you forget the speaker.
- When AirPlay raises its buffer, the computer's own outputs move with it and stay in sync with the speakers, on the Mac, Windows and Linux.
- On the Mac, the settings (Launch at Login, Appearance, Show Virtual Devices, what happens when the source app quits, automatic update checks, permissions and the hidden speakers list) now live in one Settings window, under AudioSync > Settings… or Command-comma. The gear menu and the AudioSync menu got shorter, and the File menu is gone: Close Window moved to the Window menu and Apply Typed Delay to the Speakers menu.
- The Mac main window and menu bar panel got a calmer look: fewer controls in view, thin lines instead of boxes, and colour only where something is on, connecting or playing. The song now has art that moves with the music, a speaker that is connecting shows a turning amber ring, and the main window opens slim and zooms wider with the green button.
- On the Mac, the main window's page is white in light appearance, and its scrolling columns no longer run into the gap under the header.
- On Windows, Calibrate All measures in the same order as on the Mac: the reference first, then your outputs in the order Windows lists them, then Google Cast and AirPlay speakers.

### Fixed

- The Windows app now starts on a fresh Windows without the Visual C++ runtime installed. Before, it stopped at launch because VCRUNTIME140.dll was missing.
- On the Mac, the Web Remote window now shows its address and pairing code whenever the remote is listening, as it does on Windows.

## [0.8.8] - 2026-11-06

### Security

- The Web Remote now answers only devices on your computer's own networks and Tailscale devices that reach it at its Tailscale address. Before, any device with a private address could reach it, such as one elsewhere on a hotel or office network.
- Another device on your network can no longer lock the Web Remote's pairing for every phone by sending wrong codes from endless IPv6 addresses. A phone that opens the remote at the computer's IPv4 address can still pair.
- A Web Remote pairing now ends a year after the phone or computer paired, however often you use it, so a copied pairing can't keep working forever. Devices paired before this version count their year from the update. When a ninth device pairs and the oldest one is forgotten, the debug log now says so.
- If someone copies your phone's Web Remote sign-in and uses it first, the remote unpairs it once your phone comes back with its older sign-in, so the copy stops working and your phone asks for the code again. Before, your phone was signed out and the copy kept working.
- A phone's Web Remote pairing with your computer is now kept apart from any other AudioSync it meets at the same address, such as on another Wi-Fi network, so pairing or unpairing there no longer touches it. Phones already paired move over without pairing again.
- AudioSync now asks a Google Cast speaker to prove it's a genuine Cast device before playing to it, and turns off one whose answer doesn't check out. One that doesn't answer still plays and AudioSync tells you once; after a speaker has proved itself, it has to keep doing so.
- AudioSync now connects to an AirPlay or Google Cast speaker it finds only at an address on your own networks, or on another private network a router passes on. A fake announcement can no longer point it at this computer's own address, its loopback address or a host on the internet. A Cast speaker you add by its address is still used as you typed it.
- A device on your network that announces lots of made-up speakers can no longer grow the AirPlay or Google Cast list without limit or push your real speakers out of it, and it can't take a Cast speaker off the list by announcing that it left. A Cast speaker that really says goodbye leaves the list about 10 seconds later, once it stops answering.
- A device on your network can no longer garble or disguise the name of an AirPlay speaker or speaker group, or a Google Cast speaker, or add fake lines to the debug log, with hidden characters or line breaks. Speaker names, models and messages show at most 64 characters.
- AudioSync no longer sends your AirPlay speaker password to a speaker that supports AirPlay 2 in the older, weaker form that another device on your network could catch and crack. And when a paired AirPlay speaker turns down AudioSync's pairing, AudioSync no longer falls back to sending the password on its own: the speaker shows that it needs pairing again, and when you switch it on and type its password, it pairs again. Speakers that only support the original AirPlay keep working with their password.
- An AirPlay speaker reached over IPv6 now takes resend, timing and clock messages only from its own address, so another device on your network can't keep its stream alive or set off a false clock warning.
- Updates are harder for another account on the same computer to tamper with. On Windows, the update checks the new file once more right before it replaces the old one, and refuses it if it changed since the download was checked; the running version stays and the update notice says it failed. On Linux, another account can no longer make every AppImage update roll back when the session has no runtime folder.

### Added

- Advanced users can cut the AirPlay delay from about 1.75 s down to 0.1 s with a hidden setting, in milliseconds: the AUDIOSYNC_AIRPLAY_LATENCY_MS environment variable on Windows and Linux, or `defaults write` of the AirPlayLatencyMs key on the Mac. It's at your own risk: on a busy Wi-Fi network a short delay can leave gaps in the sound.

### Fixed

- A phone that missed the Web Remote's new sign-in cookie, for example because AudioSync restarted right then, now gets it again instead of being asked for the pairing code.
- When AudioSync's own stream to a Google Cast speaker stops on an internal error, the speaker now goes off at once and says the connection was lost, instead of staying on in silence or saying the speaker refused the stream.
- On Windows and Linux, a message in the main window that came back with new text right after you dismissed it, such as a Launch at Sign-In failure, now stays instead of fading out with the old one.
- On the Mac, with Several Apps set to All Apps Except the Checked Ones, the Now Playing card no longer shows a checked app's track, and its buttons no longer control that app. Set to Only the Checked Apps, the card shows only a player among them.
- On Windows and Linux, the Now Playing card and the track a TV shows now follow the same rule: with Several Apps set to All Apps Except the Checked Ones, a checked app's track no longer shows and the card's buttons no longer control it, and set to Only the Checked Apps, only a player among them shows.
- On Windows, a Several Apps mix now recognizes Firefox, which Windows lists under a code rather than its name: checked under All Apps Except the Checked Ones, its track no longer shows on the Now Playing card or a TV, and checked under Only the Checked Apps, it shows.
- On Windows, a Google Cast speaker you add by address while the speaker list already shows it now comes back under its own name, delay, zone and presets after a restart, even when your network hides it from the search.
- On Windows, removing a Google Cast speaker you added by address now also clears its message in the main window.
- On Windows, spaces typed before a speaker's new name no longer count toward its 60-character limit, so the whole name is kept.
- On Windows, Refresh Devices (F5) now searches the network again for AirPlay and Google Cast speakers, as it does on the Mac, so after you switch Wi-Fi networks it finds the speakers on the new one.

## [0.8.7] - 2026-11-05

### Security

- Pairing an Apple TV over AirPlay 1 now fails when the Apple TV doesn't send the key that identifies it, so no other device on the network can pose as it later. An Apple TV paired by an older version without that key needs pairing again with its code the next time you turn it on.
- The Web Remote no longer lists microphones and other input devices, and it refuses a switch to one, so a paired phone can't turn a microphone on from afar. You can still pick an input on the computer.
- A phone paired with the Web Remote now only works from the network address it paired from, and its sign-in cookie is swapped for a new one every 10 minutes while you use it. If your phone gets a new address on the Wi-Fi, the remote asks for the pairing code again.
- Other apps on your Mac can no longer run their own code inside AudioSync to use its microphone and audio recording permission.
- Another device on your network has a harder time posing as one of your Google Cast speakers to receive your audio. AudioSync streams only to the address it connected to and ignores announcements that try to move a known speaker somewhere else.
- Each release now includes the Mac, Windows and Linux install scripts, so they can be fetched from the release instead of the main branch, and each script downloads the app and its checksums only from that one release.

### Fixed

- On Windows, a bug that crashes the audio of one speaker no longer leaves it showing as on while it plays nothing: the speaker opens again, a failed capture stops with an error, and the debug log says where it happened.
- A bug that crashes the connection to a Chromecast or AirPlay speaker no longer leaves that speaker hanging: an AirPlay speaker tries its connection again, and a Chromecast speaker either fetches the stream again or stops with an error you can see.

## [0.8.6] - 2026-11-04

### Changed

- Shuffle and Repeat in the Now Playing card show a small dot under them while they are on, and Repeat has a plainer icon.
- The speaker before the Master Volume slider mutes and unmutes it, and its waves follow the level. Unmuting brings back the last level you had, or 50 if there was none since AudioSync started. On the Mac, the speaker after the slider is gone, so the slider is longer.

## [0.8.5] - 2026-11-04

### Added

- On Windows, pointing at a speaker's auto-connect bolt shows "Auto-Connect When Available", and Narrator reads it, as on the Mac.
- On Windows, with the debug log on, Calibrate All logs the reference output's volume, whether it's muted, and the level it reads as when a run starts.
- The Now Playing card has Shuffle and Repeat buttons beside the track buttons, for a player that takes them: Spotify and Music on the Mac, and on Windows any app whose media controls offer them. A mode that is on shows in the accent color, and Repeat goes from off to all to one where the player repeats one track.
- AudioSync for Linux is out: an AppImage and a .deb for x86_64 and aarch64 (amd64 and arm64), built from the same code as the Windows app. It needs glibc 2.39 or newer and captures and plays through PipeWire. The AppImage updates itself the way the Windows app does; a copy installed from the .deb says where to download the new version instead.
- One-line installs for Windows and Linux. On Windows, `scripts/install.ps1` in PowerShell puts the x64 or ARM64 zip for your PC under your own Programs folder with a Start menu shortcut, with no administrator rights. On Linux, `scripts/install-linux.sh` puts the AppImage for your machine in `~/.local/bin` with a menu entry and icon, without sudo. Both check the download against the release's `SHA256SUMS.txt` before they install anything, and when they update, they quit only the copy they installed.
- On the Mac, the AudioSync menu has Check for Updates Automatically, and the Speakers menu has Show Virtual Devices and Add by Address…, as the Windows menus do.

### Changed

- The main window's left column is narrower. As you widen the window, the speaker list grows to its full width first, then the left column grows back to its old width.
- A long Now Playing title stays on one line and slowly scrolls to its end and back, so you can read all of it. With Reduce Motion on the Mac, or animation effects off on Windows, it's cut short with an ellipsis instead. With the title on one line, the Now Playing card is shorter.
- The AirPlay 2 (Experimental) item is gone from the AudioSync and gear menus on the Mac and from the File menu on Windows: a speaker that does both AirPlay 1 and AirPlay 2 uses AirPlay 2, or AirPlay 1 when it was paired over AirPlay 1 or AirPlay 2 can't take it.
- On Windows, a zone whose speakers all play through a stereo pair or home theater says "N playing in a pair" instead of "None of N found", as on the Mac.
- On the Mac, when calibration can't use the microphone's sample rate, its message now says to set the microphone to 48 kHz in Audio MIDI Setup and try again.
- On Windows, the notice for several apps that aren't running says they "are not running", and "all apps except" is written in lowercase in the middle of a notice's sentence. Text that asked you to quit and reopen or restart AudioSync now says to exit AudioSync and open it again, as File > Exit names it.
- Notices that left you stuck now say what to do next. When AirPlay pairings, or on Windows your settings, couldn't be saved, the notice says to free up some space if the disk is full. A speaker without PTP timing says to close the app using port 319 or 320, a Google Cast speaker that stopped AudioSync's stream says to turn it on again, and a calibration that was interrupted or couldn't measure two speakers says how to try again. On Windows, a broken update download offers Open Release Page, and an update that doesn't fit on the disk says to free up space and try again.
- On Windows, the tray icon's tooltip reads "AudioSync: Streaming on, 2 speakers on, 1 notice", with a colon after AudioSync instead of a dash.
- On Windows, calibration records the microphone's raw signal when the device offers it, without the input's effects, and with them otherwise. Calibration results can differ from before on a microphone that applies them.
- The Equalizer row shows its preset under its name. A speaker or zone name too long for its line scrolls like the Now Playing title, or is cut short with an ellipsis with Reduce Motion on the Mac or animation effects off on Windows. Notices in the main window ease in and out instead of appearing at once, on the Mac and on Windows. On the Mac, Calibrate All Speakers stays on one line without scrolling.
- On the Mac, an Apple TV's PIN shows its digits as you type them. An AirPlay password stays hidden.
- On the Mac, the source picker lists input devices by name, as on Windows.
- On the Mac, the notices for an input that was unplugged, at start or while streaming, name the device, or call it "Unknown device" when it has no name, as on Windows.
- On the Mac, the equalizer sliders draw their track, 0 dB mark and knob edge at full contrast, so a band at 0 dB is easy to read in both themes. A click gives a band keyboard focus, and VoiceOver reads it as a slider.
- The Mac Guide covers Remove from Zone, what deleting a zone does, and a password a speaker turns down while playing, as the Windows Guide does.
- The web remote says Master Volume, Audio Source and Input Devices, and "No speakers found" for an empty list, as the Mac and Windows apps do. When every speaker is hidden, it says so and points to Hidden Speakers.
- On Windows, the delay hint for a local speaker, when there's a reference, adds that a negative value is for a speaker that sounds late, such as Bluetooth, as on the Mac.
- When a preset leaves a Google Cast speaker off because it isn't on the network, the notice says "Not on the network". Before, it read as if another app was casting to it.

### Fixed

- On Windows, an AirPlay speaker's timing and control requests that arrive just as a wait for them times out, or after a connection reset, are kept instead of dropped.
- On Windows and on Linux, a Google Cast speaker's offset set to 0 while the saved Cast speakers file couldn't be read yet at launch stays at 0 once the file reads, instead of going back to the saved offset.
- On Windows, the notices for an input that isn't connected, was disconnected or is blocked by microphone access call an input with no name "Unknown device", as on the Mac. Before, the name was left blank.
- On Windows, recalling a preset where no speaker can play now is titled "nothing changed" for Narrator, on the notice's Dismiss button and in the tray icon's tooltip, as on the Mac. Before, it was titled "some speakers stayed off".
- On Windows, the main window and the tray flyout list the newest notice first, also when the window itself posted it or posted it again. Before, a notice from the window was listed after the others and could be left out.
- On Windows, after the PC wakes from sleep, the speaker list waits 20 seconds again before it says no AirPlay or Google Cast speaker was found.
- On Windows, a speaker whose pairing is cut off because AirPlay stopped or restarted turns off with the notice that it needs pairing with a code, or its password when the pairing was waiting for one. Before, it turned off without saying why.
- On Windows, the web remote lists a speaker that was turned off because its pairing was refused as one to turn on at the PC, as it does for a speaker that asks for a PIN or password.
- On Windows, a Bluetooth speaker that just connected gets the quick restart that brings it in sync on its first start, however long after connecting you turn it on, as on the Mac. Before, it got the restart only when it started within 3 seconds of connecting, and could play late for the whole stream.
- On Windows, the "Waiting for audio" notice no longer stays up while sound comes in because the level meter read that sound first.
- On Windows, the row of a stereo pair or home theater lists its speakers, and the ones missing, sorted by name, as on the Mac.
- On Windows, the saved settings are read once at launch. Before, they were read twice, so a settings file another program held during one read could leave a stereo pair or home theater on without the notice that the AirPlay 2 choice applies at the next launch, or turn one away for the whole run though AirPlay 2 was on, and each held read added half a second to the launch.
- On Windows, stopping streaming clears the notice that the app you streamed quit and AudioSync switched to All System Audio, as on the Mac. Before, the notice stayed up after the stop.
- On Windows, Hidden Speakers names a speaker that is found by the kind it has now, such as AirPlay 2, as on the Mac. Before, it kept the kind the speaker had when you hid it.
- On Windows, a speaker that was disconnected keeps its notice until it plays again, as on the Mac. Before, the notice went away as soon as the speaker connected, even while it stayed silent for up to 30 seconds.
- On Windows, the Several Apps list sorts an app whose name starts with an accented letter, such as "Éclair", with its plain letter, as on the Mac. Before, it was listed after every other app.
- On Windows, with 50 saved curves you can save over one of them by its name, as on the Mac. Before, Save Curve said the list was full.
- On Windows, an AirPlay speaker that drops off the network while playing now shows Reconnecting… and its notice while AudioSync tries again, as on the Mac. Before, its row stayed on with no word that it had stopped.
- On Windows, AudioSync lists 4 notices at most, as on the Mac, so the tray flyout's count of more notices matches what the main window shows. Dismiss All closes only the notices you can see, and an update download whose notice dropped off the list keeps going.
- On the Mac, the menu bar panel and the main window no longer say "No speaker is on. The first one you turn on starts playing." when they list no speaker to turn on.
- With a full curve list, Save Curve now opens when the picker shows a preset or Custom, so you can overwrite a curve by giving its name, instead of only saying the list is full. On Windows, Save stores the equalizer as it was when you chose Save Curve, even if it changes while the dialog is open.
- A single Google Cast speaker with no usable address now turns off after its third failed connect and says it's not responding, instead of waiting forever. On Windows it also tries to connect now, as on the Mac.
- On the Mac, an Apple TV turns on while its home theater group is on but can't play yet because one of its speakers asks for a password you haven't typed since AudioSync started, as on Windows.
- When the input is unplugged before any sound arrives, only the notice that it's not connected shows. Before, the waiting-for-audio notice showed next to it, on the Mac even when it came up first and on Windows when it was already showing.
- On the Mac, a channel pair you pick while the input is unplugged plays once it's plugged back in, as on Windows. Before, the old pair could play while the picker showed the new one, or streaming stopped.
- On the Mac, when the last speaker goes off while you type a preset's name, Save says to turn on the speakers you want in the preset first, as on Windows. Before, the preset wasn't saved and nothing said so.
- On the Mac, a Bluetooth speaker that stops playing and drops off now shows that it was disconnected, as on Windows. Before, its row stayed on with no notice.
- On the Mac, New Zone from Active Speakers leaves out a speaker that turns off while you type the zone's name, and makes no zone when none is left on. Before, it still put that speaker in the new zone.
- On the Mac, when the saved Google Cast speakers file couldn't be read at launch, AudioSync takes in its offsets once it reads and shows them on the speaker rows, while an offset you set since launch, 0 included, wins, as on Windows.
- On the Mac, Retry after AirPlay stopped keeps what that run learned: the passwords you typed, the speakers turned off for a refused pairing and the pairings a speaker turned down, as on Windows.
- On the Mac, a speaker that asks for its password on the first click turns off with the notice that it needs a password when AirPlay fails while the prompt is open, as on Windows.
- On the Mac, the web remote shows why a speaker can't play before the speaker's own note, as on Windows.
- On Windows, a calibration result stays in the list while its speaker briefly drops out of the speaker list, and a delay that isn't a number is ignored instead of being stored as 0 or a range end.
- On Linux under X11, the zone name and Add by Address dialogs show their text field and buttons. Before, the window could open too short for them.

## [0.8.0] - 2026-11-02

### Added

- On Windows, while no AirPlay speaker is found, the note in the main window and the tray panel offers Open Network Settings, which opens Settings > Network & internet, as the Mac offers Open Local Network Settings.
- On Windows, the Calibrate All card shows Before you start while the reference output's volume is low or muted, with a link that fixes it, as on the Mac.
- On Windows, clicking the logo or the name at the top of the tray panel opens the main window, and pointing at the panel's streaming switch shows Turn On or Turn Off, as in the Mac panel.
- On Windows, the update notice has Skip This Version, as on the Mac. The automatic checks then stay quiet about that version until a newer one comes out, and Help > Check for Updates… still offers it.
- Several AirPlay 2 speakers play at once, up to 16. A speaker past that limit stays on, and its row says "Waiting: too many AirPlay 2 speakers" until another one stops. On the Mac and on Windows.
- A speaker that needs PTP timing while AudioSync plays to AirPlay 2 speakers on another network stays on, its row says "Waiting: AirPlay 2 speakers on another network", and it starts once those speakers are off. On the Mac and on Windows.
- An AirPlay speaker that's on but has left the network waits for it to come back instead of retrying, and its row says "Not on the network right now, plays once it's back". A stereo pair keeps a member that left and names it as missing. On the Mac and on Windows.
- On Windows, AudioSync updates itself. Help > Check for Updates… looks for a newer version, and File > Check for Updates Automatically, on by default, checks at launch unless a check worked in the last 24 hours, and again every 24 hours while AudioSync runs. Download and Install fetches the update, checks that it was signed with AudioSync's release key and installs it, and Restart Now opens the new version. If the new version doesn't start within 15 seconds, or Windows security blocks the file, AudioSync puts the old version back and offers the release page, and that version isn't offered again at launch. Builds you make yourself never check. AudioSync 0.7.1 on Windows can't update itself, so get this release from the release page by hand once.
- AudioSync remembers per AirPlay 2 speaker whether it plays with PTP or NTP timing, so the next launch starts with the timing that worked. It's forgotten when the speaker's software changes, when the speaker turns that timing down, and with Forget Pairing. If that saved record is damaged for one speaker, only that speaker loses it and works it out again on its next connect. On the Mac and on Windows.
- A speaker's dimmed volume slider says why it's dimmed: the speaker is off, or a Google Cast speaker isn't playing yet. VoiceOver or Narrator reads the reason, and it shows when you hover over the slider in the main window. On the Mac and on Windows.
- A Google Cast speaker you turned on is on again after you quit and reopen AudioSync, once it shows up on the network, as AirPlay and local speakers already were. A hidden speaker stays off. On the Mac and on Windows.
- On Windows, while streaming is on and nothing has played yet, a notice in the main window and the tray panel says "Waiting for audio", naming the app when you capture one, as on the Mac. It goes away once sound arrives.
- On the Mac, a playing speaker on this Mac whose device is unplugged, or that keeps refusing to start for 30 s, gets the notice "<name> was disconnected. It plays again as soon as it's back.", as on Windows. It goes away once the speaker plays again, you switch it off or streaming stops.
- An AirPlay speaker you turn on stays on while it asks for its password or code, and Cancel turns it off. While other speakers play, its row says "Waiting for the password" or "Enter the code shown on" followed by its name. Before, Windows left it off until you typed the code and the Mac row said nothing. On the Mac and on Windows.
- With the debug log on, each playing speaker on this computer logs its peak and RMS level every 10 seconds, after volume and equalizer, and every volume or master change logs the gain it plays at. On the Mac and on Windows.
- On the Mac, Calibrate All Speakers opens with a "Before you start" list: the microphone where you listen, the Mac's own volume, with an Unmute or Set to button when it's muted or quiet, and the outputs it leaves out. Each result shows as a card with the new delay, the one it replaces and whether it was measured clearly.
- The source menu keeps your last mix of several apps after you switch to another source or quit and reopen AudioSync, and lists it as one entry under the name it plays with, so you can pick it again, from the web remote too. It sits right after the whole system, as a mix in use does. Picking it captures the apps in it that are running and skips the rest. On the Mac and on Windows. While no mix is in use, the Several Apps list keeps each app of the last mix that isn't running, once and with "(not running)" after its name, so you can check or uncheck it there and on the phone.
- The web remote has Several Apps… under the source picker, while an app the main window's list of several apps offers is running. Check the apps you want and tap Play to send them as one source; an app that isn't running shows greyed out. On the Mac and on Windows.
- On Windows, while more than one notice waits, the tray panel has Dismiss All beside "n more notices…", as on the Mac.
- On Windows, the tray panel has Several Apps… under its source menu, which opens the main window with its list of apps to send.
- On Windows, while the Google Cast search finds no speaker, the tray panel offers Add by Address… under its list, as on the Mac.
- On the Mac, when every speaker that's on in a zone waits, such as for too many AirPlay 2 speakers or for AirPlay 2 speakers on another network, the zone's header in the main window and the menu bar panel shows the first one's reason and an outlined icon, and VoiceOver reads the reason, as on Windows.

### Changed

- On Windows, the notice about blocked microphone access and the calibration name both switches to turn on: "Let desktop apps access your microphone" and "Microphone access".
- On the Mac, an equalizer curve name matches a saved one by the same rule as on Windows: ignoring case only. A name typed with a ready-made accented letter and one typed with a separate accent mark are now two curves.
- On Windows, a preset holds the reference output like any other speaker, as on the Mac: recalling a preset without it switches it off, and a preset can hold it alone. A preset saved before this version leaves it as it is until you change something and choose Update to Current Settings for it.
- On Windows, folding a zone in the tray panel leaves it as it was in the main window, and the other way around, as on the Mac.
- On Windows, the tray panel no longer draws a line above its source menu, as in the Mac panel.
- On Windows, the Web Remote window shows its port whenever the remote is on, and the note that the remote uses plain HTTP also while it's off, as on the Mac. When the PC's name can't be used in a link, the QR code holds its IP address instead.
- On Windows, the list of several apps is sorted by name, with an app that isn't running among the running ones, as on the Mac.
- The Guide's AirPlay section says AirPlay 2 speakers play by default, and the note under the AirPlay 2 (Experimental) switch on the Mac, or its notice on Windows, says it only moves speakers that play both AirPlay 1 and AirPlay 2. On the Mac, on Windows and in the Linux preview.
- On the Mac, the Guide says that at launch AudioSync starts streaming only when a speaker set to auto-connect is there, and that right-clicking a speaker offers Rename… and Hide Speaker.
- On the Mac, a renamed speaker's name tooltip in the menu bar panel gives its device name, and a zone member's short row in the main window has the name tooltip, as on Windows.
- On Windows and in the Linux preview, the Guide describes Several Apps and the last mix it keeps, which track the Now Playing card shows, and that Dismiss All shows when more than one notice waits, as the Mac Guide does.
- On Windows, a source that captures every app but some reads "All Apps Except" followed by their names in the source menu, the main window, the notices and the web remote, as on the Mac.
- On Windows, a speaker row whose device another app holds says "In use by another app", the tray flyout is called the AudioSync tray panel, and a window that fails to open says so in a plain sentence, with the system's reason in the debug log.
- On the Mac, the main window opens narrower: the speaker column on the right starts at about two thirds of its old width and widens with the window up to its old width, which is also as wide as the window goes. The window opens at the new size once, centered, even if it was moved or resized before.
- On the Mac, when AirPlay stops after an internal error or can't start, a notice says "AirPlay stopped or couldn't start. Click Retry to try again." and has a Retry button, as on Windows. Before, a failed start said AudioSync keeps trying, with no button, and an internal error showed no notice.
- On Windows, the tray icon's tooltip, which Narrator reads, says whether streaming is on, how many speakers are on and how many notices wait, such as "AudioSync – Streaming on, 2 speakers on, 1 notice", the facts VoiceOver reads on the Mac. Before, it said "Streaming to 2 speakers" and gave no count of speakers while streaming was off, or of notices.
- On the Mac, VoiceOver reads how many speakers are on with the menu bar icon, between whether streaming is on and how many notices wait, such as "Streaming on, 2 speakers on, 1 notice".
- The pairing prompt, its notices and the Guide ask for the code an Apple TV or AirPlay 2 speaker shows, the word its speaker row already uses, instead of a PIN. On the Mac and on Windows.
- AirPlay 2 speakers, stereo pairs and home theater groups play without turning on AirPlay 2 (Experimental) first. A speaker that plays both AirPlay 1 and AirPlay 2 still uses AirPlay 1 unless that setting is on. On the Mac and on Windows.
- On Windows, the main window opens narrower: the speaker list starts at 464 px instead of 644 px and grows as you widen the window, up to its old width. A window you resized before opens at the new width once, in the same place and height.
- On Windows, the main window, the tray panel and the equalizer are more compact: less padding in cards and rows, smaller gaps and notes in the caption size, and a smaller logo in the header. In a wide window the header and notices end where the speaker list does.
- On the Mac, a speaker row in the menu bar panel shows its note, such as "Reconnecting…", "Waiting for the password", "Not on the network" or why a zone member doesn't play, as the main window does. Before, only VoiceOver read most of them.
- On Windows, the tray panel slides up and fades in as it opens, as Windows 11's own panels do.
- A Google Cast speaker that ends the stream on its own gets it again, unless it already ended it in the 10 minutes before, which ends the session. Before, the second end in a session always ended it. On the Mac and on Windows.
- When several AirPlay speakers start together, they connect one after another, half a second apart, and a pairing's key exchange no longer holds up the sound of a speaker that's already playing. On the Mac and on Windows.
- On Windows, the main window and the tray panel look more like the Mac app. A speaker's name, kind and note share one line, with the kind as a small icon after the name and the device name in the name's tooltip. Card titles are small grey capitals, a zone's arrow sits at the left with its speakers in one tinted box, the AirPlay delay sits in the Connected Speakers card, and Several Apps sits right under the source. The tray panel lists this PC's speakers under the volume, then zones, then connected speakers.
- A zone is renamed in place, like a speaker, instead of in a dialog. On the Mac, double-click its name in the main window or choose Rename… from its menu: Return keeps the new name, Escape the old one. On Windows, double-click its name, press F2 or choose Rename…, type, then press Enter; a speaker in its row under In zones renames the same way.
- A zone's menu item now says Rename…, as a speaker's does, and a new or renamed zone's name is cut to 60 characters with line breaks turned into spaces, as a speaker name is. On the Mac and on Windows.
- On the Mac, the notices after a source switch fails or a speaker asks for a code or password now say what to do next: pick the source again, turn streaming on again, or, for a speaker the web remote turned on, turn it on again on this Mac.
- On the Mac, a speaker or zone you turn on from the web remote no longer opens a code or password prompt on the Mac when the speaker asks for one, or turns its pairing down, as it connects. It goes off with the usual notice, as a preset recalled from the phone already did. A source picked on the phone that can't start shows a notice instead of an alert.
- On the Mac, a calibrate button that can't be pressed says why on a line under it, and with the equalizer off its gain values and band labels stay readable; only the sliders fade.
- On Windows, hovering over a speaker's "Asks for a code" or "Asks for a code every time" note explains it, with the same text as on the Mac, and Narrator reads that text after the note.
- AudioSync's AirPlay sending now asks the system for a higher priority. On Windows that's the priority AudioSync's local outputs already had. On the Mac and on Windows.
- A Google Cast speaker that loses its connection tries again at once, then after 1, 2, 4 and 8 seconds, then every 10 seconds, and right away when it shows up on the network again. On the Mac and on Windows.
- An AirPlay speaker that loses its connection shows Reconnecting… once its second retry, about 3 seconds in, has failed, and the first retry that works clears it. On the Mac its row and a notice now say so too, as on Windows.
- The web remote now lets in phones on a carrier-grade NAT address, such as the ones Tailscale gives its devices. On the Mac and on Windows.
- On the Mac, while a calibration is running, the calibrate button's hint says another calibration is still running.
- The web remote can turn on an AirPlay speaker that asks for a password once you've typed its password in AudioSync since it started. Before, the phone left it off. On the Mac and on Windows.
- On the Mac, an update's signature is checked before the update is unpacked.
- On the Mac, the update prompt no longer offers to install updates automatically. Every update waits for your click.
- On Windows, an AirPlay speaker's own delay saved by an older version is no longer applied, as on the Mac, since no window shows it or lets you reset it. Such a speaker now plays by the AirPlay delay alone.
- The master volume now sets how loud AudioSync sends to AirPlay speakers, and no longer changes any AirPlay speaker's own volume, its row or a TV's own volume. A speaker's own volume and its zone's volume still set the speaker. On the Mac and on Windows.
- The master volume turns a Google Cast speaker down inside AudioSync, as it does for local and Bluetooth speakers, and no longer changes the TV's own volume or its row. The row shows the volume the TV plays at. On the Mac and on Windows.
- AirPlay speakers and TVs show the artist alone under the song title, without the album. On the Mac and on Windows.
- On the Mac, the Pair button in an AirPlay code prompt stays off until four digits are typed, and in a password prompt until something is typed. Cancelling the prompt turns the speaker off without a notice.
- On Windows, the notice that a picked source couldn't start, so the one before it plays on, now also says to pick that source again to retry, as on the Mac.
- On the Mac, VoiceOver reads a notice's close button as "Dismiss:" followed by a few words that name the notice, the same words as on Windows, with the Mac's names for its settings. The AirPlay notices for a speaker that waits or reconnects read their title. A notice Windows doesn't have keeps "Dismiss Notice".
- On the Mac, while AudioSync waits for audio from the whole system or an app and hasn't heard any since it started, the "Waiting for audio" notice also says where to allow it: System Settings → Privacy & Security → Screen & System Audio Recording.
- On Windows, the Guide says how updates work: Help > Check for Updates… looks for a newer version, File > Check for Updates Automatically looks at most once a day, and nothing downloads until you select Download and Install. Builds without the updater leave this out, as on the Mac.
- On the Mac, the Guide says that Check for Updates… in the AudioSync menu looks for a newer version, and its Tips no longer repeat the delay rule from More Controls or quote a typical Bluetooth delay.
- On the Mac, Now Playing shows a track change, pause or play in Music or Spotify as soon as the app announces it, instead of at the next 2-second check.
- On Windows, Now Playing in the main window and on a TV playing through AirPlay shows a track change, pause or play as soon as the app reports it, instead of at the next 2-second check.
- On the Mac, Add by Address refuses 0.0.0.0, 255.255.255.255, a multicast address and a host name whose last part is all digits, and keeps at most 64 addresses, as on Windows.
- On the Mac, the Guide's equalizer line mentions the curves you save yourself, as the Windows Guide does.
- The Guide's Web Remote section lists everything the phone controls: each speaker's switch, volume and delay, Master Volume, the source or a mix of several apps, each zone's switch and volume, and the presets. Before, it named only the speakers and Master Volume. On the Mac, on Windows and in the Linux preview.

### Fixed

- On Windows, Tab reaches a zone's arrow, in the main window and the tray panel, and Space or Enter on it shows or hides the zone's speakers. A zone's volume now works while none of its speakers is found, as on the Mac. Before, Tab skipped the arrow while a speaker was found, and the volume was greyed out while none was.
- On the Mac, Escape closes the Web Remote window, also while the cursor is in its port field.
- On the Mac, Right unfolds a zone and Left folds it, in the main window and the menu bar panel, as on Windows.
- On Windows, Narrator now says a delay set with a step button or Enter, and a character the delay field doesn't take. In the Web Remote window it says a new or expired pairing code, a lockout and a forget that couldn't be saved, and the equalizer's Rename and Delete buttons name the curve, as VoiceOver does on the Mac.
- On Windows, when AudioSync turns off an AirPlay speaker that couldn't be reached or stayed busy with another device, the notice says it's off and how to turn it on again, as on the Mac. Before, it said AudioSync keeps trying.
- On the Mac, when an app you capture starts playing from a new process and AudioSync can't capture that one at first, it keeps trying for a few seconds, longer right after the Mac wakes, as Windows does. Before, streaming stopped with a notice about the source.
- On the Mac, a preset whose stereo pair or home theater you hid says it stayed off because it's hidden, as on Windows. Before, the notice said it needs AirPlay 2.
- On Windows, Narrator says every delay step you press, including one at the end of the range, which repeats the last delay, as VoiceOver does on the Mac. Before, a step that repeated the last delay said nothing.
- On Windows, when AudioSync couldn't start looking for Google Cast speakers, the speaker list says so, and Add by Address says it found no speaker, as on the Mac. Before, the list said nothing about Google Cast.
- On Windows, an AirPlay speaker that still asks for a code or password right after pairing turns off with a notice that points to its Allow Speaker & TV Access setting, as on the Mac. Before, the notice asked you to pair it again.
- On Windows, a dragged equalizer slider stops on its 0.5 dB steps, so the number, the knob and what Narrator says match the gain you hear.
- On Windows, a typed AirPlay delay above 20 000 ms applies 20 000 ms, one below 0 applies 0, and a step past either end changes nothing, as on the Mac.
- On Windows, the Calibrate Zone card shows a renamed zone's new name at once, and a deleted zone no longer comes back there, as on the Mac.
- On Windows, the notice that a speaker on this PC was disconnected goes away once streaming stops or you switch the speaker off, by its switch, its zone or a preset, as on the Mac. Before, it stayed.
- When AudioSync's AirPlay sending is held up for a moment, an answer a speaker already sent no longer counts as missing, so the speaker isn't dropped with a timeout. On the Mac and on Windows.
- On the Mac, the Hidden Speakers menu sorts numbers in names by value, as the speaker list does: Room 2 comes before Room 10.
- On the Mac, the debug log says when a Google Cast speaker's certificate changed since AudioSync last ran, as on Windows and in the Linux preview. Before, the Mac caught a change only while the app stayed open.
- On the Mac, the debug log says when the file of Google Cast certificates can't be read, and the first time saving it fails, as on Windows.
- On Windows and in the Linux preview, when the app the Now Playing card shows pauses, the card keeps its track as paused, as on the Mac. Before, another app's paused track could take its place right away.
- On the Mac, when AudioSync can't save a new AirPlay pairing or a forgotten one, you get the notice that your pairings aren't saved, as on Windows, and it goes away once a save works again. Before, the Mac told you only when the pairings file couldn't be opened at launch.
- On the Mac, when AudioSync can't save your AirPlay pairings, a speaker you pair or forget stays that way until you quit, also after Retry or an automatic retry, as on Windows. The notice that pairings aren't saved stays as it was, dismissed or not. Before, the retry read the old file again and cleared the notice.
- When a Google Cast speaker ends AudioSync's stream, by another app or by its own controls, the notice now says "<name> stopped AudioSync's stream, so it's off." instead of blaming another app. On the Mac and on Windows.
- On Windows, when Windows fails to list the input devices for a moment, the source menu keeps the ones it listed last. Before, the input you capture from showed as not connected, and the phone remote refused to pick it.
- In the web remote, when a speaker or zone volume change you drag fails, the error stays under the slider. Before, a late update from an earlier step of the same drag could hide it at once. On the Mac and on Windows.
- On Windows, Narrator reads the button that stops a calibration run as "Cancel", as VoiceOver does on the Mac. Before, it read "Cancel calibrating all speakers", also while calibrating a zone.
- On Windows, Narrator reads the Undo button in the calibration results as "Undo the new delays", as VoiceOver does on the Mac. Before, it read only "Undo".
- In the Linux preview, the notice about saved settings or AirPlay pairings that couldn't be read says the old file is in ~/.local/share/audiosync. Before, it said to type %LOCALAPPDATA% in File Explorer.
- On Windows, a Google Cast speaker you added by address and then took out of its zone has the same name in its notices as in its row. Before, its notices could still use the name the zone kept for it, and renaming it to the name its row showed kept that as a name of your own.
- On Windows, the speaker list no longer says AudioSync can't look for Google Cast speakers while a Cast speaker you added by address or one that's connected or connecting is listed, as on the Mac.
- On the Mac, a Google Cast speaker that announces no name of its own is listed under its network service name, as on Windows. Before, it read "Unknown device".
- On Windows, while you capture several apps and none of them plays a track, a TV playing through AirPlay shows the source's name from the source menu, as on the Mac. Before, it said "All System Audio", or kept showing a paused track. Now only a playing track shows, on AirPlay and on Google Cast speakers.
- On Windows, when an app other than Spotify plays a track without a cover, a TV playing through AirPlay shows AudioSync's icon at once, as on the Mac. Before, it waited 5 seconds and could keep the last track's cover meanwhile.
- The libraries behind AirPlay pairing's cryptography are updated to versions that fix published security advisories (RUSTSEC-2026-0385 and RUSTSEC-2026-0387). On the Mac, so is the one that reads AirPlay property lists (RUSTSEC-2026-0194 and RUSTSEC-2026-0195).
- On the Mac, with the equalizer on, sound could start with a short thump when AudioSync reopened the capture after it stopped, or rebuilt an app's tap. Now it starts clean.
- On Windows, the Up and Down arrow keys move a volume slider, as on the Mac: Up raises it and Down lowers it by the same step as Right and Left. Before, they did nothing.
- A Google Cast speaker you pause on the device itself, with its remote, the Google Home app or your voice, now plays in time again when you press play there. Before, it went on playing late by up to a few seconds until you chose Resync. Its row also says "Paused on the speaker" while it's paused, on Windows and the Mac, where it used to show it as playing.
- On Windows, the web remote's speaker notes now match the main window: "Waiting for the password" while you type a password, "Enter the code shown on <speaker>" during a code pairing, and "Asks for a code every time" for a speaker set that way. Before, the phone said "Asks for a code" or "Pairing…" instead.
- On Windows, a Google Cast speaker you added by address now says "Added by address" on the web remote, as in the main window and on the Mac. Before, the phone showed no note for it.
- On the Mac, a delay step button's name for Voice Control and VoiceOver starts with what it shows, such as "−100 ms, decrease delay", so saying "click −100" finds it.
- On Windows, a speaker row in the tray flyout shows the note its main window row shows, such as "Asks for a code every time", "Connecting…" or "Added by address", and Narrator reads it with the speaker. Before, the flyout showed only notes like "Reconnecting…".
- On Windows, an Apple TV that shows a code while another speaker's password dialog is open waits its turn, as on the Mac. Before, its code prompt closed the password dialog, lost what you had typed and brought it back empty once the Apple TV paired.
- On Windows, F1 (AudioSync Guide), Ctrl+N (New Zone from Active Speakers) and F5 (Refresh Devices) now work in the equalizer, the Guide, a notice's guide and the web remote window too, as they do in the main window. Before, only Escape, Ctrl+W, Ctrl+Q and Ctrl+1 to Ctrl+9 worked there.
- A Google Cast speaker's volume follows the TV again after a quick drag that ends on a level the slider passed a moment before. Before, a later change with the TV's remote to a level from that drag could leave the slider on the old value for good. On the Mac and on Windows.
- On Windows, the equalizer, the Guide, a notice's guide, the web remote window, About, the tray flyout and the name, code, password and Cast address dialogs take their Ctrl and function key shortcuts only without other modifier keys, as the main window does. Before, Ctrl+Shift+W there also closed the window or dialog, Ctrl+Shift+Q quit AudioSync, and Ctrl+Windows key+1 recalled a preset.
- On the Mac, an arrow key pressed on a Google Cast speaker's slider right after a drag now steps the TV from where the drag ended, and the slider follows the TV when you later set it with its remote to where the drag was heading. Before, the step started from an older level and the slider could stay on a number the TV no longer played.
- On Windows, a speaker on this PC that a preset recall turns on starts at the preset's master volume and the preset's volume for that speaker, as on the Mac. Before, it could play its first moment at the volumes it had before the recall.
- A Google Cast speaker with a fixed volume shows the level the speaker reports. Before, on Windows its dimmed slider moved with its zone's volume, and on the Mac its row showed the level you last set, although the speaker's own volume never changed. On the Mac and on Windows.
- On Windows, a Google Cast speaker now gets a cover up to 720 px, as on the Mac. Before, it got the 600 px cover made for AirPlay.
- On Windows, when an app you capture closes and Windows hands its process number to another program, AudioSync no longer captures that program. A mix of chosen apps leaves it out and stops once none of its apps is left, and a single app's capture lost to an audio restart doesn't come back on it.
- Picking another equalizer curve while music plays fades the volume change in over 10 ms instead of jumping, so a curve such as Bass Boost no longer makes a sustained bass note click. On the Mac and on Windows.
- On Windows, a stereo pair or home theater group you turn on stays on while it asks for a member's password, and its row says "Waiting for the password", as a single speaker's does and as on the Mac. Cancel turns it off. Before, it showed as off until you typed the password.
- On the Mac, an AirPlay speaker whose volume you change on the speaker itself just as you set its zone to 0 shows 0 on its row, as the speaker is muted. Before, the row could keep the level you set on the speaker.
- On the Mac, when AudioSync opens the capture of an app again (after macOS's audio service restarts, for example) while that app plays nothing yet, the speakers on this Mac carry on. Before, they all started over, and again once the app played.
- On the Mac, an AirPlay speaker that went off because it turned its pairing down now shows on the web remote as one to turn on in AudioSync, until you turn it on on the Mac. Before, the phone's switch turned it on and it went straight back off with the code notice.
- On the Mac, a speaker's row on the web remote now says "Waiting for the password" or "Enter the code shown on" followed by its name while that speaker's prompt is open, as the main window does and as Windows already did. Before, the phone's row said nothing.
- On the Mac, the menu bar panel's link to add a Google Cast device by address only brings the main window forward while the calibration sheet is open, and calibration doesn't start while the address sheet is open. Before, the other sheet could pop up later, or the link did nothing the next time it was clicked.
- On Windows, switching the source or channel pair while a Google Cast speaker plays now fades the old source out and the new one in on that speaker, as on the Mac. Before, the sound jumped from one to the other, which could click.
- On the Mac, a Google Cast speaker now fades out as smoothly as the others when you stop or switch the source. Before, its fade-out could be steeper than intended when it played with little or no delay.
- On Windows and in the Linux preview, the debug log line for an output that opens again in a new format now says whether the new format is converted. Before, a change in conversion alone read as a change from a format to the same one.
- An AirPlay TV you set to ask for its code every time, after AudioSync had paired with it before, no longer reads as paired once you play to it with a code typed for that session. Before, it stayed on and silent after the stream ended and auto-connect turned it on again. On the Mac and on Windows.
- On Windows, a settings file edited by hand with a huge zone or preset counter no longer makes new zones or presets share one ID, which lost all but one of them at the next launch.
- On Windows, the notice that your settings aren't saved now goes away once a Google Cast delay change is saved, and quitting while that file can't be written no longer counts your Cast delays as saved. Before, the notice stayed until you quit.
- A Google Cast speaker still connecting when the computer goes to sleep no longer turns itself off as not responding because of the failed connects while asleep. Only the failures before the sleep and after the wake count now, on Windows and the Mac.
- On Windows, Measure Again on an AirPlay speaker in Calibrate All's results now measures it when you only turned another AirPlay speaker on or off since, as on the Mac. Before, it said the delay had changed and measured nothing.
- On Windows, Calibrate All now stops and says a delay changed when the AirPlay latency moves during the run, as it can when another AirPlay speaker is turned on or off, as on the Mac. Before, the run went on.
- On Windows, Calibrate All says a delay changed when you change a speaker's delay during the run, that the source was switched when you switch the source, and that the speakers changed when AudioSync restarts the same source on its own, as on the Mac. Before, it said the speakers or their delays changed, or that streaming stopped or the source changed.
- On Windows, Calibrate All's Apply now writes nothing when you changed the AirPlay delay after the run while it sat at its 20 s limit, as on the Mac. Before, it took the change for no change and overwrote it.
- On the Mac, a Google Cast group that never answers now goes off after its third failed connect with a notice that it isn't responding, as on Windows. Before, AudioSync kept trying it with no notice. A group that lists no address yet still keeps trying until it does.
- On Windows, when a newer version of AudioSync wrote your settings and an older one opens them, the older one now tells you it's using the default settings, names the copy of your file it kept and says updating AudioSync gets them back. Its dismiss button, the tray tooltip and Narrator say a newer version wrote them. Before, it said nothing.
- On Linux, AudioSync started from the app menu or at login now knows the computer's name, so the web remote shows it and offers the computer's .local address. Before, only a start from a terminal had it.
- On the Mac, when a newer AudioSync wrote the AirPlay pairings file, or its folder couldn't be found, a notice says pairings you add or forget won't be kept after AudioSync quits. Before, a speaker asked for its code again with no reason given.
- On the Mac, when the AirPlay pairings file can't be read, because another account owns it for example, the same notice says pairings you add or forget won't be kept after AudioSync quits. Before, it said nothing, though the file was left as it was.
- On the Mac, Escape closes the equalizer window. On Windows, Enter closes the About dialog and any message that has only an OK button, such as New Zone with no speaker on or a full curve list.
- On Windows, a Google Cast speaker that reconnects shows Reconnecting… on its row even when it's muted or part of a group, as on the Mac. Before, the mute or group note showed instead.
- On Windows, the tray flyout now shows the network speaker note under this PC's outputs, as the main window does. While AirPlay is still searching and Google Cast found nothing or couldn't start, both say "Looking for AirPlay speakers…" followed by the Google Cast note.
- On the Mac, a stereo pair or home theater group whose speakers all ask for a code or can't play from AudioSync no longer shows as a speaker you can turn on, and auto-connect leaves it alone, as on Windows. Before, it could be turned on and then went off again with a notice.
- On the Mac, a Bluetooth headset's microphone saved as the source, such as AirPods, now stays in the source picker under its name, greyed out, and the menu bar panel and the web remote name it. Before, the panel said "All System Audio" while nothing played.
- On Windows, the note that no AirPlay or Google Cast speaker was found now always says that Windows Firewall must allow AudioSync, and the Guide says so too. Before, on a Private network the note asked only that the PC be on the speakers' network, so after Cancel on the first Windows Firewall prompt nothing pointed to the firewall. The note suggests setting the network to Private only while Windows counts a connected network as Public.
- On Windows, with a mix of apps as the source, the main window and the web remote now show the track that plays, as with the whole system. Before, both showed no track.
- After a source switch fails, picking the source that still plays on the web remote, while it still shows "Switching to …", now clears the "Couldn't start …" notice, as picking it in the window does. Before, the phone's pick changed nothing and the notice stayed. On the Mac and on Windows.
- On the Mac, recalling a preset where no speaker can play now shows only "Nothing changed: …" with the list, no longer under the "Some speakers stayed off" title, and VoiceOver reads it that way too.
- On the Mac, an AirPlay speaker whose pairing ends while its code prompt is open now goes off with a notice and the prompt closes. Before, AudioSync handled no speaker or network change while the prompt was open, and the code typed into it went nowhere.
- On the Mac, AudioSync now keeps handling speaker and network changes while an error alert is open. Before, they waited until the alert closed.
- On the Mac, the first launch after an update could find no AirPlay or Google Cast speakers until you quit and reopened AudioSync. It now looks again on its own when nothing turns up a few seconds after Local Network access is allowed, and Refresh Devices looks again too.
- On Windows, holding a menu open for 10 seconds or more is no longer taken for the PC waking from sleep.
- On Windows, an update check now gives up after 30 s even when the server answers slowly or sends the update list a few bytes at a time. Before, a slow server could hold it for about a minute.
- On Windows, calibrating one speaker now goes on when you switch another speaker on or off, or one reconnects, during the measurement, as on the Mac, unless that change moves the timing of the measured speaker or the PC's own speakers. Before, any change to the speakers that play cancelled it.
- On Windows, the web remote keeps the controls of a speaker that is on while it pairs, waits to pair or can't be used, so the phone can switch it off or set its volume and delay, as on the Mac. Before, the phone showed it without a switch and couldn't turn it off.
- On Windows, clicking a speaker that is set to play when streaming starts but can't be used now turns it off, in the main window and the tray, as the web remote does. Before, the click only showed why it can't play and left it on.
- A TV you turned up with its own remote while the master or its zone volume was at 0 keeps that volume after Calibrate All. Before, the TV ended muted and its row showed 0. On the Mac and on Windows.
- On Windows, Calibrate Zone… is no longer offered for a zone whose speakers all play as part of a stereo pair or home theater, as on the Mac. Before, it was offered but had nothing to measure.
- On Windows, the "Couldn't start ..., still on ..." notice from a source switch that didn't work now goes away when streaming stops because the last speaker couldn't start or the last AirPlay speaker dropped, as on the Mac. Before, it stayed and still said the old source was playing.
- On the Mac, a flood of Google Cast speaker announcements on the network can no longer hold up the app. AudioSync now handles 256 at a time and the rest a moment later, as on Windows.
- On the Mac, calibrating one speaker or using Measure Again with no microphone, or with a Bluetooth headset's hands-free one, now stops before the music fades, as on Windows. Before, it found out only after the fade. A microphone at a sample rate calibration can't use is reported as that, no longer as a microphone it couldn't record from.
- On the Mac, one damaged equalizer value in the saved settings now resets only that value: the preamp or band goes to 0 dB, or the switch to off, and the rest stays as saved, as on Windows. Before, the whole equalizer went back to off and flat.
- On the Mac, a Google Cast speaker whose volume can't be changed no longer offers Mute in its menu or under its volume, as on Windows. Before, Mute was there but did nothing. A Mute the speaker refuses no longer shows it as muted.
- On the Mac, an auto-connect AirPlay speaker whose password you typed this run connects again by itself when it drops off the network and comes back, as on Windows. Before, it stayed off without a notice.
- On Windows, after a relaunch, the notice from recalling a preset names a speaker that isn't there by the name its zone kept for it, else as Unknown device, as on the Mac. Before, it could show the speaker's device ID.
- On Windows, signing out, shutting down or restarting for an update while AudioSync streams now ends the stream the way Quit does: the outputs fade out, AirPlay speakers are told the stream ended, and a Google Cast speaker closes its receiver app. Before, only the settings were saved.
- On Windows, the equalizer keeps the curve you picked when you recall a speaker preset with the same gains or set a band to the value it already has, as on the Mac. Before, the picker could jump to a saved curve with those gains.
- On Windows, a speaker preset recalled from the phone remote that changes the equalizer gains lets go of the curve you picked, as on the Mac. Before, the picker showed that curve again once a later recall brought its gains back.
- On Windows, the equalizer's Save…, Rename… and Delete buttons are disabled while the curve name dialog is open, as on the Mac. Before, deleting a curve while you typed its new name dropped the rename without a word.
- On the Mac, an input device you stream from that comes back on another USB port is captured again and stays your source, with its channel pair, as on Windows. Before, streaming kept waiting with its notice and the source list showed the device twice until you picked it again.
- On the Mac, moving an AirPlay TV into or out of a zone set at 100 no longer sets its row to 0 while the master is at 0 and the TV plays at the level set on its own remote, as on Windows. Before, the row dropped to 0 and the TV kept playing at that level.
- On Windows, Calibrate All Speakers says a speaker was turned off when streaming stops mid-run, as on the Mac, rather than that the source changed. It also stops when a speaker is turned on during Measure Again or headphones are turned on during a run, and a run stopped before it measured anything shows only why, without an empty results table.
- On the Mac, a stereo pair or home theater group whose speaker asks for pairing goes off with a notice that it didn't accept the connection, without offering a pairing AudioSync can't do, and turning it on again tries once more, as on Windows. Before, the notice said it couldn't be reached.
- On the Mac, a stereo pair or home theater group whose speaker has an AirPlay password but answers as if it needs pairing now asks for that speaker's password by its name, as on Windows. When AudioSync turned the pair on by itself, it goes off with a notice naming that speaker. Before, the pair went off saying it didn't accept the connection.
- On the Mac, when an AirPlay speaker, or a speaker in a stereo pair or home theater group, asks again for the password you typed this run, the prompt says the password was wrong, as on Windows. Before, it asked as if no password had been typed.
- On the Mac, a Bluetooth speaker that had just connected when the Mac went to sleep no longer gets a quick restart left over from before the sleep, which cut the sound for a moment within 2 seconds of wake.
- On the Mac, the debug log says why a Google Cast speaker failed to connect, reconnected, stopped or refused WAV, such as the TLS alert of a failed handshake, as on Windows. Before, it showed at most an error code.
- On the Mac, the right and left arrow keys move an equalizer band one step up or down, as the up and down arrows already did.
- On Windows, the Left and Right arrow keys move an equalizer band one step down or up, as Down and Up already did, and double-clicking a band sets it to 0 dB, as on the Mac.
- On the Mac, when you start streaming to speakers on this Mac together with an AirPlay speaker that needs a password you typed, the speakers on this Mac wait for the AirPlay speaker from the start, as on Windows. Before, they played at once and then fell silent for about 2 seconds in the middle of the song.
- On Windows, when the app you capture quits while AudioSync is opening its capture again (after Windows audio restarts, or after the PC wakes), the notice now says the app quit, and with File > Switch to All System Audio When the Source App Quits on, AudioSync switches to All System Audio. Before, streaming stopped with the notice that the capture was lost.
- On Windows, a Google Cast speaker another app took over stays off when you turn on a zone or recall a preset, until you turn it on yourself, even after you dismiss its notice, as on the Mac. Before, it went back on and took the TV back from the other app.
- On Windows, the speaker list, the tray panel, the web remote and Hidden Speakers sort numbers in names by value, as on the Mac: Room 2 comes before Room 10.
- A volume change from a TV's remote while Calibrate All runs is kept: the slider follows and the TV keeps your new volume after the calibration. Before, on Windows, the slider kept the old number and the TV jumped back to it at the end. On the Mac this holds during calibration, and an old volume report that arrives late no longer moves the slider. On the Mac and on Windows.
- On the Mac, a stereo pair stays on when one of its speakers fails while the other is still connecting, and plays on the one that connects, as on Windows. Before, the whole pair turned off.
- On the Mac, a stereo pair that named a missing side stops naming it once you turn the pair off or stop streaming. Before, its row kept saying the side was missing until the speaker list changed.
- On Windows, the debug log stays within 50 MB. Before, it wrote the line that went past 50 MB and then the line saying the log is full.
- On the Mac, the debug log stays within 50 MB. Before, the line saying it stopped could take it past 50 MB.
- On the Mac, the debug log says when saved speaker groups, zones or presets can't be read at all and none were kept. Before, they were dropped without a line.
- On the Mac, a speaker whose system name changes in macOS, a Bluetooth one included, shows the new name in AudioSync at once, as on Windows. Before, its row could keep the old name for up to 30 seconds. A name you gave the speaker in AudioSync stays.
- On the Mac, after you pause and resume the app AudioSync captures, a speaker on this computer that waits for the AirPlay speakers plays the new audio together with them. Before, it first played the audio from just before the pause, which the AirPlay speakers had already played.
- With the equalizer on, a speaker on this computer set below full volume gets back as much of the level the equalizer takes off as fits under full volume, starting with the first audio played with the new curve. AirPlay and Google Cast speakers get it back too while the master volume is below full, and follow a curve change within a moment. At full volume the cut stays. On the Mac and on Windows.
- On Windows, Ctrl+C or Ctrl+Break in the console AudioSync was started from ends it the way Quit does, so the outputs fade out instead of being cut. A second one ends it at once.
- On the Mac, when macOS doesn't let AudioSync stop launching at login, a notice says so and points to Login Items & Extensions in System Settings. Before, nothing showed.
- On the Mac, the arrow keys on a Google Cast speaker's volume slider in the web remote move it by the speaker's own step, or by 5 when the speaker reports none, as on the Mac's own slider. Before, they moved it by 1.
- On the Mac, the web remote says to turn on in AudioSync a speaker that asks for a code, a stereo pair whose member asks for a password included, even when its row has a note of its own. Before, the phone showed only that note.
- On the Mac, setting a speaker in the web remote to the number its row already shows sets it to that number, as on Windows. Before, the phone changed nothing, so an AirPlay speaker could stay a fraction above that number after a master volume move.
- An AirPlay speaker set to connect automatically that asks for a code or password when it shows up, at launch too, now turns off with a notice saying which one it needs. Every notice for an AirPlay speaker turned off because it asks for a code says whether it needs a code or a password. Before, on the Mac it was skipped without a word, or, if it was on when you quit, stayed on with no notice until streaming started; on Windows, one that was on at launch read On while nothing played. On the Mac and on Windows.
- On the Mac, an Apple TV and its home theater group can no longer both be on while AudioSync isn't streaming: the second one stays off and says why, as on Windows.
- On the Mac, a stereo pair or home theater group whose member is on the network but plays nothing names that member as missing, as on Windows. Before, it only said a speaker was missing.
- On the Mac, a long speaker or zone name, one with accents or emoji included, is cut at the same place as on Windows. On both, typing back a long system name keeps the system name instead of saving a cut copy.
- Unplugging the input device you stream from no longer stops streaming. A notice says the device isn't connected, and stays when you pick that input again, and the sound comes back once you plug it in again, also when it drops off and comes straight back. On Windows that works on another USB port too, and AirPlay Retry keeps waiting for the device as well. Before, on Windows, it gave up after a few tries. On the Mac and on Windows.
- On the Mac, an input you stream from that's unplugged stays in the source list, greyed, as its name with "(not connected)". Before, the list showed All System Audio while AudioSync still waited for the input.
- On Windows, an input device you stream from that's unplugged stays in the source list as its name followed by (not connected), or as Input Device (not connected) when no name was kept, as on the Mac. Before, it showed only its name, as if it were still plugged in.
- On Windows, Stop or Quit while a few chosen apps are still being opened for streaming no longer waits on each of them in turn when they don't answer.
- On Windows, streaming a few chosen apps no longer stops when one of them restarts and plays again within about 2 seconds, as a browser can when it relaunches to install an update.
- Muting a Google Cast speaker right after changing its volume no longer jumps its volume slider back to the old level. On the Mac and on Windows.
- On Windows, when AirPlay can't start at launch, AudioSync tries again every 10 seconds, and once it runs, either that way or after Retry, the AirPlay speakers you left on come on again, as on the Mac. Before, AirPlay waited for Retry and those speakers stayed off until the next launch.
- On Windows, after a start that AudioSync made by itself failed, for example because the saved source app wasn't running, picking another source or input channel pair lets a speaker you set to connect automatically start streaming again, as on the Mac.
- On the Mac, the web remote keeps a volume you set for a speaker that is off, a Google Cast speaker included, and uses it once the speaker plays, as on Windows. Before, the slider jumped back a second later.
- On Windows, a renamed stereo pair, home theater or Google Cast speaker shows by its new name in the notice that AirPlay plays ahead of Cast, in the note and notice of a pair member, and in the member list of a Cast group.
- On Windows, the notice that a member of a stereo pair or home theater asks for a password names that member by the name you gave it, as on the Mac. Before, it showed the member's network name.
- On Windows, after Remove from Zone on an In zones row, the keyboard focus moves to the next row there, or the one before it, or to the speaker list once none is left, instead of getting lost.
- A Google Cast speaker whose connection drops again while it reconnects keeps trying instead of turning off with an error, and when another app takes it over while its stream restarts, AudioSync says so instead of showing an error. A Google Cast speaker that ignores a mute now shows its real state again. On the Mac and on Windows.
- A speaker whose device takes sound faster than AudioSync can send it, so it plays in bursts while the other speakers play fine, is now restarted once on its own. If that happens again within 30 seconds, it keeps playing and a notice says its link is struggling and to turn the speaker off and on again. On the Mac and on Windows.
- A Bluetooth speaker whose clock runs slow, by up to 1%, no longer drifts later and later until it skips back with a short dropout: AudioSync measures its clock and keeps pace with it. On the Mac and on Windows.
- The equalizer picker shows a saved curve by the name you gave it when a preset has the same gains, also after you move a band away and back, or recall speaker presets that change the equalizer and then return it to the same curve. Before, on Windows a saved all-0 dB curve showed as Flat, and on the Mac the picker kept showing the preset you'd picked. On the Mac and on Windows.
- On Windows, a chosen app that isn't running is listed in name order among the other apps, as on the Mac.
- A Google Cast speaker you added by address keeps the name and settings AudioSync found for it after a relaunch, its zone, presets and on state included, before the network search finds it again. Once the search finds it, it keeps its name, zone, presets and Hide Speaker mark. On the Mac it also keeps its auto-connect setting, and one that's playing keeps its loudness. On Windows it also keeps its fixed-volume mark and volume step, and the volume you set for it while it isn't playing. After it leaves the network, a zone and the notice from recalling a preset still show its own name instead of the address. If the search finds it at another address, it shows as one row you can remove. On the Mac and on Windows.
- On Windows, a ±10 or ±100 step in a delay field, the AirPlay delay included, now adds to the value you typed, as on the Mac. Before, it threw the typing away and stepped from the saved value.
- On the Mac, adding an address whose speaker AudioSync already found at another address leaves that speaker's row as it is.
- When a saved input channel pair the device doesn't have plays as channels 1-2, picking 1-2 no longer restarts the capture, and the pick is kept, so the old pair doesn't come back once the device has those channels again. On the Mac and on Windows.
- On Windows, settings a newer version of AudioSync added are kept when an older version saves. Before, going back a version lost them.
- The code prompt of a speaker set to ask for a code every time no longer says it connects without a code after pairing. On the Mac and on Windows.
- On Windows, the tray panel says "No connected speakers" when it has nothing to list, as the main window does, instead of staying blank.
- On Windows, with the equalizer off, its gain values and band labels stay readable; only the sliders fade.
- On the Mac, the line under a speaker list's In zones box no longer runs into the box's rounded corners.
- On Windows and in the Linux preview, a speaker's row under In zones keeps its name in view when its zone's name is long, and the zone link ends in an ellipsis instead.
- On the Mac, after macOS restarts its audio service AudioSync keeps following each speaker's volume and mute, and the list of outputs.
- On Windows, when the app you play from runs as administrator and quits or restarts, AudioSync now notices within about 2 seconds and stops or switches to the whole system, as your setting says, with the usual notice. Before, streaming went on in silence.
- On Windows, when the PC wakes from sleep while AudioSync streams and Windows audio is slow to come back, AudioSync keeps trying to capture for up to a minute after the wake. Before, it stopped streaming after about 5 seconds of tries. A speaker Windows was refusing to open when the PC went to sleep gets its full 30 seconds again after the wake before AudioSync shows its notice. It hasn't been tried on a real sleep and wake yet.
- A speaker the system still lists but that refuses to start stays on and plays again by itself once the device starts: on the Mac, when it starts, AudioSync tries it every 3 seconds (a Bluetooth speaker that's still reconnecting, a device being set up again after a wake, or a device another app took for itself), and any other start error still switches it off with a notice. On Windows it no longer goes off after 30 seconds but stays on with a notice and is tried every few seconds (a Bluetooth speaker that reconnects slowly, say), and a speaker another app held for itself that then refuses to open, as when Windows rebuilds the device just as that app lets go, is treated the same way instead of waiting as busy.
- A speaker that drops off for a moment, such as a Bluetooth speaker losing its link, no longer makes your other speakers skip and then go silent while it reconnects. For 10 seconds after it disappears, the others keep their timing, so only that speaker has a gap. If it's still gone after 10 seconds, the others adjust once. On the Mac and on Windows.
- On the Mac, the macOS prompt asking whether AudioSync may control Spotify or Music now stays up until you answer it, for up to 5 minutes. Before, it could keep disappearing and coming back on its own. Until you allow it, AudioSync sends that app no play, pause or skip.
- On the Mac, when the captured audio stops arriving while Spotify or Music still shows it playing, or an input device you stream from stops delivering for 2 seconds, AudioSync opens the capture again while AirPlay and Cast speakers stay connected. Pausing the app, or a quiet system, never counts as the capture stopping.
- On the Mac, from the moment macOS says it's going to sleep until it wakes, AudioSync no longer takes a silent speaker or a quiet capture as stuck, so it doesn't restart either while the Mac goes to sleep. At the wake both checks count from zero again, so a capture that's slow to come back gets its full time before it's opened again.
- A device on the network announcing a flood of fake Google Cast speakers no longer grows the speaker list without end: it keeps up to 128, and the speaker you play to stays listed. If something goes wrong inside AudioSync's Google Cast sender, the speaker stops with an error on its row and can be started again, instead of Google Cast going quiet until AudioSync restarts. On the Mac and on Windows.
- A Google Cast speaker added by address that doesn't answer AudioSync's regular check, for example because it's switched off, is listed as offline instead of online, and if it's on it waits and plays once it answers again. Only a finished secure connection counts as an answer, so a router or filter that takes the connection with no speaker behind it doesn't make it look online. One that was on when you quit and is offline at the next launch, such as a TV in standby, waits until it comes online before it turns on again. Before, on the Mac, it turned on while still offline, and switching on another Cast speaker was refused as one at a time. On the Mac and on Windows.
- Removing a Google Cast speaker you added by address now takes it out of its zone too, unless AudioSync also finds it on the network. Before, the zone kept it as a member that read Not found, with no way to drop it. On the Mac and on Windows.
- On Windows, Only This Speaker on a Google Cast speaker that's offline now changes nothing, and a zone click or a preset recall passes over it as busy, as on the Mac. Before, Only This Speaker switched the other speakers off for nothing.
- A local speaker whose sound starts late catches up in one step within its first 3 seconds, instead of playing late or drifting into place. On the Mac and on Windows.
- On the Mac, when AudioSync stalls for a moment and a local speaker comes back late against the others, it jumps back to its delay in one step. Before, it could stay late for the rest of the stream.
- Calibration times a speaker by the sound that reaches the microphone first, so a louder reflection off a wall no longer makes it read late, and a knock or hiss just before the test sound isn't taken for it. On the Mac and on Windows.
- When calibration can't start, its message names only what's off instead of asking for all of it. Calibrate All and Measure Again say it the same way. On the Mac and on Windows.
- A paired speaker that also announces it asks for a code plays with its stored pairing. Only a speaker that turns the pairing down asks for the code again. On the Mac and on Windows.
- A speaker that offers AirPlay 1 and AirPlay 2 and turns AirPlay 1 down now gets the AirPlay 2 code prompt. On the Mac and on Windows.
- Two speakers that share one link-local IPv6 address on different network interfaces now each get their own PTP timing. Before, AudioSync took them for one speaker and only one of them got it. On the Mac and on Windows.
- A pairing step that never gets an answer no longer leaves the speaker on Connecting. It fails and tries again like any other failed start. On the Mac and on Windows.
- An AirPlay speaker that first shows up with only some of its addresses, say only an IPv6 one it can't be reached on, no longer sits on Connecting while AudioSync waits out each of them. Once the rest of its addresses show up, a start that hasn't connected yet begins again on them. On the Mac and on Windows.
- On the Mac, while macOS asks for microphone access for a new input, picking the source that's already playing cancels the switch.
- On the Mac, the menu bar panel opens and closes by growing from the tip of its arrow, its content growing with it, and keeps its round corners and shadow throughout. The arrow stays on the tip under the icon, in the panel's own color, and the grow doesn't stall at the end.
- On the Mac, the menu bar panel's first open after launch grows in from the menu bar like every open after it. Before, that first one just faded in at full size.
- On the Mac, while none of a zone's speakers is found, Tab in the main window skips the zone's greyed round icon and stops on its arrow, which shows or hides the zone's speakers, as in the menu bar panel. Before, the focus stopped on the icon, which VoiceOver doesn't read.
- On the Mac, while an AirPlay problem is showing, the "no speakers found" note asks you to check Local Network access only once macOS has refused it, not while AudioSync merely can't tell yet.
- On the Mac, a saved Switch to All System Audio When the Source App Quits setting that AudioSync doesn't recognize now reads as on, the default, as when nothing was saved. Before, it read as off.
- On the Mac, after the menu bar panel changes size, it moves back under its icon once the icon has moved in from the screen edge that held the panel.
- On the Mac, a damaged value in your saved zones, presets or AirPlay pairings now loses only that value or entry, not all of them. A zone or master volume that can't be read goes back to 100, and a preset whose equalizer gains are missing or damaged is dropped on its own. A damaged pairings file is kept as a copy next to it before AudioSync writes a new one, and one AudioSync can't read at all is left as it is instead of being written over. One damaged entry in the list of permissions AudioSync already explained no longer makes it explain them all again.
- Forget Pairing, which shows while a speaker is paired or AudioSync still keeps its credentials, also deletes the kept-aside copies of the pairings file that still hold that speaker, even after the main file lost its entry. Before, those copies kept its key. On the Mac and on Windows. On Windows, when Forget Pairing can't write the AirPlay 2 pairings file, the notice that pairings couldn't be saved now shows even if the speaker's AirPlay 1 pairing was removed fine.
- On Windows, a speaker you forget while the pairings file can't be read stays forgotten for the rest of the run, also once the file reads again. Before, forgetting another speaker soon after could bring its pairing back.
- A saved Google Cast speakers file that AudioSync can't read is kept as a copy next to it before AudioSync first saves over it, so the delays and formats in it aren't lost. On the Mac and on Windows. On the Mac, a file AudioSync can't open at all is left as it is.
- On the Mac, while the web remote is off, Paired Devices counts the phones it will let back in. Before, one damaged entry in the saved list made it say "No paired devices" while the others still worked.
- A local speaker that goes silent because the system stops taking its sound, while its row still says it plays, now starts again on its own a few seconds after it went quiet. If it keeps going silent, or its device won't start, for example because another app took the device for itself, AudioSync keeps it on and keeps trying. On the Mac, one that then can't start for good, for example because it refuses the format, goes off with a notice instead. On Windows a notice says the speaker was lost and goes once it has played a few seconds. The other speakers keep playing in step. On the Mac and on Windows.
- A damaged entry among the phones paired with the web remote now costs only that phone, which pairs again. On Windows, a damaged value in your settings, zones or presets no longer resets all your settings. That one value goes back to its default and the rest is kept. A damaged entry among your AirPlay pairings now costs only that speaker, which pairs again. Either way the old file is kept as a copy first. On the Mac and on Windows.
- On Windows, pasting something that isn't a whole number, such as "1,5", into a delay box no longer leaves just its digits behind ("15"), which Enter then applied. The paste is ignored and the box keeps what it showed, as on the Mac.
- On Windows, the tray panel's Open AudioSync and Exit buttons no longer get cut off at its bottom edge when a notice in it runs over more than one line. On a screen too short for the whole panel, its speaker list gets shorter and scrolls, and when that is not enough, everything between its top row and the buttons scrolls.
- On Windows, when another program resizes the main window past the screen, it now stops at the largest size Windows gives any window, instead of growing taller than the screen.
- An AirPlay speaker set to ask for a code every time that you turned on yourself goes off with the notice that it needs a code when streaming stops, and the next click asks for a new code. Before, it stayed on after a stop, and on Windows it then read On while nothing played. On Windows the same happens to any such speaker when you click Retry after AirPlay sending stops (before, it could show as ready with a code that no longer worked, or stay on with no sound), and to one you turned on yourself when the PC goes to sleep (before, it stayed on through the sleep). On the Mac and on Windows.
- Stopping streaming while an AirPlay speaker that asks for a code every time is still pairing, or its code prompt is open, no longer turns it off. Type the code and it stays on. If the pairing fails before streaming starts again, it turns off with the notice that it needs a code, and closing its code prompt after the stop cancels your click. On the Mac and on Windows.
- On Windows, after a screen reader sets an AirPlay speaker's volume, the speaker's row follows its own remote again within a few seconds. Before, the row ignored the remote until you dragged its slider or pressed a key on it.
- On Windows, Narrator reads a zone speaker's note, such as "Stayed off, since one Cast speaker plays at a time", from its button in the main window, as it already did under In zones and in the tray panel. Before, it read only "Turn On".
- On Windows, Narrator and other UI Automation tools can now fold and unfold a zone header, in the main window and in the tray panel.
- On Windows, when Windows audio restarts or the captured device drops out for a moment, only the capture starts again. Your speakers keep playing, silent for that moment, and AirPlay and Google Cast speakers stay connected, instead of every speaker stopping and starting again.
- On Windows, a speaker whose format changes while it plays, for example after you change its sample rate in the Sound settings or when a Bluetooth headset switches to its hands-free mode, plays again in the new format within about half a second. Before, it could stay silent for up to a second and a half. The other speakers keep their timing.
- On the Mac, a local speaker whose sample rate or channel count changes while it plays, for example after you pick another rate in Audio MIDI Setup, starts again in the new format right away, with a short gap on that speaker only. Before, it played on through macOS's own conversion, timed by what was measured when it started.
- When another app takes the input device you're streaming for itself (exclusive mode on Windows, hog mode on the Mac), your speakers stay on and AudioSync tries the input again every 3 seconds until that app lets go. Meanwhile the notice says AudioSync couldn't capture audio from the source, and it clears once the input plays again. Before, streaming stopped after about 5 seconds with a notice that the capture was lost. On the Mac and on Windows.
- On Windows, a Bluetooth speaker that starts playing within 3 seconds of connecting restarts once about 2 seconds later, with a short gap, so it doesn't play late for the whole stream. The Mac already does this, and that's where we saw such a speaker stay late before the restart was added. On Windows this hasn't been checked with a real Bluetooth speaker yet.
- On Windows, while you stream the whole system and pause the app that played last, a TV keeps showing its track and cover, as on the Mac, until another app plays, that app stops or quits, or you pick another source. Before, it switched to AudioSync's own title right away. Another app that's also paused doesn't take its place. Play and pause from a speaker's remote go to that same app, and an app that was already paused when you picked it keeps its track there too.
- Turning the equalizer on or off fades over 10 ms instead of clicking, and boosted bands no longer clip: the equalizer turns its level down by as much as the boosts add at their peak. On the Mac and on Windows.
- The web remote shows a paused track as Paused, counts a zone's speakers as on the way their switches show, and says "None of 3 found" for a zone whose speakers are all missing. On the Mac and on Windows.
- On the Mac, the now-playing card's play and pause symbol flips as soon as the player takes the command. Before, it could take up to 2 seconds.
- On the Mac, an AirPlay speaker whose own volume reads below -30 dB no longer starts muted after a reconnect.
- A Google Cast speaker that's on but not playing turns off with the notice that it isn't responding when it leaves the speaker list, so it no longer keeps another Cast speaker from playing. On Windows it also turns off when its session ends after it left. On the Mac and on Windows.
- An AirPlay speaker turned off because it declined the stream, or on the Mac because it's playing from another device, now says so in its notice. Before, on the Mac it read as unreachable, and on Windows the notice said AudioSync would try again. On the Mac and on Windows.
- On the Mac, two copies of AudioSync opened at the same moment no longer both quit. One stays open.
- On Windows, a settings save that fails is tried again about every 30 seconds and at quit, so a change made just before you sign out isn't lost. Before, a failed save counted as saved.
- On Windows, a new zone or preset never takes the number of a deleted one, so an old preset or a web remote page still open can't reach it.
- On Windows, the main window opens on the main screen when the screen it was on is gone, and opening it from the tray leaves it where you put it.
- Quitting while you rename a speaker or zone in place keeps the name you typed. On the Mac and on Windows.
- On the Mac, an AirPlay speaker that answers with an error AudioSync retries stays on while it retries, and one that turns the stream down says it declined the stream.
- On the Mac, after Hide Speaker the keyboard focus lands on a row the window still shows, and the "couldn't start" alert lists speakers the way the rest of the app does.
- On the Mac, VoiceOver announces a new notice once, announces the new delay after a delay step, reads the preset picker as Presets and the current preset, and says whether a delay's controls are open.
- On the Mac, the menu bar panel grows as soon as its content does, so its bottom is no longer cut off.
- On the Mac, a zone or preset volume that isn't a valid number no longer keeps your zones and presets from being saved.
- A Google Cast offset is capped at 20 seconds when you set it, the same as when it's read back after a restart. Before, a longer offset played until the next launch and then came back as 20. On the Mac and on Windows.
- A Google Cast speaker group that shows up on the network without an address keeps being tried instead of ending the session, and a group whose leader moved to another speaker counts as back right away. On the Mac and on Windows.
- A Google Cast speaker whose status leaves out its volume or what it's running no longer reads as idle or at full volume; AudioSync keeps what it knew. On the Mac and on Windows.
- When your computer's network address changes and a Google Cast speaker reconnects, it gets the sound from the new address. Before, it was still told to fetch it from the old one. On the Mac and on Windows.
- On Windows, a Google Cast speaker's volume set before it connects, by a preset for example, is kept and set once it connects, and a change made on the speaker itself still shows.
- On the Mac, a Google Cast speaker's volume set while it's still connecting, by a preset for example, is kept and set once it connects.
- On Windows, a Google Cast speaker added by a host name that belongs to a speaker AudioSync already found on the network plays as that speaker.
- On Windows, an AirPlay speaker muted for calibration stays muted when its own remote sets a volume while calibration runs.
- The web remote reports its port as in use when another app holds it on IPv4 or IPv6 alone. Before, it started anyway. On the Mac and on Windows.
- On Windows, when network discovery stops, a Google Cast speaker that was on but no longer listed goes off, so another speaker can play. Before, it stayed on with nothing playing.
- On the Mac, a Google Cast speaker that left the list just before discovery stops now gets the search-stopped notice too.
- On the Mac, a saved equalizer preamp or band gain beyond 12 dB either way loads at the nearest limit.
- A Google Cast speaker that reconnects keeps the volume it had, and a volume change made just as it reconnects still reaches it. On the Mac and on Windows.
- On Windows, when another program holds your settings file while AudioSync starts, AudioSync reads it once it's free and uses it, starting the speakers you set to connect automatically. Before, it kept the defaults and could later save them over your settings.
- A Google Cast speaker that rounds its volume to its own steps gets a volume you set only once, and the next volume step goes on from the level the speaker shows. On the Mac, its slider no longer jumps when you move it, for example from 53 to 50 while the master volume is below 100. On Windows, the speaker's rounded answer no longer reads as a change made on the speaker itself. On the Mac and on Windows.
- On Windows, if a saved curve is deleted while its Rename dialog is open, the new name no longer goes to another curve. Opening Add by Address again while it's still checking an address drops that check.
- The web remote page notices when its connection has died, for example after the computer slept or the phone woke the page, and connects again. Before, it kept showing what it last had, with no warning. On the Mac and on Windows.
- On Windows, when you stream Several Apps and one of them runs as administrator, AudioSync now stops or switches to the whole system once they have all quit, as your setting says. Before, streaming went on in silence. A mix whose app plays on in a newer copy of itself no longer ends because Windows couldn't list the audio for a moment.
- In the Linux preview, an input with more than two channels offers every channel pair, as on Windows, a device with more than 64 channels plays or captures on its first 64 instead of stopping, and notice times show your local time instead of UTC.
- Switching a zone off also switches off its members that aren't found right now, so a speaker you unplugged stays off when it's back. On the Mac and on Windows.
- On the Mac, the menu bar panel no longer counts AirPlay speakers whose rows are hidden because AirPlay sending failed, and it keeps room for Open and Quit on a small screen while a notice or the permission card shows.
- On the Mac, a speaker you turn off finishes its fade-out even when its format changes during the fade.
- Calibrate All's Apply sets the right AirPlay delay when the AirPlay latency moved or was at its limit, and writes nothing for results measured against a reference speaker that changed or is gone. On the Mac, the run stops if the reference speaker changes. On Windows, Calibrate Zone's Apply no longer goes wrong when an AirPlay speaker in the zone is off. On the Mac and on Windows.
- On Windows, removing the address of a Google Cast speaker that AudioSync found and then lost on the network turns it off. Before, it stayed on with no row, and every other Cast speaker was refused as busy.
- Stopping an AirPlay 2 speaker and starting it again right away no longer makes it read Busy. On the Mac and on Windows.
- AudioSync no longer keeps a processor core busy while an AirPlay 2 speaker is slow to answer. On the Mac and on Windows.
- When you change an AirPlay speaker's delay while it's still taking something else, such as new cover art, the new delay starts only once the speaker has been told to drop what it buffered. Before, sound at the new delay could reach it first. On the Mac and on Windows.
- A muted AirPlay 1 speaker that AudioSync mutes by sending it silence no longer plays a moment of sound when it joins a stream that's already playing. On the Mac and on Windows.
- When an AirPlay 2 code pairing fails at its last check, AudioSync keeps what the speaker already stored and tries it at the next connect, instead of starting a new code pairing. On the Mac and on Windows.
- A Google Cast volume step made before the speaker has reported its volume no longer takes it to near full volume. The step waits until the speaker reports one. On the Mac and on Windows.
- Dragging a Google Cast speaker's volume quickly no longer makes the slider jump back as the speaker's answers come in. On the Mac and on Windows.
- On Windows, a zone speaker moved to another USB port while AudioSync was closed rejoins its zone.
- On Windows, a zone shows as on exactly when a click on it would switch it off, so a Google Cast member that the click leaves off, because another Cast speaker plays or another app took it over, no longer keeps the zone from showing as on.
- On Windows, Ctrl+N while the Save Curve dialog is open no longer turns it into the New Zone dialog.
- On Windows, while a local speaker restarts after it stopped taking sound or changed format, the other speakers keep their timing instead of shifting until it plays again.
- On Windows, a speaker lost as the PC goes to sleep is tried again at the wake, not while the PC sleeps.
- On Windows, when the device you capture from disappears just as capture starts, the notice says the device isn't connected or Windows audio isn't running, as it does when it drops out while playing, instead of showing a system error.
- On Windows, when Windows audio stops answering while AudioSync reads a speaker's format, the window no longer freezes. AudioSync gives up on that read after 5 seconds.
- On Windows, Narrator announces a new notice even while one of the window's own notices is showing, and reads a notice again when it goes away and comes back. The tray icon's tooltip names the newest notice.
- Reloading the web remote page on a phone no longer disconnects that phone's other open remote page. On the Mac and on Windows.
- On Windows, turning the web remote off, changing its port or quitting no longer freezes the window for up to half a second while a phone's page has stopped reading.
- On Windows, Launch at Sign-In shows off when the startup entry points to an AudioSync that was moved or deleted, since that entry starts nothing. Turning the option on points it at this copy.
- On Windows, a stretch of captured audio that Windows marks with a timing error no longer adds a gap of silence.
- In the Linux preview, the tray icon appears when the desktop's tray starts after AudioSync.
- The notice from recalling a preset names a speaker that's gone by the name it last had. On the Mac and on Windows.
- Recalling a preset leaves on the stereo pair or home theater that plays one of the preset's speakers. On the Mac and on Windows.
- On Windows, when the only Google Cast speaker that's on ends its session on its own without a problem, streaming stops. Before, AudioSync went on capturing with nothing to play to.
- On the web remote, the error under a speaker, zone or preset goes away once it changes from the computer or another phone. Before, it stayed until you changed something from that phone. On the Mac and on Windows.
- On Windows, a source of several apps is named "Chrome and Spotify" in its notices, as in the source list. Before, the notices read "Chrome, Spotify".
- On Windows, an offset you set on an output that you unplug before AudioSync saves its settings is kept at the next launch. Before, it was lost.
- On Windows, after you forget an AirPlay speaker's pairing, turning it on from the web remote no longer starts a code pairing.
- A Google Cast speaker that's listed as online but doesn't answer when you turn it on, for example a TV that was just switched off, turns off after a few tries and tells you it isn't responding. Before, its row said Connecting forever. On the Mac and on Windows.
- On Windows, picking other input channels while the input device is unplugged no longer turns streaming off; the new channels play once the device is back.
- An AirPlay speaker that briefly drops off the network while it plays keeps the latency it reported, so its timing against the other speakers stays as it was. Before, AudioSync forgot that latency until the speaker started again. On the Mac and on Windows.
- A Google Cast speaker's Mute button changes to Unmute, and back, as soon as you click it. Before, it waited for the speaker to answer. On the Mac and on Windows.
- On the Mac, VoiceOver says whether streaming is on or off when it reaches the menu bar icon, before the number of notices waiting.
- On the Mac, an AirPlay 2 speaker that has left the network still shows "AirPlay 2" as its kind, and VoiceOver reads that it isn't on the network after its on or off state.
- On the Mac, a calibration whose microphone drops audio while it records now stops and changes nothing, as on Windows. Before, it could set a delay that was off by the audio it lost, without saying so. A microphone that's unplugged during a calibration now stops it at once instead of after a wait.
- On the Mac, Measure Again no longer starts on a speaker whose delay changed after Calibrate All measured it, or after the reference speaker changed, and says why, as on Windows. A calibration whose microphone changed while it ran now says so, instead of saying the speakers changed.
- On Windows, recalling a preset also switches off a speaker that's on but unplugged or gone from the network, so it stays off when it's back and the preset still shows as current, as on the Mac. Before, it came back playing.
- On Windows, a zone speaker that plays as part of its stereo pair or home theater now reads "Plays as part of" with the pair's name, and its zone's menu offers to use the pair instead, as on the Mac. Before, it read Not found.
- On Windows, using a stereo pair or home theater instead of its speaker in a zone moves the pair into that zone, out of any other zone it was in, and takes its other speakers out of the zone, as on the Mac. Before, a pair already in another zone stayed there and the speaker just left.
- Forget Pairing on an AirPlay speaker now also removes its AirPlay 2 pairing while AirPlay 2 is turned off. Before, turning AirPlay 2 back on let the speaker play again without asking for its code. On the Mac and on Windows.
- On Windows, a calibration of one speaker changes nothing when that speaker is turned off or the reference changes while it works out the delay, as on the Mac. Before, it could still set the delay. A microphone that changes during a calibration is now reported as such, instead of as a change between two measurements.
- On Windows, the main window keeps its size and place within half a second of a move or resize, so it opens where it was even after AudioSync crashes or is ended from Task Manager. Before, they were saved only when the window closed, the app quit or a View setting changed.
- On Windows, an AirPlay speaker set to connect automatically that turns AudioSync down because it wants a pairing stays off until you turn it on, as on the Mac. Before, it was turned on again, turned down again and showed the same notice each time it dropped off the network and came back.
- On Windows, an AirPlay speaker that turned AudioSync down because it wants a pairing stays off when the web remote switches it on, by its own switch, its zone or a preset, and the notice says why, as on the Mac. Before, the phone turned it on and AudioSync tried to connect to it again.
- On Windows, AudioSync now keeps handling speaker and network changes while the error box for a window that failed to open is up. Before, they waited until the box closed.
- On Windows, a Google Cast speaker that refuses a Mute no longer shows as muted, as on the Mac.
- The web remote shows an unplugged input you stream from greyed, under its plain name. On the Mac and on Windows.
- On the Mac, the web remote shows only the reason under a calibrate button that can't be pressed.
- On Windows, a Google Cast speakers file that couldn't be read at launch but reads by the first save is merged in instead of saved over, so its delays and formats stay. A change you made since launch wins.
- On Windows, an AirPlay speaker that was waiting clears its waiting label and notice once AudioSync starts it again, and stops waiting on any error that isn't a wait, as on the Mac.
- The web remote's sign-in cookie is named for its port, so remotes on two ports no longer overwrite each other's pairing on a phone. A phone paired before keeps working. On the Mac and on Windows.
- On Windows, the notice that Windows has no sound output also shows while a Google Cast speaker is on, as it does for AirPlay.
- A stereo pair you switched off stays whole when a late note about a missing member arrives. On Windows, a speaker forgotten while the pairings file couldn't be read also stays out of that file's kept-aside copies. On the Mac and on Windows.
- On Windows, the notice that the PTP ports are taken goes away once a speaker plays and no row is off for PTP timing, as on the Mac.
- A Google Cast speaker's mute state is no longer lost when a newer volume report replaces one still waiting, and AudioSync remembers at most 256 Google Cast devices. On the Mac and on Windows. On the Mac, a Cast memory file written by a newer AudioSync is kept aside before it's saved over.
- On the Mac, a speaker's own cancelled calibration no longer reads as another calibration on its row while its test sound plays out. The button stays off with no hint until the outputs come back.
- On Windows, an off virtual output set to connect automatically or in a zone keeps its row after a restart with Show Virtual Devices off, as on the Mac.
- On Windows, Calibrate All results not yet applied close when the AirPlay delay changes while AirPlay isn't running, as on the Mac.
- On Windows, a Bluetooth speaker that came back mid-session restarts once more, quietly, about 5 minutes later, as on the Mac. That restart is cancelled when you turn the speaker off or its stream is lost.
- On the Mac, an input that drops out again while AudioSync waits for its next try no longer uses up one of the tries.
- On the Mac, when a Google Cast speaker added by address is found on the network, the offset of another speaker at that address is no longer cleared.
- On the Mac, the web remote shows a speaker that will play once streaming starts as off, as on Windows, and switching it on from the phone starts streaming like the button in the window.
- On Windows, a saved Google Cast speaker's offset no longer moves to another device that answers at its address.
- On Windows, the web remote keeps your app pick when that app starts again, and two copies of one app show as one entry.
- A stereo pair or home theater group turned off and on again no longer names a member as missing because the earlier run did. On the Mac and on Windows.
- On the Mac, Forget Pairing and Forget Password clear that AirPlay speaker's notices, as on Windows.
- On the Mac, a Google Cast speaker added by address stays on and listed when the network search loses the device it found there, and turns off as not responding when its address can't be reached again.
- On Windows, the input level meter reads the input only while the main window shows, and starts empty when the window shows again instead of holding an old peak.
- On the Mac, choosing Web Remote again while its window shows keeps the code a phone is typing, and a lockout. A new code is made only when the window opens from hidden, as on Windows.
- On the Mac, the screen recording notice waits while the app you capture sends nothing, so a paused app, or one playing on another device, is no longer blamed on the permission.
- On Windows, a Bluetooth speaker opened again after a stall, a runaway or a lost stream gets the restart about 2 seconds in that a newly connected one gets, as on the Mac.
- On Windows, an input device you stream from that stops delivering for 2 seconds is opened again, as on the Mac, and capturing the whole system or an app never stops because it's silent.
- On Windows, calibration records from the microphone of its first recording, keeps its results after you change a delay by hand, and says another calibration is running only when one is, as on the Mac.
- On Windows, quitting or signing out turns the web remote off before the settings are saved.
- On Windows, a speaker in a stereo pair or home theater isn't shown or switched on alone before the pair shows up, and a pair plays while any of its speakers can, one whose speaker asks for a code included, as on the Mac.
- On Windows, the notice that AirPlay plays ahead of Google Cast no longer replaces other notices, an AirPlay speaker that plays clears all its notices, and pairing failures read as on the Mac.
- On the Mac, AudioSync keeps trying to capture for up to a minute after a wake, as on Windows, also when the session is rebuilt.
- On Windows, no AirPlay speaker starts while the PC sleeps, and failures then don't count toward the Reconnecting… notice.
- On the Mac, an AirPlay error AudioSync retries while the Mac sleeps no longer counts toward the Reconnecting… notice, as on Windows.
- On the Mac, an AirPlay speaker turned on or found while the Mac sleeps now starts playing at the wake, as on Windows. Before, it could start while the Mac slept.
- On the Mac, the notice that AirPlay plays ahead of a Google Cast speaker counts each AirPlay speaker's own receiver delay, as on Windows.
- On Windows, a web remote command with one bad part still applies the rest, and its volumes and delays are clamped to their range, as on the Mac.
- On the Mac, opening AudioSync a second time shows the running copy's window only once that launch has finished, and a launch at login leaves the window as it is.
- Dragging an AirPlay speaker's volume on the web remote no longer makes its row jump back: readings from the speaker wait until 1 second after your last step. On the Mac and on Windows.
- On Windows, any line break in a speaker or zone name you type now becomes a space, the Unicode line and paragraph separators included, as on the Mac. Before, only a Return did.
- On the Mac, a USB output that macOS lists under a new ID after you plug it into another port keeps its settings while AudioSync runs, as on Windows: its switch, volume, delay, name, zones, presets and hidden mark follow it.
- A PTP time that isn't a number no longer stops AudioSync's AirPlay 2 sending. Before, the AirPlay 2 speakers could go silent. On the Mac and on Windows.
- A Google Cast TV that closes AudioSync's stream as it powers down and then stops answering now reconnects like any speaker that drops its connection. Before, it turned off as if it had declined the stream. On the Mac and on Windows.
- A Google Cast speaker that closes the stream or reports a playback error a second time now recovers again when it has played for a minute since the first. Before, a second one hours later turned it off. On the Mac and on Windows.
- On Windows, Refresh Devices (F5) starts AirPlay again after it stopped because of an error, as the notice's Retry does. Before, once that notice was dismissed, AirPlay stayed off until you quit AudioSync.
- On Windows, a USB speaker you only renamed, or only saved in a preset, keeps its name and its place in the preset when you plug it into another USB port. Before, it came back under its system name and the preset still pointed at the old port.
- On the Mac, a zone whose speakers all play as part of a stereo pair now says "2 playing in a pair" instead of "None of 2 found".
- On Windows and in the Linux preview, a Bluetooth headset's hands-free input saved as your source counts as not connected at start, as on the Mac, instead of being opened and dropping the headset to call quality.
- On Windows, an older Apple TV that turns its stored pairing down when you turn it on asks for a new code right away, as an AirPlay 2 speaker does. If no pairing can start, it goes off with the notice that it needs a code.
- In the Linux preview, Calibrate All leaves out headphones, headsets and virtual or network outputs, as its Guide says, and Include Anyway puts one in. A Bluetooth or USB speaker takes part.
- In the Linux preview, a saved input that isn't plugged in at start counts as not connected, and AudioSync waits for it, as on Windows.
- On Windows, the web remote no longer drops a phone's live updates when the PC is busy.
- On the Mac, on Windows and in the Linux preview, a Google Cast speaker's volume slider no longer jumps back during a quick drag while the TV is still catching up with your earlier steps, and it follows the TV again after the TV refuses a level you set.
- On the Mac, an AirPlay speaker muted for a calibration stays muted when AudioSync connects it again while the calibration runs.
- On Windows, a zone name, zone count, zone member name or stereo pair member line that ends in an ellipsis in the half-width speaker list shows its full text in a tooltip, and one that fits shows none. A name in the In zones list keeps its tooltip, which holds the device name and the rename hint.

## [0.7.1] - 2026-10-27

### Changed

- In the Mac's menu bar panel and the Windows tray flyout, a zone works like its header in the main window: the round icon switches the zone on or off, and the arrow, the name or the space around them shows or hides the zone's speakers. Before, a click on the name switched the whole zone in the panel and anywhere on the row did in the flyout, and the speakers were always listed. On Windows, showing or hiding a zone's speakers in the main window does the same in the flyout, and the other way round; on the Mac, the main window and the menu bar panel each show or hide them on their own.
- On the Mac, while none of a zone's speakers is found, its greyed round icon shows or hides the zone's speakers, in the main window and the menu bar panel, as on Windows. Before, it did nothing.
- A speaker in a zone keeps a short row in its own section, This Mac (This PC on Windows) or Connected Speakers, under "In zones": its switch, its name and a link to its zone. Its switch there turns only that speaker on or off, and the zone's other speakers stay as they are; Go to Zone and Remove from Zone are in its menu. On the Mac and on Windows.
- Go to Zone puts the keyboard focus on the zone's round icon, or on its arrow while none of the zone's speakers is found, so VoiceOver always reads where the focus lands. On the Mac.
- Only This Speaker, in a speaker's menu under its zone, plays this speaker and turns off the zone's other speakers that are on; speakers you hid stay as they are. When this one is a Google Cast speaker that's offline or that another app took over, nothing switches. Nobody leaves the zone. On the Mac and on Windows.
- On the Mac, double-click a zone's name in the main window to rename it, as you already could with a speaker's name. A single click on the name still shows or hides the zone's speakers.
- On the Mac, double-click the name of a speaker in a zone to rename it in its short row under "In zones", as you already could in its row under the zone.
- On the Mac, a zone's speakers sit in one tinted box in the main window, under the zone and under "IN ZONES", with thin lines between them instead of a box around each speaker that plays. The short rows are a little taller, and the link to the zone after a speaker's name is now a small button with the zone's icon and name. The "IN ZONES" label and the lines between rows start where the speaker names do.
- On the Mac, Switch to All System Audio When the Source App Quits is now on unless you turned it off. When the app you capture quits, AudioSync keeps playing all system audio instead of stopping.
- About AudioSync shows just the version number, on the Mac and on Windows. The Mac no longer adds the build number in parentheses, and Windows no longer lists the audio core's version under it.

### Fixed

- On Windows, while none of a zone's speakers is found, Tab reaches the zone's arrow, in the main window and the tray flyout, and Space or Enter shows or hides its speakers; Go to Zone puts the focus there, and Narrator reads on it that none of them was found, as on the Mac. Before, the keyboard couldn't fold that zone and Go to Zone landed on its … button. A one-speaker zone now reads "1 of 1 speaker on".
- On Windows, a stereo pair or home theater in a zone that can't play while AirPlay 2 is off says under the zone that it needs AirPlay 2, as on the Mac, instead of saying it wasn't found. Every zone row that needs AirPlay 2 is dimmed, as on the Mac.
- On Windows, a Google Cast speaker that is off in a zone says "Stayed off, since one Cast speaker plays at a time" only while another Cast speaker is on, as on the Mac. Before, it said so whenever any other speaker in the zone was on, such as the PC's own speakers.
- On the Mac, a zone click or a preset leaves a Google Cast speaker that another app took over off, as on Windows. Before, AudioSync took it back from that app.
- Opening the Mac's menu bar panel again while it's still fading out no longer leaves it stuck at its old size: it grows and shrinks with its content again.
- The Mac's menu bar panel no longer shows a second, full-size box behind it while it opens or closes; its background and shadow grow with it. Showing or hiding a zone's speakers in the panel resizes it in one motion, and the rows below no longer slide over the ones fading out.

## [0.7.0] - 2026-10-27

### Added

- A Terminal install for the Mac: `curl -fsSL https://raw.githubusercontent.com/yassersutojoyo/audiosync/main/scripts/install.sh | bash` downloads the latest release, checks its SHA-256 checksum and installs or updates AudioSync in Applications, with no Open Anyway step. The DMG stays the main download.
- The Mac disk image opens on a window with an arrow to drag AudioSync to Applications and the Open Anyway steps for the first launch.
- The Mac app updates itself. Check for Updates… in the AudioSync menu looks for a newer release on GitHub, checks the download's signature, installs it and opens AudioSync again; it also checks now and then on its own once you allow it. Builds you make yourself never check.
- Zones, on the Mac and on Windows. They replace speaker groups. A zone is a set of speakers with its own volume, and a speaker is in one zone at a time. Click a zone's round icon to switch its speakers on or off together. A zone turns on at most one Google Cast speaker and never switches off a Cast speaker outside it. Move a speaker with Move to Zone in its menu; a zone you empty stays until you delete it.
- A speaker in a zone plays at its own volume times the zone's volume times the master, on local speakers, AirPlay and Google Cast. A zone volume change reaches its playing speakers right away. When a speaker changes its own volume, say from its buttons, AudioSync moves that speaker's slider and leaves the zone and the master alone. A speaker in no zone plays exactly as before.
- Calibrate Zone… in a zone's menu (the ⋯ button or a right-click on the Mac) runs Calibrate All Speakers over that zone's speakers only, on the Mac and on Windows. A speaker in the zone that's off is listed as Off, isn't measured and is never turned on for it, and speakers outside the zone are muted in what AudioSync sends them for the run, without touching their volume, and keep their delays. A zone with nothing to measure says so instead of starting. When the run is done, the Calibrate Zone button measures the same zone again, and clicking any zone while a calibration runs ends it.
- Speaker presets, on the Mac and on Windows. A preset saves which speakers are on, each one's volume, the zone volumes, the master and the equalizer curve. Recalling it is a full scene: the saved speakers go on, every other speaker except the reference goes off, and the volumes and curve are set. Delays, zones, the preamp and the equalizer switch stay as they are. A saved speaker that can't play, because it isn't found, is hidden, is busy or can't play on its own, is named in one notice. A preset counts as current only while everything still matches it exactly.
- Presets live in a Presets card in the main window, in a row under the source in the menu bar panel or the notification area flyout, and under Window > Presets on the Mac or View > Presets on Windows, where the first nine have Control-Command-1 to 9 (Ctrl+1 to Ctrl+9 on Windows).
- A source can now be several apps at once, on the Mac and on Windows. On the Mac, Several Apps in the source menu plays Only the Checked Apps or All Apps Except the Checked Ones, and it shows a checkmark while such a mix plays. On Windows, Several Apps under the source menu has the same two choices. An app that isn't running is skipped, and AudioSync itself is never part of the mix. On Windows, All Apps Except the Checked Ones leaves out Windows system sounds, such as notification chimes; the Mac takes them in.
- An input device with more than two channels, such as an audio interface, gets an Input Channels menu under the source, on the Mac and on Windows. Pick Channels 1-2, Channels 3-4 and so on, or the last channel alone when the count is odd, which plays on both sides. The choice is kept per device, and a pair the device no longer has plays 1-2. On Windows, Channels 1-2 keeps Windows' own stereo mix of the device, as before.
- An input level meter under the source while a microphone or line in is captured, on the Mac and on Windows. VoiceOver and Narrator read it as Input level, in steps of 10%.
- Web Remote: control your speakers from a phone on the same network. It's off until you turn it on under Web Remote… in the gear menu or the Window menu on the Mac, or in the File menu on Windows. Open the address it shows or scan its QR code, add the page to the Home Screen, open it from there and enter the pairing code, and the phone can switch each speaker on and off, set its volume and delay and Master Volume, and show what's playing. It uses plain HTTP, so keep it to your home network. Forget All Remote Devices unpairs every phone, also while the remote is off.
- Web Remote: the page has an Audio source menu with the app's sources, grouped under Apps and Input devices, several apps included, so the phone can switch the source too, on the Mac and on Windows.
- Web Remote: the page shows your zones and presets. The phone can switch a zone on or off, set its volume and recall a preset. A speaker that asks for a PIN or password stays off with a notice to pair it on the computer first, and the rest plays. While AudioSync calibrates, the page says so and only Unpair works.
- Saved equalizer curves, on the Mac and on Windows. Save the ten bands under a name and the curve shows up in the picker after the presets, up to 50 of them. Rename and Delete act on the saved curve the picker shows, and saving under a name you already used replaces that curve. The preamp is yours: picking a preset or a saved curve leaves it alone.
- Calibrate All Speakers, on the Mac and on Windows. It plays the test sweep on each speaker that's on, one at a time, and lists each speaker's new delay, or why it couldn't be measured. It leaves out headphones and virtual outputs, which the microphone can't hear, and so does Calibrate with Microphone under one speaker; the row says why. Include Anyway on such a row measures it with the others until the results close, for an output that reports the wrong kind. Apply sets them all as one change, Undo puts them all back, and Measure Again repeats one speaker. A Cast speaker that had no offset goes back to none on Undo, so the next run searches for it again, also after a restart.
- The Mac Guide has a Calibration topic: measuring one speaker, Calibrate All Speakers, which outputs are left out and Include Anyway, and what to try when a speaker isn't measured clearly.
- On Windows, Calibrate with Microphone under a local speaker sets its delay for you, as on the Mac. If the microphone is blocked, AudioSync says so and offers to open the privacy settings.
- A speaker group made in the Google Home app now plays as one Cast speaker, with one volume and one offset. Its row names the speakers in the group once the group reports them. Those speakers keep their own rows, but they're busy while the group plays.
- AirPlay 2 has a switch now: turn on "AirPlay 2 (Experimental)" in the app menu or the gear menu on the Mac, or in the File menu on Windows. It's off by default, it's saved, and it takes effect the next time AudioSync starts.
- With AirPlay 2 on, a stereo pair, or an Apple TV with HomePods as its home theater speakers, shows as one row with one switch and one volume. The row says "Stereo pair" or "Home theater group" with the speakers in it, or which one is missing. No real stereo pair or home theater group has been tried yet.
- If a Google Cast speaker doesn't show up, you can add it by its IP address or host name: Add by Address… under Connected Speakers on the Mac, or Speakers > Add by Address… on Windows. AudioSync checks that a speaker answers there and keeps the address for the next launch. The row says "Added by address" until a search finds the speaker, and Remove in its menu forgets it.
- A Google Cast speaker now shows what's playing, with the title, artist, album and cover. When AudioSync doesn't know the track, the speaker gets none.
- Master Volume now scales Google Cast speakers and groups too, on the device's own volume, on the Mac and on Windows.
- AirPlay speakers that show a track's progress now get how far into the track you are and how long it is. On the Mac that comes from Spotify and Music, on Windows from any app that reports its track's length. A track without a known length sends none.
- When you change an AirPlay speaker's volume on the speaker itself, its slider in AudioSync follows, on speakers that report it. With AirPlay 2 on, that includes AirPlay 2 speakers.
- With AirPlay 2 on, a notice tells you when another app holds port 319 or 320, so AirPlay 2 speakers that need PTP timing can't play. It comes back for each speaker that can't play because of it, until the ports are free again. It hasn't been tried yet on a receiver that needs PTP timing.
- Web Remote: too many wrong pairing codes from one device block pairing for that device until the code is renewed, not for every phone, and a paired phone still gets in while other devices hold connections open, also when one device holds them from many addresses.
- The Web Remote window shows the setup as three numbered steps under the QR code, worded for iPhone or Android, and the page shows the same steps until you open it from the Home Screen. On iPhone a pairing made in Safari doesn't carry over to the Home Screen, so the Home Screen comes before the code.
- On the Mac, the AirPlay 2 (Experimental) switch has a note under it in the app menu and the gear menu that says what it does and that it takes effect once you quit and reopen AudioSync.
- Hide Speaker in a speaker's menu takes a speaker you never use out of the main window, the menu bar panel or notification area flyout, Calibrate All and the Web Remote, on the Mac and on Windows. It's turned off first and keeps its volume, delay and name. Hidden Speakers in the gear menu and the Speakers menu on the Mac, or the Speakers menu on Windows, brings it back. The reference output can't be hidden. On Windows, when every connected speaker is hidden, the notification area flyout says so under the PC's own speakers.
- With AirPlay 2 on, AirPlay 2 speakers get the track's title, artist, cover and progress too, on speakers that take them. The cover goes out larger to AirPlay 2 speakers and smaller to AirPlay 1 speakers, and a speaker that turns the large one down gets the small one.
- The buttons on an AirPlay speaker's remote work with AudioSync, on the Mac and on Windows. Play/pause, next and previous go to the app AudioSync shows as playing, and the volume buttons move that speaker's volume in AudioSync.
- AirPlay speakers stop when you pause, on the Mac and on Windows, instead of playing on through the audio they still hold. That goes for a pause from the speaker's remote, from AudioSync's play/pause button or in the player itself, such as Spotify, also under All System Audio. Playing again resumes them, and so does sound from another app a few seconds after the pause. Stopping the player, skipping a track or seeking doesn't count as a pause. It hasn't been tried on a real receiver yet.
- AirPlay speakers start from the latency they report, on the Mac and on Windows, so they line up with each other before you calibrate, and Calibrate All counts it when it listens for an AirPlay speaker. While a speaker is playing, AudioSync doesn't move the shared AirPlay delay under it.
- A zone remembers the name of each of its speakers, so one that isn't around shows under its last name, also after a restart, on the Mac and on Windows.
- Forget Password in a speaker's menu, when AudioSync holds a password for it, on the Mac and on Windows. The speaker asks for the password the next time you turn it on.
- On the Mac, the first time a feature needs a macOS permission (Local Network, audio capture, the microphone or Automation), AudioSync says why before macOS asks, and you can choose Not Now. If you said no, the notice has a button that opens the right pane in System Settings, and the rest of the app keeps working. If you update from an earlier version, Now Playing reads Spotify and Music right away, as before, and macOS asks for Automation itself if it still needs to.
- On the Mac, a Permissions window opens once on a first install and asks for Local Network and audio capture together, so streaming doesn't stop later to ask. Each row shows where that permission stands and links to System Settings if it's refused. The microphone and Automation wait until you use them. Skip for Now closes it, and AudioSync > Set Up Permissions… opens it again.

### Changed

- On the Mac, turning streaming on with every speaker off starts it anyway: the speaker list says no speaker is on, and the first one you turn on starts playing. Before, an alert stopped you. On a first install, This Mac starts on, once. A start AudioSync makes on its own still waits for a speaker.
- Plainer wording across the Mac app, the Windows and Linux app and the web remote: menu items, buttons and labels in Title Case on the desktop apps, notices that say what failed and what to do in fewer sentences, and on the desktop apps a zone with none of its speakers around reads "None of 3 found". On the Mac, Connected Speakers says "Looking for speakers…" while AirPlay takes its first look, as Windows does, and the Guide's headings stand out. A notice that only reports a change shows an info icon instead of a warning.
- Your groups become zones once, at the first launch, with their names and speakers, at full volume. A speaker that was in more than one group stays in the first zone only, and a later group that lost a speaker this way also becomes a preset with all its speakers, their volumes, the master and the curve. On the Mac the old groups are kept, so an older build still has them; an older Windows build can't read the new settings file and starts from defaults.
- A microphone or line in as the source keeps every speaker in step, as any other source does, on the Mac and on Windows. With only local speakers on, they play with little delay. With an AirPlay or Google Cast speaker on too, the local speakers wait for it, so everything plays about 2 seconds after the input. The delays you calibrated with music apply unchanged.
- On the Mac, changing the source or the input channels while streaming keeps the AirPlay and Google Cast speakers connected. Only the local speakers fade out and back in on the new source, so a speaker that asks for a code doesn't ask again. If the new source can't start, the old one plays on under the same speakers and a notice says "Couldn't start" with the new source's name, "still on" with the old one's. While macOS still asks for microphone access to a new input, the old source keeps playing.
- Switching the source or the input channels leaves a much shorter gap on AirPlay speakers, on the Mac and on Windows. AudioSync no longer restarts their stream for it, so on a test receiver the silence went from about 1.7 s to about 0.3 s.
- On the Mac, when the source app quits and Switch to All System Audio When the Source App Quits is on, the AirPlay and Google Cast speakers stay connected while AudioSync moves to all system audio.
- On Windows, a source or input channel change that can't start no longer stops every speaker. The old source plays on under the same speakers, with the same "Couldn't start" notice as on the Mac.
- On Windows, turning streaming on with every speaker off starts it instead of asking for a speaker first. The main window and the notification area flyout say "No speaker is on. The first one you turn on starts playing.", and the first speaker you turn on plays. Once the last speaker goes off again, streaming stops. A start AudioSync makes on its own, such as auto-connect, still waits for a speaker. On a first install the PC's built-in speakers are on from the start; an update keeps your speakers as they were.
- On the Mac, an input device that sends 16-, 24- or 32-bit integer samples can be a source now. Before, only float input was read. AudioSync reads the device as it is and never changes its format.
- On the Mac, a Bluetooth headset's hands-free microphone is no longer offered as a source, as on Windows: recording from it switches the headset to call mode and interrupts its stereo sound. A source saved before says the selected input is a hands-free microphone and asks you to pick another one.
- On the Mac, Calibrate with Microphone and Calibrate All Speakers won't record from a Bluetooth headset's hands-free microphone. If that's the default input, they say so and point to System Settings > Sound.
- The equalizer's preset menu is now a Curve picker, presets first and your saved curves after them, on the Mac and on Windows. When the bands match no curve it reads Custom. On Windows, Custom is no longer an entry in the list, just what the picker shows.
- Equalizer Reset sets the preamp back to 0 dB too, so the picker reads Flat afterwards. The equalizer stays on or off as it was.
- The Equalizer card shows the curve's name while the equalizer is on, instead of just On.
- Undo after Calibrate All Speakers goes away once you change a delay it set, now on the Mac too, so it never overwrites your own change. A new AirPlay latency on its own keeps Undo, on both apps.
- Web Remote: wrong pairing codes sent while no code is valid no longer lock pairing, and a paired phone that hasn't been used for 90 days is forgotten and has to pair again.
- An AirPlay 2 speaker set to ask for a code every time no longer connects by itself, on the Mac and on Windows. Auto-connect leaves it off, and so does the next launch when it was on before; its row says Asks for a code every time. Turning it on yourself still asks for the code. Speakers that ask for a code only once, or for a password, auto-connect as before.
- AirPlay speakers can now wait up to 20 seconds instead of 3, so a long Cast offset or a large Calibrate All result plays in full instead of being cut short.
- An AirPlay speaker's row shows the volume the speaker itself is at, on the Mac and on Windows, so a speaker whose display follows AirPlay's usual volume scale, such as a Samsung TV, shows the same number as AudioSync, whichever side you change it on. While the speaker plays, a change on it shows in its row within about a second. AudioSync still keeps each speaker's own volume under its zone and the master, and a preset saves that own volume as before. The zone and the master scale it but never cap it: a row goes where you move it, even when that takes the own volume past 100, and that volume stays after a restart. Turning the master down and back up brings each speaker back to where it was.
- The arrow keys on a Google Cast speaker's volume slider now move by the step the speaker reports, if it reports one.
- On the Mac, a Bluetooth speaker gets the speaker icon instead of headphones, unless its name says it's headphones, such as AirPods or a name with "headphones", "headset", "earbuds", "earphones" or "buds" in it. Calibration goes by the same names, so a Bluetooth speaker that macOS reports as headphones, such as a soundcore Select 4 Go, is still measured.
- A speaker's name tooltip in the main window starts with its full name, on the Mac and on Windows, so a long name cut short in the row can still be read. On Windows the tooltip wraps instead of cutting the name off, and on the Mac the menu bar panel row has the full name as its tooltip.
- On Windows, the notification area flyout says "Looking for speakers…" while it searches, and "No speakers found" only after 20 seconds without one. The main window's Connected Speakers says "Looking for speakers…" during that search too, with no Google Cast note under it.
- On the Mac, the Add by Address button reads "Checking…" while AudioSync tries the address, and the Web Remote window now says "Control your speakers from a phone on the same network as this Mac."
- On the Mac, the Guide uses the system font and wraps its text to the width of the window.
- On the Mac, a column in the main window fades at its top or bottom only while there's more to scroll that way, and a column that fits no longer bounces.
- On Windows, Use Port in the Web Remote window is only available for a valid port that differs from the current one, or for the same port again after it couldn't be used.
- With AirPlay 2 on, a speaker that asks for a PIN starts playing over the same connection once you enter it. A wrong PIN is asked for again, and after repeated wrong ones the next try waits a little. A speaker that turned its pairing down and is switched on again without a new PIN goes off with a notice.
- On the Mac, with `AUDIOSYNC_DEBUG=1`, the debug log notes each time a local output's audio arrives late, with the output's name.
- With `AUDIOSYNC_DEBUG=1`, the debug log says why a speaker asks for its PIN again, on the Mac and on Windows.
- On the Mac, VoiceOver reads the source menu as Audio Source and the equalizer's menu as Curve, each with what's chosen as its value.
- On the Mac, the notice for AirPlay stopping after an internal error now also says to restart AudioSync if it keeps happening, as on Windows.
- For testing, with `AUDIOSYNC_DEBUG=1`: `AUDIOSYNC_NO_AUTO_CONNECT=1` keeps every speaker off for that launch and saves nothing, `AUDIOSYNC_WEB_REMOTE=1` turns the Web Remote on for one run, the debug log shows each Web Remote pairing code, and on the Mac it says why each session stopped. On the Mac and on Windows.

### Fixed

- A volume step made with an AirPlay TV's own remote stays where the remote put it. Before, AudioSync sent the new level back to the TV, which could round it and undo the step. On the Mac and on Windows.
- On Windows, a phone turned away because the Web Remote is busy now gets the busy message instead of a dropped connection.
- On the Mac, streaming All System Audio while nothing plays no longer brings up the notice that capture permission is missing. The notice now waits for sound.
- On the Mac, calibration works while the source plays nothing. Before, the test sound never started and the run failed as if the source were silent.
- On the Mac, after you type in a delay field, a click on that panel's step button steps from the value you typed, and a click that closes the panel leaves the keyboard focus on the speaker's delay.
- On the Mac and on Windows, a + step on a delay that's already at the 20 s maximum no longer clears the speaker's last calibration result.
- Web Remote: quick taps on the page, such as on the delay - and + buttons, no longer zoom it in on iPhone, and tapping a text field doesn't zoom either. Pinch to zoom still works.
- If a Google Cast speaker's volume turns fixed while you drag its slider, the last drag value no longer gets sent to it.
- With AirPlay 2 on, AudioSync ignores timing packets from devices it isn't playing to, so a flood of them from another computer can't hold up the audio.
- If a Google Cast speaker's Resync fails, AudioSync reconnects and reloads once, and ends the session with the reason if that fails too. Before, the row could stay on Playing over silence.
- A delay set on a Google Cast speaker added by address stays once a search finds that speaker under its own name, on the Mac and on Windows.
- Quitting no longer waits on a Cast device that stopped reading.
- On the Mac, the menu bar panel keeps its text readable over any window behind it, light or dark.
- On the Mac, the menu bar panel now opens as a popover from the icon, with a little arrow pointing at it. It grows out of the icon and shrinks back into it, and a second click on the icon closes it again, like other menu bar items. On recent macOS that second click opened the panel right back up.
- On the Mac, a Bluetooth speaker turned on within 3 seconds of connecting no longer plays late for the whole stream. AudioSync restarts it once, quietly, 2 seconds after it starts.
- On the Mac, the menu bar panel no longer stutters when it opens or closes, also on a quick second open or when you close it while it's still opening. A notice that comes or goes while the panel is open resizes it smoothly, and with Reduce Motion on the panel only fades.
- On the Mac, the Calibrate All list scrolls when you have many speakers, so Apply and Close stay on screen.
- On the Mac, a local speaker that can't start because the source's sample rate is higher than AudioSync can hold now says so, instead of blaming another app or the format.
- On the Mac, a Google Cast offset you set by hand, or with Apply or Undo in Calibrate All, stays put. Before, a late update from the speaker could put the old offset back.
- With AirPlay 2 on, a speaker that answers with an error about its own state, or a server error, keeps its HomeKit pairing and AudioSync tries again later. Only a rejected pairing asks you to pair again.
- On the Mac, Forget All Remote Devices stays available after a save fails, so you can try again.
- On Windows, an auto-connect speaker that can't start no longer brings up a Start notice when no speaker is left on.
- On Windows, Apply and Undo in Calibrate All set the AirPlay delay even while no AirPlay speaker plays, as on the Mac, instead of waiting until one does. Undo puts the old AirPlay delay back even after AirPlay started again with a different latency.
- On the Mac, a paused player keeps its track and cover on AirPlay speakers. Before, a player woken after a long pause could answer with nothing and the speakers flashed AudioSync's own title and icon.
- A source that starts after an AirPlay stream no longer loses its first moment of sound on the AirPlay speakers.
- On the Mac, a mix keeps playing when one of its apps quits while the others still run. Before, it could switch to All System Audio or stop. A source you pick or a stop you make right then is carried out too.
- On the Mac, AudioSync notices within about 6 seconds when a paused source app quits, also when macOS doesn't report the quit.
- On the Mac, with Switch to All System Audio When the Source App Quits on, streaming no longer stops when the app quits right after its sound ended. AudioSync tries all system audio up to 3 times, half a second apart, before it gives up.
- On the Mac, an app in the source that quits without macOS reporting it now leaves the source menu right away, and a quit single source app is noticed about a second sooner.
- An AirPlay speaker stopped while it's still connecting now has its session ended on the speaker too, on AirPlay 1 and AirPlay 2, so turning it on again right away doesn't run into the old session.
- A paired AirPlay speaker that can't prove it's the same speaker no longer plays. AudioSync turns it off with its own notice and keeps the pairing.
- When a speaker turns down its stored pairing, AudioSync keeps it until a new pairing replaces it, on the Mac and on Windows. Cancelling the PIN prompt no longer loses it, and Forget Pairing stays in the speaker's menu.
- A speaker you paired over AirPlay 2 always plays over AirPlay 2 and never falls back to AirPlay 1 on its own. With AirPlay 2 off, its row reads AirPlay 2 only until you forget the pairing.
- An AirPlay 2 speaker or a Google Cast group can no longer make AudioSync hold an endless amount of data. Past a fixed limit, AudioSync closes that connection.
- The connection an AirPlay speaker's remote buttons use closes after a wrong code, and a device that keeps trying is held off for a few seconds.
- On the Mac, the Web Remote's pairing code and a wrong-code lock stay when the Mac's network name changes, instead of starting over.
- An AirPlay 2 speaker set to ask for a code every time that was on when you quit no longer gets paired by auto-connect when it asks again, on the Mac and on Windows. It goes off each time it asks without playing, not only when it first shows up. While its code prompt is open, AudioSync starts no second pairing and plays nothing to it, and on Windows a speaker you turn on while its pairing runs goes off again if the pairing fails or you cancel it.
- On the Mac, under All System Audio, a paused player's track and cover stay on the AirPlay speakers until another player plays, the player stops or it quits.
- On the Mac, picking the source or input channels that are already playing clears the "Couldn't start" notice and changes nothing else.
- In the dark theme the teal text, such as a link or a delay value, is lighter, so it stays readable on a hovered or playing row, and so do the speaker icons in the Mac menu bar panel over a light window. On the Mac and on Windows.
- On Windows, Narrator reads a name for the port box and each button in the Web Remote window.
- After streaming starts with every speaker off, a speaker that goes off before it ever plays, such as one that asks for a code every time, no longer stops streaming: AudioSync waits for the next one. Once a speaker has played, turning the last one off still stops streaming. On the Mac and on Windows.
- An AirPlay speaker that turns the connection down before any pairing starts goes off with a notice that says it didn't accept the connection, instead of one that asks for a PIN or code. On the Mac and on Windows.
- An AirPlay speaker that's retrying when its receiver leaves the network stops retrying along with its row, and its retrying notice goes away. It stays on and joins again once the receiver is back. On the Mac and on Windows.
- In the main window, on the Mac and on Windows, a zone's header works like a speaker row: only its round icon switches the zone on or off, and a click anywhere else on the header, its name, count, arrow and the space around its volume and ⋯ button included, shows or hides the zone's speakers. Before, a click on the name switched the whole zone, and parts of the header did nothing.

### Windows and Linux (preview, not released yet)

- The first release with the Windows 11 version, for x64 and ARM64 PCs, is still to come. It isn't code-signed, so SmartScreen may warn the first time you open it. It has the changes above and in 0.6.0 too, except the entries about the Mac. Google Cast speakers play on Windows as well, "Switch to All System Audio When the Source App Quits" is in the File menu, the Guide's diagrams have descriptions for Narrator, and a click on the empty space of an open delay panel closes it.
- You can rename a speaker: double-click its name, or right-click it or use its … button and choose Rename. Press Enter to keep the new name or Escape to cancel; a click outside the field keeps it too. The name stays after a restart and shows in the notification area flyout, in notices and in the AirPlay code and password dialogs. Leave it empty to go back to the device's own name, which the name's tooltip keeps showing while it's renamed.
- A renamed speaker shows its device's own name under the new one, in the main window and the notification area flyout, and a double-click on the name goes by the double-click speed set in Windows.
- A Now Playing card in the main window follows what Windows reports as playing, with the track, artist and artwork, and Previous Track, play or pause and Next Track buttons.
- View > Appearance shows AudioSync's windows in Light or Dark, or follows Windows with Match System. Ctrl+W closes the window you're in, and Ctrl+Q exits AudioSync from any of its windows.
- The Guide now covers input devices, track info on AirPlay receivers, Launch at Sign-In, AirPlay passwords, and what happens when the source app quits.
- While the Web Remote is on and the PC is connected to a network that Windows marks as Public, the Web Remote window and a notice say anyone on that network can open the pairing page.
- There's a Linux preview too, built from the same code as the Windows app, as an x86_64 AppImage. It captures the whole system or one app through PipeWire, plays to AirPlay 1 and Google Cast speakers (AirPlay 2 behind the same switch) and to your local PipeWire outputs, and shows what's playing from MPRIS players. When PipeWire or WirePlumber restarts, it reconnects and finds your outputs again. Like the Windows build, it hasn't been tried on a real speaker yet.

## [0.6.0] - 2026-10-24

### Added

- Google Cast speakers. They're listed with your other speakers and start and stop with streaming, with their own volume and Mute. One plays at a time, and speaker groups made in the Google Home app can't play. If another app starts casting to a speaker AudioSync plays on, AudioSync turns it off and says so.
- Cast has no shared clock, so AudioSync can't line a Cast speaker up by itself: you set its offset by ear under the speaker, and it's kept for that speaker. If one drifts, Resync under its volume restarts the stream with a short gap. AudioSync never does that on its own.
- When a Cast speaker and AirPlay speakers are on together, the side that's ahead waits for the other. AirPlay can wait at most 3 seconds; past that a notice says how far ahead AirPlay plays and suggests lowering the Cast speaker's offset.
- AirPlay 2, experimental and off unless you start AudioSync with `AUDIOSYNC_AIRPLAY2=1`. It plays one AirPlay 2 speaker at a time: a second one waits with a note under its name and starts once the first stops. A speaker that asks for a PIN gets the pairing prompt, and a pairing the speaker turns down is forgotten, so the next try pairs again. It hasn't been tried on a real AirPlay 2 receiver yet.
- On the Mac, Calibrate with Microphone under a local speaker sets its delay for you. It fades the music out, plays a short, quiet sweep on the built-in speakers and then on that speaker, and sets the delay from the difference. It needs the built-in speakers in the list. If you cancel, the microphone isn't allowed, or the result isn't clear, the delay stays as it was and AudioSync says why.
- The Guide has three diagrams, in light and dark: where the sound goes, what a speaker's delay does, and how a Cast speaker's offset fits with your other speakers. Each has a description for VoiceOver.
- When the app you capture quits, AudioSync can switch to all system audio instead of stopping. Turn on "Switch to All System Audio When the Source App Quits" in the app menu or the gear menu. A notice tells you when it switched.
- On the Mac, you can rename a speaker: double-click its name, or choose "Rename…" from the speaker's … menu. The name stays after a restart and shows in the menu bar panel and in notices too. Clear it to go back to the device's own name, which the speaker's tooltip keeps showing while it's renamed.

### Changed

- A Bluetooth speaker or headset now keeps about 10 ms more audio buffered, so it's less likely to run short right after it starts. When it's the earliest of your local speakers and no AirPlay speaker is on, everything plays up to about 10 ms later against the screen; the delays between your speakers stay as you set them.
- When no AirPlay speaker is on and your earliest local speaker runs at the same sample rate as the captured audio, everything plays about 25 ms later against the screen than before. That comes with the fix below for speakers at the capture rate running short. The delays between your speakers stay as you set them.
- When a local speaker drifts further than AudioSync can smooth out, it now waits longer before a short skip or moment of silence puts it back in time, so those come less often. Until then, such a speaker can sit a little further from the others than before.

### Fixed

- On the Mac, a delay you've typed now applies as soon as you leave its field: when you click into another delay field, move on with Tab, or click any other control, such as a volume slider or the power switch. A step button adds to the value you typed.
- On the Mac, a delay field no longer shows a character it can't take for a moment before removing it: the keystroke is blocked, and the field gets the red outline with a note on what it takes. While the field has the focus, one red outline marks it in place of the blue focus ring.
- On the Mac, a click on the empty space of an open delay panel closes it, like a click anywhere else on the speaker's row.
- On the Mac, a Bluetooth speaker that reports a latency below 50 ms or above 1 second no longer cuts its fade-out short when you switch it off, or holds the stop for the full half second. AudioSync uses the last plausible latency it saw for that speaker instead, or 150 ms. Your delays and the timing between speakers don't change.
- A local speaker that plays later than your earliest one, because you set a delay on it or an AirPlay speaker is on, now keeps its timing when its clock runs a little fast or slow. AudioSync now nudges its speed in small, smoothed steps, where before it drifted until a short skip or moment of silence put it back. Speakers whose clocks keep time are also no longer adjusted back and forth when the system wakes AudioSync a little late now and then.
- A local speaker at the same sample rate as the captured audio no longer runs short for a moment now and then when its clock runs a little fast. It gets the same small speed adjustments as a speaker at another rate, and plays the audio unchanged between them.
- On the Mac, a speaker (often Bluetooth) that started while the system was waking AudioSync late, or whose second wake-up came late, no longer plays a little ahead of your other speakers for the whole session, or skips once right after it starts. Once its wake-ups come on time again, it eases to the timing you set, so the same delay lands on the same timing every session.
- On the Mac, a speaker whose timestamps briefly said it was early no longer ends up that much later than its delay when you change the delay within the next minute, and the debug log no longer counts that minute's wake-ups as late.
- Raising a playing speaker's delay by more than 5 seconds restarts it at the new delay, instead of leaving it silent for the whole increase.

## [0.5.0] - 2026-10-21

### Added

- AirPlay speakers with a screen, such as a TV, show the track that's playing in Spotify or Music: title, artist, album and artwork. When nothing is playing there, or with any other source, they show "AudioSync", the source's name (such as the app or input device) and "From your Mac" instead of a file name. It uses the same Automation access to Spotify or Music as Now Playing in the window.
- When a local speaker you switched on sits at 25% or less, or is muted, in macOS (every output has its own volume there, and only the default one is in the Sound menu), its row says so, and one click sets it to 75% or unmutes it. The menu bar panel shows a small speaker icon on that row.
- A new audio engine written in Rust, which now plays your audio. It replaces the previous engine completely, so the hidden "Use Swift Audio Engine (Next Start)" option from the test builds is gone.

### Changed

- AudioSync is now licensed under the GNU General Public License, version 3 or later (GPL-3.0-or-later), instead of MIT. The About panel shows the copyright and the license, and that it comes with no warranty. Contributions now come with short contributor terms, described in `CONTRIBUTING.md`.
- AirPlay on the Mac now goes through AudioSync's own AirPlay sender, the one the Windows version uses, and the bundled AirPlay engine is gone, so the app is much smaller and runs nothing next to itself. Your AirPlay speakers, their volumes, groups and auto-connect carry over the first time the sender finds them. An Apple TV that asks for a PIN pairs once more, and an AirPlay 1 speaker with a password now works: AudioSync asks for the password when you turn it on. A speaker that only takes AirPlay 2 isn't listed yet, and neither is this Mac's own AirPlay Receiver.
- Delays now work with local speakers alone. The Mac's built-in speakers are the reference and have no delay of their own; every other local speaker's delay is relative to them and always applies, so you can line a Bluetooth speaker up with the built-in speakers (it usually needs about −150 to −300 ms) without any AirPlay speaker on. Lining the Mac up with AirPlay speakers happens in one place now, the AirPlay delay under Connected Speakers. Delays from an earlier version are carried over once, so a setup tuned for AirPlay sounds the same.
- Sound now fades in over about 20 ms when it starts and fades out when it stops, on local and AirPlay speakers alike.
- Building from source now needs a Rust toolchain, since the app links a small Rust library.
- A delay you've typed but not applied yet is marked, with a hint to press Return (Enter on Windows).
- A speaker's delay, shown at the top right of its row, changes as soon as you apply a new one, with a short roll and a brief tint. With Reduce Motion on it fades instead.
- In the main window, the speaker list fades out under the header instead of being cut off by a hard edge, and the header band drags the window again.
- The Guide's setup section is now called First Steps, with clearer tips for lining up your speakers.

### Removed

- The built-in updater, which was never switched on, is gone. Updates stay manual: download the new version from the [Releases](https://github.com/yassersutojoyo/audiosync/releases) page.

### Fixed

- An AirPlay speaker no longer jumps to full volume when streaming starts. Each AirPlay speaker keeps its own volume, and the master slider scales it too, never above its own slider. After the update each AirPlay speaker starts at 60% or lower the first time, so set its slider once.
- After the Mac wakes from sleep, AirPlay speakers that were playing stay on and play again by themselves, instead of being switched off with a "couldn't be reached" notice.
- Ctrl-C in the Terminal you started AudioSync from now quits it cleanly, the same way Quit does, even while an alert is open: the sound fades out and the AirPlay speakers are let go first, and a second Ctrl-C leaves at once. It also ends with the usual exit status (130 for Ctrl-C, 143 when it's told to quit), which only matters if a script started it.
- A PIN or password prompt for an AirPlay speaker now closes by itself when the pairing behind it ends, for example when it times out or fails, instead of staying open with nothing waiting for it. That includes a prompt sitting under another alert: it closes as soon as that alert is gone, without a short flash that could swallow the PIN you typed.
- Switching an AirPlay speaker off and straight back on no longer lets a late answer from the first pairing spoil the second one, which could make it refuse the right PIN.
- An Apple TV that turns down its stored pairing is now paired again instead of being switched off, even when that happens while AudioSync is busy with other speaker updates.
- If the audio engine can't be set up when streaming starts, the message now says exactly that and suggests quitting and reopening AudioSync, instead of pointing at the audio source.
- An AirPlay speaker that sends back broken or odd answers can no longer crash AudioSync. Pairing answers nested too deeply or pointing back at themselves are refused, and so are malformed replies from the speaker. This goes for the Windows version too.
- Building from source also finds Rust when it's installed through Homebrew's rustup.
- A Bluetooth speaker, or any other output that runs at 44.1 kHz, no longer crackles when you switch it on. It used to run short of audio for a moment at the start. This goes for the Windows version too.
- With two Bluetooth speakers on at once, the one whose audio arrives late from macOS no longer runs short of audio and drifts off the delay you set. When an output stops, the debug log now says how many of its audio callbacks came late and by how much at most.
- A 44.1 kHz speaker on Windows or a 96 kHz one on the Mac whose clock runs a touch fast no longer clicks every minute or two. AudioSync now keeps following the speaker's clock and nudges its pace a frame at a time, either way, so one that runs a touch slow no longer jumps ahead every few minutes either. This goes for the Windows version too.
- A delay you type, for a speaker or for AirPlay, now applies once, not at every keystroke, so typing 220 no longer jumps through 2 and 22 ms on the way. Return applies it and keeps the controls open, and Command-S does the same for every delay you typed. A click anywhere on a speaker's row opens or closes its delay controls (the AirPlay note under the last row counts as part of that row), and a click on another speaker's row applies what you typed in the open one first, and that one stays open. A click outside every speaker row applies every delay you typed and closes them all. Escape drops what you typed and closes them, and so does quitting before the delay applies. The delay field takes only digits after an optional + or −, and a number out of range gets a red outline and a line saying the range and what Return applies.
- With several Bluetooth speakers on, one whose audio arrives from macOS a little later minute by minute no longer stutters with short skips and gaps. AudioSync used to take that slow creep for a clock running off and kept correcting it.
- A USB or Bluetooth speaker that came back after being unplugged or disconnected could look like it was playing and still stay silent. It plays again now.
- Speakers now play as far apart as their delays say, to within about 10 ms. When the speaker with the lowest delay was a Bluetooth speaker, or another one running at 44.1 kHz, the others used to play about 20 ms too early next to it, and a speaker set within a few ms of the lowest delay played a little early too. With an AirPlay speaker on, this didn't happen. If you tuned a delay by ear, you may need to nudge it by about 10 to 20 ms. The speaker with the lowest delay now starts a little later than before: a 44.1 kHz Bluetooth speaker on its own plays about 37 ms behind the source instead of about 22. This goes for the Windows version too.

### Windows (preview, not released yet)

- A Windows 11 version, written in Rust, for x64 and ARM64 PCs. It's built to play all system audio or one app on the PC's own outputs and Bluetooth speakers, each with its own delay, through the same equalizer. It isn't released: it goes out with a release only as an unsigned preview, and only after I've tried that build on a real Windows 11 PC.
- AirPlay from Windows, through AudioSync's own AirPlay sender. It plays to receivers that take AirPlay 1, and the PC's own outputs wait for the AirPlay speakers so everything stays in step. An Apple TV that asks for a code gets a PIN prompt, and the pairing is kept for the current Windows user until Forget Pairing. A receiver that asks for a password opens a prompt when you turn it on, and AudioSync keeps the password in memory until it quits. Receivers that only play AirPlay 2 are listed with a note and stay off. This part hasn't been tried with a real speaker or Apple TV yet.
- A Windows 11 look: Mica in the title bars, the system's rounded corners and shadow on the tray flyout, and speaker rows that line up.
- When the source can also be heard straight from an output you listen to, a notice says you may hear it twice, and Show How opens a short guide with the steps and a button for the right Settings page.
- Bluetooth hands-free endpoints (the call profile) are left out of the speaker list, since they carry mono call audio and opening one puts the headset in call mode. A headset's stereo output is still listed.
- The Windows version remembers your choices between launches: the source, which speakers are on with their delays and volumes, the master volume, auto-connect, groups, the equalizer, Show Virtual Devices and the window's size, place and whether it was maximized. Like the Mac, it doesn't start streaming by itself at launch unless an auto-connect speaker is there, and a speaker that's unplugged keeps its settings for when it's back.
- The AirPlay delay field takes what you typed when you press Enter or click an empty spot in the window, and Escape puts back the delay that's in use. Before, with a receiver that has a high latency, it could rewrite the field right after the first digit.
- A speaker's delay field works the same way now: Enter applies what you typed and keeps its sync controls open, Ctrl+S (File > Apply Typed Delay) does the same for every delay you typed, a click anywhere on the speaker's row or on the AirPlay note under the last row opens or closes them, and a click outside every speaker row applies every delay you typed and closes them all. The field takes only digits after an optional + or −, and a number out of range gets a red outline and a line saying the range and what Enter applies. Escape puts back the delays in use and closes them, and quitting drops what you typed. Before, typing 220 re-timed the speaker at 2 and 22 ms on the way.
- When the only outputs are virtual ones and they're hidden, Connected Speakers says so and points you to View > Show Virtual Devices.
- A virtual output you turn off stays in the list for the rest of the session, instead of disappearing from under the keyboard focus.
- If you switch on a second Apple TV while another one is showing its PIN prompt, it says "Waiting to pair…" and gets its own prompt next.
- The same pairing fix as on the Mac: switching an AirPlay speaker off and straight back on no longer lets the first pairing's late answer spoil the second one.
- Opening AudioSync a second time brings the running window forward instead of starting a second copy. When the first copy runs as administrator, a normal launch doesn't start a second copy either, but it can't bring that window forward. If you open it while the running copy is still quitting, the new one starts once the old one is gone, as long as that takes no more than a few seconds.
- The pairing wording matches the Mac: the dialog is called "Pair with" and the speaker's name, it asks for a PIN, and it says that Cancel turns the speaker off and that it connects without a PIN once paired. A few notices read more clearly too.
- A debug log for testing: start it with `AUDIOSYNC_DEBUG=1` and it writes `%TEMP%\audiosync-debug.log` (see [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md)).
- An output that another app holds for itself (exclusive mode) stays on instead of being switched off. AudioSync tries it again every few seconds and plays to it as soon as it's free, and a notice says what to do: close that app, or stop apps from taking exclusive control of it in Sound settings.
- When Windows restarts its audio service, the capture starts again by itself. It gets a few tries over about five seconds before streaming stops.
- If AirPlay can't start at launch, or can't start looking for speakers, you now get the notice "AirPlay stopped or couldn't start" with Retry, the same one as when it stops later.
- A speaker that's on but can't play right now says so: "Waiting for device" while another app holds it, "Reconnecting…" while an AirPlay speaker comes back.
- When no AirPlay speaker turns up after about 20 seconds, the list says to check that the PC is on the same network, that Windows Firewall allows AudioSync, or to set the network to Private.
- Keyboard fixes: Escape closes the PIN, group name and About dialogs wherever the focus is, the focus stays on the same control or moves to a neighbouring row when the list changes instead of getting lost, and Narrator says which notice a dismiss button closes and what happened, such as "Kitchen didn't start, turned off" or "settings unreadable, copy kept".
- Settings or Apple TV pairings that can't be read at launch are no longer overwritten. The old file is kept as a copy in AudioSync's data folder and a notice tells you where. You also get a notice when your settings or pairings can't be saved, and when Windows has no working sound output.
- The window fits a 1366×768 screen at 150% scaling.
- As on the Mac, when a speaker that's on sits at 25% or less, or is muted, in Windows, its row says so and one click sets it to 75% or unmutes it. If Windows audio stops answering, reading or fixing that volume can no longer freeze the window: AudioSync gives up after five seconds and tries again a little later.
- A speaker that disappears always gets its notice, a USB device plugged into another port keeps its settings, short Windows audio errors (after sleep, for example) are retried, and an output that doesn't answer holds up the window for about five seconds at most.
- Launch at Sign-In, in the File menu and the tray menu, starts AudioSync in the tray when you sign in to Windows. If Windows has it turned off under Settings > Apps > Startup, AudioSync opens that page and a notice says to turn it on there.
- An input device, such as a microphone or line in, can be the source. A notice tells you when it isn't connected, gets unplugged while streaming, or is blocked by Windows' microphone privacy settings, with a button that opens them.
- AirPlay receivers with a screen, such as a TV, show the playing track's title, artist, album and artwork, read from the media sessions Windows lists. Without a track they show AudioSync's own labels with the source's name, and an input device's name as the artist, as on the Mac.
- Help > AudioSync Guide (F1) opens a guide written for Windows. It doesn't cover input devices, track info, Launch at Sign-In or AirPlay passwords yet.
- The PIN dialog no longer cuts off its contents, the main window can't be made smaller than its controls need, and a speaker's volume slider has its own line in the speaker's row.
- Stopping a speaker lets its short fade-out play to the end instead of cutting off the last few milliseconds.

## 0.4.1 - 2026-10-17

### Changed

- The prebuilt app's AirPlay engine now works on macOS 15 (Sequoia) and later, whichever macOS the release was built on. You no longer need to build from source on macOS 15.
- The bundled engine is smaller (about 30 MB instead of 46 MB): its libraries are built from pinned sources, and FFmpeg no longer includes video encoders AudioSync never used. The engine as distributed is now GPL-2.0-or-later; see `THIRD_PARTY_NOTICES.md`.

### Fixed

- The AirPlay engine in the 0.4.0 download could crash on macOS 26.0 through 26.3, because one of its bundled libraries needed macOS 26.4.

## 0.4.0 - 2026-10-17

The big one: AudioSync is now a regular Dock app with a main window, and it can pair with speakers that ask for a code.

### Added

- A main window (source, Now Playing, master volume, equalizer, groups and speakers) and app menus. The menu bar item now opens a compact panel instead of the old popover. Closing the window keeps AudioSync running in the menu bar; the Dock icon brings it back.
- PIN and password pairing for AirPlay speakers that ask for one, such as an Apple TV. AudioSync only asks when you turn the speaker on yourself; one turned on by auto-connect or at launch is switched off with a notice instead. Speakers show "Asks for a code" or "Password not supported" when they can't simply play.
- AirPlay engine status in the speaker list: "Starting AirPlay…" while it starts, and the reason plus a Retry button when it can't start or stopped after repeated crashes. If the engine needs a newer macOS, the list says so and speakers on this Mac keep working.
- Several notices can wait at once, each clears itself when its cause is gone, and a dot next to the menu bar icon shows one is waiting.
- Groups can be renamed (blank names are rejected).
- Hints when speakers are missing (Local Network access) or when Automation access to Spotify or Music is denied.
- Show Virtual Devices in the gear menu.
- New logo, app icon and menu bar icon.

### Changed

- Speakers are listed under This Mac, then groups, then Connected Speakers: AirPlay and every other output in one list by name, each with a small icon for its kind that turns to color while it plays. The menu bar panel uses the same order.
- Local speakers only apply their sync delay while an AirPlay speaker is on; on their own they play right away.
- Virtual outputs (loopback drivers, meeting apps, aggregate and multi-output devices) are hidden unless you already use one.
- Switching streaming off keeps your speakers chosen; they show as "will play" and come back when streaming is switched on.
- Sync delays are shown and typed in milliseconds.
- Accessibility: the equalizer works with the keyboard and VoiceOver and shows correct half-dB labels, every image-only control has a label, and small text is easier to read.
- The AudioSync Guide covers the main window, groups, pairing, engine status and notices.
- The bundled engine carries eight small patches (up from five), adding password pairing through its API, removal of speakers that stop advertising, and a fresh pairing when a speaker rejects its saved key. See `THIRD_PARTY_NOTICES.md`.

### Fixed

- Starting streaming before the source plays no longer raises a false "Audio is not being captured" alert. AudioSync shows it's waiting for audio and only blames the permission when Now Playing shows the source playing.
- A speaker that rejects its saved pairing key pairs again (HomePods without a prompt, speakers that show a code with one) instead of looking unreachable.
- This Mac's own AirPlay receiver no longer shows up as a speaker (selecting it looped the audio back into the Mac).
- AirPlay speakers that leave the network are removed from the list, and a speaker renamed while AudioSync runs keeps working.
- Quitting can't hang: pending speaker changes get a short time to reach the engine before it stops.
- Automatic source stops no longer show a modal alert.

### Security

- The engine's per-run password is kept off disk once the engine has loaded it, and its config file is readable only by your user.

### Release tooling

- From 0.4.0 on, every release attaches the exact source of the bundled GPL and LGPL libraries (collected by the new `scripts/archive_sources.sh`) next to the patched engine source. The written offer in `THIRD_PARTY_NOTICES.md` stays as a fallback. `RELEASE.md` now matches how releases are actually built (locally signed, not notarized).

### Known limitations

- Older AirPlay 1 receivers protected by a password can't be used; turn the password off on the receiver.
- The prebuilt app's AirPlay engine needs macOS 26 (Tahoe) or later. On macOS 15, build from source.

## 0.3.0 - 2026-10-16

The first public release, an early alpha.

### Added

- Play all system audio, a single app (with its helper processes) or an input device on AirPlay and AirPlay 2 speakers and every local output (built-in, headphones, HDMI/DisplayPort, USB and Bluetooth) at the same time.
- A per-speaker sync delay of 0–20 s, with clock drift correction.
- Per-speaker and master volume, and a 10-band equalizer with preamp and presets.
- Now Playing for Spotify and Music, speaker groups, per-speaker auto-connect and launch at login.
- A bundled open-source AirPlay engine (GPL-2.0-or-later, with five small patches), managed by AudioSync. Its source is attached to the release.

### Known limitations

- About two seconds of latency, because of the AirPlay buffer.
- AirPlay 2 support is reverse-engineered, so a HomePod or macOS update can break it.
- Now Playing works with Spotify and Music only.
- The prebuilt app needs macOS 26 (Tahoe) or later.

[0.9.5]: https://github.com/yassersutojoyo/audiosync/releases/tag/v0.9.5
[0.9.4]: https://github.com/yassersutojoyo/audiosync/releases/tag/v0.9.4
[0.9.3]: https://github.com/yassersutojoyo/audiosync/releases/tag/v0.9.3
[0.9.2]: https://github.com/yassersutojoyo/audiosync/releases/tag/v0.9.2
[0.9.1]: https://github.com/yassersutojoyo/audiosync/releases/tag/v0.9.1
[0.9.0]: https://github.com/yassersutojoyo/audiosync/releases/tag/v0.9.0
[0.8.8]: https://github.com/yassersutojoyo/audiosync/releases/tag/v0.8.8
[0.8.7]: https://github.com/yassersutojoyo/audiosync/releases/tag/v0.8.7
[0.8.6]: https://github.com/yassersutojoyo/audiosync/releases/tag/v0.8.6
[0.8.5]: https://github.com/yassersutojoyo/audiosync/releases/tag/v0.8.5
[0.8.0]: https://github.com/yassersutojoyo/audiosync/releases/tag/v0.8.0
[0.7.1]: https://github.com/yassersutojoyo/audiosync/releases/tag/v0.7.1
[0.7.0]: https://github.com/yassersutojoyo/audiosync/releases/tag/v0.7.0
[0.6.0]: https://github.com/yassersutojoyo/audiosync/releases/tag/v0.6.0
[0.5.0]: https://github.com/yassersutojoyo/audiosync/releases/tag/v0.5.0
