# Changelog

All notable user-visible changes to Astrofarer are recorded here. The format
follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

## [1.31.3] - 2027-01-02

### Added

- Searches also look inside files, without `content:`. Files with matching names are
  found first and stay on top; then those follow that have the words in their text, or
  some there and the others in the name. This leaves out words shorter than 3 letters,
  files over 64 MB and network drives, where `content:` still searches everything.
  **Settings -> Search inside files** turns it off.
- Filters may have spaces around their value, as in `content: word`, `in: reports` or
  `size > 5MB`.
- In list view, a file found by its contents shows the line with the found words. In grid
  view the line is in the tooltip.
- A row under the results shows whether a search still runs: a spinner with the number of
  items checked and files read, and then "Search finished".
- The details pane shows what a file says about itself:
  - Images: dimensions, color depth, and from Exif data when, where and with what camera,
    lens and exposure a photo was taken.
  - Audio: title, artist, album, track, year, genre, duration, format and bit rate.
  - Videos: duration, dimensions, frame rate, codecs, audio and subtitle languages, recording
    time, camera and place. This needs `ffprobe` from FFmpeg.
  - Documents: title, author, pages, words, slides or sheets, dates and application of
    PDF (with `pdfinfo` from poppler-utils), Word, Excel, PowerPoint and OpenDocument
    files, and title, authors and publisher of EPUB books.

  Files are read in the background, and only while the pane shows them.
- **Settings -> Run file operations one at a time** makes copies, moves, deletions and
  archive jobs of a window wait for each other, for slow drives and networks. It is off by
  default. Waiting jobs are listed in the operations panel, where each can be cancelled.
  Quick actions such as renaming do not wait, and a paused job keeps its turn.
- A **Tools** menu runs your own scripts and programs on the selected files or the current
  folder. Tools are set up in a file, as described in the
  [README](README.md#add-your-own-tools). They are the entries already offered in the context
  menu, which can now also use the current folder (`%d`), start in it, name a file more than
  once, and show a message when they cannot be started.
- A tool whose command has a placeholder that would not be filled in, such as `%F` inside a
  longer word or the `%Y` of `date +%Y`, is not run, and a message names the placeholder.
  Placeholders are now also filled in the program, as in `%d/build.sh`.
- A message tells when a tool from the **Tools** or context menu ends with an error, such as an
  encryption whose output file already exists. It names the tool, the files it failed for and
  the error code, and stays until you close it.
- With **Verify copied files** on, the operations panel shows how much of the current file has been
  compared with its original, as in `Verifying: 1.2 GB of 4.0 GB`.
- HEIC and HEIF photos, as phones take them, have thumbnails and open in the gallery, upright and
  without any other program installed.
- AVIF images have thumbnails and open in the gallery without any other program installed.
  Their transparent areas stay transparent.
- Files and folders whose names are not valid Unicode text, as on old drives and in old
  archives, are listed, also in Trash, in searches and in file dialogs. The unreadable
  letters are shown as `�`. These items can be selected, opened, copied, moved, renamed
  and deleted like any other, and compressed to `.tgz` or `.tar.zst`, and keep their names
  unless renamed. **Copy path** gives a `file://` address for them, as text cannot hold such
  a path. The sidebar cannot keep them until they are renamed, and says so.

### Changed

- The menus are sorted by what their entries do. **View** keeps only what changes the view, and now
  has Reload folder. **Sort** also has Group by and List folders first. The **Tools** menu also has
  folder sizes, comparing and copying between panes, History and Settings, and the new **Help** menu
  has About. **File** has Open in split view, and **Edit** has Copy path.
- The panel called "Edit history" is now called "History".

### Fixed

- **Delete permanently**, which the File menu shows while Shift is held, moved files to the
  trash. It now asks and deletes them, like the same entry of the right-click menu.
- Keys pressed while a message or question is open no longer act on the window behind it,
  whether the sidebar, the search box, the path bar or the files were used last. Enter used
  to open the selected files or the clicked sidebar entry, starting programs, and Delete
  used to move files to the Trash, for example at "Operations failed". Escape closes the
  message, also in file dialogs, where it used to close the whole dialog or clear the
  selection.
- A network share or drive that has stopped answering no longer freezes the window. While the
  share is silent you can click, go to other folders, open menus and name dialogs, and cancel a
  copy that is stuck on it. A folder opens once its drive has answered; going elsewhere
  meanwhile gives up on it, and each further press of Back, Forward or Up leads one folder on.
- A RAR5 archive whose download or copy stopped exactly between two files is now
  reported as damaged by Extract and Test archive; before, the files that had
  arrived were extracted as if they were all. An archive in the older RAR4
  format cut at such a place is still extracted without a warning, because a
  complete one may end the same way.
- Extracting a TAR archive, such as a `.tgz` or `.tar.zst`, gives back a named pipe as a pipe,
  no longer as an empty ordinary file. A pipe that the drive cannot hold, as on a FAT stick or a
  cloud drive mounted with rclone, and a device are left out instead of replaced by an empty
  file, and the message and the history name them.
- The question about replacing a file shows its whole name also when it is long and has no
  spaces, instead of cutting it off at the edge of the dialog.
- Copying photos, from an SSH folder or elsewhere, no longer makes the app use gigabytes of
  memory while the receiving folder is open. Every new file started the thumbnails there
  again beside those still being made. Thumbnails now stay on screen while files arrive, and
  at most four are made at once for each drive, also while scrolling through photos.
- Search in an Open or Save dialog lists only files of the type chosen in the dialog, as
  its folders do, and changing the type searches again. A click on a pinned file of another
  type no longer hands it to the application.
- Extracting an archive whose own name is not valid Unicode text no longer reports success
  without extracting anything.
- A thumbnail helper that gets stuck on a file is stopped after 10 seconds, so it no
  longer keeps the other files without thumbnails. The next registered helper is tried,
  and if none works the file keeps its icon. A file whose helper ran out of time, as on a
  busy computer or a slow drive, is tried again when you open or reload its folder or
  start a search that lists it. If the file has changed since, as when it was still being
  written, it is also tried the next time the open folder is listed again, for example
  when another file arrives.
- MKV videos show a frame again on desktops that call them `video/matroska` while the video
  thumbnailer is registered for `video/x-matroska`, such as Fedora COSMIC. Thumbnailers are
  now found under any alias of a file's type, and one listed under several runs only once.
- A folder with a crafted picture, `.hidden` file or launcher no longer freezes the app or uses
  up the memory. Previews and launcher names are read only from regular files, not from pipes or
  devices. An SVG is shown without the other files it refers to; one that unpacks to more than
  16 MB, or holds a picture too large to preview, gets the normal icon. A `.hidden` file or
  launcher over 1 MB is ignored; such a launcher is listed under its file name.
- Closing the window with a paused job, or with a job waiting at the Replace question, now
  cancels that job and removes its partial data, so the app no longer stays running in the
  background. Jobs queued behind such a job are cancelled too. Running jobs still finish.
- A change in the folder, or a copy finishing, no longer shifts the gallery to another
  picture, so Delete moves the picture shown to Trash and no other. Arrow and Shift-arrow
  keys in the list also go on from the same file. The gallery closes if its picture is
  removed or renamed, and Delete in the gallery now shows and selects the next picture.
- Skipping a file while moving a folder onto one of the same name no longer ends the move
  with "Directory not empty" and files left in both places. Everything else is moved, the
  skipped file stays in its folder, and a message and the history say so.
- Undo after moving files to Trash brings back exactly those files, not an older one of
  the same name deleted earlier, also for names with letters outside ASCII. Restoring
  now carries on past a file that cannot come back and names it.
- `content:"two words"` also finds the words where a line ends between them, as in most
  PDF files, and words written with joined letters (ﬁ, ﬂ) or a typographic apostrophe.
- The status bar shows the available space together with the size of the drive, as in
  `1.2 TB of 4.0 TB available`.
- A drive mounted on a folder that is in the sidebar, such as an rclone mount in the home
  folder, no longer has a second row. The folder's own row has the eject button. File
  dialogs also show such drives and saved network shares once.
- Opening a launcher (`.desktop` file) that was downloaded, extracted or received no longer
  runs its command at once. A question first shows the file's real name and the command, and
  Enter cancels. Such a file is listed under its real name with the launcher icon, not with
  the name and icon it states, and its own actions are not in the context menu. Launchers in
  the applications folders of the system and the user start as before.
- Going Up, Back or Forward out of a hidden folder with hidden files off no longer leaves
  that folder selected where it is not shown, so Delete, Cut, Copy and dragging cannot take
  it along. Reload and finished operations likewise select no hidden item while hidden
  files are off.
- Moving or copying files whose names differ only in case, or in dots and spaces at the end,
  no longer loses one of them where these are one name, as on a FAT stick. The Replace
  question is shown for the second one, also after an earlier Replace with "Apply to all". If
  it replaces the first one, the original of the first stays where it was.
- A copy or move no longer fails with "the destination is the same file" when the destination
  leads back to the source, as through a linked folder. What is already in its place stays, and
  the other items go on.
- Dropping a selection onto a link that leads into one of the selected folders is no longer
  refused as a whole. The other items are copied or moved. A move leaves that folder as it was
  and says why, and a copy puts a copy of the folder there.
- Compressing a folder that contains a link to another folder no longer leaves an empty folder
  in its place. The link is kept if it leads to a folder that is in the archive too; otherwise
  the files behind it are stored. A link that leads nowhere, or to a folder that contains the
  selection, stops the job with a message naming it, and no archive is created. So does an
  item that cannot be read, also one behind a link.
- Compressing a folder that holds sockets, as the settings folders of running programs do,
  devices, or links to them such as one to `/dev/null`, no longer refuses the whole folder. These
  items are left out, and a message and the history name them. If the window was closed
  meanwhile, a desktop notification does.
- Compressing to `.tgz` or `.tar.zst` while another program writes to one of the files no longer
  leaves an archive that cannot be extracted. A file that grows is stored with the length it had
  when its turn came. If a file becomes shorter while it is read, the job stops with a message
  naming it, and no archive is created. Files on drives that report no used space for them are
  stored with their content instead of zeros.
- Open and Save dialogs return the file that was clicked. A file pinned to the sidebar is
  opened itself, not what is selected in the list. In a Save dialog it shows its folder and
  fills in its name. Saving over a search result asks about that file and no longer writes one
  of the same name in the searched folder. The Replace question shows the folder of the file.
- Where a folder is chosen, as in "Move to...", clicking a pinned file or double-clicking a
  file in the list no longer starts the action.
- With **Verify copied files** on, a copy or move in which files were skipped no longer says that
  everything was verified. The message and the history give the number of files verified and the
  number not copied or moved. If part of a move was only renamed, they say so.
- When a drive refuses an item of a ZIP or TAR-based archive, for example a file that is too
  large or a name it does not allow, the message names that item and the reason, not only the
  destination. A link or folder refused this way, or a network share that is lost
  meanwhile, is no longer called a damaged archive.
- A damaged `.tar`, `.tar.bz2` or `.tar.xz` is called damaged, without the name of a hidden
  temporary folder or the text "failed to iterate over archive".

## [1.18.3] - 2026-12-25

### Added

- `content:` also searches the text of EPUB and FB2 books, Word, Excel and PowerPoint
  files (`.docx`, `.xlsx`, `.pptx`), OpenDocument files, HTML pages and RTF files,
  without any other program. Files with a password are left out.
- Searches can be narrowed down further, and all filters can be combined:
  - `modified<6h` finds what changed in the last 6 hours and `modified>30d` what did
    not change for 30 days (`m`, `h`, `d`, `w`, `y`). `created` works the same.
  - `modified:today`, `modified:2026-12` or `modified>=2026-12-01` compare dates.
  - `audio:`, `video:`, `image:`, `document:`, `archive:` and `code:` find a kind of
    file, as in `audio: beethoven`.
  - `-draft`, `-type:pdf` or `-in:backup` leave out a word, a type or a folder with all
    below it. `in:reports` finds only what is below a folder of that name.
  - `name:*.tar.*` compares the whole name, with `*` for any text and `?` for any
    character. `regex:^IMG_\d{4}` finds a regular expression in the name.
- The path bar has a button that opens the parent folder (Alt+Up) and one that
  copies the path of the current folder.
- The header has buttons for grid view, list view, sorting and split view, which
  act on the focused pane and show what is in effect. The sort button lists each
  column once; choosing the one in effect reverses it. Its menu also has Group by
  and List directories first. A narrow window leaves out the split button.
- **View -> Split view** (F3) shows a second file pane beside the first, opened
  at the same folder. Each pane keeps its own folder, history, selection and
  scroll position; clicking in a pane uses that pane, and the menus and shortcuts
  act on it. Turning it off closes the pane that is not focused and keeps the
  focused one where it is.
- A split view belongs to its tab: the tab bar shows it as one tab named after
  both folders, other tabs are shown alone or with a split of their own, and
  going back to the tab brings back both panes. **Ctrl+W** closes the focused
  pane; the tab's close button closes both.
- In split view the focused pane has a thicker accent outline, and selections
  in the other pane are drawn muted. **F6** (View -> Switch pane) moves the
  focus to the other pane, **Ctrl+U** (View -> Swap panes) swaps the sides and
  **Ctrl+Shift+Enter** (Open in split view) shows the selected folder, or the
  current one, in the other pane, splitting the window first if needed. The
  context menus of folders and of sidebar entries offer it as well. The
  focus stays where it was, so shortcuts keep acting on the outlined pane.
- In split view, **View -> Compare folders** (Shift+F2) marks how the two
  folders differ, matching entries by name (in search results, by their path
  from the searched folder). Names found in one pane only are bold and green,
  the newer of two files has a bold orange date, and files of different sizes
  a bold accent-colored size; in grid view the tooltip says which. The marks
  follow changes to either folder and go away with the split view. Only the
  listed details are compared: no file is opened or changed, folders are not
  compared by their contents, and times less than 2 seconds apart count as equal.
- In split view, **View -> Compare contents** reads the files of the same name
  and size in both panes and marks those whose bytes differ, with a bold name.
  A dialog shows its progress; Cancel stops reading at once and keeps what was
  already compared. Files compared before are not read again until either is
  listed changed. **View -> Select changed files** selects, in both panes, the
  entries found in one pane only, the newer files and those of other size or bytes.
- In split view, **View -> Copy differences to other pane...** previews copying
  the selected entries of the focused pane that differ from the other pane's
  into the other pane's folder: it names both folders and lists each target as
  new, replacing an entry or replacing a newer file. Cancel copies nothing; the
  copy asks before replacing, as any copy does, and never deletes, so entries
  found only in the other pane are kept. A file cannot replace a folder of the
  same name, nor a folder a file, so such entries are listed as not copied and
  left out of the copy; if nothing else is selected, Copy stays disabled.
- In split view, files dragged from one pane can be dropped on a folder in the
  other pane or on the other pane's empty area; the target is highlighted while
  the files are over it. Holding Ctrl copies them and Shift moves them, even to
  another drive, also when pressed after reaching the target; without a key
  they are moved (copied to another drive). A folder dropped or pasted into itself or a folder inside it
  is refused with a message, and nothing is copied or moved.
- Files dragged near the top or bottom edge of a folder's items scroll them,
  faster closer to the edge, also in the pane without the focus; released
  there, they go into the folder now under them, which is highlighted. In split view
  files dropped from other apps, on a sidebar favorite or on a tab reach that
  pane, folder or tab whichever pane is focused.
- Searches can be saved in the sidebar. While a search is shown, **File ->
  Save search...** (also in the right-click menu of the results) keeps its
  folder, text and filters under a name of your choice. Its sidebar entry,
  below the favorites, runs the search again each time it is opened, so it
  lists the files that match then. Right-click it to open it in a new tab,
  rename it or remove it; removing it changes no file.
- **Open item location** has the shortcut Ctrl+Alt+O and a File menu entry for
  search and Recent results. It opens a tab per folder of the selected results,
  selects exactly those files (even if several share a name) and leaves the
  search tab as it was.
- Searches can be filtered by file type and size. Add `type:pdf` (an
  extension), `type:image` (a kind of file), `type:image/png`, `type:folder` or
  `type:file`, several separated by commas, and `size>=10MB` or `size<1GB`
  (also `>`, `<=`, and units B, KB, MB, GB, TB or KiB, MiB, GiB, TiB) to the
  search text. Results must match every filter; size filters leave out folders.
  Filters alone, such as `type:pdf size>1MB`, search every name.
- Searches can look inside plain text files with `content:word` or
  `content:"a phrase"`, ignoring case, in the folder and its subfolders or in
  Recent files. Only such searches read files; binary files are skipped and
  Trash is not searched. Changing or clearing the search stops the reading.
- Content searches also find text in PDF files, using `pdftotext` from
  poppler-utils. Without it, PDFs are left out, other files are still found,
  and the search notes that `pdftotext` is needed.
- PDF files show their first page in icon view, list view and Details. A
  thumbnailer registered for PDFs is used first; otherwise the page is drawn
  with `pdftocairo` from poppler-utils. Without either, PDFs keep their icon,
  and the preview appears once a helper is installed.
- While LocalSearch (the desktop's file indexer) runs, content searches in a
  folder take its matches among the files it has indexed and has not seen
  change since, so those files are not read again and indexed documents such as
  OpenDocument files can be found by their text. Other files are read as before,
  so nothing found before is missed, and without LocalSearch the search works
  as it did. It is never started for a search.
- Running content searches are listed in the operations panel (Edit -> History)
  under **Searches**, with the folder searched, the search text, how many items
  were checked and files read, and the results found so far. **Stop** ends one
  search only: other searches and file operations go on, and the results found
  are kept and marked as partial.
- **New document**, in the File menu and the menu of a folder's empty area,
  lists the files of your Templates folder (`XDG_TEMPLATES_DIR`), with its
  subfolders as submenus. Choosing one copies its contents into the folder under
  the template's name, numbered if that name is taken. Nothing is replaced, run
  or made executable. Without templates the entry is not shown.
- Open and folder selection dialogs offer **New Folder** (also Ctrl+Shift+N)
  like the Save dialog and enter the new folder. File dialogs offer it only in
  folders you can write to.
- Pausing a transfer or archive job shows **Pausing** until its work has
  actually stopped, then **Paused**, and **Resuming** until it goes on again.
  Progress stays where it was. A file that GVFS copies by itself cannot be
  paused part way: the job stays **Pausing** until that file is done.
- While a large file (64 MiB or more) is copied to a new name, that name
  holds an empty file and the content appears there once it is complete.
- A status bar below the files shows the number of items and selected items,
  their size, and the available space of the drive when it is known. Folders add
  to the size only once something else has counted them; `≥` marks a total
  that is not complete.
- Added Latvian translations and expanded Georgian and Vietnamese coverage.
- **Verify copied files**, a switch in Settings that is off by default, reads
  every copied file back and compares it with the original. A copy that differs
  fails the operation, is not kept, and replaces nothing; a move then deletes no
  original. Moves within one drive copy nothing and so compare nothing.
- 7z archives can be extracted and tested, with a password if they are
  encrypted. A 7z that uses a compression method or a format feature that cannot be read
  says so, and nothing is extracted from it.
- RAR and RAR5 archives can be extracted and tested when the system's
  libarchive is installed; the packages recommend it. Encrypted RAR files and
  archives split into several files cannot be read, and say so. Test archive
  reports a RAR as Incomplete when libarchive cannot check all of it: files
  stored without compression, files without a checksum and encrypted files.
- **Test archive** in the context menu checks ZIP and gzip-compressed TAR
  files for damage by reading every entry, without extracting anything. Each
  selected archive is reported as Passed, Failed or Incomplete.
- The operations panel names each compression, extraction, archive test, copy
  and move with its items, and says whether it is preparing, working, finishing,
  paused or cancelling. A cancelled job no longer shows controls while it stops.
- List view has optional Owner, Permissions and Extension columns, chosen like
  the others from the list header's menu or **View > Columns**, and can be sorted
  by them. Permissions are written as in `ls -l` (`rwxr-xr-x`). Names of owners
  are looked up in the background: until one is known, or if there is none, its
  number is shown. Values a location does not report are blank. Where a narrow
  view cannot hold all chosen columns, the last ones are left out until it is wider.
- In the working tree of a local Git repository, files changed since the last
  commit, staged or not, have a round **M** badge on their icon or thumbnail, and
  files Git does not track a square **?**, in grid and list view; in grid view the
  tooltip says which. Unchanged files, ignored files and folders have none. The
  status is read in the background when the folder is opened or refreshed or its
  files change; after a commit, refresh the folder. Nothing a repository configures
  is run and nothing in it is written. As filters such as Git LFS or git-crypt are
  not run either, a file that uses one counts as changed once it is written again,
  even with the same contents, until the next `git status`. Repositories with
  SHA-256 objects, reftable references, or a split or sparse index cannot be read
  and show no badges.
- Symbolic links have a small arrow in the lower left corner of their icon or
  thumbnail in list, compact list and grid view, also in search results and Trash.
  Links whose target is missing, which folders left out before, are now listed and
  marked too.

### Changed

- Content searches no longer ask LocalSearch, the desktop's file indexer, unless
  **Settings -> Use the desktop's search index** is on. Astrofarer reads the files itself.
- The words of a search are found in any order: `annual report` also finds
  "Report annual.txt". Put them in quotes, `"annual report"`, to find them exactly so.
  This also applies to saved searches.
- The path bar looks the same on every filesystem: it starts with the home folder
  or the mount that holds the current folder, under the name of its bookmark if
  there is one. Network folders show each folder below their mount, and Alt+Up
  works in them.
- The searches of a window together use at most 64 MB of memory to remember the names
  in searched folders. **Settings -> Memory for searching** changes this or turns it off;
  folders that do not fit are still searched, but read again for each search. The
  names are never written to disk.
- Search results no longer include the searched folder itself when its name
  matches, so selecting all of them to move or delete does not take that folder.
- Searching lists the names in a folder once and answers each further letter from
  memory. Results that match the longer word stay in place while the rest are
  looked for, an unfinished search says "Searching..." instead of "No results
  found", and repeating a recent search shows what it finds again at once while
  the folder is listed anew. Network drives connected in Astrofarer are asked once
  per folder instead of several times per result.
- When a copy or move fails, the dialog names the item that failed, says in plain
  words which step failed (reading the original, creating, placing, renaming,
  writing, saving or checking the copy, replacing a file, removing the original,
  or listing and saving) and gives the system's cause, such as "Permission
  denied" or "Directory not empty", instead of the program's internal terms and
  both full paths. The log still records
  the step and the full paths of every failure. A failed replacement or move
  that leaves a temporary file or a staged item behind gives its full path and
  what to do about it; when nothing remains, it says nothing about leftovers.
- Details no longer counts folders on its own. **Calculate** counts a folder's
  files and their total size, **Recalculate** counts them again, and a result
  that could not include everything is marked **Partial**.
- Opening an archive starts the application registered for its type, as for
  other files, instead of asking where to extract it. Without one, **Open With**
  appears. **Extract here**, **Extract to** and **Test archive** stay in the
  context menu.
- Opening an RPM or DEB package hands it to an installer registered for it.
  Without one, **Open With** appears, so an archive tool no longer opens a
  package unless you chose it as the default. Astrofarer does not install
  packages itself.
- Astrofarer has a new blue folder launcher icon with a small star.
- Updated translations in nine other languages from [COSMIC Files #2129](https://github.com/pop-os/cosmic-files/pull/2129).
- Astrofarer has its own launcher, settings, and packages. Use `astrofarer`
  to start it. It can be installed alongside COSMIC Files and selected as the
  default file manager.

### Removed

- Copy progress stays within the running job. Pause and Resume remain available
  while that job is active. Saved copy records and the Interrupted copies panel
  have been removed.
- RPM and DEB packages no longer include `astrofarer-applet`. COSMIC's
  desktop applet handles desktop icons and the file manager D-Bus service.

### Fixed

- Tabs and windows showing a network folder are named after the folder, not its
  address.
- Searching no longer freezes the window, for minutes on network drives and in
  short stalls on local disks. Files, folders and servers are asked about results
  and typed letters in the background only.
- Results of a search on a slow drive appear as they are found, not all at its end.
- In file dialogs, a change in the searched folder no longer clears the results.
- Network drives mounted while Astrofarer runs are recognized as such, so their
  files are not read to find out their type.
- Clicking the other split pane while the View or Sort menu is open no longer
  crashes Astrofarer. Options the focused pane does not offer are shown disabled.
- Opening the File menu after adding the first template to the Templates folder,
  or removing the last one, no longer crashes Astrofarer.
- When a copy or move of a folder fails, the message names the failed file by its
  place in that folder (for example `2023/May/report.pdf`), so files of one name
  in different subfolders can be told apart.
- History lists cancelled jobs separately (including cancelling a Replace
  question), reports failed jobs at their actual progress, and names documents
  created from templates by their final name.

- Folder counts in Details omit network, automatic and virtual mounts below
  the selected folder, just as list-view sizes do. Skipping network or automatic
  mounts marks the count as partial. Local mounted drives are still counted.

- Details and the status bar forget folder counts when a change to the folder
  is detected. Calculate again to get the new size and file count.

- Content searches show direct file matches while LocalSearch is still answering,
  then include its indexed matches without duplicates.

- In Open and Save dialogs, **Open item location** (Ctrl+Alt+O) opens the
  first selected search result or recent file’s folder and selects the chosen
  items in that folder. Back returns to the results.

- A RAR archive made with the "encrypt file names" option is no longer called
  damaged when extracted: it says that encrypted RAR archives cannot be read,
  asks for no password and leaves no folder, and Test archive still reports it
  as encrypted.
- A 7z archive that fails to extract or test with a password given is no longer
  reported as "password required" when the cause is something else: a full or
  lost destination now says so, a damaged archive without encryption is
  reported as damaged and Cancel never turns into a password question. A wrong
  or missing password for an encrypted archive still asks for it.
- Archive password prompts name the archive and its location. Extraction resumes
  at the archive asking for a password, keeping previously extracted folders.

- Creating a ZIP of a folder that holds a named pipe, socket or device, or a
  link to one, no longer hangs: it fails at once, naming the item, and leaves
  no archive behind. Creating a TGZ or TAR.ZST of a folder with a named pipe,
  which used to fail, now stores the pipe. The message for a socket or device
  no longer tells you to move it out of the folder, which could cut a running
  program off; it suggests compressing the other items instead.
- Copying or moving onto an existing file whose name is not valid Unicode text,
  as old archives and drives can leave behind, now asks whether to replace it,
  showing replacement marks for what cannot be read. Previously the job was
  cancelled without a question.
- Cancelling a file-service copy requests cancellation even if progress stalls.
  If storage may still be writing, the message identifies the destination to
  check before retrying. The source and any possible partial copy are kept.
  If the service rejects a copy as unsupported, the message suggests another
  destination even when a partial file remains.

- **Apply to all** in the Replace question of a copy or move now counts only
  the conflicts still left, so it goes down after each answered question
  instead of keeping the starting number.
- **Copy to** and **Move to** check the chosen folder as pasting does: a
  folder is not put into itself.
- The dialogs for a new file, a new folder and a new name now say that a name
  is taken when a link that leads nowhere has it, instead of offering to go on.
- **Rename** no longer replaces another item that took the new name after the
  dialog was shown: it fails and both items stay as they were.
- **New file** no longer empties a file that took the same name after the
  dialog was shown: it fails and the file keeps its contents.
- A paused move to the Trash no longer stops every other file operation until
  it is resumed.
- A malformed answer from the search index no longer stops the search with a
  crash.
- Items inside a folder in the Trash show the right original location when
  the folder had letters outside ASCII in its path. Each byte of such a letter
  was shown as a separate wrong character.
- **Extract** now unpacks a .tar.gz or .tar.bz2 whose compressed data is
  several parts joined together, as fast parallel compressors such as pbzip2
  make, wherever the split is. Previously only the first part was read, so the
  archive was called damaged or only some of the files appeared while the job
  reported success. If a later part is damaged or cut short, extraction fails
  and no folder is created. Archives that failed or came out incomplete can be
  extracted again.
- **Keep both** now works for files and folders whose names are already as long
  as the drive allows, such as some saved web pages and downloads, and so does
  pasting one into its own folder. The end of the name is cut to make room for
  the number, and the extension stays. Previously the job failed with "File name
  too long".
- Moving a folder together with an item inside it, as search results can list
  them, or the same item twice, is now refused before anything moves, also when
  dropped on the folder's parent or pasted into the folder. The message names the
  item and asks to select it only once or select just the folder. Previously the
  folder moved first and the move stopped partly done. A drag to another drive
  or mount, which copies, still copies both.
- Compressing no longer leaves out files and folders whose names are not valid
  Unicode text while reporting success. TAR archives now store those names as
  they are. A ZIP cannot, so creating one fails and names the first such item.
- A copy or move no longer replaces a file that another job or program puts at
  the destination just after Astrofarer found the name free. It asks about that
  file as about any existing one, and only **Replace** overwrites it. The question
  of a copy or move now also offers **Keep both**. Copies that fall back to the
  desktop's file service (as to phones) no longer delete what is at the
  destination first, and say what to do if it refuses to create the file. When a
  failed copy cannot tell its own partly copied file from another program's, it
  leaves the file and says where it is. Moves
  within a network folder or phone without hard links rename the file instead
  of failing after a conflict, and a copy over a link that leads nowhere asks first.
- A copy of a file of 64 MiB or more now fails, naming the file, when another
  program replaces, writes to or touches the empty file holding its name. That
  file is left as it is, and the copy is not counted as done.
- Retrying an interrupted move with **Replace** finishes moving files already
  linked at the destination. Dragging across mount points keeps the sources.
- Moves that fall back to GIO save the copied file before removing the source.
- Files dragged across the tab bar no longer switch to a tab they only passed
  over; only resting on a tab shows it. A folder scrolled partly out of view no
  longer takes drops meant for the location bar or status bar over it.
- Copying or moving several items that share a name, such as search results
  from different folders, into one folder keeps them all: each later one gets a
  numbered name, while one already in that folder keeps its own. A move used to
  let the last one replace the others without asking, and **Keep both** never
  takes the name meant for another item of the same copy or move. Choosing
  **Replace** with **Apply to all** keeps other items in the move under their
  own names. The replace dialog says which folder each file is in, and in the
  grid view the tooltip of a search or Recent result shows its full path.
- When a network share or other mounted destination does not confirm that a move
  reached it, the move stops and reports any known partial completion. It asks
  you to check the source and destination paths before retrying.
- Moving no longer deletes a source file that changed or was replaced after it
  reached the destination, or one whose move was cancelled while the destination
  was being saved. Such a move is reported as failed or cancelled.
- Extracting archives selected from different folders, as in search results or
  Recents, puts each one next to its archive instead of all in one folder.
- When compression or extraction cannot write its result, for example because a
  network share or drive was disconnected, the error names the failed step and
  the destination, and any temporary file or folder that could not be removed.
- A folder extracted from a TAR-based archive (`.tar`, `.tar.gz`, `.tar.zst`
  and others) appears only once its files are saved to the drive, as with ZIP,
  7z and RAR. This also saves whatever else is waiting to be written to that
  drive. If the drive goes away while saving, no folder appears and the error
  names the saving step.
- Cancelling or pausing compression and extraction takes effect while a large
  file or a folder with many items is being processed, not only afterwards.
- A cancelled or failed extraction, such as of a damaged archive or with a wrong
  password, no longer leaves a partial folder: the folder appears only once it is
  complete. Compressed TAR files with a bad checksum are now reported as damaged.
- ZIP and gzip-compressed TAR files can be extracted when their name suggests
  another type, and a damaged or unsupported file now gets a plain explanation.
- ZIP and TGZ archives can be created from items outside the folder the archive
  is saved in, such as results from several folders.
- Creating an archive stops with a message if its name is already taken, instead
  of saving it as a copy, or if the selection would add an item to it twice.
- Compressing a folder with a dot in its name, such as `release-1.2`, suggests
  the whole name for the archive.
- A ZIP archive is no longer encrypted if a password is typed and then erased.

## [1.11.0] - 2026-11-27

### Added

- Favorites in the sidebar can be reordered: drag them with the mouse, use Move
  up and Move down in their context menu, or press Ctrl+Shift+Up/Down on a
  focused favorite. A folder dragged between favorites is added at that place.
- List view can group files under section headers: View > Group by, or the
  right-click menu, by Date modified (Date deleted in Trash), Kind or Size.
  Headers show a count and collapse by click or keyboard. The choice is
  remembered for each folder; the default for other folders is in Settings.
  Grid view, search results and file dialogs are not grouped.
- **Calculate selected folder sizes** and **Calculate all folder sizes**, in the
  View and right-click menus of list view, show the total size of folders and
  sort by it. Folders on local storage are counted a few at a time with a running
  total; unreadable ones are marked as partial or unknown. Nothing is counted
  until asked, and sizes are forgotten on leaving or reloading the folder.
- **Stop calculating folder sizes**, in the same menus while folders are being
  counted, keeps the finished sizes and marks the other folders **Stopped**.
- View > **Show sizes in bytes** shows every byte of the file and folder sizes
  in list view.
- List view has optional Type and Created columns that can be sorted by.
- Right-click the list header, or use View > Columns, to show or hide Modified,
  Created, Type and Size. Drag a column divider to resize; double-click it to
  restore the default width. Choices and widths are remembered. File dialogs,
  Trash and search results keep their columns.

### Fixed

- List view's Created column, and sorting by it, now work for network and other
  GVFS locations whose backend reports a creation time.
