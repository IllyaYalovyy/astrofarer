# Astrofarer

An independent file manager for COSMIC, derived from
[COSMIC Files](https://github.com/pop-os/cosmic-files). We focus on practical
usability improvements, reliable file operations, and reproducible evidence.

Astrofarer has its own launcher, settings, and executables. Install the RPM or
DEB for your distribution, then launch **Astrofarer** or run `astrofarer`.
Astrofarer and COSMIC Files can be installed side by side. See the
[packaging and migration instructions](packaging/README.md) if you used the
earlier drop-in release.

## Screenshots

![Split-pane file lists with tabs, date grouping and active copy progress](docs/screenshots/split-view.png)

![File list grouped by modification date](docs/screenshots/file-list.png)

![File copy progress at the bottom of the window](docs/screenshots/copy-progress.png)

![Folder properties and permissions alongside the file list](docs/screenshots/folder-properties.png)

## Set Astrofarer as the default file manager

In **COSMIC Settings → Applications → Default Applications → File manager**,
select **Astrofarer**. You can also set and check the folder association from
a terminal.

```sh
xdg-mime default io.github.IllyaYalovyy.Astrofarer.desktop inode/directory
xdg-mime query default inode/directory
xdg-open "$HOME"
```

This setting handles folder links. If COSMIC's dock has the old launcher
pinned, replace that pin with Astrofarer.

## Use the Astrofarer open and save dialog

Native and Flatpak apps that call the XDG FileChooser portal share the session's
portal backend. The standard COSMIC backend has its chooser built in. To use
Astrofarer's chooser, build the COSMIC backend with this repository as its
chooser dependency and select it using the
[portal setup and rollback instructions](packaging/README.md#astrofarer-file-chooser).
Apps that draw their own dialogs control those dialogs themselves.

## Development

```sh
git clone https://github.com/IllyaYalovyy/astrofarer.git
cd astrofarer
cargo build --locked
./scripts/check.sh
```

Use the pinned Rust toolchain. Linux builds need a C/C++ toolchain, pkg-config,
Clang, GLib/GIO and xkbcommon development packages. Validate GUI behavior with
disposable files and a separate test session; builds alone do not establish it.

Contributions are welcome regardless of authoring tools. Read
[CONTRIBUTING.md](CONTRIBUTING.md) for the quality bar and
[DEVELOPMENT.md](DEVELOPMENT.md) for checks and ktask setup.
Report this fork's problems in [our issue tracker](https://github.com/IllyaYalovyy/astrofarer/issues).

## Upstream and license

Maintained independently by Illya Yalovyy; not a System76 product. Upstream history,
copyright notices, and the [GPL-3.0-only license](LICENSE) are retained. Useful
upstream fixes remain welcome after review and validation. Upstream authors are
not responsible for this fork or its support.
