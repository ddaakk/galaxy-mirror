#!/bin/bash
# Galaxy Mirror.app을 만들어 ~/Applications에 설치한다. 로컬 SDK의 adb를 앱에 넣는다(개인용).
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
ADB="${ADB:-${ANDROID_HOME:-$HOME/Library/Android/sdk}/platform-tools/adb}"
[ -x "$ADB" ] || { echo "adb가 없습니다: $ADB (ADB=경로 로 지정)" >&2; exit 1; }
cargo build --release
APP="dist/Galaxy Mirror.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp target/release/galaxy-mirror "$APP/Contents/MacOS/"
cp "$ADB" "$APP/Contents/Resources/adb"
cp assets/scrcpy-LICENSE "$APP/Contents/Resources/"
cat > "$APP/Contents/Info.plist" <<'P'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>local.galaxy-mirror</string>
<key>CFBundleName</key><string>Galaxy Mirror</string>
<key>CFBundleExecutable</key><string>galaxy-mirror</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>0.1.0</string>
<key>CFBundleVersion</key><string>1</string>
<key>LSMinimumSystemVersion</key><string>14.0</string>
<key>NSHighResolutionCapable</key><true/>
<key>NSLocalNetworkUsageDescription</key><string>같은 Wi-Fi의 갤럭시를 찾아 화면을 연결합니다.</string>
<key>NSBonjourServices</key><array><string>_adb-tls-pairing._tcp</string><string>_adb-tls-connect._tcp</string></array>
</dict></plist>
P
codesign --force --sign - "$APP/Contents/Resources/adb"
codesign --force --sign - "$APP"
codesign --verify --strict "$APP"
# 같은 앱이 두 곳에 있으면 검색에 겹쳐 나오므로 복사하지 않고 옮긴다.
DEST="$HOME/Applications/Galaxy Mirror.app"
mkdir -p "$HOME/Applications"
rm -rf "$DEST"
mv "$APP" "$DEST"
echo "완성: $DEST"
