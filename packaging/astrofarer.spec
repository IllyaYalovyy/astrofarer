# scripts/package-srpm.sh puts the real values of these above this line.
%{!?astrofarer_version:%global astrofarer_version 0}
%{!?astrofarer_release:%global astrofarer_release 0}
%{!?astrofarer_build_id:%global astrofarer_build_id astrofarer}

%global debug_package %{nil}
# Fedora's flags add full debug information, which would only be stripped again.
%undefine _auto_set_build_flags

Name:           astrofarer
Version:        %{astrofarer_version}
Release:        %{astrofarer_release}%{?dist}
Summary:        File manager for the COSMIC desktop
License:        GPL-3.0-only
URL:            https://github.com/IllyaYalovyy/astrofarer
Source0:        astrofarer-%{version}.tar.gz

BuildRequires:  cargo >= 1.95
BuildRequires:  rust >= 1.95
BuildRequires:  clang-devel
BuildRequires:  desktop-file-utils
BuildRequires:  gcc
BuildRequires:  gcc-c++
BuildRequires:  just
BuildRequires:  pkgconfig(glib-2.0)
BuildRequires:  pkgconfig(xkbcommon)

Requires:       cosmic-icon-theme >= 1.11.0
Requires:       gvfs
Requires:       gvfs-fuse
Requires:       xdg-utils
# Loaded when present, to read RAR archives
Recommends:     libarchive
# Runs pdftotext, when present, to search the text of PDFs, and pdfinfo for their details
Recommends:     poppler-utils
# Tells the details of videos, when present; both ffmpeg and ffmpeg-free have it
Recommends:     /usr/bin/ffprobe

%description
Independent file manager for the COSMIC desktop. Includes the Astrofarer
application and thumbnailer.

%prep
%autosetup

%build
# A checkout tells its own identity
[ -e .git ] || export ASTROFARER_BUILD_ID="%{astrofarer_build_id}"
just build-release --locked

%install
just rootdir="%{buildroot}" install

%check
desktop-file-validate "%{buildroot}%{_datadir}/applications/io.github.IllyaYalovyy.Astrofarer.desktop"
"%{buildroot}%{_bindir}/astrofarer" --version | grep -F "%{version}"

%files
%license LICENSE
%doc README.md
%{_bindir}/astrofarer
%{_bindir}/astrofarer-thumbnailer
%{_datadir}/applications/io.github.IllyaYalovyy.Astrofarer.desktop
%{_datadir}/metainfo/io.github.IllyaYalovyy.Astrofarer.metainfo.xml
%{_datadir}/thumbnailers/io.github.IllyaYalovyy.Astrofarer.thumbnailer
%{_datadir}/icons/hicolor/*/apps/io.github.IllyaYalovyy.Astrofarer.svg
