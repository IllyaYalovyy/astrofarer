# Install Astrofarer

Download the package for your distribution from the
[GitHub releases](https://github.com/IllyaYalovyy/astrofarer/releases). Install
the RPM on Fedora with `sudo dnf install ./astrofarer-<version>.rpm`, or the
DEB on Pop!_OS with `sudo apt install ./astrofarer_<version>_amd64.deb`.

The earlier drop-in release used the `cosmic-files` package name. If your
installed version contains `astrofarer` in its release string, restore the
distribution's COSMIC Files package using the distribution's package manager.
Then select Astrofarer under
[Default Applications](../README.md#set-astrofarer-as-the-default-file-manager).
To bring over the old favorites and settings, close both file managers and
copy the contents of
`${XDG_CONFIG_HOME:-$HOME/.config}/cosmic/com.system76.CosmicFiles` to
`${XDG_CONFIG_HOME:-$HOME/.config}/cosmic/io.github.IllyaYalovyy.Astrofarer`
if the destination does not exist. The two apps then save settings independently.

Astrofarer packages leave desktop icons and the `org.freedesktop.FileManager1`
service to COSMIC's desktop applet. If you previously configured
`astrofarer-applet` to start automatically, remove that startup entry and log
out and back in. You can still select Astrofarer as your default file manager.

If you use automatic tiling and want Astrofarer dialogs to float, add this
entry to the list in `${XDG_CONFIG_HOME:-$HOME/.config}/cosmic/com.system76.CosmicSettings.WindowRules/v1/tiling_exception_custom`.
Create the file with a list containing this entry if needed.

```ron
(appid: "io\\.github\\.IllyaYalovyy\\.AstrofarerDialog", title: ".*", enabled: true),
```

## Build the RPM

On Fedora install the tools and build dependencies, then run the script from a clean
checkout. Rust from rustup works as well as Fedora's `cargo`.

```sh
sudo dnf install cargo dnf5-plugins git jq rpm-build
sudo dnf builddep packaging/astrofarer.spec
./scripts/package-rpm.sh
```

The script reuses the release build in `target/`, so only changes are compiled. The RPM
is written to `target/rpm/RPMS/` and the source RPM to `target/rpm/SRPMS/`. Unless the
commit has its release tag, the RPM's release includes the time of the commit and its
hash.

## Build the DEB

On Pop!_OS or Ubuntu 24.04, install `build-essential git rustup jq dpkg-dev
debhelper libclang-dev libglib2.0-dev libxkbcommon-dev pkg-config`. Install the
repository's Rust toolchain and Just (`cargo install just --locked --version
1.59.0`). Run `./scripts/package-deb.sh` from a clean checkout. The package is
written to `target/deb/` with dependencies calculated by `dpkg-shlibdeps`.

To build the DEB on Fedora, use the Ubuntu container and a separate source copy.

```sh
podman build -t astrofarer-deb -f packaging/debian.Containerfile packaging
git clone --no-hardlinks . target/deb-source
mkdir -p target/deb
podman run --rm -e CARGO_BUILD_JOBS=4 -v "$PWD/target/deb-source:/src:Z" \
  -v astrofarer-deb-build:/build -v astrofarer-deb-cargo:/root/.cargo \
  -v "$PWD/target/deb:/out:Z" astrofarer-deb
```

## Astrofarer file chooser

Install your distribution's `xdg-desktop-portal` and
`xdg-desktop-portal-cosmic` packages first. Build a COSMIC backend that
links to Astrofarer, then override the existing COSMIC backend's executable
for your user. This chooser serves Flatpak apps using the FileChooser portal
and native apps using that same portal. A native app's own file dialog is
controlled by that app. See the
[FileChooser interface](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.FileChooser.html).

Install the Astrofarer build dependencies plus the portal development
packages for EGL, GBM, PipeWire, Wayland, libdrm, GStreamer, and the systemd
journal. On Ubuntu 24.04 the additional packages include `libegl-dev
libgbm-dev libpipewire-0.3-dev libwayland-dev libdrm-dev libgstreamer1.0-dev
libsystemd-dev`. From the parent directory of the Astrofarer checkout, use the pinned
COSMIC portal source below. Keep the dependency alias so the portal can
import the chooser under the name expected by its source.

```sh
git clone https://github.com/pop-os/xdg-desktop-portal-cosmic.git
cd xdg-desktop-portal-cosmic
git switch --detach e046d1f29669e24d76fa7042e88e91dca8cdb782
sed -i '/^cosmic-files = /s|git = "https://github.com/pop-os/cosmic-files"|package = "astrofarer", path = "../astrofarer"|' Cargo.toml
cargo +1.100.1 build --release --bin xdg-desktop-portal-cosmic
install -Dm755 target/release/xdg-desktop-portal-cosmic \
  "$HOME/.local/libexec/xdg-desktop-portal-astrofarer"
```

Run `systemctl --user edit org.freedesktop.impl.portal.desktop.cosmic.service`
and add this override.

```ini
[Service]
ExecStart=
ExecStart=%h/.local/libexec/xdg-desktop-portal-astrofarer
```

In COSMIC the distribution usually already selects the `cosmic` backend for
FileChooser. To select it explicitly, use
`${XDG_CONFIG_HOME:-$HOME/.config}/xdg-desktop-portal/cosmic-portals.conf`.
If the per-user file does not exist, start from the distribution's
`/usr/share/xdg-desktop-portal/cosmic-portals.conf` to preserve its other
interfaces. Set this entry in its existing `[preferred]` section.

```ini
org.freedesktop.impl.portal.FileChooser=cosmic
```

Restart the services, then open and save a disposable file from a native app
that uses the portal and from a Flatpak app. Confirm that the COSMIC backend
is running the executable under `.local/libexec`. See the
[portal configuration reference](https://flatpak.github.io/xdg-desktop-portal/docs/portals.conf.html).

```sh
systemctl --user restart org.freedesktop.impl.portal.desktop.cosmic.service
systemctl --user restart xdg-desktop-portal.service
systemctl --user show -p ExecStart -p MainPID \
  org.freedesktop.impl.portal.desktop.cosmic.service
```

To roll back, remove only the `ExecStart` override you added using
`systemctl --user edit`. Restore any chooser preference you changed,
then restart the same services.
