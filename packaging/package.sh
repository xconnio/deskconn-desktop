#!/usr/bin/env bash
# Packs the apps, as built in target/release, for a release, in dist/:
#
#   linux: <app>-<version>-linux-<arch>.tar.gz, a folder with the app, a README and the license.
#          The folder is named <app>, without the version: a newer one unpacked over it keeps
#          the app where the desktop's entry for it, which it writes once, has it.
#   macos: <app>-<version>-macos-<arch>.dmg, the app as a .app to drag to Applications. It's
#          signed ad hoc, not with a Developer ID, so macOS asks to open it the first time.
#
# Usage: packaging/package.sh linux|macos [app...], all the apps if none are named.
set -euo pipefail

cd "$(dirname "$0")/.."
platform=${1:?usage: packaging/package.sh linux|macos [app...]}
shift
apps=("$@")
[ ${#apps[@]} -gt 0 ] || apps=(deskconn-terminal deskconn-desktop)

version=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"$/\1/p' Cargo.toml)
[ -n "$version" ] || { echo "No version in Cargo.toml's [workspace.package]" >&2; exit 1; }
arch=$(uname -m)
mkdir -p dist

# Staging folders, removed however the script ends.
stages=()
trap 'rm -rf "${stages[@]}"' EXIT
new_stage() {
    stage=$(mktemp -d)
    stages+=("$stage")
}

# The name the desktop shows an app by, and its app ID.
app_name() {
    case $1 in
        deskconn-terminal) echo "DeskConn Terminal" ;;
        deskconn-desktop) echo "DeskConn" ;;
        *) echo "Unknown app: $1" >&2; exit 1 ;;
    esac
}
app_id() {
    case $1 in
        deskconn-terminal) echo io.xconn.deskconn.terminal ;;
        deskconn-desktop) echo io.xconn.deskconn.desktop ;;
    esac
}

linux() {
    local app=$1 name archive
    name=$(app_name "$app")
    archive=dist/$app-$version-linux-$arch.tar.gz
    new_stage
    mkdir "$stage/$app"
    install -m 755 "target/release/$app" "$stage/$app/$app"
    sed -e "s/@NAME@/$name/g" -e "s/@APP@/$app/g" -e "s/@VERSION@/$version/g" \
        packaging/linux/README.md >"$stage/$app/README.md"
    cp LICENSE "$stage/$app/LICENSE"
    tar -czf "$archive" -C "$stage" --owner=0 --group=0 "$app"
    echo "$archive"
}

macos() {
    local app=$1 name id bundle iconset size dmg attempt
    name=$(app_name "$app")
    id=$(app_id "$app")
    new_stage
    bundle="$stage/$name.app"
    mkdir -p "$bundle/Contents/MacOS" "$bundle/Contents/Resources"
    install -m 755 "target/release/$app" "$bundle/Contents/MacOS/$app"
    sed -e "s/@NAME@/$name/g" -e "s/@APP@/$app/g" -e "s/@ID@/$id/g" \
        -e "s/@VERSION@/$version/g" packaging/macos/Info.plist >"$bundle/Contents/Info.plist"

    # The icon, at the sizes macOS takes, from the app's 512px one.
    iconset="$stage/AppIcon.iconset"
    mkdir "$iconset"
    for size in 16 32 128 256 512; do
        sips -z "$size" "$size" "apps/$app/assets/icon.png" --out "$iconset/icon_${size}x${size}.png" >/dev/null
        if [ "$size" -lt 512 ]; then
            sips -z $((size * 2)) $((size * 2)) "apps/$app/assets/icon.png" \
                --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
        fi
    done
    iconutil -c icns "$iconset" -o "$bundle/Contents/Resources/AppIcon.icns"
    rm -rf "$iconset"

    # Signed ad hoc, for the bundle to be whole: unsigned, macOS calls it damaged.
    codesign --force --deep --sign - "$bundle"
    cp LICENSE "$stage/LICENSE"

    ln -s /Applications "$stage/Applications"
    # hdiutil now and then finds the disk image busy, on CI's Macs: it's tried again.
    dmg=dist/$app-$version-macos-$arch.dmg
    for attempt in 1 2 3 4 5; do
        hdiutil create -volname "$name $version" -srcfolder "$stage" -format UDZO -ov "$dmg" >/dev/null && break
        [ "$attempt" -lt 5 ] || { echo "hdiutil failed to make $dmg" >&2; exit 1; }
        sleep 5
    done
    echo "$dmg"
}

# The apps are packed on the system they're built for.
case $platform/$(uname -s) in
    linux/Linux | macos/Darwin) ;;
    linux/* | macos/*) echo "Pack the apps for $platform on $platform: this is $(uname -s)." >&2; exit 1 ;;
    *) echo "usage: packaging/package.sh linux|macos [app...]" >&2; exit 1 ;;
esac
for app in "${apps[@]}"; do
    app_name "$app" >/dev/null
    [ -x "target/release/$app" ] || { echo "Build $app first: target/release/$app" >&2; exit 1; }
    "$platform" "$app"
done
