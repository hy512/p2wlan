#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# The Flutter app that owns `android/app/src/main/jniLibs` defaults to the
# production client; experimental app copies pass P2WLAN_APP_ROOT so the freshly
# built libraries land in their own packaging directory instead of the main app.
app_root="${P2WLAN_APP_ROOT:-$repo_root/apps/flutter_client}"
host_os="$(uname -s)"

# Windows builds run under Git for Windows (MSYS), not WSL.  Paths that reach
# this script from Windows arrive in Windows form, so normalize them before any
# POSIX tool touches them.
to_posix_path() {
  case "$host_os" in
    MINGW*|MSYS*|CYGWIN*) cygpath -u "$1" 2>/dev/null || printf '%s\n' "$1" ;;
    *) printf '%s\n' "$1" ;;
  esac
}

ndk_root="${ANDROID_NDK_HOME:-${ANDROID_NDK_ROOT:-}}"

if [[ -z "$ndk_root" ]]; then
  sdk_root="${ANDROID_SDK_ROOT:-${ANDROID_HOME:-}}"
  if [[ -z "$sdk_root" && -f "$app_root/android/local.properties" ]]; then
    # local.properties is a Java properties file: backslashes arrive doubled.
    sdk_root="$(sed -n 's/^sdk\.dir=//p' "$app_root/android/local.properties" \
      | head -n 1 \
      | sed 's/\\\\/\\/g')"
  fi
  sdk_root="$(to_posix_path "$sdk_root")"
  if [[ -n "$sdk_root" && -d "$sdk_root/ndk" ]]; then
    ndk_root="$(find "$sdk_root/ndk" -mindepth 1 -maxdepth 1 -type d | sort | tail -n 1)"
  fi
fi

if [[ -z "$ndk_root" || ! -d "$ndk_root" ]]; then
  echo "Android NDK not found. Set ANDROID_NDK_HOME (or ANDROID_SDK_ROOT)." >&2
  exit 1
fi

case "$host_os" in
  Darwin)
    if [[ -d "$ndk_root/toolchains/llvm/prebuilt/darwin-arm64" ]]; then
      host_tag="darwin-arm64"
    else
      host_tag="darwin-x86_64"
    fi
    ;;
  Linux) host_tag="linux-x86_64" ;;
  # Git for Windows ships the same NDK host toolchain; the wrappers just carry
  # a .cmd sibling that native rustc can execute.
  MINGW*|MSYS*|CYGWIN*) host_tag="windows-x86_64" ;;
  *) echo "Unsupported build host: $host_os" >&2; exit 1 ;;
esac

llvm_bin="$ndk_root/toolchains/llvm/prebuilt/$host_tag/bin"
if [[ ! -x "$llvm_bin/llvm-ar" ]]; then
  echo "Android NDK LLVM toolchain not found at $llvm_bin" >&2
  exit 1
fi

build_native() {
  local target="$1"
  local abi="$2"
  local clang="$3"
  local required="${4:-false}"
  local target_key
  local cargo_target_key
  target_key="${target//-/_}"
  cargo_target_key="$(printf '%s' "$target_key" | tr '[:lower:]' '[:upper:]')"

  if ! rustup target list --installed | grep -Fxq "$target"; then
    if [[ "$required" == "true" ]]; then
      echo "Required Android Rust target is missing: $target (install it with: rustup target add $target)" >&2
      exit 1
    fi
    echo "Skipping Android Rust target $target (install it with: rustup target add $target)" >&2
    return 0
  fi
  local compiler="$llvm_bin/$clang"
  local linker="$compiler"
  case "$host_os" in
    MINGW*|MSYS*|CYGWIN*)
      # Native rustc cannot execute the extensionless POSIX wrapper (it fails
      # with "not a valid Win32 application"), so the final link goes through
      # the same NDK clang reached by its .cmd launcher. Batch launchers carry
      # no POSIX execute bit, hence the plain existence test.
      if [[ -f "$compiler.cmd" ]]; then
        linker="$compiler.cmd"
      fi
      ;;
  esac

  if [[ ! -x "$compiler" ]]; then
    if [[ "$required" != "true" ]]; then
      echo "Skipping Android ABI $abi (compiler missing: $compiler)" >&2
      return 0
    fi
    echo "Android compiler missing: $compiler" >&2
    exit 1
  fi

  local linker_var="CARGO_TARGET_${cargo_target_key}_LINKER"
  export "$linker_var=$linker"
  export "CC_${target_key}=$compiler"
  export "CXX_${target_key}=$llvm_bin/${clang/clang/clang++}"
  export "AR_${target_key}=$llvm_bin/llvm-ar"
  cargo build --manifest-path "$repo_root/Cargo.toml" \
    -p p2wlan-android-native --release --target "$target"

  mkdir -p "$app_root/android/app/src/main/jniLibs/$abi"
  cp "$repo_root/target/$target/release/libp2wlan_android.so" \
    "$app_root/android/app/src/main/jniLibs/$abi/libp2wlan_android.so"
}

requested_abis="${P2WLAN_ANDROID_ABIS:-all}"
abi_enabled() {
  local requested="$1"
  if [[ "$requested_abis" == "all" ]]; then
    return 0
  fi
  local candidate
  IFS=', ' read -r -a selected_abis <<< "$requested_abis"
  for candidate in "${selected_abis[@]}"; do
    if [[ "$candidate" == "$requested" ]]; then
      return 0
    fi
  done
  return 1
}

# Gradle does not consistently filter raw `jniLibs` directories when the
# source contains stale ABIs from an earlier build. Remove only the generated
# P2WLAN library for ABIs excluded by this invocation; this keeps a local
# arm64 release from silently shipping old emulator/32-bit copies.
if [[ "$requested_abis" != "all" ]]; then
  for abi in arm64-v8a armeabi-v7a x86_64 x86; do
    if ! abi_enabled "$abi"; then
      rm -f "$app_root/android/app/src/main/jniLibs/$abi/libp2wlan_android.so"
      rmdir "$app_root/android/app/src/main/jniLibs/$abi" 2>/dev/null || true
    fi
  done
fi

build_native_if_enabled() {
  local abi="$2"
  if abi_enabled "$abi"; then
    build_native "$@"
  else
    echo "Skipping Android ABI $abi (P2WLAN_ANDROID_ABIS=$requested_abis)"
  fi
}

# Keep the app useful on the common 64-bit Android devices and emulators. ABI
# directories are generated only when their Rust target is installed, so a
# local arm64-only toolchain can still build an arm64 APK.
build_native_if_enabled "aarch64-linux-android" "arm64-v8a" "aarch64-linux-android23-clang" true
build_native_if_enabled "x86_64-linux-android" "x86_64" "x86_64-linux-android23-clang"
build_native_if_enabled "armv7-linux-androideabi" "armeabi-v7a" "armv7a-linux-androideabi23-clang"
build_native_if_enabled "i686-linux-android" "x86" "i686-linux-android23-clang"
