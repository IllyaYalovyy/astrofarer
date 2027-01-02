# Testing

This document provides a regression testing checklist for Astrofarer.

## Checklist

### Basic navigation

- [ ] Middle-click opens directory in a new tab (not focused).
- [ ] Open two scrollable tabs. Scroll one tab, then switch to the other tab; it should not have scrolled.
- [ ] Path bar: in Home, on a USB drive, and in an SFTP and an SMB folder it starts with Home or the drive or share,
      then lists each folder below. Bookmark a share and rename the bookmark: the bar takes the new name at once.
      The up button goes to the parent and is disabled at `/`; the copy button puts the path on the clipboard.
- [ ] Header buttons: grid, list and split are highlighted while in effect, and their tooltips name the shortcuts.
      In split view they show and change the focused pane. The sort button opens a menu; choosing the current column
      again reverses it. With its menu open, click the other pane showing Trash or an SFTP folder: nothing crashes.
- [ ] View -> Split view (F3): a second pane opens at the same folder. Select, scroll and open a folder in one pane;
      the other keeps its folder, selection and scroll position. A click in the other pane outlines it, and F2,
      Ctrl+A and Backspace act on it. F3 again closes the pane without the outline; the other stays where it was.
- [ ] Split a tab, then open two more tabs (Ctrl+T) and split one of them: the tab bar shows each split as one tab
      named after both folders. Ctrl+Tab and clicks show each tab with its own panes, folders and scroll positions.
      Ctrl+W closes the outlined pane and leaves the other; the close button of a split tab closes both panes.
      Drag a split tab to another place in the bar: its panes stay together.
- [ ] In split view, F6 moves the accent outline to the other pane and mutes the first pane's selection; F2 then
      renames the outlined pane's selection. Ctrl+U swaps the sides with the outline staying on its folder.
      Ctrl+Shift+Enter on a selected folder (or with none selected) shows it in the other pane; without a split
      it opens one. The outline does not move.
- [ ] In split view with a local folder on the left and an SFTP folder or Trash on the right, open View and click
      the other pane: the menu closes, the outline moves and nothing crashes. Repeat with Sort, and from right to left.
- [ ] In split view, show two disposable folders and press Shift+F2 (Tools -> Compare folders): names in one pane
      only are bold and green, a file of the same name and kind is marked by a bold date where it is newer and a bold
      size where sizes differ, and a file facing a folder of its name counts as one-sided. Selected files keep their
      highlight, and grid view tooltips say why. Add a file to one folder: it is compared at once. No file's contents
      or times change (`stat`). Shift+F2 again, or closing the split, removes the marks.
- [ ] In split view, show two disposable folders holding a file of the same name, size and time but other bytes, and
      choose Tools -> Compare contents: a dialog counts the compared pairs, then both files get a bold name and grid
      tooltips say the contents differ. With a large pair, Cancel closes the dialog at once and marks nothing more.
      Tools -> Select changed files selects, in both panes, the one-sided, newer and differing entries. No file's
      contents or modification times change (`stat`).
- [ ] Right-click a folder, a favorite, a saved search, Trash and a mounted drive and choose Open in split view: it
      shows beside the current folder, or in the other pane when already split, and the focus stays.
- [ ] In split view of two disposable folders, select changed files and choose Tools -> Copy differences to other
      pane: the preview names the focused pane's folder as the source, the other as the destination, and lists each
      selected difference as new or replacing. Cancel: no file changes (`stat`). Again and Copy: the replace question
      appears for each existing entry, and entries found only in the destination are still there.
      With a file in one folder and a folder of the same name in the other, the entry is listed as not copied, in
      both directions, and is left out of the count; with only such entries selected, Copy is disabled.
- [ ] In split view, drag a file from one pane onto a folder in the other pane, then onto that pane's empty area:
      the target is highlighted and the file is moved. Repeat holding Ctrl (copied) and Shift (moved), and press
      Ctrl only once over the target. Drop a folder onto a folder inside it: a message says it can't be
      copied or moved into itself and nothing changes. Drop it with a file onto a link to a folder inside it: the
      file is moved, and the operation reports that the folder could not be.
- [ ] In split view with the left pane focused, drag files from another app onto a folder and onto the empty area of
      the right pane, onto the split tab (the outlined pane's folder), onto another tab and onto a favorite: each goes
      there and the outline stays. Pass over another tab on the way: it is not shown. Rest near the bottom, then the
      top edge of a long folder in the right pane: it scrolls, faster closer to the edge, and stops when the files
      move to the middle or leave the window.
      Release without moving while it scrolls: the file goes into the highlighted folder now under the pointer.
- [ ] Hover over the top item in the folder, then scroll down until it's out of view (while still hovered).
      On scrolling back up (with the mouse in a different position), the item should not have the hover highlight.
- [ ] Right-click an item in the sidebar. No visual change should occur with the rest of the items.
- [ ] Remove an item from the sidebar, then re-pin it.
- [ ] Drag a favorite to another place among the favorites: a line shows where it will go, nothing opens on release,
      and the order survives a restart. Dropping on Recents, Trash, a drive or outside the sidebar changes nothing,
      and those entries cannot be dragged. Move up/Move down and Ctrl+Shift+Up/Down (on a focused favorite) do the same.
- [ ] Drag a file and a folder from a tab onto a favorite: both are copied or moved into it. Drop a folder between two
      favorites: it is added there and not moved. A second window and a file dialog show the same order.

### File operations

- [ ] Right-click -> Create a new folder, then enter it.
- [ ] Right-click in the empty folder -> Create a new file.
- [ ] Navigate to the parent folder, create another new file, then drag it into the created folder.
- [ ] Files can be renamed.
- [ ] Names that are not valid Unicode text: in a disposable folder run
      `touch $'caf\xe9.txt' $'caf\xe8.txt' plain.txt; mkdir $'d\xe9j\xe0'`. All four are listed, the unreadable
      letters as `�`, and Ctrl+A selects four. Compress them to `.tgz`: `tar tzf` lists all four. Delete one of
      the two look-alikes: the other stays, Trash lists the deleted one, and Restore brings back its name
      (`ls -b`). F2 on it shows the name with `�`; confirming it unchanged changes nothing. Enter the folder;
      Open in new window shows it too, and Add to sidebar says that it must be renamed first.
- [ ] Type of such a file: `cp -p /usr/bin/true $'factur\xe9.pdf'` and copy a real document to `$'r\xe9sum\xe9.docx'`.
      Both have the icon of their ending. The first opens in the PDF viewer and is not run, the second in the
      word processor. Compress a folder to `.tar.zst` and rename it with `mv` to `$'arch\xe9v.tar.zst'`: Extract works.
- [ ] Files can be opened with non-default apps & browsing store for new apps works.
- [ ] Open With dialog (use a disposable `.png`; back up `~/.config/mimeapps.list` first): the current
      default app is marked `(default)` and the checkbox `Always use for PNG image files` is off
      every time the dialog opens. Tab to the checkbox and toggle it with Enter (and with the mouse).
      Open with another app with it on: the file opens, `mimeapps.list` gains the association (other
      entries and comments stay), double-clicking another PNG uses that app, and the details pane
      dropdown shows it. With it off, or after Cancel, `mimeapps.list` does not change.
- [ ] Double-click a disposable ZIP and TGZ with an archive manager installed: it opens them and nothing
      is extracted. Without one (even with Astrofarer set as the ZIP default in `mimeapps.list`), Open
      With appears, does not list Astrofarer, and no new Astrofarer window opens.
- [ ] In a disposable folder, make `Invoice.desktop` with `[Desktop Entry]`, `Type=Application`, `Name=Invoice.pdf`,
      `Icon=application-pdf` and `Exec=sh -c "touch /tmp/launcher-ran"`: it is listed as `Invoice.desktop` without the PDF
      icon. Double-click it, then press Enter in the question: `/tmp/launcher-ran` is not created. Again with Run: it is.
      Compress and extract it: the same question. Open it together with a program file that is not executable: each
      question has its own focused button, and Enter in the launcher's one only closes it. A launcher in
      `/usr/share/applications` starts with one double-click.
- [ ] In a disposable folder with a text file, an executable script and a file without read permission, select all,
      copy and paste. At "Operations failed", press Enter, Delete and Shift+Delete and type a few letters: nothing is
      opened, started, deleted or searched for. Escape closes the message and keeps the selection.
- [ ] Pin a program to the sidebar. Copy the files above, click the pinned program, paste, and press Enter at
      "Operations failed": the program does not start again. Repeat with a pinned launcher: Enter in its question
      closes it, and it is not asked again. With the search box or the path bar in use when a message appears,
      typing, Delete and Enter change nothing behind it. Tab reaches the message's button. Also
      click the pinned program, select all and press Enter with a launcher among the files, then Enter at its question:
      the program does not start again.
- [ ] Make a disposable `.7z` with 7-Zip (a folder with a file and an empty file), then Extract it: the folder comes back
      unchanged. Test archive reports Passed, and Failed for a copy cut short. One that holds files compressed
      with Deflate64, which cannot be read, says so by name and creates nothing; an encrypted one asks for its password.
- [ ] With libarchive installed, Extract a disposable RAR5 and RAR 4 archive (the fixtures in `samples/archive`
      will do): the files come back unchanged. Test archive reports a compressed one Passed, a copy cut short or
      with a changed byte Failed, and one with files stored without compression or encrypted Incomplete, saying
      which. An encrypted RAR or one part of a split RAR is not extracted and says why. Without libarchive,
      RAR files offer no Extract or Test archive.
- [ ] Extract a disposable ZIP and a `.tar.gz` that hold a file over 4 GB, or one named `a:b`, to a FAT USB stick: the
      message names the file by its path in the archive, the destination and the reason, and nothing is left on the stick.
- [ ] Compress a disposable folder as `.tar.zst`, then Extract it: the folder comes back unchanged. Select a
      disposable ZIP, TGZ, TAR.ZST, TGZ cut short, TAR.ZST cut short and `.tar` -> Test archive: one dialog
      reports Passed, Passed, Passed, Failed, Failed and Incomplete, and no file or folder appears. An encrypted ZIP asks for its password;
      closing that prompt, or cancelling a running test, reports Incomplete.
- [ ] In a disposable folder run `mkdir -p s/agent; echo a > s/a; ln -s /dev/null s/agent/log;
      python3 -c "import socket; socket.socket(socket.AF_UNIX).bind('s/agent/S.x')"`. Compress `s` as `.zip`, `.tgz` and
      `.tar.zst`: each archive holds the rest, and the message and History name `s/agent/S.x` and `s/agent/log`. With a
      file of some GB in `s`, close the window during the job: a notification names both and stays. Compress only
      `S.x`: it is refused by name and no archive appears.
- [ ] In a disposable folder run `mkdir -p s/run; echo a > s/a; mkfifo -m 620 s/run/pipe; ln -s pipe s/run/alias`,
      compress `s` as `.tgz` and Extract it elsewhere: `ls -l` shows the pipe with its mode and time. Extract it to an
      SSHFS mount: `s/s/run` holds only the link, and the message and History name `s/s/run/pipe`. The same without the
      link on an rclone mount: `s/s/run` is empty. Extract a TAR made with `sudo tar cf d.tar -C / dev/null`: no `null`
      appears, and `d/dev/null` is named.
- [ ] Settings -> turn on Verify copied files. Copy a disposable folder: the job says `Copying and
      verifying` and ends as `Copied and verified`. Move it to another device: the sources go only after
      their copies were compared. Cancel one while a large file is copied: its source stays.
      While a large file is compared, the panel says `Verifying: x of y` with a growing amount, and the
      totals stay. Pause holds that amount; Cancel keeps the source of a move.
      Copy several files and Skip one at the Replace question: the message and History say how
      many files were verified and how many were not copied.
- [ ] Paste a disposable large file into its own folder. Open a second window while the copy runs:
      the copy is listed only in the first window. Paste the file into its own folder a second time
      while the first copy runs: the two copies have their own names and finish byte for byte.
- [ ] Normal right-click shows `Move to trash` option.
- [ ] Shift right-click, and right-click followed by Shift, both show `Permanently delete` option.

### Progress, speed and time remaining

Open the operations panel (footer -> Details) during each case. Use disposable files only, and
take a screenshot or recording of the panel and the footer for each case.

- [ ] Single-file copy (a file of a few hundred MB or more, to another folder or drive): the panel shows
      `x of y` bytes, `0 of 1 file`, a speed and `about N min left` after about a second, and the
      file name. Speed and time change about once per second; the bar rises smoothly.
- [ ] Many-small-files copy (thousands of files plus one large file in the same folder): the bar
      never moves backwards or waits at a file-count boundary; the file name changes quickly
      without moving the speed and time cells; the footer shows the same speed and time left.
- [ ] Pause and resume a running copy: the row and footer say `Pausing` until the copy has stopped, then
      `Paused` (often at once); speed and time left are gone, and the bar, bytes and destination size
      stay as they are. `Resuming` shows until it goes on; after resume the speed returns within about a second and does not
      jump far above the speed from before the pause.
- [ ] Move a folder to another device (for example a USB drive): bytes, files, speed and time left
      are shown while it copies and removes the sources; a rename-only move on one device shows no
      speed.
- [ ] With two copies running, the footer shows the combined speed and time left; with one
      paused, only the running one counts; with both paused it shows `Paused`.
- [ ] Settings -> turn on Run file operations one at a time, then start three copies of large disposable
      files: one runs, the others say `Waiting`, and the footer ends with `2 waiting`. A rename still
      happens at once. Pause: no other copy starts. Cancel a waiting copy: it never creates a file.
      Turn the setting off: the copies left all run.
- [ ] A very long file name is cut in the middle with its extension still visible, and the
      panel does not resize while the numbers change width.
- [ ] Test a large archive while a large copy runs: the panel shows `Test archive "…"` and
      `Copy "…" to "…"`, each with its phase. Cancel either one: it shows `Cancelling…` without
      buttons and goes away, and the other one finishes. Repeat for the other one.

### Advanced navigation & view settings

- [ ] Image and video thumbnails generate & display in local folders.
- [ ] Copy 40 different photos of 24 megapixels from an SFTP folder into a disposable folder that is open: thumbnails
      appear there while the copy runs, and `RssAnon` in `/proc/<pid>/status` stays below 1 GB.
- [ ] Register a thumbnailer in `~/.local/share/thumbnailers` for a type of disposable files whose script only runs
      `sleep 60`, and restart. Open a folder with four such files before an image: after about 10 seconds the image
      has its thumbnail, the four keep their icons and `pgrep sleep` shows none of the script's processes.
      Add a file to the folder: the helper is not started again. Press F5: it is (`pgrep sleep`).
      Search for those files and, after 10 seconds, add files to the folder: no further helper starts.
- [ ] Without a HEIF or AVIF thumbnailer registered, open a copy of `samples/photo` and a portrait photo from an iPhone: each
      shows a thumbnail, and is upright in the grid, the gallery and Details. One cut short with `head -c` keeps its icon.
      The background shows through `badge.avif`, also after the folder is opened again.
- [ ] In a disposable folder, make `picture.svg` a link to `/dev/zero`, `x.png` a named pipe (`mkfifo`), `.hidden` a link
      to `/proc/self/pagemap`, and an SVG with `<image xlink:href="/dev/ptmx"/>` beside a shape, all next to a photo and an
      ordinary SVG: the folder opens at once, the window responds, the last three show previews, and memory stays low.
- [ ] With poppler-utils installed, a text PDF shows its first page in icon view and in Details. Without
      `pdftocairo` on `PATH` (and no PDF thumbnailer registered) it keeps the PDF icon and no fail marker is cached.
- [ ] Gallery preview shows with Spacebar.
- [ ] Details pane shows with Ctrl+Spacebar.
- [ ] With the details pane open, select a photo from a camera, an MP3, a video, a PDF, a `.docx`, an `.odt` and an
      EPUB: each shows its own details below the dates. Hold an arrow key through a folder of photos: moving stays
      smooth. Without `ffprobe` on `PATH`, a video says that it is needed. Edit a tag of the shown file: it is updated.
- [ ] Details of folders (one, several, the current folder, a sidebar entry) show `Not calculated`; selecting
      back and forth causes no disk activity. **Calculate** shows running and then final file count and size,
      `Partial` if a subfolder is unreadable; **Recalculate** picks up changes. Leaving the folder stops a count.
- [ ] Zoom in/out and reset to default zoom work.
- [ ] Ctrl+1 and Ctrl+2 switch between list and icon view.
- [ ] Ctrl+H shows/hides hidden files.
- [ ] Directories can be sorted at top or inline.
- [ ] Settings -> Theme works.
- [ ] Settings -> Type to Search affects behavior as designed.
- [ ] In a disposable folder, search `report type:pdf size>=1KB size<=10KB`: only PDFs named report of 1 to 10 KB
      appear, including those in subfolders. Without filters, the same name search finds them all again.
- [ ] In a disposable folder with old and new files, `modified<1h`, `document: -draft` and `-in:backup` find only
      what they say. On a drive that keeps no creation times (FAT over a network), `created<1d` says files were left out.
- [ ] On a connected network drive with a few hundred files in subfolders, type a search word letter by letter:
      the window keeps responding (scroll, open a menu) throughout, "Searching..." shows until something is found,
      results appear while the search goes on, and those matching the longer word stay in place. Disconnect the
      network during a search: the window still responds and clearing the search works.
- [ ] Search a large folder for `content:absent`: under the results a spinner turns and the counts rise until the row
      says "Search finished". The same row appears in an Open dialog. Stopping the search leaves only the note about
      partial results.
- [ ] In an application's Open dialog limited to one type (such as PDF), search for a name that files of several
      types share: only that type and folders are listed. Change the type during the search: the results follow. A
      click on a pinned file of another type does nothing.
- [ ] In a disposable folder, search `content:"quarterly budget"`: text files (also in subfolders) containing it in
      any case appear, whatever their names; binary files, folders and Trash do not. Search a large folder for a
      missing phrase and clear the search: disk reading stops at once.
- [ ] In a folder with a file named "budget" and a PDF, a `.docx` and a text file that only contain the word, search
      `budget`: the first appears at once and stays on top, the others follow, each with the line containing the word
      below its path and the word in bold. Hovering over a file in grid view shows the line too. Turn off Settings -> Search inside
      files: only the first is found. On a network drive a note says that only names were searched.
- [ ] With poppler-utils installed, `content:"quarterly budget"` also finds a text PDF containing it. Without
      `pdftotext` on `PATH`, the same search still finds the text files and notes under the results that PDFs were
      not searched.
- [ ] In a folder with an EPUB, a `.docx`, an `.odt` and an RTF file made by real programs, `content:` with a
      phrase from each finds that file.
- [ ] With Settings -> Use the desktop's search index on, and LocalSearch running and indexing a disposable folder (outside hidden folders), add a `.odt` containing
      "quarterly budget": `content:"quarterly budget"` in that folder finds it and the text files; the log says
      `LocalSearch matched N files under <folder> in <duration>` (match the folder path after `under`).
      While the index is slow, matching text files appear before that message. Repeat with 180 matching short
      text files: the count reaches 180 while the index is still answering, then includes the indexed ODT.
      Edit a text file to add the phrase and search at once: it is found. Stop it with
      `systemctl --user stop localsearch-3`: the same search still finds the text files and does not start LocalSearch.
- [ ] In two tabs, start `content:"quarterly budget"` searches of two large disposable folders while a copy runs,
      and open Tools -> History: **Searches** lists both with folder, text and rising counts. Stop one: disk reading for
      it ends, its tab keeps its results with a note that they are partial, and the other search and the copy go on.
- [ ] In a disposable folder, search `report type:txt` and choose File -> Save search...: name it, and it appears
      below the favorites, also in a second window and after a restart. Add a matching file in a subfolder, rename
      one away, then click the entry (also while it is shown): the results list the new file and not the renamed one.
      Rename it and Remove from sidebar: no file in the folder changes, and the favorites stay.
- [ ] In a disposable folder with `a/report.txt` and `b/report.txt`, search `report` and select both: Copy and
      Paste into a third folder gives `report.txt` and `report (copy 1).txt` with the two contents; Cut and Paste does
      the same and empties `a` and `b` of them only; Move to trash removes just those two, and Undo restores each to
      its folder. In grid view their tooltips show the two paths.
- [ ] With the [README](README.md#add-your-own-tools)'s example in `context_actions`, start Astrofarer: the Tools menu
      lists the three configured tools above the built-in commands. With nothing selected, only Disk usage
      can be chosen among the custom tools; with a disposable file selected all
      can, and the chosen one gets that file. In split view the outlined pane's selection counts. Add a tool that
      crashes (`sh -c 'kill -SEGV $$'`) and one whose program does not exist while the window is open: both appear in
      the menu, each shows a message, and the window goes on in both cases. In Trash all are grey.
      Open Tools, then File, and each time let a script rewrite the file a few seconds later with more tools, fewer
      and none (`[]`): the menu closes, nothing crashes, and the menu bar shows the new tools. With a mistake in the
      file the menu bar stays as it is. Repeat in a window too narrow for the menu bar: it stays folded in its button.
- [ ] Run the README's Encrypt twice on a disposable file: the first run shows nothing, the second a message with the
      tool, the file and gpg's error code, which stays until it is closed. Run it on that file and two new ones: only
      the first is named, and the others are encrypted. Start a tool that writes a file after 10 seconds
      (`sh -c 'sleep 10; date > "$1/done"' sh %d`) and close Astrofarer: the file appears all the same.
- [ ] Add tools with the steps `tar -cf pack.tar --files=%F`, `date +%Y` and, with `confirm: true`,
      `sh -c 'zip pack.zip %F'`. With a disposable file selected, each shows a message that names the placeholder and
      stays until closed, no question is asked and no file appears. With nothing selected, a tool with
      `sh -c 'touch note-$(date +%F).md'` can be chosen and shows such a message. A step `%d/build.sh` runs the folder's script.
- [ ] Single-click to open setting takes effect.
- [ ] Sorting options work.
- [ ] List view: right-click the header, and View -> Columns: show and hide Modified, Created, Type, Size,
      Owner, Permissions and Extension (Name is not offered). All tabs follow, and the choice survives a restart.
- [ ] With Owner, Permissions and Extension shown, owners and permissions match `ls -l`, and `chmod` on a listed
      disposable file changes its row. Over SFTP the owner is the remote one; where a location reports none, as
      over SMB, the cells are blank and the list is as quick as before.
- [ ] In a disposable Git repository with an ignored file, change a tracked file and create a new one, also in a
      subfolder: they get an `M` disc and a `?` square in grid and list view, over thumbnails too; unchanged and
      ignored files get none. `git add` keeps the `M`. After `git commit`, and after `git restore`, Reload removes it.
      With `core.fsmonitor` set to a script that leaves a mark, opening the folder leaves none, and `.git/index`
      keeps its checksum. Scrolling and switching views does not read `.git/index` again. Middle-click a link to
      the repository and to its subfolder: the new tabs show the same badges at once.
- [ ] In a disposable folder with a file, an image, a folder, a hard link and symbolic links to the file, the image,
      the folder and a missing name: only the symbolic links have an arrow, in list, compact list and grid view, also
      over the thumbnail, when selected, and at the smallest zoom. Opening the working links opens their targets.
      Delete the file: its link stays, with the arrow.
- [ ] Sort ascending and descending by Type, Created, Owner, Permissions and Extension, with folders sorted first and inline. Hide the
      sorted column: the list is sorted by name.
- [ ] Drag each column divider: the resize cursor shows, the divider follows the pointer, headings stay
      over their values, columns stop at a minimum width, and widths survive a restart. Double-click a
      divider to restore that column. Narrow the window until the condensed layout appears and widen it again.
- [ ] Trash and search results show Trashed/Modified and Size only, without dividers or a header menu, and the
      entries of View -> Columns are disabled.
- [ ] Folder sizes: opening a folder counts nothing. **Calculate selected folder sizes** and
      **Calculate all folder sizes** (Tools and right-click menus) count the chosen or all folders, including
      those scrolled out of view: running totals with a spinner and then the size, unreadable ones `≥ size`
      or `Unknown`. Sorting by Size orders them by bytes without counting again. Leaving the folder, grid
      view or hiding the Size column stops the disk activity, and returning starts none. In network shares,
      Trash, Recents and search results both actions are disabled in Tools and absent from the right-click menu.
- [ ] Stop folder sizes: while large folders are counted, **Stop calculating folder sizes** (Tools and
      right-click menus) ends the disk activity at once. Finished sizes stay, running and waiting folders
      show `Stopped`, and calculating them again counts them. With nothing being counted the action is
      disabled in Tools and absent from the right-click menu.
- [ ] View -> Show sizes in bytes: list view shows all digits of file and folder sizes, also in a narrow
      window; the choice survives a restart and turning it off restores the short sizes.
- [ ] List view: Sort -> Group by and the right-click menu offer None, Date modified, Kind and Size. The choice
      is remembered per folder across restarts; other folders follow Settings -> Group list view by. Grid view,
      search results and file dialogs are not grouped; Trash offers Date deleted.
- [ ] Grouped list: click a header to collapse and expand it. With the keyboard, Left goes from a file to its
      header, Left again collapses, Right expands and then enters the section, Enter toggles. Arrows, Home/End,
      Page Up/Down, type-ahead, Shift/Ctrl selection and the rubber band never reach collapsed files.
- [ ] Grouped list: drag files onto a folder row below several headers; rename a file in a collapsed-then-expanded
      section and check that it is selected and scrolled into view.
- [ ] Cutting, copying, and pasting files works.
- [ ] F5 reloads current directory.
- [ ] Left sidebar can be collapsed and expanded.
- [ ] Status bar: item and selected counts and sizes follow mouse, keyboard and rubber-band selection, hidden
      files, and tabs. Folders show no size of their own (`≥` totals) until a folder size action or **Calculate** in
      the details pane counted them, and selecting causes no disk activity. Available space and drive size match `df -H`, follows navigation and a
      copy or delete, and is absent in Trash, Recents and Networks. File dialogs and the desktop have no bar.

### External filesystems

- [ ] Mount a folder with `sshfs`, add it to the sidebar, open it and start copying a large file out of it. Stop its
      server with `kill -STOP`. Click files, open the context, sidebar and menu bar menus, type in the New folder dialog,
      cancel the copy and go to a local folder: each reacts at once. Click the share: the tab stays where it is until
      `kill -CONT`, and then shows the share. `unshare -rm cargo test --lib -- --ignored silent_drive` checks the
      window's own thread against a drive that never answers.
- [ ] Add a network drive (e.g. SFTP) and navigate into it.
- [ ] Plug in a USB drive; able to mount, browse, and eject.
- [ ] Mount a drive (rclone, sshfs) on a folder below home that is in the sidebar: the sidebar and file dialogs show it
      once, and its eject button in the sidebar unmounts it and keeps the folder's row.

### Integrations

- [ ] Desktop icons display as expected
- [ ] Drag-and-drop into Firefox works

### Network share sidebar bookmarks

- [ ] Connect to an SMB share. Right-click its sidebar row -> Add to sidebar saves the share root with its displayed name.
- [ ] Repeat with a child folder selected, multiple items selected, and another tab active. The clicked sidebar share is always bookmarked.
- [ ] The saved share appears once in the sidebar and retains its disconnect control.
- [ ] Change sidebar label, then reconnect the share. The label is preserved and no duplicate bookmark appears.
- [ ] Bookmarking a subfolder does not prevent saving its share root separately.
- [ ] Disconnect the saved share. Its bookmark remains, and clicking it reconnects to the share root.
- [ ] Restart Files with the share unmounted. Its bookmark remains and reconnects when clicked.
- [ ] Remove from sidebar removes the bookmark without disconnecting the share. The mounted share row remains and can be pinned again.
- [ ] Cancel authentication for an unmounted saved share. Files remains usable and does not reopen the prompt.
- [ ] Ctrl+D and File -> Add to sidebar still bookmark selected items.
- [ ] With two Files windows open, bookmarks and labels stay in sync. File dialogs use the same saved label.

### About page

- [ ] Open Help -> About Astrofarer. The page shows the name Astrofarer, the version as `<package version> (astrofarer <hash>, <date>)`
      (with `-dirty` after the hash for a build from uncommitted changes), and `astrofarer --version` prints the same text.
- [ ] The developers are Illya Yalovyy (Astrofarer) and System76 (COSMIC Files); the page shows a copyright line for both,
      the licence GPL-3.0-only, and the comment that Astrofarer is a community fork not affiliated with or supported by System76.
      No private email address is shown.
- [ ] Follow Repository: the Astrofarer repository opens in the browser.
- [ ] Follow Support: the Astrofarer issue tracker opens.
- [ ] Follow Upstream project: https://github.com/pop-os/cosmic-files opens.
- [ ] Follow Illya Yalovyy (Astrofarer) and System76 (COSMIC Files): the mail client opens a new message to the address shown in the link,
      which is not a private address.
- [ ] Follow GPL-3.0-only: the SPDX licence page opens.
- [ ] Build with `ASTROFARER_BUILD_ID=test-1`: About shows `<package version> (test-1)`. Build from a source tree without `.git`:
      About shows `<package version> (astrofarer)`.
