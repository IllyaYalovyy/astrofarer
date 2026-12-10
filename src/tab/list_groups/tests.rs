// SPDX-License-Identifier: GPL-3.0-only

use std::collections::HashMap;
use std::path::PathBuf;
use std::{fs, io};

use cosmic::iced::core::renderer::Headless;
use cosmic::iced::core::widget::Tree;
use cosmic::iced::core::{Layout, clipboard, layout, mouse};
use cosmic::iced::keyboard::Modifiers;
use cosmic::iced::{Point, Rectangle, Size};
use cosmic::{Element, widget};
use jiff::{ToSpan, Zoned};
use tempfile::TempDir;
use test_log::test;

use super::super::{Command, HeadingOptions, Message, Mode, Tab, View};
use super::{GROUP_HEADER_HEIGHT, ListEntry};
use crate::config::{IconSizes, TabConfig, ThumbCfg};
use crate::fl;
use crate::grouping::{GroupBy, GroupKey, SizeGroup};
use crate::location::Location;

const FRAME: Size = Size::new(900.0, 640.0);
const HEADER: f32 = GROUP_HEADER_HEIGHT as f32;
/// How far below the pointer the "Group by" entry of the background context menu is.
const GROUP_BY_ENTRY: f32 = 308.0;

/// Name, size and age in days; `None` for an old date in 2001. A trailing slash is a folder.
const FILES: [(&str, u64, Option<i32>); 7] = [
    ("docs/", 0, Some(0)),
    ("music/", 0, None),
    ("apple.txt", 5, Some(0)),
    ("banana.png", 200_000, Some(1)),
    ("cherry.txt", 0, Some(4)),
    ("damson.png", 2_000_000, Some(20)),
    ("elder.txt", 10, None),
];

/// A listed folder of [`FILES`]. With `fake_types` the text files are of the kind
/// `.../x-astrofarer-alpha` and the pictures `...-beta`, whatever the system knows.
fn fixture(fake_types: bool) -> io::Result<(TempDir, Tab)> {
    let dir = tempfile::tempdir()?;
    let today = Zoned::now().date();
    for (name, size, age) in FILES {
        let path = dir.path().join(name.trim_end_matches('/'));
        if name.ends_with('/') {
            fs::create_dir(&path)?;
        } else {
            // Sparse, so that sizes cost no storage
            fs::File::create(&path)?.set_len(size)?;
        }
        let date = match age {
            Some(days) => today.checked_sub(days.days()).unwrap(),
            None => jiff::civil::date(2001, 6, 15),
        };
        let noon = date
            .at(12, 0, 0, 0)
            .to_zoned(jiff::tz::TimeZone::system())
            .unwrap();
        let time = filetime::FileTime::from_unix_time(noon.timestamp().as_second(), 0);
        filetime::set_file_mtime(&path, time)?;
    }
    let location = Location::Path(dir.path().to_owned());
    let (parent_item_opt, mut items) = location.scan(IconSizes::default());
    if fake_types {
        for item in &mut items {
            if !item.metadata.is_dir() {
                let kind = if item.name.ends_with(".txt") {
                    "alpha"
                } else {
                    "beta"
                };
                item.mime = format!("application/x-astrofarer-{kind}").parse().unwrap();
            }
        }
    }
    let mut tab = Tab::new(
        location,
        TabConfig::default(),
        ThumbCfg::default(),
        None,
        widget::Id::unique(),
        None,
    );
    tab.parent_item_opt = parent_item_opt;
    tab.set_items(items);
    tab.size_opt.set(Some(FRAME));
    tab.item_view_size_opt.set(Some(FRAME));
    Ok((dir, tab))
}

fn grouped(group_by: GroupBy) -> io::Result<(TempDir, Tab)> {
    let (dir, mut tab) = fixture(true)?;
    send(&mut tab, Message::SetGroupBy(group_by));
    Ok((dir, tab))
}

fn send(tab: &mut Tab, message: Message) -> Vec<Command> {
    tab.update(message, Modifiers::empty())
}

fn shift(tab: &mut Tab, message: Message) {
    tab.update(message, Modifiers::SHIFT);
}

fn ctrl(tab: &mut Tab, message: Message) {
    tab.update(message, Modifiers::CTRL);
}

fn index(tab: &Tab, name: &str) -> usize {
    tab.items_opt()
        .unwrap()
        .iter()
        .position(|item| item.name == name)
        .unwrap_or_else(|| panic!("{name} is listed"))
}

/// The text a row draws for `name`, which has break opportunities added.
fn shown(tab: &Tab, name: &str) -> String {
    tab.items_opt().unwrap()[index(tab, name)]
        .display_name
        .clone()
}

fn name(tab: &Tab, index: usize) -> String {
    tab.items_opt().unwrap()[index].name.clone()
}

/// The names in listing order, collapsed or not.
fn order(tab: &Tab) -> Vec<String> {
    tab.column_sort()
        .unwrap()
        .into_iter()
        .map(|(_, item)| item.name.clone())
        .collect()
}

fn selected(tab: &Tab) -> Vec<String> {
    let mut names: Vec<_> = tab
        .items_opt()
        .unwrap()
        .iter()
        .filter(|item| item.state.selected)
        .map(|item| item.name.clone())
        .collect();
    names.sort();
    names
}

/// Where the keyboard is: an item name, or `# label` for a section header.
fn at(tab: &Tab) -> String {
    if let Some(key) = &tab.focused_group {
        assert!(
            selected(tab).is_empty(),
            "nothing is selected on a header: {:?}",
            selected(tab)
        );
        format!("# {}", short(&key.label()))
    } else {
        tab.select_focus.map_or_else(String::new, |i| name(tab, i))
    }
}

fn short(label: &str) -> String {
    label.trim_start_matches("application/x-astrofarer-").into()
}

/// The headers and rows as listed: `# label (count)` and names.
fn listing(tab: &Tab) -> Vec<String> {
    tab.arrange_list()
        .unwrap()
        .entries
        .iter()
        .map(|entry| match entry {
            ListEntry::Header { key, count, .. } => format!("# {} ({count})", short(&key.label())),
            ListEntry::Item { item, .. } => item.name.clone(),
        })
        .collect()
}

fn key(tab: &Tab, label: &str) -> GroupKey {
    tab.grouped_items()
        .unwrap()
        .into_iter()
        .filter_map(|(key, ..)| key)
        .find(|key| short(&key.label()) == label)
        .unwrap_or_else(|| panic!("a section {label}"))
}

fn toggle(tab: &mut Tab, label: &str) {
    let key = key(tab, label);
    send(tab, Message::ToggleGroup(key));
}

fn rect(tab: &Tab, name: &str) -> Rectangle {
    let _ = tab.arrange_list();
    tab.items_opt().unwrap()[index(tab, name)]
        .state
        .rect_opt
        .get()
        .unwrap_or_else(|| panic!("{name} has a place"))
}

fn header(tab: &Tab, label: &str) -> Rectangle {
    let _ = tab.arrange_list();
    tab.header_rect(&key(tab, label)).unwrap()
}

const BY_KIND: [&str; 10] = [
    "# Folders (2)",
    "docs",
    "music",
    "# alpha (3)",
    "apple.txt",
    "cherry.txt",
    "elder.txt",
    "# beta (2)",
    "banana.png",
    "damson.png",
];

#[test]
fn sections_have_a_fixed_order_and_the_sort_applies_within_them() -> io::Result<()> {
    let (_dir, mut tab) = grouped(GroupBy::Kind)?;
    assert_eq!(listing(&tab), BY_KIND);

    // Reversing the sort reverses the rows, not the sections
    send(&mut tab, Message::SetSort(HeadingOptions::Name, false));
    assert_eq!(
        listing(&tab),
        [
            "# Folders (2)",
            "music",
            "docs",
            "# alpha (3)",
            "elder.txt",
            "cherry.txt",
            "apple.txt",
            "# beta (2)",
            "damson.png",
            "banana.png",
        ]
    );

    // Largest first, within each section too
    send(&mut tab, Message::SetSort(HeadingOptions::Size, false));
    send(&mut tab, Message::SetGroupBy(GroupBy::Size));
    assert_eq!(
        listing(&tab),
        [
            "# Folders (2)",
            "docs",
            "music",
            "# 1 MB to 100 MB (1)",
            "damson.png",
            "# 100 KB to 1 MB (1)",
            "banana.png",
            "# Under 100 KB (2)",
            "elder.txt",
            "apple.txt",
            "# Empty (1)",
            "cherry.txt",
        ]
    );
    assert_eq!(key(&tab, "Folders"), GroupKey::Folders);
    assert_eq!(key(&tab, "Empty"), GroupKey::Size(SizeGroup::Empty));

    // Newest first; folders lead their section only because "folders first" is on
    send(&mut tab, Message::SetSort(HeadingOptions::Name, true));
    send(&mut tab, Message::SetGroupBy(GroupBy::Modified));
    assert_eq!(
        listing(&tab),
        [
            "# Today (2)",
            "docs",
            "apple.txt",
            "# Yesterday (1)",
            "banana.png",
            "# Previous 7 days (1)",
            "cherry.txt",
            "# Previous 30 days (1)",
            "damson.png",
            "# 2001 (2)",
            "music",
            "elder.txt",
        ]
    );
    Ok(())
}

#[test]
fn hidden_files_are_neither_listed_nor_counted() -> io::Result<()> {
    let (_dir, mut tab) = grouped(GroupBy::Kind)?;
    let apple = index(&tab, "apple.txt");
    tab.items_opt_mut().unwrap()[apple].hidden = true;
    assert_eq!(
        listing(&tab)[3..6],
        ["# alpha (2)", "cherry.txt", "elder.txt"]
    );
    send(&mut tab, Message::SelectFirst);
    send(&mut tab, Message::ItemDown);
    send(&mut tab, Message::ItemDown);
    assert_eq!(at(&tab), "cherry.txt");

    tab.config.show_hidden = true;
    assert_eq!(listing(&tab), BY_KIND);
    Ok(())
}

/// Rows and headers of the list as built, laid out on their own: list coordinates are
/// then those of the recorded rectangles.
fn lay_out<'a>(
    element: &mut Element<'a, Message>,
    size: Size,
) -> (Tree, layout::Node, cosmic::Renderer) {
    let renderer = cosmic::iced::futures::executor::block_on(<cosmic::Renderer as Headless>::new(
        cosmic::iced::Font::DEFAULT,
        cosmic::iced::Pixels(14.0),
        Some("tiny-skia"),
    ))
    .expect("headless renderer");
    let mut tree = Tree::new(element.as_widget());
    let node = element.as_widget_mut().layout(
        &mut tree,
        &renderer,
        &layout::Limits::new(Size::ZERO, size),
    );
    (tree, node, renderer)
}

fn text_bounds(tab: &Tab, text: &str) -> Option<Rectangle> {
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        FRAME,
        tab.list_view(Modifiers::empty(), None).1,
    );
    ui.find(text).ok().map(|found| found.bounds())
}

/// Vertical extents of the drop targets of the list, those of its folder rows.
fn drop_targets(tab: &Tab) -> Vec<(f32, f32)> {
    let mut element = tab.list_view(Modifiers::empty(), None).1;
    let (tree, node, renderer) = lay_out(&mut element, FRAME);
    let mut destinations = clipboard::DndDestinationRectangles::new();
    element
        .as_widget()
        .drag_destinations(&tree, Layout::new(&node), &renderer, &mut destinations);
    let mut targets: Vec<_> = destinations
        .as_ref()
        .iter()
        .map(|d| (d.rectangle.y as f32, d.rectangle.height as f32))
        .collect();
    targets.sort_by(|a, b| a.0.total_cmp(&b.0));
    targets
}

#[test]
fn rows_and_headers_are_drawn_where_they_are_recorded() -> io::Result<()> {
    let (_dir, tab) = grouped(GroupBy::Kind)?;
    let row = f32::from(tab.list_metrics().row_height);

    // Header, rule, rows with rules between, rule, header
    assert_eq!(
        (header(&tab, "Folders").y, header(&tab, "Folders").height),
        (0.0, HEADER)
    );
    assert_eq!(rect(&tab, "docs").y, HEADER + 1.0);
    assert_eq!(rect(&tab, "music").y, HEADER + row + 2.0);
    assert_eq!(header(&tab, "alpha").y, HEADER + 2.0 * row + 3.0);
    assert_eq!(
        rect(&tab, "apple.txt").y,
        header(&tab, "alpha").y + HEADER + 1.0
    );
    assert_eq!(rect(&tab, "damson.png").height, row);

    // The text of every row and header is centred on its rectangle
    for file in order(&tab) {
        let drawn = text_bounds(&tab, &shown(&tab, &file)).unwrap();
        assert!(
            (drawn.center_y() - rect(&tab, &file).center_y()).abs() <= 1.0,
            "{file}: drawn at {drawn:?}, recorded {:?}",
            rect(&tab, &file)
        );
    }
    for (label, count) in [("Folders", 2), ("alpha", 3), ("beta", 2)] {
        let text = key(&tab, label).label();
        let drawn = text_bounds(&tab, &text).unwrap();
        assert!(
            (drawn.center_y() - header(&tab, label).center_y()).abs() <= 1.0,
            "{label}: drawn at {drawn:?}, recorded {:?}",
            header(&tab, label)
        );
        let count = fl!("group-count", items = count);
        assert!(text_bounds(&tab, &count).is_some(), "{label}: {count}");
    }

    // Files are dropped on folder rows where those rows are now
    let folder_rows = ["docs", "music"].map(|name| (rect(&tab, name).y, row));
    assert_eq!(drop_targets(&tab), folder_rows);
    Ok(())
}

#[test]
fn drop_targets_follow_folders_below_other_sections() -> io::Result<()> {
    // By date the folder "music" is near the bottom, below five headers
    let (_dir, tab) = grouped(GroupBy::Modified)?;
    let row = f32::from(tab.list_metrics().row_height);
    assert!(rect(&tab, "music").y > 4.0 * HEADER + 4.0 * row);
    assert_eq!(
        drop_targets(&tab),
        ["docs", "music"].map(|name| (rect(&tab, name).y, row))
    );
    Ok(())
}

#[test]
fn only_visible_rows_and_headers_are_built() -> io::Result<()> {
    let (_dir, mut tab) = grouped(GroupBy::Kind)?;
    let row = f32::from(tab.list_metrics().row_height);
    let short_view = Size::new(FRAME.width, HEADER + 2.0 * row);
    tab.size_opt.set(Some(short_view));

    assert!(text_bounds(&tab, &shown(&tab, "docs")).is_some());
    assert!(text_bounds(&tab, &shown(&tab, "elder.txt")).is_none());
    assert!(text_bounds(&tab, &key(&tab, "beta").label()).is_none());

    // Scrolled to the end, the first section is no longer built
    let bottom = rect(&tab, "damson.png");
    tab.scroll_opt = Some(cosmic::iced::widget::scrollable::AbsoluteOffset {
        x: 0.0,
        y: bottom.y + bottom.height - short_view.height,
    });
    assert!(text_bounds(&tab, &shown(&tab, "docs")).is_none());
    assert!(text_bounds(&tab, &key(&tab, "Folders").label()).is_none());
    assert!(text_bounds(&tab, &shown(&tab, "damson.png")).is_some());
    assert!(text_bounds(&tab, &key(&tab, "beta").label()).is_some());
    Ok(())
}

#[test]
fn arrows_home_and_end_follow_the_order_on_screen() -> io::Result<()> {
    let (_dir, mut tab) = grouped(GroupBy::Kind)?;
    let items: Vec<&str> = BY_KIND
        .into_iter()
        .filter(|entry| !entry.starts_with('#'))
        .collect();

    // Expanded headers are passed over
    let mut seen = Vec::new();
    for _ in &items {
        send(&mut tab, Message::ItemDown);
        seen.push(at(&tab));
    }
    assert_eq!(seen, items);
    send(&mut tab, Message::ItemDown);
    assert_eq!(at(&tab), "damson.png", "stays on the last row");

    for expected in items.iter().rev().skip(1) {
        send(&mut tab, Message::ItemUp);
        assert_eq!(at(&tab), *expected);
        assert_eq!(selected(&tab), [*expected]);
    }
    send(&mut tab, Message::SelectLast);
    assert_eq!(at(&tab), "damson.png");
    send(&mut tab, Message::SelectFirst);
    assert_eq!(at(&tab), "docs");
    Ok(())
}

#[test]
fn headers_are_collapsed_and_expanded_with_the_keyboard() -> io::Result<()> {
    let (_dir, mut tab) = grouped(GroupBy::Kind)?;
    let clicked = index(&tab, "cherry.txt");
    send(&mut tab, Message::Click(Some(clicked)));

    // Left goes to the header, Left again collapses
    send(&mut tab, Message::ItemLeft);
    assert_eq!(at(&tab), "# alpha");
    assert_eq!(listing(&tab), BY_KIND);
    send(&mut tab, Message::ItemLeft);
    assert_eq!(at(&tab), "# alpha");
    assert_eq!(
        listing(&tab),
        [
            "# Folders (2)",
            "docs",
            "music",
            "# alpha (3)",
            "# beta (2)",
            "banana.png",
            "damson.png",
        ]
    );

    // A collapsed header is a stop; its items are not
    send(&mut tab, Message::ItemDown);
    assert_eq!(at(&tab), "banana.png");
    send(&mut tab, Message::ItemUp);
    assert_eq!(at(&tab), "# alpha");
    send(&mut tab, Message::ItemUp);
    assert_eq!(at(&tab), "music");
    send(&mut tab, Message::ItemDown);
    assert_eq!(at(&tab), "# alpha");

    // Enter toggles, and Right expands and then enters the section
    send(&mut tab, Message::Open(None));
    assert_eq!(listing(&tab), BY_KIND);
    send(&mut tab, Message::Open(None));
    assert!(tab.collapsed_groups.contains(&key(&tab, "alpha")));
    send(&mut tab, Message::ItemRight);
    assert_eq!((at(&tab).as_str(), listing(&tab).len()), ("# alpha", 10));
    send(&mut tab, Message::ItemRight);
    assert_eq!(at(&tab), "apple.txt");

    // A collapsed last section is where End goes, a collapsed first one where Home goes
    toggle(&mut tab, "beta");
    toggle(&mut tab, "Folders");
    send(&mut tab, Message::SelectLast);
    assert_eq!(at(&tab), "# beta");
    send(&mut tab, Message::SelectFirst);
    assert_eq!(at(&tab), "# Folders");

    // Escape leaves the header
    assert!(tab.select_none());
    assert_eq!(at(&tab), "");
    Ok(())
}

#[test]
fn page_keys_move_by_what_fits_in_the_view() -> io::Result<()> {
    let (_dir, mut tab) = grouped(GroupBy::Kind)?;
    let row = f32::from(tab.list_metrics().row_height);
    // Room for two rows and a header between two places
    let page = 2.0 * row + HEADER + 3.0;
    tab.item_view_size_opt
        .set(Some(Size::new(FRAME.width, page)));

    send(&mut tab, Message::SelectFirst);
    for expected in ["apple.txt", "elder.txt", "damson.png", "damson.png"] {
        let from = rect(&tab, &at(&tab)).y;
        send(&mut tab, Message::ItemPageDown);
        assert_eq!(at(&tab), expected);
        assert!(rect(&tab, expected).y - from <= page);
    }
    for expected in ["elder.txt", "apple.txt", "docs", "docs"] {
        send(&mut tab, Message::ItemPageUp);
        assert_eq!(at(&tab), expected);
    }

    // A view too small for a row still moves by one
    tab.item_view_size_opt
        .set(Some(Size::new(FRAME.width, 1.0)));
    send(&mut tab, Message::ItemPageDown);
    assert_eq!(at(&tab), "music");
    Ok(())
}

#[test]
fn type_ahead_searches_the_shown_items_from_top_to_bottom() -> io::Result<()> {
    let (_dir, mut tab) = grouped(GroupBy::Kind)?;
    // Names starting with "d" on screen: docs (Folders), then damson.png (beta)
    assert!(tab.select_by_prefix("d"));
    assert_eq!(at(&tab), "docs");
    assert!(tab.select_by_prefix("d"));
    assert_eq!(at(&tab), "damson.png");
    assert!(tab.select_by_prefix("d"));
    assert_eq!(at(&tab), "docs");
    assert!(tab.select_by_prefix("da"));
    assert_eq!(at(&tab), "damson.png");

    // Collapsed items cannot be found
    toggle(&mut tab, "beta");
    assert!(!tab.select_by_prefix("da"));
    assert!(!tab.select_by_prefix("b"));
    assert!(selected(&tab).is_empty());
    assert!(tab.select_by_prefix("d"));
    assert_eq!(at(&tab), "docs");

    // From a header the search goes down from there
    toggle(&mut tab, "beta");
    let clicked = index(&tab, "apple.txt");
    send(&mut tab, Message::Click(Some(clicked)));
    send(&mut tab, Message::ItemLeft);
    assert_eq!(at(&tab), "# alpha");
    assert!(tab.select_by_prefix("d"));
    assert_eq!(at(&tab), "damson.png");

    // Sorting the other way changes the order the search follows
    send(&mut tab, Message::SetSort(HeadingOptions::Name, false));
    tab.select_none();
    assert!(tab.select_by_prefix("d"));
    assert_eq!(at(&tab), "docs");
    Ok(())
}

#[test]
fn ranges_follow_the_listing_and_leave_out_collapsed_items() -> io::Result<()> {
    let (_dir, mut tab) = grouped(GroupBy::Kind)?;
    let click = |tab: &Tab, name| Message::Click(Some(index(tab, name)));

    // music, then three of alpha, then banana: the order on screen, not by name
    let message = click(&tab, "music");
    send(&mut tab, message);
    let message = click(&tab, "banana.png");
    shift(&mut tab, message);
    assert_eq!(
        selected(&tab),
        [
            "apple.txt",
            "banana.png",
            "cherry.txt",
            "elder.txt",
            "music"
        ]
    );

    // Collapsing deselects what it hides, and only that
    toggle(&mut tab, "alpha");
    assert_eq!(selected(&tab), ["banana.png", "music"]);

    // A range across the collapsed section does not reach into it
    let message = click(&tab, "docs");
    send(&mut tab, message);
    let message = click(&tab, "damson.png");
    shift(&mut tab, message);
    assert_eq!(
        selected(&tab),
        ["banana.png", "damson.png", "docs", "music"]
    );

    // Ctrl adds and removes single items
    let message = click(&tab, "music");
    ctrl(&mut tab, message.clone());
    let clicked = index(&tab, "music");
    ctrl(&mut tab, Message::ClickRelease(Some(clicked)));
    assert_eq!(selected(&tab), ["banana.png", "damson.png", "docs"]);
    ctrl(&mut tab, message);
    assert_eq!(
        selected(&tab),
        ["banana.png", "damson.png", "docs", "music"]
    );

    send(&mut tab, Message::SelectAll);
    assert_eq!(
        selected(&tab),
        ["banana.png", "damson.png", "docs", "music"]
    );

    // Shift with the keys: items only, across the collapsed header
    let message = click(&tab, "docs");
    send(&mut tab, message);
    shift(&mut tab, Message::ItemDown);
    shift(&mut tab, Message::ItemDown);
    assert_eq!(selected(&tab), ["banana.png", "docs", "music"]);
    shift(&mut tab, Message::ItemRight);
    assert_eq!(
        selected(&tab),
        ["banana.png", "damson.png", "docs", "music"]
    );
    shift(&mut tab, Message::ItemLeft);
    shift(&mut tab, Message::ItemUp);
    assert_eq!(selected(&tab), ["docs", "music"]);
    shift(&mut tab, Message::SelectLast);
    assert_eq!(
        selected(&tab),
        ["banana.png", "damson.png", "docs", "music"]
    );
    shift(&mut tab, Message::SelectFirst);
    assert_eq!(selected(&tab), ["docs"]);
    shift(&mut tab, Message::ItemPageDown);
    assert_eq!(
        selected(&tab),
        ["banana.png", "damson.png", "docs", "music"]
    );
    Ok(())
}

#[test]
fn the_rubber_band_selects_what_it_covers_on_screen() -> io::Result<()> {
    let (_dir, mut tab) = grouped(GroupBy::Kind)?;
    let band = |from: Rectangle, to: Rectangle| {
        Message::Drag(Some(Rectangle::new(
            Point::new(from.x + 5.0, from.center_y()),
            Size::new(50.0, to.center_y() - from.center_y()),
        )))
    };

    // From music, over the alpha header, into the alpha rows
    let message = band(rect(&tab, "music"), rect(&tab, "cherry.txt"));
    send(&mut tab, message);
    assert_eq!(selected(&tab), ["apple.txt", "cherry.txt", "music"]);

    // A band over a header alone selects nothing
    let alpha = header(&tab, "alpha");
    send(&mut tab, band(alpha, alpha));
    assert!(selected(&tab).is_empty());

    // With alpha collapsed the same kind of band passes over its items, also when Ctrl
    // inverts what it touches after the band had been over them
    let all = band(header(&tab, "Folders"), rect(&tab, "damson.png"));
    send(&mut tab, all);
    assert_eq!(selected(&tab).len(), 7);
    toggle(&mut tab, "alpha");
    let all = band(header(&tab, "Folders"), rect(&tab, "damson.png"));
    ctrl(&mut tab, all.clone());
    assert_eq!(
        selected(&tab),
        ["banana.png", "damson.png", "docs", "music"]
    );
    send(&mut tab, all);
    assert_eq!(
        selected(&tab),
        ["banana.png", "damson.png", "docs", "music"]
    );
    Ok(())
}

/// The tab view with real pointer events, messages going to the tab.
struct Pointer {
    tab: Tab,
    renderer: cosmic::Renderer,
    cache: Option<cosmic::iced::runtime::user_interface::Cache>,
}

impl Pointer {
    fn new(tab: Tab) -> Self {
        let renderer =
            cosmic::iced::futures::executor::block_on(<cosmic::Renderer as Headless>::new(
                cosmic::iced::Font::DEFAULT,
                cosmic::iced::Pixels(14.0),
                Some("tiny-skia"),
            ))
            .expect("headless renderer");
        Self {
            tab,
            renderer,
            cache: Some(Default::default()),
        }
    }

    /// The centre of a text of the tab view, on screen.
    fn find(&self, text: &str) -> Point {
        let key_binds = HashMap::new();
        let modifiers = Modifiers::empty();
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            FRAME,
            self.tab.view(
                &key_binds,
                &modifiers,
                false,
                &[],
                &crate::templates::NO_TEMPLATES,
            ),
        );
        ui.find(text)
            .unwrap_or_else(|err| panic!("{text:?} should be shown: {err:?}"))
            .bounds()
            .center()
    }

    fn send(&mut self, at: Point, event: mouse::Event) {
        let key_binds = HashMap::new();
        let modifiers = Modifiers::empty();
        let mut messages = Vec::new();
        let mut ui = cosmic::iced::runtime::UserInterface::build(
            self.tab.view(
                &key_binds,
                &modifiers,
                false,
                &[],
                &crate::templates::NO_TEMPLATES,
            ),
            FRAME,
            self.cache.take().unwrap(),
            &mut self.renderer,
        );
        let _ = ui.update(
            &[cosmic::iced::Event::Mouse(event)],
            mouse::Cursor::Available(at),
            &mut self.renderer,
            &mut clipboard::Null,
            &mut messages,
        );
        self.cache = Some(ui.into_cache());
        for message in messages {
            let _ = self.tab.update(message, Modifiers::empty());
        }
    }

    fn press(&mut self, at: Point) {
        self.send(at, mouse::Event::CursorMoved { position: at });
        self.send(at, mouse::Event::ButtonPressed(mouse::Button::Left));
    }

    fn release(&mut self, at: Point) {
        self.send(at, mouse::Event::ButtonReleased(mouse::Button::Left));
    }

    fn click(&mut self, text: &str) {
        let at = self.find(text);
        self.press(at);
        self.release(at);
    }
}

#[test]
fn clicks_on_headers_and_rows_land_where_they_are_drawn() -> io::Result<()> {
    let (_dir, tab) = grouped(GroupBy::Kind)?;
    let mut ui = Pointer::new(tab);
    let alpha = key(&ui.tab, "alpha").label();

    ui.click(&shown(&ui.tab, "banana.png"));
    assert_eq!(selected(&ui.tab), ["banana.png"]);

    // A click on a header collapses, and keeps the selection of other sections
    ui.click(&alpha);
    assert!(ui.tab.collapsed_groups.contains(&key(&ui.tab, "alpha")));
    assert_eq!(selected(&ui.tab), ["banana.png"]);
    assert_eq!(listing(&ui.tab).len(), 7);

    // Rows moved up are hit where they are now
    ui.click(&shown(&ui.tab, "damson.png"));
    assert_eq!(selected(&ui.tab), ["damson.png"]);

    std::thread::sleep(crate::tab::DOUBLE_CLICK_DURATION);
    ui.click(&alpha);
    assert_eq!(listing(&ui.tab), BY_KIND);

    // A rubber band dragged across the alpha header, from music down to cherry.txt
    std::thread::sleep(crate::tab::DOUBLE_CLICK_DURATION);
    let from = Point::new(5.0, ui.find(&shown(&ui.tab, "music")).y);
    let to = Point::new(165.0, ui.find(&shown(&ui.tab, "cherry.txt")).y);
    ui.tab.select_none();
    ui.press(from);
    for step in 1..=4u8 {
        let part = f32::from(step) / 4.0;
        let at = Point::new(
            from.x + (to.x - from.x) * part,
            from.y + (to.y - from.y) * part,
        );
        ui.send(at, mouse::Event::CursorMoved { position: at });
    }
    ui.release(to);
    assert_eq!(selected(&ui.tab), ["apple.txt", "cherry.txt", "music"]);
    Ok(())
}

#[test]
fn the_focused_row_or_header_is_scrolled_into_view() -> io::Result<()> {
    let (_dir, mut tab) = grouped(GroupBy::Kind)?;
    let row = f32::from(tab.list_metrics().row_height);
    let view = Size::new(FRAME.width, HEADER + 2.0 * row);
    tab.item_view_size_opt.set(Some(view));

    send(&mut tab, Message::SelectLast);
    let last = rect(&tab, "damson.png");
    assert_eq!(
        tab.scroll_opt.map(|offset| offset.y),
        Some(last.y + last.height - view.height)
    );

    // The first row of a section brings its header along
    let first = index(&tab, "apple.txt");
    send(&mut tab, Message::Click(Some(first)));
    let _ = tab.select_focus_scroll();
    assert_eq!(tab.scroll_opt.map(|o| o.y), Some(header(&tab, "alpha").y));

    send(&mut tab, Message::SelectFirst);
    assert_eq!(tab.scroll_opt.map(|o| o.y), Some(0.0));

    // A header reached with the keyboard
    toggle(&mut tab, "beta");
    send(&mut tab, Message::SelectLast);
    let beta = header(&tab, "beta");
    assert_eq!(
        tab.scroll_opt.map(|o| o.y),
        Some(beta.y + beta.height - view.height)
    );

    // Collapsing shortens the list; the offset does not stay past its end
    for label in ["alpha", "Folders"] {
        toggle(&mut tab, label);
    }
    assert_eq!(tab.scroll_opt.map(|o| o.y), Some(0.0));
    Ok(())
}

#[test]
fn files_selected_by_path_are_revealed_where_they_now_are() -> io::Result<()> {
    // As after a rename, which Files does in a dialog and answers by selecting the result
    let (dir, mut tab) = grouped(GroupBy::Kind)?;
    toggle(&mut tab, "alpha");
    tab.select_paths(vec![dir.path().join("elder.txt")]);
    assert_eq!(listing(&tab), BY_KIND);
    assert_eq!(selected(&tab), ["elder.txt"]);
    let row = f32::from(tab.list_metrics().row_height);
    let view = Size::new(FRAME.width, HEADER + 2.0 * row);
    tab.item_view_size_opt.set(Some(view));
    let _ = tab.arrange_list();
    send(&mut tab, Message::ScrollToFocused);
    let elder = rect(&tab, "elder.txt");
    assert_eq!(
        tab.scroll_opt.map(|o| o.y),
        Some(elder.y + elder.height - view.height)
    );

    toggle(&mut tab, "alpha");
    tab.select_name("apple.txt");
    assert_eq!(selected(&tab), ["apple.txt"]);
    assert_eq!(listing(&tab), BY_KIND);
    Ok(())
}

#[test]
fn a_rescan_keeps_collapsed_sections_and_selects_nothing_inside_them() -> io::Result<()> {
    let (_dir, mut tab) = grouped(GroupBy::Kind)?;
    toggle(&mut tab, "beta");
    let clicked = index(&tab, "apple.txt");
    send(&mut tab, Message::Click(Some(clicked)));

    // The selected file turns out to be of the collapsed kind
    let mut items = tab.items_opt().unwrap().clone();
    let apple = index(&tab, "apple.txt");
    items[apple].mime = "application/x-astrofarer-beta".parse().unwrap();
    tab.set_items(items);
    assert!(tab.collapsed_groups.contains(&key(&tab, "beta")));
    assert!(selected(&tab).is_empty());
    assert_eq!(at(&tab), "");

    // A header whose section disappears loses the focus
    send(&mut tab, Message::SelectLast);
    assert_eq!(at(&tab), "# beta");
    let mut items = tab.items_opt().unwrap().clone();
    items.retain(|item| item.mime.subtype() != "x-astrofarer-beta");
    tab.set_items(items);
    assert!(tab.focused_group.is_none());
    Ok(())
}

#[test]
fn the_drag_image_keeps_dragged_rows_as_far_apart_as_the_list() -> io::Result<()> {
    let (_dir, mut tab) = grouped(GroupBy::Kind)?;
    let row = f32::from(tab.list_metrics().row_height);
    let clicked = index(&tab, "apple.txt");
    send(&mut tab, Message::Click(Some(clicked)));
    let clicked = index(&tab, "banana.png");
    ctrl(&mut tab, Message::Click(Some(clicked)));

    let mut drag = tab
        .list_view(Modifiers::empty(), None)
        .0
        .expect("a drag image");
    let (_, node, _) = lay_out(&mut drag, FRAME);
    // The dragged rows are as high as their icons; between apple and banana are the rows
    // of cherry and elder and the beta header, and damson follows
    let icon = f32::from(tab.list_metrics().icon_size);
    assert_eq!(node.size().height, 2.0 * icon + 3.0 * row + HEADER);
    Ok(())
}

#[test]
fn the_choice_is_saved_for_the_folder_and_overrides_the_default() -> io::Result<()> {
    let (dir, mut tab) = fixture(true)?;
    assert_eq!(tab.group_by(), GroupBy::None);

    let commands = send(&mut tab, Message::SetGroupBy(GroupBy::Size));
    let location = Location::Path(dir.path().to_owned())
        .normalize()
        .to_string();
    assert!(
        commands.iter().any(|command| matches!(
            command,
            Command::SetGroupBy(folder, GroupBy::Size) if *folder == location
        )),
        "{commands:?}"
    );

    // The global default applies to folders without a choice of their own
    let config = TabConfig {
        group_by: GroupBy::Kind,
        ..tab.config
    };
    send(&mut tab, Message::Config(config));
    assert_eq!(tab.group_by(), GroupBy::Size);
    tab.group_by_opt = None;
    assert_eq!(tab.group_by(), GroupBy::Kind);

    // Collapsed sections last through a reload, and end with another folder or grouping
    toggle(&mut tab, "alpha");
    let here = tab.location.clone();
    let items = tab.items_opt().unwrap().clone();
    tab.change_location(&here, None);
    tab.set_items(items);
    assert!(tab.collapsed_groups.contains(&key(&tab, "alpha")));
    send(
        &mut tab,
        Message::Config(TabConfig {
            group_by: GroupBy::Size,
            ..config
        }),
    );
    assert!(tab.collapsed_groups.is_empty());

    send(&mut tab, Message::SetGroupBy(GroupBy::Kind));
    toggle(&mut tab, "alpha");
    tab.change_location(&Location::Path(dir.path().join("docs")), None);
    assert!(tab.collapsed_groups.is_empty());
    assert_eq!(tab.group_by_opt, None);
    Ok(())
}

#[test]
fn a_folder_back_on_the_default_follows_it_without_losing_collapsed_sections() -> io::Result<()> {
    // The app drops a stored choice equal to the default and tells the tab
    let (_dir, mut tab) = grouped(GroupBy::Kind)?;
    tab.config.group_by = GroupBy::Kind;
    toggle(&mut tab, "alpha");
    tab.set_group_by_choice(None);
    assert_eq!(tab.group_by(), GroupBy::Kind);
    assert!(tab.collapsed_groups.contains(&key(&tab, "alpha")));

    // Another grouping, as stored by another tab, starts with everything expanded
    tab.set_group_by_choice(Some(GroupBy::Size));
    assert!(tab.collapsed_groups.is_empty());
    Ok(())
}

#[test]
fn search_results_and_file_dialogs_are_not_grouped() -> io::Result<()> {
    let (dir, mut tab) = grouped(GroupBy::Kind)?;
    assert!(tab.groups_offered());
    tab.location = Location::Search(
        crate::location::SearchLocation::Path(PathBuf::from(dir.path())),
        "a".into(),
        false,
        std::time::Instant::now(),
    );
    assert_eq!(tab.group_by(), GroupBy::None);

    let (_dir, mut tab) = grouped(GroupBy::Kind)?;
    tab.mode = Mode::Dialog(crate::dialog::DialogKind::OpenFile);
    assert_eq!(tab.group_by(), GroupBy::None);
    assert!(send(&mut tab, Message::SetGroupBy(GroupBy::Size)).is_empty());
    Ok(())
}

/// Row rectangles as list view placed them before there was grouping.
fn ungrouped_rects(tab: &Tab) -> Vec<(String, Rectangle, (usize, usize))> {
    let space_s = cosmic::theme::spacing().space_s;
    let row = f32::from(tab.list_metrics().row_height);
    tab.sorted_by_column()
        .unwrap()
        .iter()
        .zip(0u8..)
        .map(|((_, item), n)| {
            let rect = Rectangle::new(
                Point::new(f32::from(space_s), f32::from(n) * (row + 1.0)),
                Size::new(FRAME.width - f32::from(2 * space_s), row),
            );
            (item.name.clone(), rect, (usize::from(n), 0))
        })
        .collect()
}

fn recorded(tab: &Tab) -> Vec<(String, Rectangle, (usize, usize))> {
    order(tab)
        .into_iter()
        .map(|file| {
            let state = &tab.items_opt().unwrap()[index(tab, &file)].state;
            let (rect, pos) = (state.rect_opt.get(), state.pos_opt.get());
            (file, rect.unwrap(), pos.unwrap())
        })
        .collect()
}

#[test]
fn without_grouping_the_list_is_laid_out_and_navigated_as_before() -> io::Result<()> {
    let (_dir, mut tab) = fixture(true)?;
    assert_eq!(tab.group_by(), GroupBy::None);
    // Folders first, then by name
    let names = [
        "docs",
        "music",
        "apple.txt",
        "banana.png",
        "cherry.txt",
        "damson.png",
        "elder.txt",
    ];
    assert_eq!(order(&tab), names);

    let (_, node, _) = lay_out(&mut tab.list_view(Modifiers::empty(), None).1, FRAME);
    assert_eq!(recorded(&tab), ungrouped_rects(&tab));
    assert!(tab.group_headers.borrow().is_empty());
    assert_eq!(node.size().width, FRAME.width);
    for file in names {
        let drawn = text_bounds(&tab, &shown(&tab, file)).unwrap();
        assert!((drawn.center_y() - rect(&tab, file).center_y()).abs() <= 1.0);
    }

    // Left and Right step through rows, as they always have in list view
    send(&mut tab, Message::SelectFirst);
    send(&mut tab, Message::ItemRight);
    send(&mut tab, Message::ItemRight);
    assert_eq!(at(&tab), "apple.txt");
    send(&mut tab, Message::ItemLeft);
    assert_eq!(at(&tab), "music");
    assert!(tab.focused_group.is_none());

    // Grouping and back again leaves nothing behind, collapsed sections included
    send(&mut tab, Message::SetGroupBy(GroupBy::Kind));
    toggle(&mut tab, "alpha");
    send(&mut tab, Message::SetGroupBy(GroupBy::None));
    let _ = tab.arrange_list();
    assert_eq!(order(&tab), names);
    assert_eq!(recorded(&tab), ungrouped_rects(&tab));
    send(&mut tab, Message::SelectAll);
    assert_eq!(selected(&tab).len(), names.len());
    Ok(())
}

#[test]
fn grid_view_ignores_the_grouping() -> io::Result<()> {
    let (_dir, mut tab) = grouped(GroupBy::Size)?;
    toggle(&mut tab, "Under 100 KB");
    let config = TabConfig {
        view: View::Grid,
        group_by: GroupBy::Kind,
        ..tab.config
    };
    tab.config.view = View::Grid;
    send(&mut tab, Message::Config(config));

    assert!(!tab.groups_offered());
    assert_eq!(tab.group_by(), GroupBy::None);
    let names: Vec<_> = tab
        .sorted_by_column()
        .unwrap()
        .iter()
        .map(|(_, item)| item.name.clone())
        .collect();
    assert_eq!(order(&tab), names);
    assert!(send(&mut tab, Message::SetGroupBy(GroupBy::Modified)).is_empty());
    assert_eq!(tab.group_by_opt, Some(GroupBy::Size));
    send(&mut tab, Message::SelectAll);
    assert_eq!(selected(&tab).len(), names.len());

    {
        let (_, element, _) = tab.grid_view(Modifiers::empty(), None);
        let mut ui =
            iced_test::Simulator::with_size(iced_test::core::Settings::default(), FRAME, element);
        assert!(ui.find(shown(&tab, "apple.txt").as_str()).is_ok());
        assert!(ui.find(fl!("group-folders").as_str()).is_err());
    }
    // Every item has a place in the grid, the collapsed ones too
    assert!(
        tab.items_opt()
            .unwrap()
            .iter()
            .all(|item| item.state.pos_opt.get().is_some())
    );

    // Back in list view, what is collapsed there is not left selected
    tab.set_view(View::List);
    assert_eq!(tab.group_by(), GroupBy::Size);
    assert!(!selected(&tab).contains(&"apple.txt".to_string()));
    assert!(selected(&tab).contains(&"damson.png".to_string()));
    Ok(())
}

/// Saves the tab view to `KTASK_ARTIFACT_DIR` when it is set; use
/// `ICED_TEST_BACKEND=tiny-skia`.
fn save_render(tab: &Tab, name: &str) {
    let key_binds = HashMap::new();
    let modifiers = Modifiers::empty();
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        FRAME,
        tab.view(
            &key_binds,
            &modifiers,
            false,
            &[],
            &crate::templates::NO_TEMPLATES,
        ),
    );
    // What the picture should show is checked even when it is not saved
    for entry in &tab.arrange_list().unwrap().entries {
        let text = match entry {
            ListEntry::Header { key, .. } => key.label(),
            ListEntry::Item { item, .. } => item.display_name.clone(),
        };
        assert!(ui.find(text.as_str()).is_ok(), "{name}: {text}");
    }
    if let Some(dir) = std::env::var_os("KTASK_ARTIFACT_DIR") {
        let path = PathBuf::from(dir).join(format!("{name}.png"));
        ui.snapshot(&cosmic::Theme::dark())
            .expect("render the list view")
            .matches_image(path)
            .expect("write the list view render");
    }
}

#[test]
fn renders_of_the_grouped_list() -> io::Result<()> {
    let (_dir, mut tab) = fixture(false)?;
    tab.size_opt.set(Some(FRAME));
    send(&mut tab, Message::SetGroupBy(GroupBy::Modified));
    save_render(&tab, "group-by-date");

    send(&mut tab, Message::SetGroupBy(GroupBy::Kind));
    save_render(&tab, "group-by-kind");

    // Folders collapsed, with the keyboard focus on their header
    let clicked = index(&tab, "docs");
    send(&mut tab, Message::Click(Some(clicked)));
    send(&mut tab, Message::ItemLeft);
    send(&mut tab, Message::ItemLeft);
    assert_eq!(at(&tab), format!("# {}", fl!("group-folders")));
    save_render(&tab, "group-collapsed");

    send(&mut tab, Message::SetGroupBy(GroupBy::Size));
    save_render(&tab, "group-by-size");
    Ok(())
}

// libcosmic's menu overlay cannot be searched for text, so its entries are used by
// position, as shown in the saved render.
#[test]
fn the_list_context_menu_offers_group_by() -> io::Result<()> {
    use cosmic::iced::mouse::{Button, Event as MouseEvent};

    let (_dir, tab) = fixture(true)?;
    let key_binds = HashMap::new();
    let modifiers = Modifiers::empty();
    let moved = |position| cosmic::iced::Event::Mouse(MouseEvent::CursorMoved { position });
    for (row, group_by) in (0u8..).zip(GroupBy::ALL) {
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            Size::new(900.0, 900.0),
            tab.view(
                &key_binds,
                &modifiers,
                false,
                &[],
                &crate::templates::NO_TEMPLATES,
            ),
        );
        // Below the last row
        let opened = Point::new(200.0, 450.0);
        ui.point_at(opened);
        let _ = ui.simulate([
            cosmic::iced::Event::Mouse(MouseEvent::ButtonPressed(Button::Right)),
            cosmic::iced::Event::Mouse(MouseEvent::ButtonReleased(Button::Right)),
        ]);
        let _ = ui.simulate([moved(opened)]);

        let parent = Point::new(opened.x + 60.0, opened.y + GROUP_BY_ENTRY);
        ui.point_at(parent);
        let _ = ui.simulate([moved(parent)]);
        let _ = ui.simulate([moved(parent)]);
        if row == 0
            && let Some(dir) = std::env::var_os("KTASK_ARTIFACT_DIR")
        {
            ui.snapshot(&cosmic::Theme::dark())
                .expect("render the context menu")
                .matches_image(PathBuf::from(dir).join("context-menu-group-by.png"))
                .expect("write the context menu render");
        }
        // The submenu opens beside the 360 px wide menu
        let entry = Point::new(opened.x + 420.0, parent.y + 36.0 * f32::from(row));
        ui.point_at(entry);
        let _ = ui.simulate([moved(Point::new(entry.x, parent.y))]);
        let _ = ui.simulate([moved(entry)]);
        let _ = ui.simulate(iced_test::simulator::click());

        let chosen: Vec<_> = ui
            .into_messages()
            .filter_map(|message| match message {
                Message::ContextAction(crate::app::Action::SetGroupBy(choice)) => Some(choice),
                _ => None,
            })
            .collect();
        assert_eq!(chosen, [group_by], "submenu row {row}");
    }
    Ok(())
}
