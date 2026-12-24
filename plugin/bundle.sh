#!/bin/sh
# Build the plugin and put it together as `target/doinu.clap`.
# With --install it goes to the folder where hosts look for plugins.
set -eu
cd "$(dirname "$0")/.."
cargo build --release -p doinu-clap
target=$(cargo metadata --format-version 1 --no-deps | sed 's/.*"target_directory":"\([^"]*\)".*/\1/')
mkdir -p target
out=target/doinu.clap
rm -rf "$out"
case "$(uname)" in
Darwin)
    mkdir -p "$out/Contents/MacOS"
    cp "$target/release/libdoinu_clap.dylib" "$out/Contents/MacOS/doinu"
    printf 'BNDL????' >"$out/Contents/PkgInfo"
    cat >"$out/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>doinu</string>
<key>CFBundleIdentifier</key><string>com.rsistance.doinu</string>
<key>CFBundleName</key><string>doinu</string>
<key>CFBundlePackageType</key><string>BNDL</string>
<key>CFBundleSignature</key><string>????</string>
<key>CFBundleShortVersionString</key><string>0.1.0</string>
<key>CFBundleVersion</key><string>0.1.0</string>
</dict></plist>
PLIST
    codesign --force --sign - "$out" 2>/dev/null
    dir="$HOME/Library/Audio/Plug-Ins/CLAP"
    ;;
*)
    cp "$target/release/libdoinu_clap.so" "$out"
    dir="$HOME/.clap"
    ;;
esac
echo "$out"
if [ "${1:-}" = --install ]; then
    mkdir -p "$dir"
    rm -rf "$dir/doinu.clap"
    cp -R "$out" "$dir/"
    echo "installed in $dir"
fi
