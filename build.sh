#!/bin/zsh
set -euo pipefail
cd "${0:A:h}"
export MACOSX_DEPLOYMENT_TARGET=14.2
if [[ -z "${SDKROOT:-}" && -d /Applications/Xcode.app/Contents/Developer ]]; then
  export SDKROOT="$(DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer xcrun --sdk macosx --show-sdk-path)"
fi
cargo build --release --locked
bundle="$PWD/target/bundle/Meeting Recorder.app"
install_path="$HOME/Applications/Meeting Recorder.app"
mkdir -p "$bundle/Contents/MacOS" "$bundle/Contents/Resources"
cp icons/icon.icns "$bundle/Contents/Resources/"
cp target/release/MeetingRecorder "$bundle/Contents/MacOS/MeetingRecorder"
cp Info.plist "$bundle/Contents/Info.plist"
codesign --force --sign - --identifier local.denis.meetingrecorder "$bundle"
codesign --verify --strict "$bundle"
if pgrep -f "^${install_path}/Contents/MacOS/MeetingRecorder$" >/dev/null; then
  print -u2 "Сборка готова: $bundle. Закройте Meeting Recorder и повторите ./build.sh для установки."
  exit 1
fi
mkdir -p "$HOME/Applications"
ditto "$bundle" "$install_path"
codesign --verify --strict "$install_path"
print "Готово: $install_path"
