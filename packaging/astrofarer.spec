%global debug_package %{nil}
%global _build_id_links none

Name:           astrofarer
Version:        %{astrofarer_version}
Release:        %{astrofarer_release}%{?dist}
Summary:        File manager for the COSMIC desktop
License:        GPL-3.0-only
URL:            https://github.com/IllyaYalovyy/astrofarer
Vendor:         Astrofarer
Requires:       cosmic-icon-theme >= 1.11.0
Requires:       gvfs
Requires:       gvfs-fuse
Requires:       xdg-utils
# Loaded when present, to read RAR archives
Recommends:     libarchive
# Runs pdftotext, when present, to search the text of PDFs
Recommends:     poppler-utils

%description
Independent file manager for the COSMIC desktop. Includes the Astrofarer
application and thumbnailer.

%install
mkdir -p "%{buildroot}"
cp -a "%{payload}/." "%{buildroot}/"

%files
%license %{_licensedir}/astrofarer/LICENSE
%doc %{_docdir}/astrofarer/README.md
%{_bindir}/astrofarer
%{_bindir}/astrofarer-thumbnailer
%{_datadir}/applications/io.github.IllyaYalovyy.Astrofarer.desktop
%{_datadir}/metainfo/io.github.IllyaYalovyy.Astrofarer.metainfo.xml
%{_datadir}/thumbnailers/io.github.IllyaYalovyy.Astrofarer.thumbnailer
%{_datadir}/icons/hicolor/*/apps/io.github.IllyaYalovyy.Astrofarer.svg
