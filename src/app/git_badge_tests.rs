use super::compress_dialog_tests::app_in;
use super::*;
use crate::config::IconSizes;
use crate::git_status::GitBadge::{self, Modified, Untracked};
use crate::git_status::tests::{git, repository};
use cosmic::iced::futures::StreamExt as _;

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

/// Runs `task` with the folder scans and reads of Git badges that follow from it.
/// Returns the folders of each of those reads.
fn settle(
    app: &mut App,
    runtime: &tokio::runtime::Runtime,
    task: Task<Message>,
) -> Vec<Vec<PathBuf>> {
    let mut reads = Vec::new();
    let mut tasks = vec![task];
    while let Some(task) = tasks.pop() {
        let Some(mut actions) = cosmic::iced::runtime::task::into_stream(task) else {
            continue;
        };
        while let Some(action) = runtime.block_on(actions.next()) {
            let cosmic::iced::runtime::Action::Output(cosmic::Action::App(message)) = action else {
                continue;
            };
            match &message {
                Message::TabRescan(..) => drop(app.update(message)),
                Message::ReadGitBadges | Message::TabMessage(_, tab::Message::Arrived(_)) => {
                    tasks.push(app.update(message));
                }
                Message::GitBadges(folders, _) => {
                    let mut folders = folders.clone();
                    folders.sort();
                    reads.push(folders);
                    tasks.push(app.update(message));
                }
                _ => {}
            }
        }
    }
    reads
}

fn refresh(app: &mut App, runtime: &tokio::runtime::Runtime) -> Vec<Vec<PathBuf>> {
    let task = app.update(Message::TabMessage(None, tab::Message::Reload));
    settle(app, runtime, task)
}

/// The files that a tab lists with a badge.
fn badged(app: &App, entity: Entity) -> Vec<(String, GitBadge)> {
    let tab = app.tab_model.data::<Tab>(entity).unwrap();
    let items = tab.items_opt().expect("items").iter();
    items
        .filter_map(|item| Some((item.name.clone(), tab.git_badge(item)?)))
        .collect()
}

fn event(kind: notify::EventKind, path: PathBuf) -> Message {
    Message::NotifyEvents(vec![DebouncedEvent::new(
        notify::Event::new(kind).add_path(path),
        Instant::now(),
    )])
}

#[test]
fn a_refresh_of_several_tabs_reads_their_repository_once() {
    let (_dir, root) = repository();
    let sub = root.join("sub");
    let runtime = runtime();
    let _runtime = runtime.enter();
    let mut app = app_in(&root);
    let top = app.tab_model.active();
    let _ = app.open_tab(Location::Path(sub.clone()), true, None);
    let inner = app.tab_model.active();

    // Below the folders of both tabs, so both are refreshed
    let created = notify::EventKind::Create(notify::event::CreateKind::File);
    let task = app.update(event(created, sub.join("fresh")));
    let reads = settle(&mut app, &runtime, task);
    assert_eq!(reads, [[root.clone(), sub.clone()]]);
    let top_badges = [("edited".into(), Modified), ("new".into(), Untracked)];
    assert_eq!(badged(&app, top), top_badges);
    assert_eq!(
        badged(&app, inner),
        [("fresh".into(), Untracked), ("inner".into(), Modified)]
    );

    for view in [tab::View::Grid, tab::View::List, tab::View::Grid] {
        let task = app.update(Message::TabView(Some(top), view));
        assert!(settle(&mut app, &runtime, task).is_empty(), "{view:?}");
        assert_eq!(badged(&app, top), top_badges, "{view:?}");
    }

    // Other changes while the status is being read are read after it, together
    let _ = app.update(event(created, sub.join("fresh")));
    let running = app.update(Message::ReadGitBadges);
    fs::write(root.join("same"), "changed in place").unwrap();
    let written = notify::EventKind::Modify(notify::event::ModifyKind::Data(
        notify::event::DataChange::Any,
    ));
    for _ in 0..3 {
        let task = app.update(event(written, root.join("same")));
        assert!(settle(&mut app, &runtime, task).is_empty());
    }
    let reads = settle(&mut app, &runtime, running);
    assert_eq!(reads, [vec![root.clone(), sub], vec![root]]);
    assert!(badged(&app, top).contains(&("same".into(), Modified)));
}

#[test]
fn refreshing_after_a_commit_removes_the_badges() {
    let (_dir, root) = repository();
    let runtime = runtime();
    let _runtime = runtime.enter();
    let mut app = app_in(&root);
    let entity = app.tab_model.active();
    refresh(&mut app, &runtime);
    assert_eq!(badged(&app, entity).len(), 2);

    git(&root, &["add", "."]);
    git(&root, &["commit", "--quiet", "-m", "all"]);
    assert_eq!(refresh(&mut app, &runtime), [[root]]);
    assert_eq!(badged(&app, entity), []);
}

#[test]
fn a_linked_folder_opened_in_a_new_tab_has_its_badges() {
    let (_dir, root) = repository();
    let links = tempfile::tempdir().unwrap();
    let targets = [("top", root.clone()), ("inner", root.join("sub"))];
    for (name, target) in &targets {
        std::os::unix::fs::symlink(target, links.path().join(name)).unwrap();
    }
    let runtime = runtime();
    let _runtime = runtime.enter();
    let mut app = app_in(links.path());
    let start = app.tab_model.active();
    refresh(&mut app, &runtime);

    for (name, target) in targets {
        let items = app.tab_model.data::<Tab>(start).unwrap().items_opt();
        let link = items.unwrap().iter().position(|item| item.name == name);
        let click = tab::Message::MiddleClick(link.expect("link"));
        let task = app.update(Message::TabMessage(Some(start), click));
        let linked = app.tab_model.iter().last().unwrap();
        assert_eq!(settle(&mut app, &runtime, task), [[target.clone()]]);

        let task = app.open_tab(Location::Path(target), false, None);
        let direct = app.tab_model.iter().last().unwrap();
        settle(&mut app, &runtime, task);
        assert_eq!(badged(&app, direct).len(), 2);
        assert_eq!(badged(&app, linked), badged(&app, direct), "{name}");
    }
}

#[test]
fn badges_stay_with_the_folder_they_were_read_for() {
    let (_dir, root) = repository();
    let runtime = runtime();
    let _runtime = runtime.enter();
    let mut app = app_in(&root);
    let entity = app.tab_model.active();
    let go_to = |app: &mut App, location: Location| {
        let tab = app.tab_model.data_mut::<Tab>(entity).unwrap();
        tab.change_location(&location, None);
        app.update_tab(entity, location, None)
    };

    // The folder is left while its status is being read
    let late = app.update(Message::ReadGitBadges);
    let sub = root.join("sub");
    let task = go_to(&mut app, Location::Path(sub.clone()));
    assert!(settle(&mut app, &runtime, task).is_empty());
    let late: Vec<_> = {
        let mut actions = cosmic::iced::runtime::task::into_stream(late).unwrap();
        std::iter::from_fn(|| runtime.block_on(actions.next())).collect()
    };
    let [cosmic::iced::runtime::Action::Output(cosmic::Action::App(late))] =
        <[_; 1]>::try_from(late).expect("one message")
    else {
        panic!("no badges");
    };
    assert!(matches!(&late, Message::GitBadges(folders, _) if *folders == [root.clone()]));
    let next = app.update(late);
    assert_eq!(badged(&app, entity), []);
    assert_eq!(settle(&mut app, &runtime, next), [[sub]]);
    assert_eq!(badged(&app, entity).len(), 2);

    // Search results are not a folder, and neither are read nor keep the badges
    let task = go_to(&mut app, Location::Path(root.clone()));
    settle(&mut app, &runtime, task);
    assert_eq!(badged(&app, entity).len(), 2);
    let task = app.search_set(entity, Some("e".into()), None);
    assert!(settle(&mut app, &runtime, task).is_empty());
    let tab = app.tab_model.data_mut::<Tab>(entity).unwrap();
    tab.set_items(Location::Path(root).scan(IconSizes::default()).1);
    assert_eq!(badged(&app, entity), []);
}
