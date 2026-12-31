#!/bin/bash
# AppIcon.java를 고쳤을 때만 실행한다. JDK와 Android SDK(platforms, build-tools)가 필요하다.
set -euo pipefail
cd "$(dirname "$0")"
SDK="${ANDROID_HOME:-$HOME/Library/Android/sdk}"
JAR="$(ls -d "$SDK"/platforms/android-*/android.jar | sort -V | tail -1)"
D8="$(ls -d "$SDK"/build-tools/*/d8 | sort -V | tail -1)"
OUT="$(mktemp -d)"
trap 'rm -rf "$OUT"' EXIT
javac --release 11 -nowarn -cp "$JAR" -d "$OUT" AppIcon.java
"$D8" --release --min-api 30 --lib "$JAR" --output "$OUT" "$OUT/AppIcon.class"
cp "$OUT/classes.dex" ../assets/app-icon.dex
