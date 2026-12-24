#!/usr/bin/env bash
# Build the Arch packages from this checkout's HEAD in a clean container, then install them in a
# second one that has nothing but their declared dependencies. Touches neither this PC's packages
# nor its Streetlight. Needs Docker. Packages land in target/arch (or the folder given).
#   JOBS=8 scripts/arch-package.sh [folder]
set -euo pipefail
cd "$(dirname "$0")/.."
OUT=$(realpath -m "${1:-target/arch}")
IMAGE=${IMAGE:-archlinux:latest}
JOBS=${JOBS:-$(nproc)}
[ -z "$(git status --porcelain)" ] || echo "note: uncommitted changes are not in the package"
W=$(mktemp -d "${TMPDIR:-/tmp}/streetlight-arch.XXXXXX")
trap 'rm -rf "$W"' EXIT
# Only this commit and what led to it: makepkg takes master when there is one.
git init -q --bare "$W/streetlight.git"
git push -q "$W/streetlight.git" HEAD:refs/heads/master
git --git-dir="$W/streetlight.git" symbolic-ref HEAD refs/heads/master
git archive HEAD packaging/arch | tar x -C "$W"
mkdir -p "$OUT" "$W/out"
chmod -R a+rX "$W"; chmod a+rwx "$W/out"

cat > "$W/build.sh" <<'SH'
set -euo pipefail
pacman -Syu --noconfirm --needed base-devel git namcap > /tmp/pacman.log 2>&1 || { tail -20 /tmp/pacman.log; exit 1; }
useradd -m build
echo 'build ALL=(ALL) NOPASSWD: ALL' > /etc/sudoers.d/build
install -d -o build /work
cp /src/packaging/arch/* /work/ && cp -r /src/streetlight.git /work/checkout.git && chown -R build /work/*
# This checkout in place of the PKGBUILD's own GitHub address: makepkg ignores the system's Git settings.
sed -i 's|git+$url.git|git+file:///work/checkout.git|' /work/PKGBUILD
grep -q checkout.git /work/PKGBUILD
cd /work
sudo -u build env CARGO_BUILD_JOBS="$JOBS" MAKEFLAGS="-j$JOBS" PKGDEST=/out \
  makepkg --syncdeps --noconfirm --noprogressbar
sudo -u build makepkg --printsrcinfo > /out/SRCINFO
namcap PKGBUILD /out/*.pkg.tar.zst | tee /out/namcap.txt
SH

cat > "$W/install.sh" <<'SH'
set -euo pipefail
pacman -Syu --noconfirm > /tmp/pacman.log 2>&1
for package in host client; do
  file=$(ls /out/streetlight-$package-git-[0-9]*.pkg.tar.zst)
  pacman -U --noconfirm "$file" > /tmp/pacman.log 2>&1 || { tail -20 /tmp/pacman.log; exit 1; }
  if ldd /usr/bin/streetlight-$package | grep 'not found'; then exit 1; fi
done
# The container's pacman leaves /usr/share/doc out of every package.
if pacman -Qkk streetlight-host-git streetlight-client-git 2>&1 | grep '^warning' | grep -v /usr/share/doc; then exit 1; fi
for tool in kscreen-doctor busctl pw-dump xdg-open pactl; do command -v $tool > /dev/null || { echo "missing: $tool"; exit 1; }; done
streetlight-host help 2>&1 | grep -q 'streetlight-host \[serve\]'
streetlight-client --help 2>&1 | grep -qi usage
mkdir -p /tmp/run && XDG_RUNTIME_DIR=/tmp/run systemd-analyze verify --user /usr/lib/systemd/user/streetlight-{host,client}.service
udevadm verify /usr/lib/udev/rules.d/60-streetlight-uinput.rules
pacman -S --noconfirm desktop-file-utils firewalld ufw > /tmp/pacman.log 2>&1
desktop-file-validate /usr/share/applications/dev.streetlight.Client.desktop
firewall-offline-cmd --info-service=streetlight
ufw app info Streetlight
SH

docker run --rm -e JOBS="$JOBS" --cpus "$JOBS" -v "$W:/src:ro" -v "$W/out:/out" "$IMAGE" bash /src/build.sh
docker run --rm -v "$W:/src:ro" -v "$W/out:/out" "$IMAGE" bash /src/install.sh
cp "$W"/out/* "$OUT/"
echo "PASS: Arch packages built and installed in clean containers: $OUT"
