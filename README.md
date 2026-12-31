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

## Add your own tools

The **Tools** menu runs your scripts and command-line programs on the selected files or the
open folder. It appears once a tool is configured; the context menu lists tools as well.
Write them to `~/.config/cosmic/io.github.IllyaYalovyy.Astrofarer/v1/context_actions`, in
the [RON](https://github.com/ron-rs/ron) format of all COSMIC settings. A running window
takes up changes when the file is saved, and closes a menu of the menu bar that is open then.

```ron
[
    (
        name: "Send by email",
        selection: Files,
        steps: ["xdg-email --attach %f"],
    ),
    (
        name: "Encrypt",
        confirm: true,
        selection: Files,
        steps: ["gpg --batch --default-recipient-self --output %f.gpg --encrypt %f"],
    ),
    (
        name: "Disk usage",
        steps: ["baobab %d"],
    ),
]
```

| Placeholder | Stands for |
| --- | --- |
| `%f` | A selected file or folder; the command runs once for each |
| `%F` | All selected files and folders, as separate arguments |
| `%d` | The current folder |
| `%c` | The name of the tool |
| `%%` | A percent sign |

`%u` and `%U` are the same as `%f` and `%F`. `%f`, `%d`, `%c` and `%%` are filled in anywhere,
also inside a word (`--output=%f.gpg`) and in the program (`%d/build.sh`). `%F` must be a word
of its own after the program, and a step with `%F` cannot name the items a second time. A tool
with any other `%` is not run, and a message names it: write `date +%%Y` for `date +%Y`.

- `selection` limits a tool to `Files` or `Folders`; the default is `Any`. A tool without `%f`
  and `%F` also runs with nothing selected. Entries that do not fit the selection are grey.
- `confirm: true` asks before each run.
- Commands start in the current folder and are not read by a shell: give scripts with their
  full path, without `~` or `$HOME`. For pipes, call one:
  `r#"sh -c 'sort "$1" > "$1.sorted"' sh %f"#`. A script gets all items with `%F` as
  `"$@"`: `r#"sh -c 'zip pack.zip "$@"' sh %F"#`.
- Several `steps` start one after another without waiting for each other to finish. Put
  commands that depend on each other in a script.
- Tools run on their own: they cannot take Astrofarer down and go on after it is closed. A
  message tells when a tool cannot be started. Another one tells when a command ends with an
  error, that is with an exit code other than 0 or by a signal, and for which file; it stays
  until you close it. What a tool prints is not shown, and once Astrofarer is closed nothing
  tells of failures.
- A file with a mistake is not used: a running window keeps the tools it has, and the next
  start shows none. `RUST_LOG=astrofarer=info astrofarer --no-daemon` prints the line and
  column of the mistake.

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
