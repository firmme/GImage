#!/bin/bash
set -euo pipefail

if [[ "$(uname -s)" != Darwin ]]; then
    echo '请在 macOS 上运行打包脚本。' >&2
    exit 1
fi

cd "$(dirname "$0")/.."
mkdir -p dist
stage=$(mktemp -d "$PWD/dist/.gimage-macos.XXXXXX")
trap 'rm -rf "$stage"' EXIT

version=$(awk '/^\[workspace.package\]$/ { package = 1; next } /^\[/ { package = 0 } package && /^version = / { split($0, fields, "\""); print fields[2]; exit }' Cargo.toml)
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]

cargo build --release --locked -p gimage-app --message-format=json-render-diagnostics |
    /usr/bin/perl -MJSON::PP -ne '
        my $message = decode_json($_);
        if ($message->{reason} eq "compiler-artifact" &&
            $message->{target}{name} eq "gimage" && $message->{executable}) {
            print "$message->{executable}\n";
        }
    ' > "$stage/executable"
binary=$(cat "$stage/executable")
arch=$(lipo -archs "$binary")
case "$arch" in
    arm64|x86_64) ;;
    *) echo "不支持的 macOS 架构：$arch" >&2; exit 1 ;;
esac

app="$stage/GImage.app"
contents="$app/Contents"
mkdir -p "$contents/MacOS" "$contents/Resources"
install -m 755 "$binary" "$contents/MacOS/gimage"
cp LICENSE THIRD_PARTY_LICENSES.md "$contents/Resources/"

# Package exact native-size icon representations for Finder, Dock and Retina.
iconset="$stage/GImage.iconset"
mkdir "$iconset"
for size in 16 32 128 256 512; do
    sips -z "$size" "$size" ui/assets/gimage.png --out "$iconset/icon_${size}x${size}.png" >/dev/null
    doubled=$((size * 2))
    sips -z "$doubled" "$doubled" ui/assets/gimage.png --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns -o "$contents/Resources/GImage.icns" "$iconset"

cat > "$contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleIdentifier</key><string>com.firmme.gimage</string>
    <key>CFBundleName</key><string>GImage</string>
    <key>CFBundleExecutable</key><string>gimage</string>
    <key>CFBundleIconFile</key><string>GImage.icns</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>$version</string>
    <key>CFBundleVersion</key><string>$version</string>
    <key>LSMinimumSystemVersion</key><string>11.0</string>
    <key>NSHighResolutionCapable</key><true/>
    <key>NSLocalNetworkUsageDescription</key><string>GImage 需要访问局域网，以连接你添加的 SMB 共享。</string>
    <key>CFBundleDocumentTypes</key>
    <array>
        <dict>
            <key>CFBundleTypeName</key><string>图片</string>
            <key>CFBundleTypeRole</key><string>Editor</string>
            <key>LSHandlerRank</key><string>Alternate</string>
            <key>LSItemContentTypes</key>
            <array>
                <string>public.jpeg</string><string>public.png</string><string>public.webp</string>
                <string>com.compuserve.gif</string><string>com.microsoft.bmp</string>
                <string>public.tiff</string><string>com.microsoft.ico</string>
                <string>public.heic</string><string>public.heif</string><string>public.avif</string>
            </array>
        </dict>
        <dict>
            <key>CFBundleTypeName</key><string>视频</string>
            <key>CFBundleTypeRole</key><string>Viewer</string>
            <key>LSHandlerRank</key><string>Alternate</string>
            <key>LSItemContentTypes</key>
            <array>
                <string>public.mpeg-4</string><string>com.apple.quicktime-movie</string>
            </array>
        </dict>
    </array>
    <key>NSServices</key>
    <array>
        <dict>
            <key>NSMenuItem</key><dict><key>default</key><string>使用 GImage 浏览</string></dict>
            <key>NSMessage</key><string>service</string>
            <key>NSPortName</key><string>GImage</string>
            <key>NSUserData</key><string>0</string>
            <key>NSSendFileTypes</key><array><string>public.item</string></array>
        </dict>
        <dict>
            <key>NSMenuItem</key><dict><key>default</key><string>使用 GImage 转换图片</string></dict>
            <key>NSMessage</key><string>service</string>
            <key>NSPortName</key><string>GImage</string>
            <key>NSUserData</key><string>5</string>
            <key>NSSendFileTypes</key><array><string>public.item</string></array>
        </dict>
        <dict>
            <key>NSMenuItem</key><dict><key>default</key><string>使用 GImage 批量重命名</string></dict>
            <key>NSMessage</key><string>service</string>
            <key>NSPortName</key><string>GImage</string>
            <key>NSUserData</key><string>6</string>
            <key>NSSendFileTypes</key><array><string>public.item</string></array>
        </dict>
    </array>
</dict>
</plist>
PLIST

plutil -lint "$contents/Info.plist"
codesign --force --sign - "$app"
codesign --verify --strict "$app"
archive="GImage-$version-macos-$arch.zip"
ditto -c -k --keepParent "$app" "$stage/$archive"
mv -f "$stage/$archive" "dist/$archive"
echo "已生成 dist/$archive"
