use super::*;
use crate::config::{CONFIG_VERSION, Favorite};
use cosmic::cosmic_config::CosmicConfigEntry;

#[test]
fn dialog_sidebar_follows_the_saved_order_of_favorites() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("alpha")).unwrap();
    let handler = cosmic_config::Config::with_custom_path(
        "dialog-sidebar-test",
        CONFIG_VERSION,
        dir.path().join("config"),
    )
    .unwrap();
    let saved = || Config::get_entry(&handler).unwrap_or_else(|(_, config)| config);
    // One favorite does not exist
    let mut favorites: Vec<Favorite> = ["alpha", "gone", "bravo"]
        .map(|name| Favorite::Path(dir.path().join(name)))
        .into();
    saved().set_favorites(&handler, favorites.clone()).unwrap();

    let (mut app, _) = App::init(
        Core::default(),
        Flags {
            kind: DialogKind::OpenFile,
            path_opt: Some(dir.path().join("alpha")),
            window_id: window::Id::unique(),
            config_handler: Some(handler.clone()),
            config: saved(),
            state_handler: None,
            state: State::default(),
        },
    );
    let shown = |app: &App| -> Vec<String> {
        app.nav_model
            .iter()
            .filter_map(|e| match app.nav_model.data::<Location>(e) {
                Some(Location::Path(path)) if path.starts_with(dir.path()) => {
                    app.nav_model.text(e).map(str::to_string)
                }
                _ => None,
            })
            .collect()
    };
    assert_eq!(shown(&app), ["alpha", "gone", "bravo"]);
    let selected = app.nav_model.active();

    favorites.rotate_right(1);
    saved().set_favorites(&handler, favorites).unwrap();
    // What the config watcher delivers
    let _ = app.update(Message::Config(saved()));

    assert_eq!(shown(&app), ["bravo", "alpha", "gone"]);
    assert_eq!(app.nav_model.text(app.nav_model.active()), Some("alpha"));
    assert_ne!(app.nav_model.active(), selected);
    assert_eq!(app.tab.location, Location::Path(dir.path().join("alpha")));
}

#[test]
fn clicking_a_linked_favorite_keeps_that_row_active() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("target");
    let link = dir.path().join("linked");
    fs::create_dir(&target).unwrap();
    std::os::unix::fs::symlink(&target, &link).unwrap();

    for kind in [
        DialogKind::OpenFile,
        DialogKind::SaveFile {
            filename: "new.txt".into(),
        },
    ] {
        for target_pinned in [false, true] {
            let mut favorites = vec![Favorite::Path(link.clone())];
            if target_pinned {
                favorites.push(Favorite::Path(target.clone()));
            }
            let config = Config {
                favorites,
                ..Config::default()
            };
            let (mut app, _) = App::init(
                Core::default(),
                Flags {
                    kind: kind.clone(),
                    path_opt: Some(dir.path().to_path_buf()),
                    window_id: window::Id::unique(),
                    config_handler: None,
                    config,
                    state_handler: None,
                    state: State::default(),
                },
            );
            let linked = app
                .nav_model
                .iter()
                .find(|&entity| {
                    app.nav_model.data::<Location>(entity) == Some(&Location::Path(link.clone()))
                })
                .unwrap();
            let task = app.on_nav_select(linked);
            app.settle(task);
            assert_eq!(app.tab.location, Location::Path(target.clone()).normalize());
            assert_eq!(app.nav_model.active(), linked);
        }
    }
}

#[cfg(feature = "gvfs")]
#[test]
fn a_drive_mounted_on_a_favorite_has_one_row() {
    let dir = tempfile::tempdir().unwrap();
    let pinned = dir.path().join("pinned");
    let other = dir.path().join("other");
    let (mut app, _) = App::init(
        Core::default(),
        Flags {
            kind: DialogKind::OpenFile,
            path_opt: Some(dir.path().to_path_buf()),
            window_id: window::Id::unique(),
            config_handler: None,
            config: Config {
                favorites: vec![Favorite::Path(pinned.clone())],
                ..Config::default()
            },
            state_handler: None,
            state: State::default(),
        },
    );

    let _ = app.update(Message::MounterItems(
        MounterKey("test"),
        vec![
            MounterItem::mounted_at("pinned", &pinned),
            MounterItem::mounted_at("other", &other),
        ],
    ));

    for path in [pinned, other] {
        let location = Location::Path(path);
        let rows = app
            .nav_model
            .iter()
            .filter(|&e| app.nav_model.data::<Location>(e) == Some(&location))
            .count();
        assert_eq!(rows, 1, "{location:?}");
    }
}
