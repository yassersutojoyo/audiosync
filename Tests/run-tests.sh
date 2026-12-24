#!/bin/bash
# Builds and runs AudioSync's standalone tests (no XCTest needed, so it works with
# just the Command Line Tools). Usage: Tests/run-tests.sh [--hardware]
#   --hardware  also runs the engine test, which opens real output devices at
#               zero volume (silent) to check render flow and delay end to end.
# Also runs shellcheck on the scripts in scripts/shellcheck-files.txt (it fails
# if shellcheck isn't installed: brew install shellcheck), the private-reference
# check, scripts/privacy_check.py, the host spec-marker check,
# scripts/spec_markers.py, the SwiftUI macro check, scripts/swift_macros.py,
# and the appcast checker's and screen comparer's self-tests. The logic and core suites, the soak harness
# and the engine test link the Rust core, so this builds it first with
# scripts/build_core.sh (which needs a Rust toolchain).
# Off macOS (the Windows PC's Git Bash) the Swift suites can't build, so it runs
# the checks that don't need them and the Rust crates' cargo tests instead. It
# still fails there when shellcheck isn't installed.
# AUDIOSYNC_TESTS_ONLY=python runs only the Python checks (Tests/pythonpicktest.sh).
set -o errexit -o nounset -o pipefail
cd "$(dirname "$0")/.."
SRC=Sources/AudioSync
OUT=$(mktemp -d "${TMPDIR:-/tmp}/audiosync-tests-XXXXXX")
# A run passes only by reaching the last line. macOS's bash 3.2 can end a
# run that set -u stopped (an unbound variable) with status 0 once an EXIT
# trap has run, which once let CI pass with suites left unrun, so any exit
# before the end fails.
finished=0
# shellcheck disable=SC2329 # runs from the EXIT trap below, not by name
cleanup() {
  local rc=$?
  rm -rf "$OUT"
  if [ "$finished" != 1 ] && [ "$rc" = 0 ]; then
    echo "❌ Tests/run-tests.sh stopped before its last suite" >&2
    rc=1
  fi
  exit "$rc"
}
trap cleanup EXIT

# The core's C interface and the static library scripts/build_core.sh makes.
CORE=(-I Sources/CAudioSyncCore -L core/target/universal-apple-darwin/release -laudiosync_core
  -framework Security -framework CoreFoundation)
# The engine's parts on the core, with what they need to compile.
ENGINE_PARTS=(EngineParts.swift CoreEngine.swift OutputRenderer.swift OutputFades.swift OutputFormatWatch.swift Equalizer.swift Diagnostics.swift
  NativeAirPlayTap.swift CastTap.swift CalibrationTap.swift)
# The app sources the logic suite checks, which the engine test's capture checks need too.
APP_PARTS=(TrackMetadata.swift ReceiverInfo.swift NowPlaying.swift NowPlayingAdapter.swift Volume.swift AudioSource.swift SpeakerGroups.swift
  AirPlayPairing.swift Notices.swift PermissionFlow.swift SpeakerState.swift CaptureCheck.swift CaptureSupport.swift
  AudioDevices.swift LocalNetworkProbe.swift DeviceIcons.swift SpeakerLayout.swift Appearance.swift PanelColors.swift
  NativeReceiver.swift NativeAirPlayModel.swift AirPlayStandby.swift NativeAirPlay.swift CastModel.swift CastSender.swift WindowRules.swift FieldEditor.swift AppSettings.swift Zones.swift Presets.swift HiddenSpeakers.swift SpeakerNames.swift AppLifecycle.swift UpdateGate.swift MicrophoneRequestGate.swift LocalDelay.swift InputLevel.swift MarkBreath.swift DeviceVolume.swift LocalVolumeMemory.swift SystemMaster.swift MasterFollowers.swift
  Localization.swift AboutPanel.swift MenuActions.swift BrandTokens.swift WebRemoteModel.swift CalibrationFlow.swift CalibrateAllFlow.swift GuideArtwork.swift GuideLayout.swift ProcessTapCapture.swift CallListeners.swift SyncEngine.swift OutputStall.swift)

build() {   # [SWIFT_OPT=-Onone] build <name> <test file> <source files…> [-- <more swiftc arguments…>]
  local name=$1 test=$2 opt=${SWIFT_OPT:--O}; shift 2
  mkdir -p "$OUT/$name"
  cp "$test" "$OUT/$name/main.swift"
  local srcs=() extra=()
  while [ $# -gt 0 ] && [ "$1" != "--" ]; do srcs+=("$SRC/$1"); shift; done
  if [ $# -gt 0 ]; then shift; extra=("$@"); fi
  swiftc "$opt" -swift-version 5 "$OUT/$name/main.swift" ${srcs[@]+"${srcs[@]}"} ${extra[@]+"${extra[@]}"} \
    -o "$OUT/$name/run"
}

status=0
macos=0
if [ "$(uname -s)" = Darwin ]; then macos=1; fi
only=${AUDIOSYNC_TESTS_ONLY:-}
case "$only" in
  "" | python) ;;
  *)
    echo "❌ unknown AUDIOSYNC_TESTS_ONLY value: $only (only python is supported)" >&2
    exit 2
    ;;
esac

if [ -z "$only" ]; then
  echo "▶ shellcheck"
  scripts/shellcheck.sh || status=1
fi

# Windows puts a Microsoft Store stub named python3 on PATH that only prints
# "Python was not found", so a candidate counts only when it runs code.
python=
for candidate in python3 python; do
  if [ "$("$candidate" -I -c 'print(6 * 7)' 2>/dev/null)" = 42 ]; then
    python=$candidate
    break
  fi
done
no_python="FAIL: no working Python (python3 or python) on PATH"

echo "▶ private references (scripts/privacy_check.py)"
# --verify-names checks scripts/forbidden-names.txt against the local plain
# list (info/forbidden-names in the git directory) and skips without one.
if [ -z "$python" ]; then
  echo "$no_python"
  status=1
else
  { "$python" -I scripts/privacy_check.py --self-test && "$python" -I scripts/privacy_check.py \
    && "$python" -I scripts/privacy_check.py --verify-names; } || status=1
fi

echo "▶ no em dashes in public docs (scripts/text_check.py)"
if [ -z "$python" ]; then
  echo "$no_python"
  status=1
else
  { "$python" -I scripts/text_check.py --self-test && "$python" -I scripts/text_check.py; } || status=1
fi

echo "▶ host spec markers name real clauses (scripts/spec_markers.py)"
if [ -z "$python" ]; then
  echo "$no_python"
  status=1
else
  { "$python" -I scripts/spec_markers.py --self-test && "$python" -I scripts/spec_markers.py; } || status=1
fi

echo "▶ no SwiftUI macros the Command Line Tools can't build (scripts/swift_macros.py)"
if [ -z "$python" ]; then
  echo "$no_python"
  status=1
else
  { "$python" -I scripts/swift_macros.py --self-test && "$python" -I scripts/swift_macros.py; } || status=1
fi

echo "▶ logic suite source checks still match the sources (scripts/source_checks.py)"
if [ -z "$python" ]; then
  echo "$no_python"
  status=1
else
  "$python" -I scripts/source_checks.py || status=1
fi

echo "▶ release appcast checker (scripts/check_appcast.py --self-test)"
if [ -z "$python" ]; then
  echo "$no_python"
  status=1
else
  "$python" -I scripts/check_appcast.py --self-test || status=1
fi

echo "▶ screen element comparer (scripts/screen_compare.py --self-test)"
if [ -z "$python" ]; then
  echo "$no_python"
  status=1
else
  "$python" -I scripts/screen_compare.py --self-test || status=1
fi

echo "▶ stranger workflow's heard-once check (scripts/stranger/heard.py --self-test)"
if [ -z "$python" ]; then
  echo "$no_python"
  status=1
else
  "$python" -I scripts/stranger/heard.py --self-test || status=1
fi

echo "▶ Windows app icon (scripts/brand/app_tile.py --check)"
if [ -z "$python" ]; then
  echo "$no_python"
  status=1
else
  "$python" -I scripts/brand/app_tile.py --check || status=1
fi

if [ "$only" = python ]; then
  finished=1
  exit $status
fi

echo "▶ side effects in debug logging"
# DebugTrace.log takes an autoclosure that only runs with AUDIOSYNC_DEBUG=1, so a
# call inside its message never happens in a normal run.
if grep -nE 'DebugTrace\.log\(.*\b(perform|send|write|open|close)\(' "$SRC"/*.swift; then
  echo "FAIL: a call inside DebugTrace.log(...) only runs when debugging is on"
  status=1
else
  echo "PASSED"
fi

echo "▶ Now Playing reads which players run on the main thread"
# Off the main thread the running-app list has missed a running Spotify, which dropped its paused track as quit.
np_scripts=$(awk '/^    func refresh\(\)/ { f = 1 } f { print } f && /DispatchQueue\.main\.async/ { exit }' \
  "$SRC/NowPlaying.swift")
if ! grep -q 'scripts\.async' <<< "$np_scripts"; then
  echo "FAIL: NowPlayingMonitor.refresh's scripts-queue block wasn't found"
  status=1
elif grep -nE 'runningApplications|Self\.isRunning\(' <<< "$np_scripts"; then
  echo "FAIL: refresh asks for the running apps on the scripts queue"
  status=1
else
  echo "PASSED"
fi

echo "▶ one concurrency group per workflow file"
# Two workflows sharing a group cancel each other's runs, so each group starts
# with its own file name rather than the copyable display name.
workflow_groups_ok=1
for wf in .github/workflows/*.yml; do
  base=${wf##*/}
  groups=$(grep -cE '^[[:space:]]+group:' "$wf")
  if [ "$groups" -ne 1 ] || ! grep -qE "^[[:space:]]+group: ${base//./\\.}-" "$wf"; then
    echo "FAIL: $wf needs exactly one concurrency group starting with '$base-'"
    workflow_groups_ok=0
  fi
done
if [ "$workflow_groups_ok" -eq 1 ]; then echo "PASSED"; else status=1; fi

echo "▶ capture IOProc stays real-time safe"
# The capture IOProc runs CaptureSink (ProcessTapCapture.swift), the
# CaptureChannels it builds (CaptureSupport.swift) and, during a calibration,
# CalibrationTap, which QuietFill's thread also writes through while the
# capture is quiet; the calibration's microphone IOProc runs MicrophoneSink. None
# may log, lock, dispatch or build strings; the debug log is written from the
# main thread only.
# Comment lines are dropped first; an empty extract means the check lost track.
capture_rt=$(awk '/^    final class CaptureSink/ { f = 1 } f { print } f && /^    }$/ { exit }' \
    "$SRC/ProcessTapCapture.swift"
  awk '/^struct CaptureChannels/ { f = 1 } f { print } f && /^}$/ { exit }' "$SRC/CaptureSupport.swift"
  awk '/^enum CalibrationTap/ { f = 1 } f { print } f && /^}$/ { exit }' "$SRC/CalibrationTap.swift"
  awk '/MARK: Fill thread/ { f = 1 } f { print } f && /^    }$/ { exit }' "$SRC/CalibrationTap.swift"
  awk '/^    func deliver/ { f = 1 } /^    \/\/\/ A local output reading/ { exit } f { print }' "$SRC/EngineParts.swift"
  awk '/^final class BlockGate/ { f = 1 } f { print } f && /^}$/ { exit }' "$SRC/EngineParts.swift"
  awk '/^private final class MicrophoneSink/ { f = 1 } f { print } f && /^}$/ { exit }' \
    "$SRC/CalibrationMicrophone.swift"
  awk '/AudioDeviceCreateIOProcIDWithBlock/ { f = 1 } f { print } f && /^        }$/ { exit }' \
    "$SRC/CalibrationMicrophone.swift")
capture_rt=$(grep -vE '^[[:space:]]*//' <<< "$capture_rt" || true)
# What runs on the IO threads themselves, without the sinks' setup, must not
# allocate either.
io_only=$(awk '/^        func consume/ { f = 1 } f { print } f && /^        }$/ { exit }' "$SRC/ProcessTapCapture.swift"
  awk '/^    func consume/ { f = 1 } f { print } f && /^    }$/ { exit }' "$SRC/CalibrationMicrophone.swift"
  awk '/MARK: Capture thread/ { f = 1 } /MARK: Main thread/ { exit } f { print }' "$SRC/CalibrationTap.swift"
  awk '/MARK: Fill thread/ { f = 1 } f { print } f && /^    }$/ { exit }' "$SRC/CalibrationTap.swift"
  awk '/^    func deliver/ { f = 1 } /^    \/\/\/ A local output reading/ { exit } f { print }' "$SRC/EngineParts.swift"
  awk '/^final class BlockGate/ { f = 1 } f { print } f && /^}$/ { exit }' "$SRC/EngineParts.swift"
  awk '/^struct CaptureChannels/ { f = 1 } f { print } f && /^}$/ { exit }' "$SRC/CaptureSupport.swift"
  awk '/AudioDeviceCreateIOProcIDWithBlock/ { f = 1 } f { print } f && /^        }$/ { exit }' \
    "$SRC/CalibrationMicrophone.swift")
io_only=$(grep -vE '^[[:space:]]*//' <<< "$io_only" || true)
if ! grep -q 'func copy' <<< "$capture_rt" || ! grep -q 'func addSignal' <<< "$capture_rt" \
    || [ "$(grep -c 'func consume' <<< "$capture_rt")" -lt 2 ] \
    || ! grep -q 'sink.consume(input, at:' <<< "$capture_rt" \
    || [ "$(grep -c 'func consume' <<< "$io_only")" -lt 2 ] || ! grep -q 'func addSignal' <<< "$io_only" \
    || ! grep -q 'func fill' <<< "$io_only" || ! grep -q 'private func write' <<< "$io_only" \
    || ! grep -q 'func enter' <<< "$io_only" || ! grep -q 'private func run' <<< "$io_only"; then
  echo "FAIL: the IOProcs' code (CaptureSink, CaptureChannels, CalibrationTap, MicrophoneSink) wasn't found"
  status=1
elif grep -nE 'DebugTrace|print\(|NSLog|os_log|Logger|DispatchQueue|Lock|Mutex|pthread_|String\(|"' <<< "$capture_rt"; then
  echo "FAIL: the capture IOProc logs, locks, dispatches or builds strings"
  status=1
elif grep -nE 'Array\(|\.allocate\(|\[Float\]\(|\.append\(' <<< "$io_only"; then
  echo "FAIL: an IOProc allocates"
  status=1
else
  echo "PASSED"
fi

echo "▶ the engine's callbacks start on the main queue"
# covers: S113 (onInterrupted comes from the capture's listeners and timers, onOutputGone from a renderer's alive and format listeners)
# No suite can make a device vanish without hardware, so this checks the
# queues those callbacks start on; the logic suite checks the control calls.
main_sources=$(grep -hE 'AudioObjectAddPropertyListenerBlock\(|makeTimerSource\(' \
  "$SRC/ProcessTapCapture.swift" "$SRC/SyncEngine.swift")
alive_listener=$(awk '/func installDeviceAliveListener/ { f = 1 } f { print } f && /^    }$/ { exit }' \
  "$SRC/OutputRenderer.swift")
format_listener=$(awk '/func installFormatListener/ { f = 1 } f { print } f && /^    }$/ { exit }' \
  "$SRC/OutputRenderer.swift")
workspace_hop=$(grep -A1 'NSWorkspace\.shared\.observe' "$SRC/ProcessTapCapture.swift" || true)
if [ "$(grep -c . <<< "$main_sources")" -lt 3 ] \
    || grep -vE 'DispatchQueue\.main|queue: \.main' <<< "$main_sources" \
    || [ "$(grep -c 'onInterrupted?(' "$SRC/ProcessTapCapture.swift")" -ne 1 ] \
    || [ "$(grep -c 'onOutputGone?(' "$SRC/SyncEngine.swift")" -ne 1 ] \
    || ! grep -q 'self\.onDeviceGone?()' <<< "$alive_listener" \
    || ! grep -q 'AudioObjectAddPropertyListenerBlock(device, &address, DispatchQueue\.main, block)' <<< "$alive_listener" \
    || ! grep -q 'self\.onFormatChanged?(old, new)' <<< "$format_listener" \
    || ! grep -q 'DispatchQueue\.main\.asyncAfter' <<< "$format_listener" \
    || ! grep -q 'AudioObjectAddPropertyListenerBlock(device, &address, DispatchQueue\.main, block)' <<< "$format_listener" \
    || ! grep -q 'DispatchQueue\.main\.async' <<< "$workspace_hop"; then
  echo "FAIL: a source of onInterrupted or onOutputGone no longer starts on the main queue"
  status=1
else
  echo "PASSED"
fi

echo "▶ zone header clicks go through its routing table"
# The logic suite proves ZoneHeaderHit; this proves the view reaches it from
# each area, with the box's tap last so the slider and the menu keep theirs.
zone_card=$(awk '/^private struct ZoneCard/ { f = 1 } f { print } f && /^}$/ { exit }' "$SRC/MainWindow.swift")
if [ "$(grep -c 'hit(\.' <<< "$zone_card")" -ne 5 ] \
    || ! grep -q 'Button { hit(\.chevron) }' <<< "$zone_card" \
    || ! grep -q 'Button { hit(\.zoneIcon) }' <<< "$zone_card" \
    || ! grep -q '\.exclusively(before: TapGesture()\.onEnded { hit(\.name) })' <<< "$zone_card" \
    || ! grep -q '\.onTapGesture { hit(\.count) }' <<< "$zone_card" \
    || ! grep -A1 -E '^        \.contentShape\(Rectangle\(\)\)$' <<< "$zone_card" \
         | grep -qE '^        \.onTapGesture \{ hit\(\.blank\) \}$' \
    || [ "$(grep -c 'toggleZone(' <<< "$zone_card")" -ne 1 ] \
    || ! grep -q 'case \.toggleZone: model\.actions\.toggleZone(zone\.id)' <<< "$zone_card"; then
  echo "FAIL: a zone header area no longer goes through ZoneHeaderHit, or something else switches the zone"
  status=1
else
  echo "PASSED"
fi

echo "▶ no AirPlay 2 switch in the AudioSync menu or the gear menu"
# The sender picks AirPlay 2 or AirPlay 1 per speaker, so neither menu offers a choice.
app_menu=$(awk '/static func make/ { f = 1 } f { print } f && /^    }$/ { exit }' "$SRC/MainMenu.swift")
gear_menu=$(awk '/^private enum GearMenu/ { f = 1 } f { print } f && /^}$/ { exit }' "$SRC/MainWindow.swift")
if [ -z "$app_menu" ] || [ -z "$gear_menu" ]; then
  echo "FAIL: MainMenu.make or GearMenu wasn't found"
  status=1
elif grep -nE 'airPlay2|AirPlay 2' <<< "$app_menu$gear_menu"; then
  echo "FAIL: a menu still offers the AirPlay 2 switch"
  status=1
else
  echo "PASSED"
fi

echo "▶ the phone row's note shows the PIN or password wait the window shows"
# covers: S223 (the logic suite proves rowNote's text for a code wait; this proves WebRemote passes the wait)
remote_rows=$(awk '/^    private func rows\(\)/ { f = 1 } f { print } f && /^    }$/ { exit }' "$SRC/WebRemote.swift")
if ! grep -q 'codeWait: s\.codeWait, name: s\.name' <<< "$remote_rows"; then
  echo "FAIL: WebRemote's rows() calls rowNote without the speaker's codeWait and name"
  status=1
else
  echo "PASSED"
fi

echo "▶ the phone's zones count a speaker another device uses as waiting"
# covers: S482, C152 (the logic suite proves the count; this proves the Cast rows and the phone's rows pass it on)
cast_rows=$(awk '/^    func castSnapshot\(\)/ { f = 1 } f { print } f && /^    }$/ { exit }' "$SRC/AppDelegate+Cast.swift")
if ! grep -q 'taken: castModel\.enabled == id && castModel\.taken' <<< "$cast_rows" \
  || ! grep -q 'taken: s\.taken,$' <<< "$remote_rows"; then
  echo "FAIL: castSnapshot() or WebRemote's rows() doesn't say that another device uses the speaker"
  status=1
else
  echo "PASSED"
fi

echo "▶ a TV that waits is asked by fresh sound, and an outage in silence leaves it alone, with no AirPlay sender too"
# covers: C141, C152, S482 (the logic suite proves the policy; this proves the app runs it while no AirPlay sender does)
cast_waits=$(awk '/^        case \.waiting\(let id/ { f = 1 } f { print } f && /^        }$/ { exit }' "$SRC/AppDelegate+Cast.swift")
sound_wait=$(awk '/^    func watchForSound\(\)/ { f = 1 } f { print } f && /^    }$/ { exit }' "$SRC/AppDelegate+Cast.swift")
native_failed=$(awk '/^    private func nativeSenderFailed\(\)/ { f = 1 } f { print } f && /^    }$/ { exit }' "$SRC/AppDelegate+NativeAirPlay.swift")
if ! grep -qE '^ +soundWait\?\.begin\(quietEnd: quietEnd, at: ' <<< "$cast_waits" \
  || ! grep -qE '^ +guard .*!nativeStarts\.isUp else \{ return \}$' <<< "$sound_wait" \
  || ! grep -q 'wait\.heard(self\.engine\.takeDemandPeak()' <<< "$sound_wait" \
  || ! grep -qE '^ +self\.castQuiet\(wait\.quiet\)$' <<< "$sound_wait" \
  || ! grep -qE '^ +if back, self\.castModel\.soundLasted\(\) \{ self\.castFollow\(\) \}$' <<< "$sound_wait" \
  || ! grep -qE '^ +watchForSound\(\)$' "$SRC/AppDelegate+Cast.swift" \
  || ! grep -A1 'nativeStarts\.senderFailed()' <<< "$native_failed" | grep -qE '^ +watchForSound\(\)$' \
  || [ "$(grep -cE 'soundWait\?\.setAsleep\((true|false), at: ' "$SRC/AppDelegate+AirPlay.swift")" -ne 2 ]; then
  echo "FAIL: with no AirPlay sender, nothing takes a waiting Cast speaker back"
  status=1
else
  echo "PASSED"
fi

echo "▶ a TV that gave no answer is asked on while music plays, and the policy holds it as playing once it answers"
# covers: S339, S482 (the logic suite proves when it is asked; this proves the app says when music plays and starts what a stop made room for)
cast_quiet=$(awk '/^    func castQuiet\(/ { f = 1 } f { print } f && /^    }$/ { exit }' "$SRC/AppDelegate+Cast.swift")
cast_sync=$(awk '/^    func syncCast\(\)/ { f = 1 } f { print } f && /^    }$/ { exit }' "$SRC/AppDelegate+Cast.swift")
cast_events=$(awk '/^    private func castEventsArrived\(/ { f = 1 } f { print } f && /^    }$/ { exit }' "$SRC/AppDelegate+Cast.swift")
if ! grep -qE '^ +castModel\.quiet = quiet$' <<< "$cast_quiet" \
  || ! grep -qE '^ +syncCast\(\)$' <<< "$cast_quiet" \
  || ! grep -A1 'castModel\.stopSent()' <<< "$cast_sync" | grep -qE '^ +syncCast\(\)' \
  || ! grep -qE '^ +if castModel\.away == nil \{ nativeAirPlay\?\.demandSwitchedOn\(CastID\.app\(id\)\) \}$' <<< "$cast_sync" \
  || ! grep -qE '^ +if case \.playing\(let id\) = outcome, id == away \{ nativeAirPlay\?\.demandSwitchedOn\(CastID\.app\(id\)\) \}$' <<< "$cast_events"; then
  echo "FAIL: a TV that comes back while the music goes on stays silent until the next new sound"
  status=1
else
  echo "PASSED"
fi

echo "▶ the core hears that a Cast session ended quiet, and the Cast sender when it may end so"
# covers: C141, S482 (the core suite proves the policy; this proves the app passes both on)
demand_taken=$(awk '/^    func demandTaken\(/ { f = 1 } f { print } f && /^    }$/ { exit }' "$SRC/NativeAirPlay.swift")
if ! grep -qE '^ +nativeAirPlay\?\.demandTaken\(CastID\.app\(id\), quietEnd: quietEnd\)$' <<< "$cast_waits" \
  || ! grep -qE '^ +if quietEnd \{ asc_airplay_demand_quiet_end\(handle, id\) \} else \{ asc_airplay_demand_taken\(handle, id\) \}$' <<< "$demand_taken" \
  || ! grep -qE '^ +let demandPlaying = asc_airplay_demand_playing\(handle\)$' "$SRC/NativeAirPlay.swift" \
  || ! grep -qE '^ +self\.onDemandPlaying\?\(demandPlaying\)$' "$SRC/NativeAirPlay.swift" \
  || ! grep -qE '^ +native\.onDemandPlaying = .*castQuiet\(!playing\)' "$SRC/AppDelegate+NativeAirPlay.swift" \
  || ! grep -qE '^ +castSender\?\.setQuiet\(quiet\)$' "$SRC/AppDelegate+Cast.swift"; then
  echo "FAIL: a Cast speaker that ended quiet after a sleep isn't started by the music that goes on"
  status=1
else
  echo "PASSED"
fi

echo "▶ a zone, a preset and Only This Speaker start a speaker that waits for another device"
# covers: S246, S482 (the logic suite proves Only This Speaker's plan; this proves each click acts on who yielded)
if [ "$(grep -E '^ +yielded: .*(taken|castModel\.yielded\(id\))' "$SRC/AppDelegate+Zones.swift" | grep -vc 'engine\.isRunning')" -ne 2 ] \
  || ! grep -q 'if !running || !member\.facts\.on || member\.yielded {' "$SRC/AppDelegate+Zones.swift" \
  || ! grep -q 'facts\.busy, yielded: .*\.yielded)' "$SRC/AppDelegate+Zones.swift" \
  || ! grep -q 'if !running || !state\.facts\.on || state\.yielded {' "$SRC/AppDelegate+Presets.swift"; then
  echo "FAIL: a click leaves a speaker that waits for another device as it is"
  status=1
else
  echo "PASSED"
fi

echo "▶ the whole system's switch marks its early stop as a rebuild"
# covers: S223 (the logic suite proves a stop marked so ends the stream; this proves switchToSystem marks it)
switch_system=$(awk '/^    private func switchToSystem/ { f = 1 } f { print } f && /^    }$/ { exit }' \
  "$SRC/AppDelegate+Engine.swift")
if [ "$(grep -c 'engine\.stop()' <<< "$switch_system")" -ne 1 ] \
    || ! grep -B1 -E '^ +engine\.stop\(\)$' <<< "$switch_system" | grep -qE '^ +midRebuild = true( |$)'; then
  echo "FAIL: switchToSystem stops the engine without setting midRebuild = true on the line before"
  status=1
else
  echo "PASSED"
fi

echo "▶ the Mac says whose address a Cast speaker is added at, and takes its keys back on Remove"
# The core's own tests cover what each call does; these prove the Mac makes them, in this order.
cast_add=$(awk '/^    private func addOnQueue/ { f = 1 } f { print } f && /^    }$/ { exit }' "$SRC/CastSender.swift")
cast_remove=$(awk '/^    func removeCastAddress/ { f = 1 } f { print } f && /^    }$/ { exit }' "$SRC/AppDelegate+Cast.swift")
# in_order <text> <string>...: each string is on a line after the one before it.
in_order() {
  local text=$1 last=0 at wanted
  shift
  for wanted in "$@"; do
    at=$(grep -nF -- "$wanted" <<< "$text" | head -n 1 | cut -d: -f1) || true
    if [ -z "$at" ] || [ "$at" -le "$last" ]; then return 1; fi
    last=$at
  done
}
if ! in_order "$cast_add" 'if let from = offsetFrom { _ = asc_cast_expect_device(handle, target, from) }' \
    'guard asc_cast_add_device(handle, target) else' \
    || ! in_order "$cast_remove" 'let manualIDs = castModel.manualSenderIDs(of: id)' 'castModel.removeManual(id)' \
    'castSender?.clearDeviceKeys(manualIDs)' 'for manualID in manualIDs { castSender?.removeDevice(manualID) }'; then
  echo "FAIL: addOnQueue no longer names the expected device before the add, or removeCastAddress no longer clears the keys and removes every address"
  status=1
else
  echo "PASSED"
fi

echo "▶ cargo lookup (Tests/cargolookuptest.sh)"
Tests/cargolookuptest.sh || status=1

echo "▶ Python lookup (Tests/pythonpicktest.sh)"
Tests/pythonpicktest.sh || status=1

echo "▶ install script (Tests/installtest.sh)"
Tests/installtest.sh || status=1

echo "▶ AppImage entry point (Tests/appruntest.sh)"
Tests/appruntest.sh || status=1

echo "▶ libraries the Linux packages name (Tests/linuxdepstest.sh)"
Tests/linuxdepstest.sh || status=1

echo "▶ Linux package removal (Tests/removaltest.sh)"
Tests/removaltest.sh || status=1

echo "▶ shellcheck runner (Tests/shellchecktest.sh)"
Tests/shellchecktest.sh || status=1

echo "▶ disk image detach (Tests/dmgdetachtest.sh)"
Tests/dmgdetachtest.sh || status=1

echo "▶ appcast signing choice (Tests/signappcasttest.sh)"
Tests/signappcasttest.sh || status=1

echo "▶ updater words (Tests/updatertexttest.sh)"
Tests/updatertexttest.sh || status=1

echo "▶ Hardened Runtime for every signing identity (Tests/hardenedruntimetest.sh)"
Tests/hardenedruntimetest.sh || status=1

echo "▶ install folder outside the build's staging folder (Tests/buildstagetest.sh)"
Tests/buildstagetest.sh || status=1

if [ "$macos" = 0 ]; then
  # shellcheck source=scripts/cargo_path.sh disable=SC1091
  source scripts/cargo_path.sh
  case "$(uname -s)" in
    MINGW* | MSYS* | CYGWIN*)
      # Same shared target and touch as scripts/pc_test.sh, so worktrees don't each fill the disk.
      main=$(dirname "$(git rev-parse --path-format=absolute --git-common-dir)")
      export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$main/windows/target}"
      export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-6}"
      export CARGO_INCREMENTAL=0
      git ls-files -z desktop core airplay cast remote | xargs -0 touch
      ;;
  esac
  for crate in core airplay cast remote desktop; do
    echo "▶ $crate crate (cargo test)"
    (cd "$crate" && cargo test --locked --quiet) || status=1
  done
  echo "SKIP: Rust core library (scripts/build_core.sh) needs macOS (xcrun)"
  echo "SKIP: logic and core suites need macOS (swiftc and the core library)"
  echo "SKIP: soak rules and soak harness need macOS (swiftc)"
  if [ "${1:-}" = "--hardware" ]; then
    echo "SKIP: engine test needs macOS (Core Audio output devices)"
  fi
  finished=1
  exit $status
fi

echo "▶ Rust core (scripts/build_core.sh)"
if scripts/build_core.sh > "$OUT/core.log" 2>&1; then
  echo "▶ logic"
  # The local delay model (LocalDelay.swift) and the device volume hint
  # (DeviceVolume.swift) ask the core, and the texts (Localization.swift)
  # name the capture's and the engine's start errors, which bring the
  # engine's parts along (SyncEngine.swift with StreamEngine's StartError): the
  # logic suite links the core too.
  # Unoptimized: its -O compile was most of the macOS CI job, and no logic check relies on the optimizer.
  logic_start=$SECONDS
  SWIFT_OPT=-Onone build logic Tests/logictest.swift "${APP_PARTS[@]}" "${ENGINE_PARTS[@]}" -- "${CORE[@]}"
  echo "logic compile: $((SECONDS - logic_start)) s"
  "$OUT/logic/run" || status=1
  echo "▶ core (the app's wrappers of the core)"
  build core Tests/coretest.swift "${ENGINE_PARTS[@]}" AudioDevices.swift -- "${CORE[@]}"
  "$OUT/core/run" || status=1
else
  tail -n 20 "$OUT/core.log"
  echo "❌ the Rust core did not build, so the suites that link it (logic, core) can't run"
  status=1
fi

echo "▶ soak rules (the harness's memory check on recorded series)"
build soakrules Tests/soakrulestest.swift -- Tests/soakrules.swift
"$OUT/soakrules/run" || status=1

echo "▶ soak harness (compile only; Tests/soak.sh and Tests/bench.sh run it)"
Tests/build-harness.sh "$OUT/soaktest" || status=1

if [ "${1:-}" = "--hardware" ]; then
  echo "▶ engine (real output devices, silent)"
  build engine Tests/enginetest.swift "${APP_PARTS[@]}" "${ENGINE_PARTS[@]}" -- "${CORE[@]}"
  "$OUT/engine/run" || status=1
fi

finished=1
exit $status
