#!/bin/bash
# build.sh <app> <StopProbe.swift>: builds the checkout it is started in, with the
# probe beside the sources, as <app> and <app>.dSYM. Only for a throwaway CI Mac.
set -euo pipefail
APP=$1
PROBE=$2

git log -1 --format='%H %s'
scripts/build_core.sh
cp "$PROBE" Sources/AudioSync/StopProbe.swift
python3 "${PROBE%/*}/marks.py"
sed -i '' 's/^launchApp.run()$/MainActor.assumeIsolated { StopProbe.start(launchDelegate) }; launchApp.run()/' Sources/AudioSync/main.swift
# Metal ends the app on this machine: no window opens, as at a login start, and
# what asks for Metal is left out or drawn by the processor. Drawing code only.
sed -i '' 's/Bool { !loginItemLaunch }/Bool { false }/' Sources/AudioSync/AppLifecycle.swift
sed -i '' 's/^ *\.drawingGroup()$//' Sources/AudioSync/MenuBar.swift
sed -i '' 's/CIContext()/CIContext(options: [.useSoftwareRenderer: true])/' Sources/AudioSync/NowPlaying.swift Sources/AudioSync/WebRemoteWindow.swift
git diff -U0 -- Sources
grep -n 'StopProbe.start' Sources/AudioSync/main.swift
if grep -rnE 'Bool \{ !loginItemLaunch \}|^ *\.drawingGroup\(\)|CIContext\(\)' Sources/AudioSync; then
  echo "one of the drawing edits missed"
  exit 1
fi
swift build -c release
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Frameworks"
cp Info.plist "$APP/Contents/Info.plist"
cp .build/release/AudioSync "$APP/Contents/MacOS/AudioSync"
ditto .build/release/Sparkle.framework "$APP/Contents/Frameworks/Sparkle.framework"
dsymutil .build/release/AudioSync -o "$APP.dSYM"
codesign --force --deep --sign - "$APP"
