#!/bin/sh
# Build the Linux packages from a release build.
#
# Usage: packaging/make-packages.sh <version> <binary-dir> <out-dir>
#
# Writes, in <out-dir>:
#   launchbear_<version>_<arch>.deb
#   launchbear-<version>-1.<arch>.rpm        (when rpmbuild is installed)
#   launchbear-<version>-1-<arch>.pkg.tar.zst
set -eu

VERSION=${1:?usage: make-packages.sh <version> <binary-dir> <out-dir>}
BINDIR=$(cd "${2:?binary dir}" && pwd)
mkdir -p "${3:?out dir}"
OUTDIR=$(cd "$3" && pwd)
HERE=$(cd "$(dirname "$0")" && pwd)
SOURCE=$(cd "$HERE/.." && pwd)

case "$(uname -m)" in
x86_64)
    DEB_ARCH=amd64
    SYS_ARCH=x86_64
    ;;
aarch64 | arm64)
    DEB_ARCH=arm64
    SYS_ARCH=aarch64
    ;;
*)
    SYS_ARCH=$(uname -m)
    DEB_ARCH=$SYS_ARCH
    ;;
esac

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

# The files every package holds, under $1 as the root.
stage() {
    root=$1
    install -Dm755 "$BINDIR/mc-offline" "$root/usr/bin/mc-offline"
    install -Dm755 "$BINDIR/mc-offline-gui" "$root/usr/bin/mc-offline-gui"
    install -Dm644 "$HERE/launchbear.desktop" \
        "$root/usr/share/applications/launchbear.desktop"
    install -Dm644 "$HERE/launchbear.png" \
        "$root/usr/share/icons/hicolor/512x512/apps/launchbear.png"
    install -Dm644 "$SOURCE/LICENSE" "$root/usr/share/licenses/launchbear/LICENSE"
    install -Dm644 "$SOURCE/README.md" "$root/usr/share/doc/launchbear/README.md"
}

build_deb() {
    root=$WORK/deb
    stage "$root"
    size=$(du -sk "$root/usr" | cut -f1)
    mkdir -p "$root/DEBIAN"
    cat >"$root/DEBIAN/control" <<EOF
Package: launchbear
Version: $VERSION
Architecture: $DEB_ARCH
Maintainer: Aureus K'Tharr <aureustaur@users.noreply.github.com>
Section: games
Priority: optional
Installed-Size: $size
Depends: libc6 (>= 2.35), libgcc-s1, libx11-6, libxkbcommon0, libwayland-client0, libgl1, libegl1
Recommends: java-runtime | default-jre, libvulkan1
Homepage: https://github.com/Aureustaur/LaunchBear
Description: Offline-first Minecraft: Java Edition launcher
 LaunchBear fills a cache once, then starts Minecraft: Java Edition from
 local files with no account and no network. It holds the command line tool
 mc-offline and the window mc-offline-gui.
EOF
    dpkg-deb --root-owner-group --build "$root" \
        "$OUTDIR/launchbear_${VERSION}_${DEB_ARCH}.deb" >/dev/null
    echo "made launchbear_${VERSION}_${DEB_ARCH}.deb"
}

build_rpm() {
    if ! command -v rpmbuild >/dev/null 2>&1; then
        echo "rpmbuild is not installed: skipped the .rpm" >&2
        return 0
    fi
    root=$WORK/rpm-root
    stage "$root"
    mkdir -p "$WORK/rpm"
    rpmbuild -bb "$HERE/launchbear.spec" \
        --define "_topdir $WORK/rpm" \
        --define "launchbear_version $VERSION" \
        --define "launchbear_stage $root" \
        --define "debug_package %{nil}" \
        --define "__strip /bin/true" \
        --define "__os_install_post %{nil}" >/dev/null
    for file in "$WORK"/rpm/RPMS/*/*.rpm; do
        cp "$file" "$OUTDIR/"
        echo "made $(basename "$file")"
    done
}

build_arch() {
    root=$WORK/arch
    stage "$root"
    cat >"$root/.PKGINFO" <<EOF
pkgname = launchbear
pkgbase = launchbear
pkgver = $VERSION-1
pkgdesc = Offline-first Minecraft: Java Edition launcher
url = https://github.com/Aureustaur/LaunchBear
builddate = $(date +%s)
packager = Aureus K'Tharr <aureustaur@users.noreply.github.com>
size = $(du -sb "$root/usr" | cut -f1)
arch = $SYS_ARCH
license = Apache-2.0
depend = glibc
depend = libx11
depend = libxkbcommon
depend = wayland
depend = mesa
optdepend = vulkan-icd-loader: Vulkan renderer (falls back to OpenGL)
EOF
    # pacman checks the files against the list in .MTREE.
    (cd "$root" && bsdtar -czf .MTREE --format=mtree \
        --options='!all,use-set,type,uid,gid,mode,time,size,md5,sha256,link' \
        .PKGINFO usr)
    # .PKGINFO must be the first entry of the archive.
    (cd "$root" && bsdtar -cf - .PKGINFO .MTREE usr | zstd -q -19 -T0 \
        -o "$OUTDIR/launchbear-${VERSION}-1-${SYS_ARCH}.pkg.tar.zst")
    echo "made launchbear-${VERSION}-1-${SYS_ARCH}.pkg.tar.zst"
}

# PACKAGES picks the formats, for example PACKAGES=deb or PACKAGES=rpm.
FORMATS=${PACKAGES:-deb,rpm,arch}
wanted() {
    case ",$FORMATS," in
    *",$1,"*) return 0 ;;
    *) return 1 ;;
    esac
}

wanted deb && build_deb
wanted rpm && build_rpm
wanted arch && build_arch
exit 0
