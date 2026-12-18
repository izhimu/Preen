Name: preen
Version: %{preen_version}
Release: 1
Summary: Local AI Skills and MCP server manager across AI coding clients
License: MIT
URL: https://github.com/izhimu/Preen
Source0: preen.tar.gz
Requires: /usr/bin/pkexec, /usr/bin/dnf, fontconfig, ca-certificates, hicolor-icon-theme, libvulkan.so.1()(64bit), libwayland-client.so.0()(64bit)

%description
Preen manages local SKILL.md skill packages, MCP server configurations, 21 AI agents,
live provider quota pools, and deterministic Stage DAG workflows across 16 coding clients.

%install
mkdir -p "%{buildroot}"
tar -xzf "%{SOURCE0}" -C "%{buildroot}"

%files
/usr/bin/preen
/usr/share/applications/dev.preen.desktop.desktop
/usr/share/icons/hicolor/scalable/apps/dev.preen.desktop.svg
/usr/share/icons/hicolor/512x512/apps/dev.preen.desktop.png
/usr/share/doc/preen
/usr/share/preen
