#!/usr/bin/env bash
set -euo pipefail
app=$1
identity=$(security find-identity -v -p codesigning | awk '/Developer ID Application:/ { print $2; exit }')
test -n "$identity"
sign=(codesign --force --options runtime --timestamp --sign "$identity")
# The resource tree includes dynamically loaded Node addons and Git helpers.
# Sign the nested Mach-O files before sealing their containing application.
while IFS= read -r -d '' file; do
  case "$(file -b "$file")" in
    Mach-O*) "${sign[@]}" "$file" ;;
  esac
done < <(find "$app/Contents/Resources" -type f ! -name node \( -perm +111 -o -name '*.node' -o -name '*.dylib' \) -print0)
"${sign[@]}" --entitlements build/entitlements.mac.plist "$app/Contents/Resources/node"
# SSH verifies the final executable bytes. Refresh only the packaged copy
# after nested signing and before sealing the app's resources.
node -e 'require("./scripts/verify-native.cjs").recordMacSignatures(process.argv[1])' "$app/Contents/Resources/agent"
"${sign[@]}" "$app"
codesign --verify --deep --strict "$app"
archive=$(mktemp -d)
trap 'rm -rf "$archive"' EXIT
ditto -c -k --keepParent "$app" "$archive/Crab.zip"
xcrun notarytool submit "$archive/Crab.zip" --apple-id "$APPLE_ID" --password "$APPLE_APP_SPECIFIC_PASSWORD" --team-id "$APPLE_TEAM_ID" --wait
xcrun stapler staple "$app"
