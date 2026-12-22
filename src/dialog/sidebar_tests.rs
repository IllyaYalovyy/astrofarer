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
