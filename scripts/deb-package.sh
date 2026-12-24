#!/usr/bin/env bash
# Build Debian packages from this checkout's HEAD in a clean container, then install them in a second
# one, where apt brings in their declared dependencies. Changes nothing on this computer. Needs Docker.
#   scripts/deb-package.sh [folder]              host and viewer for Debian 13, for this CPU
#   PI=1 scripts/deb-package.sh [folder]         the viewer for Raspberry Pi OS (Trixie), on an arm64 computer
# Packages land in target/deb (or the folder given). JOBS=n limits the build.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p "${1:-target/deb}"
OUT=$(cd "${1:-target/deb}" && pwd)
IMAGE=${IMAGE:-debian:trixie-slim}
JOBS=${JOBS:-$(getconf _NPROCESSORS_ONLN)}
PI=${PI:-}
[ -z "$(git status --porcelain)" ] || echo "note: uncommitted changes are not in the package"
# Under the checkout, because Docker on a Mac shares the home folder and not every temporary one
mkdir -p target
W=$(mktemp -d "$PWD/target/deb-work.XXXXXX")
trap 'rm -rf "$W"' EXIT
mkdir "$W/src" "$W/out"
git archive HEAD | tar x -C "$W/src"
VERSION="$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' Cargo.toml)+git$(git rev-list --count HEAD).$(git rev-parse --short=7 HEAD)"

cat > "$W/apt.sh" <<'SH'
export DEBIAN_FRONTEND=noninteractive
quiet() { "$@" > /tmp/apt.log 2>&1 || { tail -30 /tmp/apt.log; exit 1; }; }
quiet apt-get update
if [ -n "$PI" ]; then
  # Raspberry Pi's own FFmpeg has the hardware decoder, and its headers differ from Debian's
  quiet apt-get install -y --no-install-recommends ca-certificates curl
  curl -fsSL https://archive.raspberrypi.com/debian/pool/main/r/raspberrypi-archive-keyring/ -o /tmp/index.html
  deb=$(grep -o 'raspberrypi-archive-keyring_[^"<>]*_all\.deb' /tmp/index.html | sort -V | tail -1)
  curl -fsSL "https://archive.raspberrypi.com/debian/pool/main/r/raspberrypi-archive-keyring/$deb" -o /tmp/keyring.deb
  quiet dpkg -i /tmp/keyring.deb
  key=$(dpkg -L raspberrypi-archive-keyring | grep -E '\.(pgp|gpg)$' | head -1)
  echo "deb [signed-by=$key] https://archive.raspberrypi.com/debian trixie main" > /etc/apt/sources.list.d/raspi.list
  quiet apt-get update
fi
SH

cat > "$W/build.sh" <<'SH'
set -euo pipefail
. /work/apt.sh
packages="ca-certificates build-essential dpkg-dev file rustup clang libclang-dev cmake ninja-build pkg-config libgtk-4-dev libwebkitgtk-6.0-dev
  libavcodec-dev libavutil-dev libswscale-dev libasound2-dev libudev-dev libwayland-dev"
crates="-p streetlight-client --features streetlight-client/webview"
if [ -z "$PI" ]; then
  packages="$packages libva-dev libegl-dev libgbm-dev libpipewire-0.3-dev"
  crates="$crates -p streetlight-host"
fi
quiet apt-get install -y --no-install-recommends $packages
quiet rustup default stable
rustc --version; dpkg-query -W libavcodec-dev libgtk-4-dev
cp -r /work/src /build && cd /build
cargo build --locked --release -j "$JOBS" $crates

# deb <name> <description> <recommends> <suggests> <extra depends>: the files are already in /pkg/<name>
deb() {
  local root=/pkg/$1 arch depends
  arch=$(dpkg --print-architecture)
  install -Dm644 LICENSE-MIT "$root/usr/share/doc/$1/copyright"
  { echo; cat LICENSE-APACHE; } >> "$root/usr/share/doc/$1/copyright"
  strip --strip-unneeded "$root/usr/bin/$1"
  mkdir -p debian "$root/DEBIAN"
  printf 'Source: streetlight\n\nPackage: %s\nArchitecture: any\n' "$1" > debian/control
  depends=$(dpkg-shlibdeps -O "$root/usr/bin/$1" | sed 's/^shlibs:Depends=//')
  cat > "$root/DEBIAN/control" <<CONTROL
Package: $1
Version: $VERSION
Architecture: $arch
Maintainer: Streetlight <https://github.com/s4njee/streetlight/issues>
Homepage: https://github.com/s4njee/streetlight
Section: net
Priority: optional
Installed-Size: $(du -sk --exclude=DEBIAN "$root" | cut -f1)
Depends: $depends, $5
Recommends: $3
Suggests: $4
Description: $2
CONTROL
  [ ! -f "packaging/debian/$1.postinst" ] || install -m755 "packaging/debian/$1.postinst" "$root/DEBIAN/postinst"
  dpkg-deb --root-owner-group --build "$root" "/out/${1}_${VERSION}_$arch.deb"
}

root=/pkg/streetlight-client
install -Dm755 target/release/streetlight-client -t "$root/usr/bin"
install -Dm644 packaging/streetlight-client.desktop "$root/usr/share/applications/dev.streetlight.Client.desktop"
for size in 48 64 128 256 512; do
  install -Dm644 "packaging/icons/$size.png" "$root/usr/share/icons/hicolor/${size}x$size/apps/dev.streetlight.Client.png"
done
install -Dm644 packaging/streetlight-client.service -t "$root/usr/lib/systemd/user"
sed -i 's|%h/.local/bin/|/usr/bin/|' "$root/usr/lib/systemd/user/streetlight-client.service"
deb streetlight-client "Shows a Streetlight host's desktop, games and apps" \
  "pipewire-alsa, pulseaudio-utils, mesa-va-drivers" "cage" "libva2, libva-drm2, hicolor-icon-theme"

if [ -z "$PI" ]; then
  root=/pkg/streetlight-host
  install -Dm755 target/release/streetlight-host -t "$root/usr/bin"
  install -Dm644 packaging/60-streetlight-uinput.rules -t "$root/usr/lib/udev/rules.d"
  install -Dm644 packaging/streetlight-modules.conf "$root/usr/lib/modules-load.d/streetlight.conf"
  install -Dm644 packaging/streetlight-firewalld.xml "$root/usr/lib/firewalld/services/streetlight.xml"
  install -Dm644 packaging/streetlight-ufw "$root/etc/ufw/applications.d/streetlight"
  install -Dm644 packaging/streetlight-host.service -t "$root/usr/lib/systemd/user"
  sed -i -e 's|%h/.cargo/bin/|/usr/bin/|' -e '1,2d' "$root/usr/lib/systemd/user/streetlight-host.service"
  mkdir -p "$root/DEBIAN" && echo /etc/ufw/applications.d/streetlight > "$root/DEBIAN/conffiles"
  deb streetlight-host "Shares a KDE Plasma desktop, games and apps with Streetlight viewers" \
    "wl-clipboard, mesa-va-drivers" "gamescope, steam-installer" \
    "kwin-wayland, libkscreen-bin, pipewire-bin, systemd, xdg-utils"
fi
SH

cat > "$W/install.sh" <<'SH'
set -euo pipefail
. /work/apt.sh
quiet apt-get install -y --no-install-recommends /out/*.deb
for deb in /out/*.deb; do
  name=$(dpkg-deb -f "$deb" Package)
  dpkg-deb -I "$deb" | grep -E 'Package|Version|Architecture|Depends'
  dpkg --verify "$name"
  if ldd "/usr/bin/$name" | grep 'not found'; then exit 1; fi
done
streetlight-client --help 2>&1 | grep -qi usage
quiet apt-get install -y --no-install-recommends desktop-file-utils systemd udev
desktop-file-validate /usr/share/applications/dev.streetlight.Client.desktop
mkdir -p /tmp/run && XDG_RUNTIME_DIR=/tmp/run systemd-analyze verify --user /usr/lib/systemd/user/streetlight-*.service
if [ -z "$PI" ]; then
  streetlight-host help 2>&1 | grep -q 'streetlight-host \[serve\]'
  for tool in kscreen-doctor busctl pw-dump xdg-open; do command -v $tool > /dev/null || { echo "missing: $tool"; exit 1; }; done
  udevadm verify /usr/lib/udev/rules.d/60-streetlight-uinput.rules
fi
SH

run() { docker run --rm -e PI="$PI" -e JOBS="$JOBS" -e VERSION="$VERSION" -v "$W:/work:ro" -v "$W/out:/out" "$@"; }
run --cpus "$JOBS" "$IMAGE" bash /work/build.sh
run "$IMAGE" bash /work/install.sh
cp "$W"/out/*.deb "$OUT/"
echo "PASS: Debian packages built and installed in clean containers: $OUT"
