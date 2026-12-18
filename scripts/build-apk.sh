#!/usr/bin/env bash
# Build the VirtualThere Android server APK.
#
#   scripts/build-apk.sh
#
# 1. cargo-ndk builds libvirtualthere.so (crates/vt-android) for arm64-v8a, armeabi-v7a, x86_64
#    into android/app/src/main/jniLibs.
# 2. Gradle builds a release APK signed with a locally generated keystore
#    (android/signing/, git-ignored, created on first run and reused afterwards).
# 3. The APK is copied to dist/virtualthere-server.apk and inspected.
#
# Needs: cargo + cargo-ndk, the Rust targets aarch64-linux-android armv7-linux-androideabi
# x86_64-linux-android, the Android SDK (platform 34, build-tools 34.0.0, NDK 27.2.12479018),
# a JDK 17+. Overridable: ANDROID_HOME, ANDROID_NDK_HOME, SKIP_NATIVE=1 (reuse existing .so).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

export PATH="$HOME/.cargo/bin:$PATH"
export ANDROID_HOME="${ANDROID_HOME:-$HOME/android-sdk}"
NDK_VERSION="27.2.12479018"
export ANDROID_NDK_HOME="${ANDROID_NDK_HOME:-$ANDROID_HOME/ndk/$NDK_VERSION}"
BUILD_TOOLS="${ANDROID_BUILD_TOOLS:-$ANDROID_HOME/build-tools/34.0.0}"
MIN_SDK=24

JNI_DIR="android/app/src/main/jniLibs"
SIGN_DIR="android/signing"
KEYSTORE="$SIGN_DIR/virtualthere-release.jks"
KEYPROPS="$SIGN_DIR/keystore.properties"
OUT_APK="dist/virtualthere-server.apk"

die() { echo "build-apk: $*" >&2; exit 1; }

[ -d "$ANDROID_HOME" ] || die "ANDROID_HOME ($ANDROID_HOME) not found"
[ -d "$ANDROID_NDK_HOME" ] || die "NDK not found at $ANDROID_NDK_HOME"
command -v cargo >/dev/null || die "cargo not found"
cargo ndk --version >/dev/null 2>&1 || die "cargo-ndk not installed (cargo install cargo-ndk)"
command -v keytool >/dev/null || die "keytool (JDK) not found"

# ---- 1. native library -------------------------------------------------------------------
if [ "${SKIP_NATIVE:-0}" != "1" ]; then
  echo "==> building libvirtualthere.so for arm64-v8a, armeabi-v7a, x86_64"
  rm -rf "$JNI_DIR"
  cargo ndk -t arm64-v8a -t armeabi-v7a -t x86_64 --platform "$MIN_SDK" \
    -o "$JNI_DIR" build -p vt-android --release
fi
for abi in arm64-v8a armeabi-v7a x86_64; do
  [ -f "$JNI_DIR/$abi/libvirtualthere.so" ] || die "missing $JNI_DIR/$abi/libvirtualthere.so"
done

# ---- 2. signing key (local, never committed) --------------------------------------------
mkdir -p "$SIGN_DIR"
if [ ! -f "$KEYSTORE" ] || [ ! -f "$KEYPROPS" ]; then
  echo "==> generating a local release keystore in $SIGN_DIR (keep it: updates must use the same key)"
  rm -f "$KEYSTORE" "$KEYPROPS"
  PASS="$(head -c 24 /dev/urandom | base64 | tr -dc 'A-Za-z0-9' | head -c 24)"
  keytool -genkeypair -keystore "$KEYSTORE" -storetype PKCS12 -alias virtualthere \
    -keyalg RSA -keysize 2048 -validity 10000 \
    -storepass "$PASS" -keypass "$PASS" \
    -dname "CN=VirtualThere, O=VirtualThere" >/dev/null
  umask 077
  cat > "$KEYPROPS" <<PROPS
storePassword=$PASS
keyPassword=$PASS
keyAlias=virtualthere
PROPS
  chmod 600 "$KEYPROPS" "$KEYSTORE"
fi
prop() { grep "^$1=" "$ROOT/$KEYPROPS" | cut -d= -f2-; }

# ---- 3. APK ----------------------------------------------------------------------------------
echo "==> gradle assembleRelease"
(
  cd android
  ./gradlew --no-daemon -q :app:assembleRelease \
    -Pvt.keystore="$ROOT/$KEYSTORE" \
    -Pvt.storepass="$(prop storePassword)" \
    -Pvt.keyalias="$(prop keyAlias)" \
    -Pvt.keypass="$(prop keyPassword)"
)
APK="android/app/build/outputs/apk/release/app-release.apk"
[ -f "$APK" ] || die "gradle did not produce $APK"
mkdir -p dist
cp "$APK" "$OUT_APK"

# ---- 4. report ------------------------------------------------------------------------------
echo "==> $OUT_APK ($(du -h "$OUT_APK" | cut -f1))"
if [ -x "$BUILD_TOOLS/apksigner" ]; then
  "$BUILD_TOOLS/apksigner" verify --verbose --print-certs "$OUT_APK" | grep -E "Verifies|Verified using|certificate DN" || true
fi
echo "ABIs in the APK:"
unzip -l "$OUT_APK" | awk '/lib\/.*\.so/ {print "  " $4}'
if [ -x "$BUILD_TOOLS/aapt2" ]; then
  "$BUILD_TOOLS/aapt2" dump badging "$OUT_APK" | grep -E "^(package|sdkVersion|targetSdkVersion|native-code|uses-feature|uses-permission)" || true
fi
