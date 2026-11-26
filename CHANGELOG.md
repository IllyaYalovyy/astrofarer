# Changelog

All notable user-visible changes to Astrofarer are recorded here. The format
follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

### Added

- View > Calculate folder sizes (also in Settings, off by default) shows the total
  size of folders in list view and sorts by it. Folders on local storage are
  counted a few at a time with a running total; unreadable ones are marked as
  partial or unknown. Sizes are remembered until a change is noticed; F5 counts
  again.
- List view has optional Type and Created columns that can be sorted by.
- Right-click the list header, or use View > Columns, to show or hide Modified,
  Created, Type and Size. Drag a column divider to resize; double-click it to
  restore the default width. Choices and widths are remembered. File dialogs,
  Trash and search results keep their columns.
