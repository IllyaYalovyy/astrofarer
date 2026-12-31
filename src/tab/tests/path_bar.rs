//! The path bar of a tab: what it shows and what its buttons do.

use super::*;
use crate::fl;
use crate::path_bar::Places;
use cosmic::iced::Point;
use test_log::test;

/// Centres of the buttons at the start of the bar, 16 px icons with a padding of 8 px each.
const UP: Point = Point::new(96.0, 20.0);
const COPY: Point = Point::new(176.0, 20.0);

fn tab_at(location: Location, places: Places) -> Tab {
    let mut tab = Tab::new(
        location,
        TabConfig::default(),
        ThumbCfg::default(),
        None,
        widget::Id::unique(),
        None,
    );
    tab.set_places(&Arc::new(places));
    // Scanning the locations here would ask a server or the user's Trash
    tab.set_items(Vec::new());
    tab
}

fn crumb_names(tab: &Tab) -> Vec<&str> {
    let names = tab.location_ancestors.iter().map(|(_, name)| name.as_str());
    names.rev().collect()
}

/// The messages of a click at `point` in the view of `tab`.
fn click(tab: &Tab, point: Point, render: Option<&str>) -> Vec<Message> {
    let key_binds = HashMap::new();
    let modifiers = Modifiers::empty();
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        COLUMNS_FRAME,
        tab.view(
            &key_binds,
            &modifiers,
            false,
            &[],
            &crate::templates::NO_TEMPLATES,
        ),
    );
    if let Some(name) = render {
        save_render(&mut ui, name);
    }
    ui.point_at(point);
    let _ = ui.simulate(iced_test::simulator::click());
    ui.into_messages().collect()
}

#[test]
fn a_bookmark_added_later_renames_the_start_and_the_title() -> io::Result<()> {
    let dir = TempDir::new()?;
    let root = dir.path().canonicalize()?;
    fs::create_dir(root.join("inner"))?;
    let mounts = [(root.as_path(), "Drive")];
    let mut tab = tab_at(Location::Path(root.join("inner")), Places::of(&mounts, &[]));
    assert_eq!(crumb_names(&tab), ["Drive", "inner"]);
    assert!(tab_shows(&tab, "Drive", Some("path-bar-mount")));

    tab.update(Message::LocationUp, Modifiers::empty());
    tab.arrive();
    assert_eq!(tab.title(), "Drive");
    let bookmarked = Arc::new(Places::of(&mounts, &[(&root, "Photos")]));
    assert!(tab.set_places(&bookmarked));
    assert!(!tab.set_places(&bookmarked));
    assert_eq!(crumb_names(&tab), ["Photos"]);
    assert_eq!(tab.title(), "Photos");
    assert!(tab_shows(&tab, "Photos", Some("path-bar-bookmark")));
    Ok(())
}

#[test]
fn the_buttons_go_up_and_copy_the_path() -> io::Result<()> {
    let dir = TempDir::new()?;
    let root = dir.path().canonicalize()?;
    fs::create_dir(root.join("inner"))?;
    let mut tab = tab_at(Location::Path(root.join("inner")), Places::default());

    let copied = click(&tab, COPY, Some("path-bar-buttons"));
    assert!(
        copied.iter().any(|m| matches!(m, Message::CopyLocation)),
        "{copied:?}"
    );
    let commands = tab.update(Message::CopyLocation, Modifiers::empty());
    assert!(commands.iter().any(|c| matches!(c, Command::Iced(_))));

    let up = click(&tab, UP, None);
    assert!(
        up.iter().any(|m| matches!(m, Message::LocationUp)),
        "{up:?}"
    );
    tab.update(Message::LocationUp, Modifiers::empty());
    tab.arrive();
    assert_eq_tab_path(&tab, &root);
    Ok(())
}

#[test]
fn a_network_folder_goes_up_by_uri_and_shows_its_mount() -> io::Result<()> {
    let dir = TempDir::new()?;
    let root = dir.path().canonicalize()?;
    fs::create_dir(root.join("Books"))?;
    let books = Location::Network(
        "smb://nas/media/Books/".into(),
        "Books".into(),
        Some(root.join("Books")),
    );
    let mut tab = tab_at(books, Places::of(&[(&root, "media on nas")], &[]));
    assert_eq!(crumb_names(&tab), ["media on nas", "Books"]);
    assert_eq!(tab.title(), "Books");
    assert!(tab_shows(&tab, "media on nas", Some("path-bar-network")));

    tab.update(Message::LocationUp, Modifiers::empty());
    tab.arrive();
    assert!(matches!(&tab.location, Location::Network(uri, ..) if uri == "smb://nas/media/"));
    assert_eq!(crumb_names(&tab), ["media on nas"]);
    assert_eq!(tab.title(), "media on nas");

    let server = Location::Network("smb://nas/".into(), "NAS".into(), None);
    assert_eq!(server.title(), "NAS");
    assert_eq!(tab_at(server, Places::default()).title(), "NAS");
    Ok(())
}

#[test]
fn there_is_nothing_above_the_root_or_in_the_trash() {
    let root = tab_at(Location::Path("/".into()), Places::default());
    assert_eq!(crumb_names(&root), [fl!("filesystem")]);
    let messages = click(&root, UP, None);
    assert!(
        !messages.iter().any(|m| matches!(m, Message::LocationUp)),
        "{messages:?}"
    );

    let trash = tab_at(Location::Trash, Places::default());
    for button in [UP, COPY] {
        let messages = click(&trash, button, None);
        assert!(
            !messages
                .iter()
                .any(|m| matches!(m, Message::LocationUp | Message::CopyLocation)),
            "{messages:?}"
        );
    }
}

/// Types `typed` into the path bar and presses Enter. Returns the files selected then.
fn enter_path(tab: &mut Tab, typed: &Path) -> Option<Vec<PathBuf>> {
    tab.update(Message::EditLocationEnable, Modifiers::empty());
    let typed = Location::Path(typed.to_owned());
    tab.update(
        Message::EditLocation(Some(typed.clone().into())),
        Modifiers::empty(),
    );
    let path = typed.into_path_opt().unwrap();
    let suggested = crate::tab::tab_complete(&path).unwrap();
    tab.update(Message::TabComplete(path, suggested), Modifiers::empty());
    tab.update(Message::EditLocationSubmit, Modifiers::empty());
    tab.arrive().into_iter().find_map(|command| match command {
        Command::ChangeLocation(_, _, selected) => selected,
        _ => None,
    })
}

#[test]
fn a_typed_path_opens_a_folder_the_folder_of_a_file_or_the_suggestion() -> io::Result<()> {
    let dir = TempDir::new()?;
    let root = dir.path().canonicalize()?;
    fs::create_dir_all(root.join("photos/summer"))?;
    let file = root.join("photos/beach.txt");
    fs::write(&file, "sand")?;
    let mut tab = tab_at(Location::Path(root.clone()), Places::default());

    enter_path(&mut tab, &root.join("photos/summer"));
    assert_eq_tab_path(&tab, &root.join("photos/summer"));
    let selected = enter_path(&mut tab, &file);
    assert_eq_tab_path(&tab, &root.join("photos"));
    assert_eq!(selected, Some(vec![file]));
    enter_path(&mut tab, &root.join("photos/sum"));
    assert_eq_tab_path(&tab, &root.join("photos/summer"));
    enter_path(&mut tab, &root.join("phot"));
    assert_eq_tab_path(&tab, &root.join("photos"));
    Ok(())
}
