#!/usr/bin/env bash
# build-embedded-apk.sh -- build the self-contained (embedded) debug APK.
#
# Purpose
# -------
# Produces an APK that runs on a phone with no PC/server next to it:
# the Rust host native library and the WASM plugins ship *inside* the
# APK and are extracted to the app-private filesDir on first launch
# (extraction itself is done by the Kotlin side / EmbeddedHost).
#
# What this script does (idempotent; safe to re-run):
#   1. Builds crates/host-android for aarch64-linux-android (release)
#      -> target/aarch64-linux-android/release/libhost_android.so
#      (cargo names cdylib outputs lib<crate_name_with_underscores>.so;
#       package `host-android` -> `libhost_android.so`).
#   2. Builds (or reuses) the WASM plugins zenproxy, store-woo, agent
#      for wasm32-wasip1 (release). Only when the .wasm artifact is
#      missing or older than its sources -- cargo itself decides, and
#      an existing artifact is reused as-is (documented fast path).
#   3. Stages the native library into the standard Gradle location
#      app/src/main/jniLibs/arm64-v8a/libhost_android.so
#      so AGP packages it as lib/arm64-v8a/libhost_android.so in the APK
#      (the name System.loadLibrary("host_android") looks up).
#   4. Stages each plugin under
#        app/src/main/assets/plugins/<id>/plugin.toml
#        app/src/main/assets/plugins/<id>/plugin.wasm
#      i.e. APK path assets/plugins/<id>/plugin.toml + plugin.wasm.
#      On first launch the app extracts assets/plugins/** to
#      <filesDir>/plugins/<id>/, which is exactly the layout the Rust
#      host expects: it discovers <plugins_dir>/<id>/plugin.toml and
#      loads <id>/plugin.wasm first, falling back to the cargo artifact
#      name (id with '-' -> '_') -- see crates/host/src/main.rs
#      plugin_wasm_path() and serve.rs WasmBridge::load().
#      The staging filename is always plugin.wasm (not e.g.
#      store_woo.wasm) so a single discovery rule works for all plugins.
#   5. Runs ./gradlew :app:assembleDebug (plus :app:testDebugUnitTest
#      when EMBEDDED_RUN_UNIT_TESTS=1).
#
# Location choice
# ---------------
# This script lives in apps/android-kotlin/scripts/ (next to gradlew)
# rather than at the repository root: everything it stages lands inside
# the Android app module, and the Gradle invocation is relative to
# app/src. It still derives the repo root from its own path, so it can
# be invoked from anywhere as
#   apps/android-kotlin/scripts/build-embedded-apk.sh
# and it never hardcodes an absolute developer-specific path.
#
# Environment
# -----------
#   ANDROID_HOME / ANDROID_SDK_ROOT   Android SDK (contains the NDK).
#   ANDROID_NDK_HOME / NDK_HOME       Android NDK (used for the
#                                     aarch64-linux-android linker).
#   EMBEDDED_SKIP_CARGO=1             reuse existing cargo artifacts
#                                     (fails if they are missing).
#   EMBEDDED_SKIP_GRADLE=1            stage only; do not run Gradle.
#   EMBEDDED_RUN_UNIT_TESTS=1         also run :app:testDebugUnitTest.
#   EMBEDDED_PLUGINS="zenproxy store-woo agent hello-tool model-openai mcp mcp-server tool-fs tool-logs tool-shell tool-system"
#                                     override the plugin list. Each
#                                     entry is "<package>:<dir>:<id>"
#                                     or just "<package>" (dir/id are
#                                     derived; see PLUGIN_SPECS below).
#
# Prerequisites: cargo + rustup targets wasm32-wasip1 and
# aarch64-linux-android, JDK 17, Android SDK platform/build-tools and
# an NDK. On failure the script exits non-zero with the failing step
# in the message; nothing is silently half-staged (staging dirs are
# rebuilt from scratch into a temp dir and only swapped in on success
# for the assets tree -- jniLibs is a single-file copy).
set -euo pipefail

# ---------------------------------------------------------------- paths
SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
# apps/android-kotlin/scripts/ -> repo root is three levels up.
REPO_ROOT="$(cd -- "$SCRIPT_DIR/../../.." && pwd)"
ANDROID_DIR="$REPO_ROOT/apps/android-kotlin"
APP_DIR="$ANDROID_DIR/app"
MAIN_DIR="$APP_DIR/src/main"
ASSETS_PLUGINS_DIR="$MAIN_DIR/assets/plugins"
JNILIBS_ARM64_DIR="$MAIN_DIR/jniLibs/arm64-v8a"
WORKSPACE_TARGET="$REPO_ROOT/target"

HOST_PACKAGE="${EMBEDDED_HOST_PACKAGE:-host-android}"
HOST_TARGET="${EMBEDDED_HOST_TARGET:-aarch64-linux-android}"
WASM_TARGET="${EMBEDDED_WASM_TARGET:-wasm32-wasip1}"
PROFILE="${EMBEDDED_PROFILE:-release}"

log() { printf '[build-embedded-apk] %s\n' "$*"; }
die() { printf '[build-embedded-apk] ERROR: %s\n' "$*" >&2; exit 1; }

command -v cargo >/dev/null 2>&1 || die "cargo not found on PATH (install Rust/rustup first)"

# ------------------------------------------------------------- plugins
# Default embedded set. Package names verified against each
# plugins/<dir>/Cargo.toml [package].name; ids against plugin.toml.
#   zenproxy   pkg=zenproxy    dir=plugins/zenproxy   id=zenproxy
#     artifact: zenproxy.wasm  (cdylib, wasm32-wasip1)
#   store-woo  pkg=store-woo   dir=plugins/store-woo  id=store-woo
#     artifact: store_woo.wasm ('-' -> '_' in the file name)
#   agent      pkg=agent       dir=plugins/agent      id=agent
#     artifact: agent.wasm (cdylib; plugin.toml exists and matches)
#   hello-tool/model-openai/mcp/mcp-server/tool-* : every remaining
#     cdylib WASM plugin under plugins/ (verified 2026-12-27).
# storage-sqlite is excluded: native sidecar, not wasm (see below).
# Full project set: every WASM (cdylib) plugin in plugins/ is embedded.
# storage-sqlite is deliberately excluded: it is a native sidecar binary
# ([sidecar] in its manifest), not a wasm32 module, and the embedded host
# uses the built-in JSONL storage instead. mcp-server is included even
# though it is not a workspace member (its dir builds standalone).
if [ -n "${EMBEDDED_PLUGINS:-}" ]; then
  # shellcheck disable=SC2206
  PLUGIN_SPECS=($EMBEDDED_PLUGINS)
else
  PLUGIN_SPECS=(
    "zenproxy:plugins/zenproxy:zenproxy"
    "store-woo:plugins/store-woo:store-woo"
    "agent:plugins/agent:agent"
    "hello-tool:plugins/hello-tool:hello"
    "model-openai:plugins/model-openai:model-openai"
    "mcp:plugins/mcp:mcp"
    "mcp-server:plugins/mcp-server:mcp-server"
    "tool-fs:plugins/tool-fs:tool-fs"
    "tool-logs:plugins/tool-logs:tool-logs"
    "tool-shell:plugins/tool-shell:tool-shell"
    "tool-system:plugins/tool-system:tool-system"
  )
fi

# --------------------------------------------------------- NDK linker
# cargo needs a linker for aarch64-linux-android unless the repo or
# user config already sets one. Resolve the NDK clang when the usual
# env vars point at one; never override an explicit user setting.
setup_android_linker() {
  if [ -n "${CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER:-}" ]; then
    log "using existing CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=$CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER"
    return 0
  fi
  local ndk="${ANDROID_NDK_HOME:-${NDK_HOME:-}}"
  if [ -z "$ndk" ]; then
    local sdk="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-}}"
    if [ -n "$sdk" ] && [ -d "$sdk/ndk" ]; then
      ndk="$(ls -d "$sdk"/ndk/*/ 2>/dev/null | sort -V | tail -n 1 | sed 's:/*$::')"
    fi
  fi
  if [ -n "$ndk" ] && [ -f "$ndk/toolchains/llvm/prebuilt/linux-x86_64/bin/aarch64-linux-android26-clang" ]; then
    export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$ndk/toolchains/llvm/prebuilt/linux-x86_64/bin/aarch64-linux-android26-clang"
    export ANDROID_NDK_HOME="$ndk"
    log "ANDROID_NDK_HOME=$ndk"
  else
    log "WARNING: no NDK clang found; relying on repo/user cargo linker config (set ANDROID_NDK_HOME)"
  fi
}
setup_android_linker

# ------------------------------------------------------------- builds
# Per-plugin cargo target dirs: every plugins/<dir>/.cargo/config.toml
# sets target-dir = "target", so artifacts land in
# plugins/<dir>/target/<target>/<profile>/ -- NOT in the workspace
# target dir -- unless built from the workspace root with an explicit
# --target-dir. We build each plugin from its own directory (matching
# the existing CI `test` job) and also accept the workspace fallback.
plugin_wasm_artifact() {
  # $1 = plugin dir (relative to repo root), $2 = id
  local dir="$1" id="$2"
  local artifact="${id//-/_}.wasm"
  local candidates=(
    "$REPO_ROOT/$dir/target/$WASM_TARGET/$PROFILE/$artifact"
    "$WORKSPACE_TARGET/$WASM_TARGET/$PROFILE/$artifact"
  )
  local c
  for c in "${candidates[@]}"; do
    if [ -f "$c" ]; then printf '%s\n' "$c"; return 0; fi
  done
  return 1
}

build_host_android() {
  local so="$WORKSPACE_TARGET/$HOST_TARGET/$PROFILE/libhost_android.so"
  if [ "${EMBEDDED_SKIP_CARGO:-0}" = "1" ]; then
    [ -f "$so" ] || die "EMBEDDED_SKIP_CARGO=1 but $so is missing; build host-android first"
    log "reuse existing $so"
    return 0
  fi
  log "building $HOST_PACKAGE for $HOST_TARGET ($PROFILE)"
  # rustup is expected to have the target; try to add it when absent
  # (no-op offline when already installed).
  rustup target add "$HOST_TARGET" >/dev/null 2>&1 || true
  (cd "$REPO_ROOT" && cargo build -p "$HOST_PACKAGE" --target "$HOST_TARGET" --release)
  [ -f "$so" ] || die "expected $so after cargo build -p $HOST_PACKAGE (check [lib] crate-type includes cdylib)"
  log "built $so"
}

build_plugins() {
  local spec pkg dir id
  for spec in "${PLUGIN_SPECS[@]}"; do
    IFS=':' read -r pkg dir id <<<"$spec"
    # A bare package name (no ':') derives dir/id from the package.
    if [ -z "${dir:-}" ]; then dir="plugins/$pkg"; fi
    if [ -z "${id:-}" ]; then id="$pkg"; fi
    [ -f "$REPO_ROOT/$dir/plugin.toml" ] || die "plugin $pkg: missing $dir/plugin.toml"
    local artifact=""
    artifact="$(plugin_wasm_artifact "$dir" "$id" || true)"
    if [ -n "$artifact" ] && [ "${EMBEDDED_SKIP_CARGO:-0}" = "1" ]; then
      log "plugin $id: reuse existing $artifact"
      continue
    fi
    if [ -n "$artifact" ]; then
      log "plugin $id: artifact present ($artifact); cargo will reuse/rebuild as needed"
    else
      log "plugin $id: no wasm artifact yet; building $pkg for $WASM_TARGET"
    fi
    rustup target add "$WASM_TARGET" >/dev/null 2>&1 || true
    # Build from the plugin dir so its .cargo/config.toml target-dir
    # applies, exactly like the CI `test` job does.
    (cd "$REPO_ROOT/$dir" && cargo build -p "$pkg" --release --target "$WASM_TARGET")
  done
}

# ------------------------------------------------------------ staging
# Assets are staged into a temp dir first, then swapped in, so a
# failed build never leaves a half-populated assets/plugins tree.
stage_assets() {
  local tmp
  tmp="$(mktemp -d "${TMPDIR:-/tmp}/embedded-apk-assets.XXXXXX")"
  # shellcheck disable=SC2064
  trap "rm -rf -- '$tmp'" EXIT
  local spec pkg dir id wasm destdir
  for spec in "${PLUGIN_SPECS[@]}"; do
    IFS=':' read -r pkg dir id <<<"$spec"
    if [ -z "${dir:-}" ]; then dir="plugins/$pkg"; fi
    if [ -z "${id:-}" ]; then id="$pkg"; fi
    wasm="$(plugin_wasm_artifact "$dir" "$id")" \
      || die "plugin $id: no $WASM_TARGET wasm found under $dir/target or $WORKSPACE_TARGET (build failed or EMBEDDED_SKIP_CARGO=1 with no artifact)"
    destdir="$tmp/plugins/$id"
    mkdir -p "$destdir"
    cp "$REPO_ROOT/$dir/plugin.toml" "$destdir/plugin.toml"
    cp "$wasm" "$destdir/plugin.wasm"
    log "staged assets/plugins/$id/{plugin.toml,plugin.wasm} (from $wasm)"
  done
  # Sanity: every staged plugin must carry both files.
  local d
  for d in "$tmp"/plugins/*/; do
    [ -f "$d/plugin.toml" ] && [ -f "$d/plugin.wasm" ] \
      || die "staging incomplete at $d"
  done
  mkdir -p "$MAIN_DIR/assets"
  rm -rf "$ASSETS_PLUGINS_DIR"
  mv "$tmp/plugins" "$ASSETS_PLUGINS_DIR"
  rm -rf "$tmp"
  trap - EXIT
  log "assets staged at $ASSETS_PLUGINS_DIR"
}

stage_native_lib() {
  local so="$WORKSPACE_TARGET/$HOST_TARGET/$PROFILE/libhost_android.so"
  [ -f "$so" ] || die "missing $so"
  mkdir -p "$JNILIBS_ARM64_DIR"
  cp "$so" "$JNILIBS_ARM64_DIR/libhost_android.so"
  log "staged $JNILIBS_ARM64_DIR/libhost_android.so"
}

verify_staging() {
  [ -f "$JNILIBS_ARM64_DIR/libhost_android.so" ] \
    || die "verification failed: jniLibs lib missing"
  local spec pkg dir id
  for spec in "${PLUGIN_SPECS[@]}"; do
    IFS=':' read -r pkg dir id <<<"$spec"
    if [ -z "${dir:-}" ]; then dir="plugins/$pkg"; fi
    if [ -z "${id:-}" ]; then id="$pkg"; fi
    [ -f "$ASSETS_PLUGINS_DIR/$id/plugin.toml" ] || die "verification failed: assets/plugins/$id/plugin.toml missing"
    [ -s "$ASSETS_PLUGINS_DIR/$id/plugin.wasm" ] || die "verification failed: assets/plugins/$id/plugin.wasm missing/empty"
  done
  log "staging verified:"
  log "  $JNILIBS_ARM64_DIR/libhost_android.so"
  local f
  for f in "$ASSETS_PLUGINS_DIR"/*/*; do log "  ${f#"$REPO_ROOT"/}"; done
}

run_gradle() {
  [ "${EMBEDDED_SKIP_GRADLE:-0}" = "1" ] && { log "EMBEDDED_SKIP_GRADLE=1: skipping Gradle"; return 0; }
  [ -x "$ANDROID_DIR/gradlew" ] || die "$ANDROID_DIR/gradlew missing or not executable"
  local tasks=":app:assembleDebug"
  if [ "${EMBEDDED_RUN_UNIT_TESTS:-0}" = "1" ]; then
    tasks="$tasks :app:testDebugUnitTest"
  fi
  log "running ./gradlew $tasks (in $ANDROID_DIR)"
  (cd "$ANDROID_DIR" && ./gradlew $tasks --stacktrace)
  local apk
  apk="$(find "$APP_DIR/build/outputs/apk/debug" -maxdepth 1 -name '*.apk' 2>/dev/null | head -n 1 || true)"
  [ -n "$apk" ] && log "APK: $apk" || log "Gradle finished; APK under $APP_DIR/build/outputs/apk/debug/"
}

main() {
  log "repo root: $REPO_ROOT"
  build_host_android
  build_plugins
  stage_native_lib
  stage_assets
  verify_staging
  run_gradle
  log "done (embedded APK staged${EMBEDDED_SKIP_GRADLE:+; gradle skipped})"
}

main "$@"
