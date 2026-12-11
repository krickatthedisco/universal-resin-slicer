#!/bin/sh
# Packs Amber into Amber.app and a disk image. Runs on a Mac.
#
#   packaging/macos/make-app.sh [program...]
#
# With no arguments it joins the release builds for Apple silicon and
# Intel into one program that runs on both:
#
#   cargo build --release --target aarch64-apple-darwin
#   cargo build --release --target x86_64-apple-darwin
#
# Give one or more built programs to use those instead. The app goes to
# dist/Amber.app and the disk image to dist/Amber-macos.dmg.
set -eu

root=$(cd "$(dirname "$0")/../.." && pwd)
dist="$root/dist"
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$root/Cargo.toml" | head -n 1)
if [ -z "$version" ]; then
    echo "No version in Cargo.toml." >&2
    exit 1
fi

if [ "$#" -eq 0 ]; then
    set -- "$root/target/aarch64-apple-darwin/release/amber" \
        "$root/target/x86_64-apple-darwin/release/amber"
fi
for program in "$@"; do
    if [ ! -f "$program" ]; then
        echo "No program at $program. Build it first." >&2
        exit 1
    fi
done

app="$dist/Amber.app"
image="$dist/Amber-macos.dmg"
work="$dist/work"
rm -rf "$app" "$image" "$work"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources" "$work"

if [ "$#" -eq 1 ]; then
    cp "$1" "$app/Contents/MacOS/amber"
else
    lipo -create "$@" -output "$app/Contents/MacOS/amber"
fi
chmod 755 "$app/Contents/MacOS/amber"
echo "Program for: $(lipo -archs "$app/Contents/MacOS/amber")"

sed "s/@VERSION@/$version/g" "$root/packaging/macos/Info.plist" >"$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist"
printf 'APPL????' >"$app/Contents/PkgInfo"

# The icon at every size the Finder and the Dock ask for.
iconset="$work/Amber.iconset"
mkdir -p "$iconset"
for size in 16 32 128 256 512; do
    double=$((size * 2))
    sips -z "$size" "$size" "$root/assets/icon/amber.png" \
        --out "$iconset/icon_${size}x${size}.png" >/dev/null
    sips -z "$double" "$double" "$root/assets/icon/amber.png" \
        --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$iconset" -o "$app/Contents/Resources/Amber.icns"

cp "$root/LICENSE" "$app/Contents/Resources/LICENSE"
cp "$root/assets/licenses.txt" "$app/Contents/Resources/Licenses.txt"

# Signed ad hoc: Apple silicon runs nothing unsigned. A Developer ID would
# also stop the "cannot check it for malicious software" question.
codesign --force --sign - "$app"
codesign --verify --strict --verbose=2 "$app"

# The disk image: the app beside a link to Applications, to drag it onto.
stage="$work/image"
mkdir -p "$stage"
cp -R "$app" "$stage/"
ln -s /Applications "$stage/Applications"
# hdiutil now and then finds the disk busy, so it gets a few tries.
tries=0
until hdiutil create -volname Amber -srcfolder "$stage" -fs HFS+ -format UDZO -ov "$image"; do
    tries=$((tries + 1))
    if [ "$tries" -ge 5 ]; then
        echo "Could not make the disk image." >&2
        exit 1
    fi
    sleep 5
done
rm -rf "$work"
echo "Made $app and $image (Amber $version)"
