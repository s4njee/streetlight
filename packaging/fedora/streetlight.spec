# Built by scripts/fedora-package.sh, which gives version, revision and the source archive.
# Fedora's own FFmpeg and Mesa have no HEVC and H.264: people need RPM Fusion's.
%global debug_package %{nil}
Name:           streetlight
Version:        %{sl_version}
Release:        %{sl_release}%{?dist}
Summary:        Low-latency desktop and game streaming
License:        MIT OR Apache-2.0
URL:            https://github.com/s4njee/streetlight
Source0:        streetlight.tar

%description
Streetlight streams a desktop or a game from one computer to another screen on your network.

%package host
Summary:        Shares a KDE Plasma desktop, games and apps with Streetlight viewers
Requires:       kwin libkscreen pipewire-utils systemd xdg-utils
Recommends:     wl-clipboard mesa-va-drivers
Suggests:       gamescope

%description host
The Streetlight host for KDE Plasma 6 on Wayland. Hardware encoding needs FFmpeg and Mesa from RPM Fusion.

%package client
Summary:        Shows a Streetlight host's desktop, games and apps
Requires:       libva hicolor-icon-theme
Recommends:     pipewire-alsa pulseaudio-utils mesa-va-drivers

%description client
The Streetlight viewer for Linux. Hardware decoding needs FFmpeg and Mesa from RPM Fusion.

%prep
%autosetup -c

%build
cargo build --locked --release -p streetlight-host -p streetlight-client --features streetlight-client/webview

%install
install -Dm755 target/release/streetlight-host target/release/streetlight-client -t %{buildroot}%{_bindir}
install -Dm644 packaging/60-streetlight-uinput.rules -t %{buildroot}%{_udevrulesdir}
install -Dm644 packaging/streetlight-modules.conf %{buildroot}%{_modulesloaddir}/streetlight.conf
install -Dm644 packaging/streetlight-firewalld.xml %{buildroot}%{_prefix}/lib/firewalld/services/streetlight.xml
install -Dm644 packaging/streetlight-host.service packaging/streetlight-client.service -t %{buildroot}%{_userunitdir}
sed -i -e 's|%h/.cargo/bin/|/usr/bin/|' -e '1,2d' %{buildroot}%{_userunitdir}/streetlight-host.service
sed -i 's|%h/.local/bin/|/usr/bin/|' %{buildroot}%{_userunitdir}/streetlight-client.service
install -Dm644 packaging/streetlight-client.desktop %{buildroot}%{_datadir}/applications/dev.streetlight.Client.desktop
for size in 48 64 128 256 512; do
  install -Dm644 packaging/icons/$size.png %{buildroot}%{_datadir}/icons/hicolor/${size}x$size/apps/dev.streetlight.Client.png
done

%files host
%license LICENSE-MIT LICENSE-APACHE
%{_bindir}/streetlight-host
%{_udevrulesdir}/60-streetlight-uinput.rules
%{_modulesloaddir}/streetlight.conf
%{_prefix}/lib/firewalld/services/streetlight.xml
%{_userunitdir}/streetlight-host.service

%files client
%license LICENSE-MIT LICENSE-APACHE
%{_bindir}/streetlight-client
%{_userunitdir}/streetlight-client.service
%{_datadir}/applications/dev.streetlight.Client.desktop
%{_datadir}/icons/hicolor/*/apps/dev.streetlight.Client.png
