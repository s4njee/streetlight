#!/usr/bin/env bash
# Build Fedora packages from this checkout's HEAD in a clean container, then install them in a second
# one. Changes nothing on this computer. Needs Docker.
#   scripts/fedora-package.sh [folder]      packages land in target/fedora, or the folder given
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p "${1:-target/fedora}"
OUT=$(cd "${1:-target/fedora}" && pwd)
IMAGE=${IMAGE:-fedora:latest}
JOBS=${JOBS:-$(getconf _NPROCESSORS_ONLN)}
[ -z "$(git status --porcelain)" ] || echo "note: uncommitted changes are not in the package"
W=$(mktemp -d "$PWD/target/fedora-work.XXXXXX")
trap 'rm -rf "$W"' EXIT
mkdir "$W/out"
git archive HEAD -o "$W/streetlight.tar"
VERSION=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' Cargo.toml)
RELEASE="0.$(git rev-list --count HEAD).g$(git rev-parse --short=7 HEAD)"
cat > "$W/build.sh" <<'SH'
set -euo pipefail
quiet() { "$@" > /tmp/dnf.log 2>&1 || { tail -30 /tmp/dnf.log; exit 1; }; }
quiet dnf -y install rpm-build systemd-rpm-macros cargo clang-devel cmake gcc-c++ perl-interpreter perl-FindBin perl-IPC-Cmd pkgconf-pkg-config \
  ffmpeg-free-devel libva-devel mesa-libgbm-devel mesa-libEGL-devel pipewire-devel gtk4-devel webkitgtk6.0-devel \
  alsa-lib-devel systemd-devel wayland-devel libxkbcommon-devel
rustc --version
mkdir -p ~/rpmbuild/SOURCES && tar xf /work/streetlight.tar -C /tmp packaging/fedora/streetlight.spec && cp /work/streetlight.tar ~/rpmbuild/SOURCES/
CARGO_BUILD_JOBS=$JOBS rpmbuild -bb --define "sl_version $VERSION" --define "sl_release $RELEASE" /tmp/packaging/fedora/streetlight.spec > /tmp/rpm.log 2>&1 || { grep -vE '^ +Compiling' /tmp/rpm.log | tail -60; exit 1; }
cp ~/rpmbuild/RPMS/*/*.rpm /out/
SH
cat > "$W/install.sh" <<'SH'
set -euo pipefail
dnf -y install --setopt=install_weak_deps=False /out/*.rpm desktop-file-utils systemd-udev > /tmp/dnf.log 2>&1 || { tail -30 /tmp/dnf.log; exit 1; }
rpm -V streetlight-host streetlight-client
for name in host client; do if ldd /usr/bin/streetlight-$name | grep 'not found'; then exit 1; fi; done
streetlight-client --help 2>&1 | grep -qi usage
streetlight-host help 2>&1 | grep -q 'streetlight-host \[serve\]'
for tool in kscreen-doctor busctl pw-dump xdg-open; do command -v $tool > /dev/null || { echo "missing: $tool"; exit 1; }; done
desktop-file-validate /usr/share/applications/dev.streetlight.Client.desktop
udevadm verify /usr/lib/udev/rules.d/60-streetlight-uinput.rules
SH
run() { docker run --rm -e JOBS="$JOBS" -e VERSION="$VERSION" -e RELEASE="$RELEASE" -v "$W:/work:ro" -v "$W/out:/out" "$@"; }
run --cpus "$JOBS" "$IMAGE" bash /work/build.sh
run "$IMAGE" bash /work/install.sh
cp "$W"/out/*.rpm "$OUT/"
echo "PASS: Fedora packages built and installed in clean containers: $OUT"
