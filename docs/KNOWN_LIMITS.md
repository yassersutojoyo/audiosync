# Known limits

These are the things I know don't go right in AudioSync 0.9.5, and what you can do about each. The numbers come from our tests on stand-in outputs, not on real speakers; the Linux ones ran on real PipeWire on GitHub's machines. In each part, the ones that can play louder than you set come first.

If you ran a 0.9.5 test build, Master, a speaker's own volume or a preset can be higher than it was in 0.9.4. Pause the music, check them, then play.

## Stopping, quitting and changing the source

- On Linux, when you change the source from the whole system to one app, you can hear that app twice for up to 3.4 seconds: once directly on the computer's output at that output's volume, past Master, and once as AudioSync's copy. In the test that was 100% beside a copy at 7%. On GitHub's Linux machine that was 4 of 60 changes in 0.9.5 and 5 of 60 in 0.9.4. Without a default output picked it was 1 of 30 and 4 of 30, for up to 2.4 and 3.5 seconds. It ends by itself.
- On Windows and Linux, AudioSync's Mute doesn't reach the computer's own sound once streaming has stopped. In one test that sound stood at 92% with Mute pressed, and in another, after a crash, at 18% where 84% had been set last. 0.9.4 was silent in both, because it had left the computer on its silent output. Use the computer's own mute there.
- On Windows and Linux without a silent output for AudioSync to use, when you change the source from an app to the whole system, the volume from before you started comes back when you stop: 90% over the 20% you set, in the test. 0.9.4 jumped to it at the change and kept yours after the stop. Check the output's volume after the stop. If that older volume was 0, the computer is silent after the stop until you turn it up.
- On Windows and Linux, a volume you set on an output in the last half second before you stop or quit isn't seen, and the output goes back to where it was. In a test it went to 57% where 10% had just been set. 0.9.4 does the same. Wait a second before you stop.
- On Windows and Linux, a volume you set on one of the computer's own outputs in the second after you stop streaming, or switch that output off, can be lost, and the older one that comes back can be louder. 0.9.4 does the same. Wait a second before you change it.
- On Windows and Linux, if you quit AudioSync during a call on a Bluetooth headset, the headset stays at the volume it played at. Its own volume comes back the next time AudioSync starts.
- On Windows and Linux, if the system refuses to give the computer's output back, the computer stays silent after you stop until you pick an output in your system's sound settings. 0.9.4 does the same.
- On Windows and Linux, if your last speaker drops out just before you press Stop, the computer's own sound can come back up to 0.8 seconds later than in 0.9.4, in the test. 0.9.4 does the same once it has noticed the drop. It comes back by itself.

## Switching speakers on and off

- On Windows and Linux, when you switch the last speaker off, the computer's own sound can come back at the volume you streamed at, for up to about a second, before it goes to its own. In a test that was 90% for 0.96 seconds, then 40%. 0.9.4 does the same. Turn the output down before you switch the last speaker off.
- On Windows and Linux, AudioSync doesn't remember the System slider of an output that's off. If the output is back at its older volume when you switch it on, it starts at the volume it last played at, which can be louder than the one you set. Set the slider once the output is on.
- On Windows and Linux, AudioSync now remembers AirPlay speakers that were on, as the Mac does. While AudioSync streams and such a speaker is out of reach with no other speaker on, you hear nothing and the window doesn't show that speaker. Stop brings the computer's sound back.
- On Windows and Linux, when you switch your only speaker on and off again right away, the computer's own sound is away for up to half a second (500 ms in the test). 0.9.4 on Linux kept playing. It comes back by itself.

## Unplugging and picking outputs

- On Windows and Linux, one of the computer's own outputs that was unplugged around a stop, or while AudioSync quit, was killed or started, gets its volume from before you started streaming back when you plug it in again, or at the next stop, over the one you set since. In our tests it played at 90% where 50% had been set after restarting AudioSync, for 8 seconds and more, and went from 20% back to 90%. 0.9.4 does the same, except when you unplug it in the same half second as the end of a stop. On Linux it stood at that 90% too, but the computer played on another output. Check that output's volume before you play anything on it.
- On Windows and Linux, if you move the computer's output to a headset while streaming, and your last speaker goes off or drops out within 3 seconds, the computer plays on the headset at that output's own volume until the stream ends, 60% in the test. Stop, or pick another output, to end it. 0.9.4 did so only once it had noticed the move. If you stop and start, or change the source, in those seconds, the headset plays at Master instead: 19% in the test, where 0.9.4 played at 90%.
- On Linux, if another program connects to the sound server just as AudioSync moves the computer's output, the computer can stay silent until you pick an output in your system's sound settings, also after you stop, and until then a speaker can stay silent too. Or the computer's own sound plays at its own volume for about 2 seconds, and then nothing for about 2 seconds. If a speaker drops out at that moment, the computer's output can end on another one, at that output's own volume, and stay there until you pick one.
- On Linux, if you never picked a default output and the one you had is unplugged for good, the system picks the next one. It can be another one than in 0.9.4, at the volume that output already has, louder or quieter. Measured with PipeWire 1.0.5 on outputs made for the test. Pick the output you want in your system's sound settings.
- On Windows, AudioSync now sees every time your last speaker is unplugged, also when it's back too soon for 0.9.4 to notice. So your default output can end up on another one more often than in 0.9.4. Pick yours again in Windows' sound settings.
- On the Mac, Windows and Linux, if you change the volume of one of the computer's own outputs within moments of plugging it back in, your change can be lost. 0.9.4 does the same. Set it again.
- On Linux, if you unplug two outputs one after the other after streaming, the computer goes silent although another output is still plugged in (6 of 6 in the test, 0.9.4 the same). Pick that output in your system's sound settings and the sound comes back.

## After a crash, or when the settings file can't be read

- On Windows and Linux, after a crash and while another program keeps AudioSync from reading its settings file, the computer's own sound plays on your speaker at that output's own volume. Master, the speaker's row and mute don't reach it until AudioSync can read the file. In a test it played at 87% where Mute had been pressed, then at 77% where 36% had been set. 0.9.4 left the computer silent there. An output you pick in that time plays at its own volume too, 90% in the test, where 0.9.4 played almost nothing. Stop, or pick another output, to end that.
- On Windows and Linux, if another program is using AudioSync's settings file as it starts, a Master you move in the first seconds goes to the lower of your level and the saved one once AudioSync can read the file, usually within half a second to about 20 seconds. If that's too quiet, turn Master up again.

## Presets, zones and Google Cast

These are the same on the Mac, Windows and Linux.

- If you change a Google Cast speaker's volume and stop streaming, or switch that speaker off, before it has answered, your change is lost. 0.9.4 does the same. Wait a moment before you stop, or set it again.
- A preset you saved with a speaker in a zone you have deleted since plays that speaker quieter than 0.9.4 did, by 18.1 dB for a zone at 50. That's as loud as it was when you saved the preset. If it's too quiet, turn the speaker up and save the preset again.

## Only on the Mac

- If you turned an output up while streaming, a volume you set in the half second after you stop now stays. Start again, and a level from before can come back over the last one you set: in a test the Mac's speakers ended at 81% where 11% had been set last, and 0.9.4 ended at 5%. If you didn't turn it up, the older volume can still come back over yours in that second, also over one you set with the volume keys, as in 0.9.4. Wait a second after a stop before you change the volume.
- When the app you stream quits and AudioSync goes on with the whole system, the volume from before you started can come back for a moment. 0.9.4 does the same. It passes by itself.
- On a Mac that lists its speakers and headphone jack as one output, as Intel Macs can, AudioSync keeps one volume for both. After you plug in or pull out headphones, one can get the other's volume, which can be louder, so check it then. AudioSync needs Apple silicon, and I can't say yet whether any of those Macs list them that way.
- While macOS still waits for your answer about recording system audio, a Stop can take about 30 seconds to work. 0.9.4 does the same. Answer the question first.
