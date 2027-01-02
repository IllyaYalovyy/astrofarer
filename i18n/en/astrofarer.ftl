app-name = Astrofarer
comment = File manager for the COSMIC desktop
keywords = Folder;Manager;
empty-folder = Empty folder
empty-folder-hidden = Empty folder (has hidden items)
no-results = No results found
searching = Searching...
search-running-names = Searching... {$checked} items checked
search-running-contents = Searching... {$checked} items checked, {$read} files read
search-finished = Search finished
search-pdf-extractor-missing = PDF files were not searched: install {$program} (poppler-utils) to search their text.
search-creation-time-missing = Files whose creation time is not known on this drive were left out.
search-remote-contents-left-out = Only names were searched on this network drive. To search inside its files, use content:word.
search-stopped-partial = The search was stopped. These results are partial.
filesystem = Filesystem
home = Home
networks = Networks
notification-in-progress = File operations are in progress
notification-finished = File operation finished
notification-tool-failed = A tool failed
trash = Trash
recents = Recents
undo = Undo
today = Today

# List view
name = Name
modified = Modified
trashed-on = Trashed
size = Size
column-type = Type
column-created = Created
column-permissions = Permissions
column-extension = Extension
type-folder = Folder
columns = Columns

# Status bar
status-items = {$items} {$items ->
    [one] item
    *[other] items
  }
status-selected = {$selected} selected
status-available = {$size} of {$total} available

# Progress footer
details = Details
dismiss = Dismiss message
operations-running = {$running} {$running ->
    [one] operation
    *[other] operations
  } running ({$percent}%)...
operations-running-finished = {$running} {$running ->
    [one] operation
    *[other] operations
  } running ({$percent}%), {$finished} finished...
operations-waiting = {$title} {$waiting} waiting
pause = Pause
resume = Resume
job-compress = Compress {$name} into "{$to}"
job-copy = Copy {$name} to "{$to}"
into-itself = A folder can't be copied or moved into itself
job-extract = Extract {$name} to "{$to}"
job-move = Move {$name} to "{$to}"
job-test = Test archive {$name}
job-waiting = Waiting
job-preparing = Preparing…
job-compressing = Compressing
job-copying = Copying
job-extracting = Extracting
job-moving = Moving
job-copying-verifying = Copying and verifying
job-moving-verifying = Moving and verifying
job-testing = Testing
job-finishing = Finishing…
job-cancelling = Cancelling…
job-percent = {$phase} ({$percent}%)

# Dialogs

## Compress Dialog
create-archive = Create archive
compression-level = Compression
compression-fast = Fast
compression-normal = Normal
compression-high = High
compression-threads = Compression threads
confirm-password = Confirm password
passwords-do-not-match = The passwords do not match.
zip-encryption = A password encrypts the files with AES-256. File and folder names stay readable without it.

## Copy To Dialog
copy-to-title = Select copy destination
copy-to-button-label = Copy

## Extract Dialog
extract-password-required = Password required
extract-password-archive = Enter the password for "{$name}".
extract-to = Extract To...
extract-to-title = Extract to folder
extract-invalid-zip = "{$name}" is damaged or is not a valid ZIP archive.
extract-invalid-gzip-tar = "{$name}" is damaged or is not a gzip-compressed TAR archive.
extract-invalid-zstd-tar = "{$name}" is damaged or is not a Zstandard-compressed TAR archive.
extract-invalid-tar = "{$name}" is damaged or is not a valid TAR archive.
extract-invalid-bzip2-tar = "{$name}" is damaged or is not a bzip2-compressed TAR archive.
extract-invalid-xz-tar = "{$name}" is damaged or is not an xz-compressed TAR archive.
extract-invalid-7z = "{$name}" is damaged or is not a valid 7z archive.
extract-unsupported-7z-method = "{$name}" is compressed with {$method}, which cannot be read.
extract-unsupported-7z = "{$name}" uses a feature of the 7z format that cannot be read, such as a newer format version.
extract-7z-too-large = "{$name}" needs more memory to unpack than is allowed.
extract-invalid-rar = "{$name}" is damaged or is not a valid RAR archive.
extract-encrypted-rar = "{$name}" is encrypted, and encrypted RAR archives cannot be read.
extract-unsupported-rar = "{$name}" uses a feature of the RAR format that cannot be read.
extract-rar-volume = "{$name}" is one part of a RAR archive split into several files, which cannot be read.
extract-rar-needs-libarchive = "{$name}" is a RAR archive, which can be read only when libarchive is installed.
extract-item-write-failed = Writing "{$item}" from the archive to "{$path}" failed: {$error}
extract-item-save-failed = Saving "{$item}" from the archive to "{$path}" failed: {$error}
extract-unsupported = "{$name}" is not a supported archive.

## Archive test results
test-results = Archive test results
test-history = Archive tests
test-passed = Passed: "{$name}"
test-failed = Failed: "{$name}"
test-incomplete = Incomplete: "{$name}"
test-cancelled = The test was cancelled.
test-no-password = No password was given.
test-password-or-damage = The password may be wrong, or the archive is damaged.
test-unsupported = "{$name}" is in a format that cannot be tested.
test-rar-encrypted = {$count ->
    [one] One file in "{$name}" is encrypted and cannot be checked. No damage was found in what could be checked.
   *[other] {$count} files in "{$name}" are encrypted and cannot be checked. No damage was found in what could be checked.
}
test-rar-unchecked = Some files in "{$name}" are stored without compression or carry no checksum, so they cannot be checked. No damage was found in what could be checked.
test-close = Close

## Empty Trash Dialog
empty-trash = Empty trash
empty-trash-title = Empty trash?
empty-trash-warning = Items in the Trash folder will be permanently deleted

## Mount Error Dialog
mount-error = Unable to access drive

## Move To Dialog
move-to-title = Select move destination
move-to-button-label = Move

## New File/Folder Dialog
create-new-file = Create new file
create-new-folder = Create new folder
file-name = File name
folder-name = Folder name
file-already-exists = A file with that name already exists
folder-already-exists = A folder with that name already exists
name-hidden = Names starting with "." will be hidden
name-invalid = Name cannot be "{$filename}"
name-no-slashes = Name cannot contain slashes

## Open/Save Dialog
cancel = Cancel
create = Create
open = Open
open-file = Open file
open-folder = Open folder
open-in-new-tab = Open in new tab
open-in-new-window = Open in new window
open-item-location = Open item location
open-multiple-files = Open multiple files
open-multiple-folders = Open multiple folders
save = Save
save-file = Save file

## Open With Dialog
open-with-title = How do you want to open "{$name}"?
browse-store = Browse {$store}
other-apps = Other applications
open-with-always = Always use for {$filetype} files
related-apps = Related applications
context-action = Context action
context-action-confirm-title = Run "{$name}"?
context-action-confirm-warning = This will run on {$items} {$items ->
    [one] item
    *[other] items
  }.
context-action-confirm-folder = This will run in the folder "{$folder}".
context-action-no-steps = "{$name}" has no steps to run
context-action-invalid-step = Couldn't run "{$name}": check the quotes in {$step}
context-action-unknown-placeholder = Couldn't run "{$name}": {$placeholder} in {$step} is not a placeholder. For a percent sign, write %%.
context-action-list-placeholder = Couldn't run "{$name}": {$placeholder} in {$step} is only filled in as a word of its own after the program. For a percent sign, write %%.
context-action-items-twice = Couldn't run "{$name}": {$placeholder} stands for all selected items, so {$step} can't name them a second time.
context-action-failed = Couldn't run "{$name}": {$program}: {$error}
context-action-ended = "{$name}" failed: {$reason}
context-action-ended-for = "{$name}" failed for {$items}: {$reason}
context-action-exit-code = {$program} ended with error code {$code}
context-action-stopped = {$program} was stopped by signal {$signal}
run = Run

## Permanently delete Dialog
selected-items = The {$items} selected items
permanently-delete-question = Permanently delete?
delete = Delete
permanently-delete-warning = {$target} will be permanently deleted. This action can't be undone.

## Rename Dialog
rename-file = Rename file
rename-folder = Rename folder
rename-confirm = Rename

## Change Sidebar Label Dialog
sidebar-label = Sidebar label
not-for-sidebar = "{$item}" cannot be kept in the sidebar. Rename "{$name}" first: its name is not valid Unicode text.

## Replace Dialog
replace = Replace
replace-title = "{$filename}" already exists in this location
replace-warning = Do you want to replace it with the one you are saving? Replacing it will overwrite its content.
replace-warning-operation = Do you want to replace it? Replacing it will overwrite its content.
original-file = Original file
replace-with = Replace with
item-folder = Folder: {$path}
replace-link-target = Link target: {$path}
apply-to-all = Apply to all
keep-both = Keep both
skip = Skip

## Set as Executable and Launch Dialog
set-executable-and-launch = Set as executable and launch
set-executable-and-launch-description = Do you want to set "{$name}" as executable and launch it?
set-and-launch = Set and launch

## Run launcher Dialog
run-launcher-title = Run this program?
run-launcher-file = "{$name}" is a launcher, not a document. It runs the command below, which can change or delete your files. Run it only if you trust where it came from.

## Metadata Dialog
open-with = Open with
owner = Owner
group = Group
other = Other
mixed = Mixed
### Mode 0
none = None
### Mode 1 (unusual)
execute-only = Execute-only
### Mode 2 (unusual)
write-only = Write-only
### Mode 3 (unusual)
write-execute = Write and execute
### Mode 4
read-only = Read-only
### Mode 5
read-execute = Read and execute
### Mode 6
read-write = Read and write
### Mode 7
read-write-execute = Read, write, and execute

## Favorite Path Error Dialog
favorite-path-error = Error opening directory
favorite-path-error-description =
    Unable to open "{$path}"
    "{$path}" might not exist or you might not have permission to open it

    Would you like to remove it from the sidebar?
remove = Remove
keep = Keep

# Context Pages

## About
repository = Repository
support = Support
upstream-project = Upstream project
about-comment = Astrofarer is a community fork of COSMIC Files. It is not affiliated with or supported by System76.

## Add Network Drive
add-network-drive = Add network drive
connect = Connect
connect-anonymously = Connect anonymously
connecting = Connecting...
domain = Domain
enter-server-address = Enter server address
network-drive-description =
    Server addresses include a protocol prefix and address.
    Examples: ssh://192.168.0.1, ftp://[2001:db8::1]
### Make sure to keep the comma which separates the columns
network-drive-schemes =
    Available protocols,Prefix
    AppleTalk,afp://
    File Transfer Protocol,ftp:// or ftps://
    Network File System,nfs://
    Server Message Block,smb://
    SSH File Transfer Protocol,sftp:// or ssh://
    WebDAV,dav:// or davs://
network-drive-error = Unable to access network drive
password = Password
remember-password = Remember password
try-again = Try again
username = Username

## Operations
cancelled = Cancelled
history = History
no-history = Nothing here yet. File operations and searches are listed here.
pending = Pending
searches = Searches
search-activity = Searching contents for "{$term}" in {$scope}
search-activity-progress = {$checked} items checked, {$read} files read, {$found} found
stop-search = Stop search
progress = {$percent}%
progress-cancelled = {$percent}%, cancelled
progress-failed = {$percent}%, failed
progress-pausing = {$percent}%, pausing
progress-paused = {$percent}%, paused
progress-resuming = {$percent}%, resuming
progress-state-pausing = Pausing
progress-state-paused = Paused
progress-state-resuming = Resuming
progress-bytes = {$done} of {$total}
progress-files = {$done} of {$total} {$total ->
        [one] file
        *[other] files
    }
progress-verifying = Verifying: {$done} of {$total}
progress-speed = {$speed}/s
time-left-under-minute = less than a minute left
time-left-minutes = about {$minutes} min left
time-left-hours = about {$hours} h left
time-left-hours-minutes = about {$hours} h {$minutes} min left
time-left-days = more than {$days} {$days ->
        [one] day
        *[other] days
    } left
failed = Failed
failed-operation = Operation failed
failed-operations = Operations failed
item-and-others = "{$name}" and {$others} more
failed-compress = Couldn't compress {$name}
archive-already-exists = "{$name}" already exists and was not replaced. Choose another archive name.
archive-duplicate-entry = "{$name}" would be added to the archive more than once. Select each item only once, without also selecting items inside a selected folder.
archive-zip-name = "{$name}" has a name that is not valid Unicode text, which a ZIP archive cannot store. Choose .tgz or .tar.zst instead.
archive-zip-pipe = "{$name}" is a named pipe, or a link to one, which a ZIP archive cannot store. Choose .tgz or .tar.zst instead.
archive-only-special = Nothing that can be put into an archive is selected, so no archive was created: {$names}. Sockets, devices and links to them hold no content that could be stored. Leave them where they are: a running program may be using them.
archive-link-above = "{$name}" is a link to "{$target}", a folder that contains the link itself or the items you are compressing, so it cannot be put into the archive. Compress the items beside the link instead, and leave the link where it is.
archive-link-broken = "{$name}" is a link to "{$target}", which is missing or cannot be opened, so it cannot be put into the archive. Compress the other items instead, or put back what the link leads to.
archive-read-failed = "{$name}" could not be read, so no archive was created: {$error}. Check that you are allowed to open it, or compress the other items without it.
archive-file-cut-short = "{$name}" ended before its full size was read, so no archive was created. Another program probably made it shorter meanwhile. Try again once that program is done, or compress the other items without it.
destination-create-failed = Couldn't create temporary data for "{$path}": {$error}
destination-write-failed = Writing to "{$path}" failed: {$error}
destination-save-failed = Saving "{$path}" to storage failed: {$error}
destination-publish-failed = Moving the finished result to "{$path}" failed: {$error}
temporary-left-behind = Temporary data couldn't be removed and may remain at "{$path}".
temporary-copy-left-behind = Temporary data of the copy couldn't be removed and may remain at "{$path}". Check it, and move or delete it if you don't need it, before trying again.
partial-left-behind = A partly copied file may remain at "{$path}". It was left there because another program may have put a file there. Check that file, and move or delete it if you don't need it, before trying again.
gio-copy-cancelled = The file service confirmed cancellation of the copy to "{$path}". A partial file may remain there. Check it before retrying. The original at "{$source}" was kept.
gio-copy-cancel-unconfirmed = The file service reported cancellation, but could not confirm that writes to "{$path}" have stopped. The destination may still change. Check it before retrying. The original at "{$source}" was kept.
gio-copy-finished-before-cancel = The file service reported that the copy to "{$path}" finished before cancellation was confirmed. Check that file before retrying. The original at "{$source}" was kept.
gio-copy-stop-error = The file service could not confirm that the copy to "{$path}" stopped: {$error}. The destination may still change. Check it before retrying. The original at "{$source}" was kept.
gio-copy-stop-no-response = The file service did not confirm that the copy to "{$path}" stopped. The destination may still change. Check it before retrying. The original at "{$source}" was kept.
gio-copy-unsupported = The file service does not support copying "{$name}" to this location. Try copying to a different location.
copy-not-created = The storage did not accept "{$name}" as a new item, so nothing was written there and the original was kept. Check that it has room and allows new items there, then try again, or copy it to another place first.
destination-name-taken = Something else now has the name "{$name}". It was left as it is. Move or rename it, then try again.
copy-name-lost = "{$name}" was not copied: while it was being copied, another program put its own file under that name or changed the empty file that held it. That file was left as it is. Move or rename it, then copy again.
move-selected-twice = "{$path}" is selected more than once, so nothing was moved. Select it only once, then move again.
move-selected-inside = "{$path}" is inside the folder "{$folder}", which is also selected, so nothing was moved. Select it only once, or select just the containing folder, then move again.
move-unconfirmed = The destination didn't confirm that "{$path}" is complete: {$error}
move-unconfirmed-source = Source to check: "{$path}".
move-unconfirmed-partial = The move partially completed. The last completed move was from "{$from}" to "{$to}".
move-unconfirmed-retry = Check the original source paths and their destinations before trying again or deleting anything. Retry only the items that still need to move.
failed-copy = Couldn't copy {$name}
step-folder = The folder "{$name}" could not be created in the destination: {$cause}
step-link = The link "{$name}" could not be created in the destination: {$cause}
step-publish = "{$name}" could not be given its final name: {$cause}
step-remove = The original "{$name}" was not removed after it was copied: {$cause}
step-remove-folder = The original folder "{$name}" was not removed after its contents were moved: {$cause}
step-read = The original "{$name}" could not be read: {$cause}
step-create = The copy of "{$name}" could not be created: {$cause}
step-write = The copy of "{$name}" could not be written: {$cause}
step-save = The copy of "{$name}" could not be saved to storage: {$cause}
step-check = The copy of "{$name}" could not be checked against the original: {$cause}
step-replace = "{$name}" could not take the place of the existing file: {$cause}
step-place = "{$name}" could not be placed in the destination folder: {$cause}
step-rename = "{$name}" could not be renamed into the destination folder: {$cause}
step-service = The file service could not copy "{$name}": {$cause}
step-special = "{$name}" is a pipe, socket or device, which cannot be copied or moved.
step-same-file = "{$name}" was left as it is: the destination is the same file.
step-source-needed = "{$name}" was not written: the file in that place is still needed as a source for this move.
step-source-kept = The original "{$name}" was kept: {$reason}
source-kept-destination-changed = the file it was to replace was changed by another program.
source-kept-copy-changed = it or its copy was changed by another program, or the move was stopped.
not-a-regular-file = a link or special file was found where the file should be.
staged-left-behind = The item is still at "{$path}", under the temporary name it had during the move. Rename or move it from there.
step-no-parent = "{$name}" was not copied: its destination has no folder.
failed-trash = Couldn't move {$name} to the trash
failed-delete = Couldn't delete {$name}
failed-empty-trash = Couldn't empty the trash
failed-extract = Couldn't extract {$name}
failed-move = Couldn't move {$name}
failed-create = Couldn't create {$name}
failed-remove-from-recents = Couldn't remove {$name} from recents
failed-rename = Couldn't rename {$name}
failed-restore = Couldn't restore {$name}
restore-not-in-trash = "{$name}" was not found in Trash, so it was not restored.
restore-failed = "{$name}" was not restored: {$reason}
failed-launch = Couldn't launch {$name}
failed-set-permissions = Couldn't set permissions for {$name}
failed-verify = Couldn't test {$name}
cancelled-compress = Compress {$name}
cancelled-copy = Copy {$name}
cancelled-trash = Move {$name} to the trash
cancelled-delete = Delete {$name}
cancelled-empty-trash = Empty the trash
cancelled-extract = Extract {$name}
cancelled-move = Move {$name}
cancelled-create = Create {$name}
cancelled-remove-from-recents = Remove {$name} from recents
cancelled-rename = Rename {$name}
cancelled-restore = Restore {$name}
cancelled-launch = Launch {$name}
cancelled-set-permissions = Set permissions for {$name}
cancelled-verify = Test {$name}
complete = Complete
compressing = Compressing {$items} {$items ->
        [one] item
        *[other] items
    } from "{$from}" to "{$to}" ({$progress})...
compressed = Compressed {$items} {$items ->
        [one] item
        *[other] items
    } from "{$from}" to "{$to}"
compressed-without-special = {$completed}. Left out, because an archive cannot hold sockets, devices or links to them: {$names}
names-and-others = {$names} and {$others} more
copy_noun = Copy
pasted-image = Pasted Image
pasted-text = Pasted Text
pasted-video = Pasted Video
creating = Creating "{$name}" in "{$parent}"
created = Created "{$name}" in "{$parent}"
copying = Copying {$items} {$items ->
        [one] item
        *[other] items
    } from "{$from}" to "{$to}" ({$progress})...
copied = Copied {$items} {$items ->
        [one] item
        *[other] items
    } from "{$from}" to "{$to}"
copied-verified = Copied and verified {$items} {$items ->
        [one] item
        *[other] items
    } from "{$from}" to "{$to}"
copied-verified-left-out = Finished copying from "{$from}" to "{$to}": {$verified} {$verified ->
        [one] file
        *[other] files
    } verified, {$left} {$left ->
        [one] file
        *[other] files
    } not copied
deleting = Deleting {$items} {$items ->
        [one] item
        *[other] items
    } from {trash} ({$progress})...
deleted = Deleted {$items} {$items ->
        [one] item
        *[other] items
    } from {trash}
emptying-trash = Emptying {trash} ({$progress})...
emptied-trash = Emptied {trash}
extracting = Extracting {$items} {$items ->
        [one] item
        *[other] items
    } from "{$from}" to "{$to}" ({$progress})...
extracted = Extracted {$items} {$items ->
        [one] item
        *[other] items
    } from "{$from}" to "{$to}"
extracted-with-note = {$completed}. {$note}
not-restored = Not restored: {$names}. Devices are never restored from an archive, and named pipes only on a drive that can hold them.
verifying = Testing "{$name}" ({$progress})...
setting-executable-and-launching = Setting "{$name}" as executable and launching
set-executable-and-launched = Set "{$name}" as executable and launched
setting-permissions = Setting permissions for "{$name}" to {$mode}
set-permissions = Set permissions for "{$name}" to {$mode}
moving = Moving {$items} {$items ->
        [one] item
        *[other] items
    } from "{$from}" to "{$to}" ({$progress})...
moved = Moved {$items} {$items ->
        [one] item
        *[other] items
    } from "{$from}" to "{$to}"
moved-verified = Moved and verified {$items} {$items ->
        [one] item
        *[other] items
    } from "{$from}" to "{$to}"
moved-partly-verified = Moved {$items} {$items ->
        [one] item
        *[other] items
    } from "{$from}" to "{$to}": {$verified} {$verified ->
        [one] file
        *[other] files
    } verified, the rest moved without copying
moved-verified-left-out = Finished moving from "{$from}" to "{$to}": {$verified} {$verified ->
        [one] file
        *[other] files
    } verified, {$left} {$left ->
        [one] file
        *[other] files
    } not moved
completed-with-skipped = {$completed}. Skipped items were kept in the source.
verification-failed = Verification failed: the copy of "{$name}" does not match the original. The original was kept.
permanently-deleting = Permanently deleting {$items} {$items ->
        [one] item
        *[other] items
    }
permanently-deleted = Permanently deleted {$items} {$items ->
        [one] item
        *[other] items
    }
removing-from-recents = Removing {$items} {$items ->
        [one] item
        *[other] items
    } from {recents}
removed-from-recents = Removed {$items} {$items ->
        [one] item
        *[other] items
    } from {recents}
renaming = Renaming "{$from}" to "{$to}"
renamed = Renamed "{$from}" to "{$to}"
restoring = Restoring {$items} {$items ->
        [one] item
        *[other] items
    } from {trash} ({$progress})...
restored = Restored {$items} {$items ->
        [one] item
        *[other] items
    } from {trash}
unknown-folder = unknown folder

## Open with
menu-open-with = Open with...
default-app = {$name} (default)
search-application = Search by app name

## Show details
show-details = Show details...
type = Type: {$mime}
items = Items: {$items}
item-size = Size: {$size}
item-created = Created: {$created}
item-modified = Modified: {$modified}
item-accessed = Accessed: {$accessed}
calculating = Calculating...
calculating-progress = {$size} in {$files} {$files ->
    [one] file
    *[other] files
  } so far...
dir-size-counted = {$size} in {$files} {$files ->
    [one] file
    *[other] files
  }
dir-size-partial = Partial: at least {$size} in {$files} {$files ->
    [one] file
    *[other] files
  }
dir-size-not-calculated = Not calculated
recalculate = Recalculate
checksum = {$kind} checksum
calculate = Calculate
error = Error

## What a file says about itself
detail-title = Title: {$value}
detail-artist = Artist: {$value}
detail-album = Album: {$value}
detail-album-artist = Album artist: {$value}
detail-track = Track: {$value}
detail-disc = Disc: {$value}
detail-genre = Genre: {$value}
detail-composer = Composer: {$value}
detail-published = Published: {$value}
detail-publisher = Publisher: {$value}
detail-author = Author: {$value}
detail-subject = Subject: {$value}
detail-keywords = Keywords: {$value}
detail-description = Description: {$value}
detail-language = Language: {$value}
detail-taken = Taken: {$value}
detail-camera = Camera: {$value}
detail-lens = Lens: {$value}
detail-exposure = Exposure: {$value}
detail-focal-length = Focal length: {$value}
detail-location = Location: {$value}
detail-altitude = Altitude: {$value}
detail-copyright = Copyright: {$value}
detail-software = Software: {$value}
detail-dimensions = Dimensions: {$value}
detail-color-depth = Color depth: {$value} bits per pixel
detail-duration = Duration: {$value}
detail-video = Video: {$value}
detail-audio = Audio: {$value}
detail-subtitles = Subtitles: {$value}
detail-frame-rate = Frame rate: {$value} fps
detail-bit-rate = Bit rate: {$value}
detail-container = Container: {$value}
detail-created = Content created: {$value}
detail-edited = Content edited: {$value}
detail-edited-by = Edited by: {$value}
detail-application = Application: {$value}
detail-producer = Producer: {$value}
detail-pages = Pages: {$value}
detail-page-size = Page size: {$value}
detail-pdf-version = PDF version: {$value}
detail-sheets = Sheets: {$value}
detail-slides = Slides: {$value}
detail-words = Words: {$value}
# As in track 3 of 9
detail-position = {$number} of {$total}
detail-channels = {$count ->
    [1] mono
    [2] stereo
    *[other] {$count} channels
  }
# $program is the name of a command, such as ffprobe
detail-missing-program = Install {$program} to see more about this file.

## Settings
settings = Settings
single-click = Single click to open
show-recents = Recents folder in the sidebar
search-contents = Search inside files
search-contents-description = After the names, searches also look for the words in documents and text files. Files on network drives are only read for content:word.
use-desktop-index = Use the desktop's search index
use-desktop-index-description = Lets content searches ask LocalSearch, if it runs, before reading files.
search-memory = Memory for searching
search-memory-description = Remembers file names for quick searches in the same folder. What does not fit is read again for each search.
search-memory-size = {$megabytes} MB
search-memory-off = Off
verify-copies = Verify copied files
verify-copies-description = Read each copy back and compare it with the original before a move deletes it. Takes longer.
queue-operations = Run file operations one at a time
queue-operations-description = In each window, a copy, move, deletion or archive job waits until the one before it ends. Good for slow drives and networks.

### Appearance
appearance = Appearance
theme = Theme
match-desktop = Match desktop
dark = Dark
light = Light

### Type to search
type-to-search = Type to search
type-to-search-recursive = Searches the current folder and all subfolders
type-to-search-enter-path = Enters the path to the directory or file
type-to-search-select = Selects the first matching file or folder

# Context menu
add-to-sidebar = Add to sidebar
clear-recents-history = Clear Recents history
compress = Compress...
copy-to = Copy to...
delete-permanently = Delete permanently
eject = Eject
extract-here = Extract
verify-archive = Test archive
new-file = New file...
new-folder = New folder...
new-document = New document
open-in-terminal = Open in terminal
move-to = Move to...
move-to-trash = Move to trash
restore-from-trash = Restore from trash
remove-from-sidebar = Remove from sidebar
change-sidebar-label = Change sidebar label
save-search = Save search...
save-search-title = Save search
move-up = Move up
move-down = Move down
sort-by-name = Sort by name
sort-by-modified = Sort by modified
sort-by-size = Sort by size
sort-by-trashed = Sort by delete time
sort-by-type = Sort by type
sort-by-created = Sort by created
sort-by-owner = Sort by owner
sort-by-permissions = Sort by permissions
sort-by-extension = Sort by extension
remove-from-recents = Remove from recents

# Menu

## File
file = File
new-tab = New tab
new-window = New window
reload-folder = Reload folder
rename = Rename...
close-tab = Close tab
quit = Quit

## Edit
edit = Edit
cut = Cut
copy = Copy
copy-path = Copy path
parent-folder = Parent folder
paste = Paste
select-all = Select all

## View
zoom-in = Zoom in
default-size = Default size
zoom-out = Zoom out
view = View
grid-view = Grid view
list-view = List view
show-hidden-files = Show hidden files
list-directories-first = List folders first
calculate-selected-folder-sizes = Calculate selected folder sizes
calculate-all-folder-sizes = Calculate all folder sizes
folder-size-waiting = Waiting…
folder-size-counting = {$size}…
folder-size-partial = ≥ {$size}
folder-size-unknown = Unknown
folder-size-stopped = Stopped
stop-folder-sizes = Stop calculating folder sizes
exact-sizes = Show sizes in bytes
git-modified = Changed since the last Git commit
git-untracked = Not tracked by Git
split-view = Split view
switch-pane = Switch pane
swap-panes = Swap panes
compare-folders = Compare folders
compare-one-sided = Only in this pane
compare-newer = Newer than in the other pane
compare-size-differs = Size differs from the other pane
compare-content-differs = Contents differ from the other pane
compare-contents = Compare contents
compare-contents-progress = Compared {$done} of {$total} pairs of files of the same size
select-changed = Select changed files
sync-to-other-pane = Copy differences to other pane...
sync-preview = Copy differences to other pane
sync-preview-direction = Copy {$count ->
    [one] 1 selected entry
   *[other] {$count} selected entries
} from {$from} to {$to}.
sync-preview-kept = Nothing is deleted: entries found only in {$to} are kept. Copying asks before replacing an entry.
sync-new = New
sync-replace = Replaces the existing entry
sync-replace-newer = Replaces a newer file
sync-missing-folder = Not copied: its folder is not in the destination
sync-into-itself = Not copied: it holds the destination
sync-folder-in-the-way = Not copied: a folder of this name is in the destination
sync-file-in-the-way = Not copied: a file of this name is in the destination
sync-nothing = None of the selected entries differ from the other pane
open-in-split-view = Open in split view
gallery-preview = Gallery preview
menu-settings = Settings
menu-about = About Astrofarer

## Sort
sort = Sort
sort-a-z = A-Z
sort-z-a = Z-A
sort-newest-first = Newest first
sort-oldest-first = Oldest first
sort-smallest-to-largest = Smallest to largest
sort-largest-to-smallest = Largest to smallest
sort-type-a-z = Type A-Z
sort-type-z-a = Type Z-A
sort-newest-created = Newest created
sort-oldest-created = Oldest created
sort-owner-a-z = Owner A-Z
sort-owner-z-a = Owner Z-A
sort-permissions-ascending = Permissions ascending
sort-permissions-descending = Permissions descending
sort-extension-a-z = Extension A-Z
sort-extension-z-a = Extension Z-A

## Tools
tools = Tools

## Help
help = Help

## Group by (list view)
group-by = Group by
group-by-default = Group list view by
group-by-none = None
group-by-modified = Date modified
group-by-trashed = Date deleted
group-by-kind = Kind
group-by-size = Size
group-count = {$items ->
    [one] {$items} item
    *[other] {$items} items
}
group-folders = Folders
group-yesterday = Yesterday
group-previous-7-days = Previous 7 days
group-previous-30-days = Previous 30 days
group-no-date = No date
group-size-huge = 1 GB or more
group-size-large = 100 MB to 1 GB
group-size-medium = 1 MB to 100 MB
group-size-small = 100 KB to 1 MB
group-size-tiny = Under 100 KB
group-size-empty = Empty
group-size-unknown = Unknown size
