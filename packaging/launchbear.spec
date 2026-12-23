Name: launchbear
Version: %{launchbear_version}
Release: 1%{?dist}
Summary: Offline-first Minecraft: Java Edition launcher
License: Apache-2.0
URL: https://github.com/Aureustaur/LaunchBear
AutoReqProv: no
Requires: glibc >= 2.35, libX11, libxkbcommon, wayland-client, mesa-libGL, mesa-libEGL

%description
LaunchBear fills a cache once, then starts Minecraft: Java Edition from local
files with no account and no network. It holds the command line tool
mc-offline and the window mc-offline-gui.

%prep

%build

%install
cp -a %{launchbear_stage}/. %{buildroot}/

%files
/usr/bin/mc-offline
/usr/bin/mc-offline-gui
/usr/share/applications/launchbear.desktop
/usr/share/icons/hicolor/512x512/apps/launchbear.png
%license /usr/share/licenses/launchbear/LICENSE
%doc /usr/share/doc/launchbear/README.md
