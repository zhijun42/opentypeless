#!/bin/bash
set -euo pipefail

project_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
built_app="$project_dir/src-tauri/target/aarch64-apple-darwin/debug/bundle/macos/OpenTypeless.app"
installed_app=/Applications/OpenTypeless.app
lock_dir=/Applications/.opentypeless-dev-install.lock

if [[ ! -d "$built_app" || -L "$built_app" || -L "$installed_app" ]]; then
  printf 'Expected the built OpenTypeless app and a regular installation path.\n' >&2
  exit 1
fi

signing_identity=${APPLE_SIGNING_IDENTITY:-}
if [[ -z "$signing_identity" ]]; then
  signing_identity=$(/usr/bin/security find-identity -v -p codesigning | awk '
    /"Apple Development: / { count++; identity = $2 }
    END { if (count != 1) exit 1; print identity }
  ') || {
    printf 'Set APPLE_SIGNING_IDENTITY to the fingerprint of an available signing identity.\n' >&2
    exit 1
  }
fi

mkdir "$lock_dir"
staged_app="$lock_dir/OpenTypeless.app"
previous_app="$lock_dir/Previous.app"

cleanup() {
  if [[ ! -e "$installed_app" && -d "$previous_app" ]]; then
    mv "$previous_app" "$installed_app" || {
      printf 'Could not restore the previous app from %s.\n' "$previous_app" >&2
      return 1
    }
  fi
  rm -rf "$lock_dir"
}
trap cleanup EXIT

/usr/bin/ditto "$built_app" "$staged_app"
/usr/bin/codesign --force --sign "$signing_identity" --timestamp=none \
  --entitlements "$project_dir/src-tauri/Entitlements.plist" "$staged_app"
/usr/bin/codesign --verify --strict --verbose=2 "$staged_app"

if [[ -e "$installed_app" ]]; then
  mv "$installed_app" "$previous_app"
fi
mv "$staged_app" "$installed_app"
if ! /usr/bin/codesign --verify --strict --verbose=2 "$installed_app"; then
  mv "$installed_app" "$staged_app"
  exit 1
fi

rm -rf "$built_app"
printf 'Installed %s\n' "$installed_app"
