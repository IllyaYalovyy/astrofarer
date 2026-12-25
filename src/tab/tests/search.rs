//! How a tab searches as the user types, and what that costs the GUI thread.

use super::*;
use test_log::test;

/// Another term typed into the search of `tab`.
fn type_term(tab: &mut Tab, term: &str) {
    let location = Location::Search(
        SearchLocation::Path(tab.location.path_opt().expect("a folder").clone()),
        term.into(),
        false,
        Instant::now(),
    );
    tab.change_location(&location, None);
}

fn names(tab: &Tab) -> Vec<&str> {
    let mut names: Vec<_> = tab
        .items_opt()
        .expect("items")
        .iter()
        .map(|item| item.name.as_str())
        .collect();
    names.sort_unstable();
    names
}

/// Runs the search of `tab` to its end.
async fn finish(tab: &mut Tab) {
    let mut subscriptions = Subscriptions::new();
    subscriptions.track(tab.subscription());
    assert!(pump_search(&mut subscriptions, tab, |_| false).await);
}

fn put(root: &Path, names: &[&str]) {
    for name in names {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "text").unwrap();
    }
}

#[tokio::test]
async fn results_wait_for_no_folder_scan() -> io::Result<()> {
    let dir = TempDir::new()?;
    put(dir.path(), &["report.txt", "deep/report.md", "notes.txt"]);
    let mut tab = Tab::new(
        Location::Path(dir.path().to_owned()),
        TabConfig::default(),
        ThumbCfg::default(),
        None,
        widget::Id::unique(),
        None,
    );
    type_term(&mut tab, "report");
    finish(&mut tab).await;
    assert_eq!(names(&tab), ["report.md", "report.txt"]);
    Ok(())
}

#[tokio::test]
async fn another_term_shows_matching_results_at_once_and_drops_the_rest() -> io::Result<()> {
    let dir = TempDir::new()?;
    put(dir.path(), &["report.txt", "deep/repair.md", "notes.txt"]);
    let mut tab = content_search_tab(dir.path(), "rep");
    finish(&mut tab).await;
    assert_eq!(names(&tab), ["repair.md", "report.txt"]);

    // Before anything is searched
    type_term(&mut tab, "repo");
    assert_eq!(names(&tab), ["report.txt"]);
    assert!(tab.is_searching());
    finish(&mut tab).await;
    assert_eq!(names(&tab), ["report.txt"]);
    assert!(!tab.is_searching());

    // A shorter term finds again what the longer one left out
    type_term(&mut tab, "r");
    assert_eq!(names(&tab), ["report.txt"]);
    finish(&mut tab).await;
    assert_eq!(names(&tab), ["repair.md", "report.txt"]);

    // The name does not tell whether the contents match
    type_term(&mut tab, "r content:absent");
    assert!(names(&tab).is_empty());
    type_term(&mut tab, "");
    assert!(names(&tab).is_empty());
    assert!(!tab.is_searching());
    Ok(())
}

#[tokio::test]
async fn searching_again_finds_new_files_and_not_removed_ones() -> io::Result<()> {
    let dir = TempDir::new()?;
    put(dir.path(), &["report-old.txt", "deep/report-kept.md"]);
    let mut tab = content_search_tab(dir.path(), "report");
    finish(&mut tab).await;
    fs::remove_file(dir.path().join("report-old.txt"))?;
    put(dir.path(), &["deep/er/report-new.txt"]);

    type_term(&mut tab, "report");
    assert!(names(&tab).is_empty(), "a removed file may be among them");
    finish(&mut tab).await;
    assert_eq!(names(&tab), ["report-kept.md", "report-new.txt"]);
    Ok(())
}

#[tokio::test]
async fn new_results_keep_the_selection_and_focus_on_their_files() -> io::Result<()> {
    let dir = TempDir::new()?;
    put(dir.path(), &["report-a.txt", "report-b.txt"]);
    let mut tab = content_search_tab(dir.path(), "report");
    finish(&mut tab).await;
    let chosen = tab.items_opt().unwrap()[0].path_opt().unwrap().clone();

    type_term(&mut tab, "report-");
    tab.select_paths(vec![chosen.clone()]);
    put(dir.path(), &["report-newest.txt"]);
    let location = tab.location.clone();
    let newest =
        crate::item::item_from_path(dir.path().join("report-newest.txt"), IconSizes::default())
            .unwrap();
    tab.update(
        Message::SearchResults(location, vec![newest]),
        Modifiers::empty(),
    );

    let items = tab.items_opt().unwrap();
    assert_eq!(
        items[0].name, "report-newest.txt",
        "listed above the others"
    );
    let selected: Vec<_> = items.iter().filter(|item| item.state.selected).collect();
    assert_eq!(selected.len(), 1);
    assert_eq!(selected[0].path_opt(), Some(&chosen));
    assert_eq!(items[tab.select_focus.unwrap()].path_opt(), Some(&chosen));
    Ok(())
}

#[tokio::test]
async fn messages_of_an_earlier_search_change_nothing() -> io::Result<()> {
    let dir = TempDir::new()?;
    put(dir.path(), &["report.txt", "notes.txt"]);
    let mut tab = content_search_tab(dir.path(), "notes");
    let earlier = tab.location.clone();
    finish(&mut tab).await;
    let results = tab.items_opt().unwrap().clone();

    type_term(&mut tab, "report");
    tab.update(
        Message::SearchResults(earlier.clone(), results),
        Modifiers::empty(),
    );
    tab.update(
        Message::SearchFinished(earlier, crate::scan::SearchOutcome::default()),
        Modifiers::empty(),
    );
    assert!(names(&tab).is_empty());
    assert!(tab.is_searching());
    finish(&mut tab).await;
    assert_eq!(names(&tab), ["report.txt"]);
    Ok(())
}

#[test]
fn a_running_search_does_not_say_that_nothing_was_found() -> io::Result<()> {
    let dir = TempDir::new()?;
    let mut tab = content_search_tab(dir.path(), "report");
    assert!(tab_shows(&tab, &crate::fl!("searching"), None));
    let location = tab.location.clone();
    tab.update(
        Message::SearchFinished(location, crate::scan::SearchOutcome::default()),
        Modifiers::empty(),
    );
    assert!(tab_shows(&tab, &crate::fl!("no-results"), None));
    Ok(())
}

#[test]
fn another_term_asks_nothing_about_the_folder() -> io::Result<()> {
    let dir = TempDir::new()?;
    let mut tab = content_search_tab(dir.path(), "r");
    let title = tab.title();
    let ancestors = tab.location_ancestors.len();
    // Asked now, the disk would not know the folder any more
    dir.close()?;
    type_term(&mut tab, "re");
    assert_eq!(tab.title(), title.replace("\"r\"", "\"re\""));
    assert_eq!(tab.location_ancestors.len(), ancestors);
    for (ancestor, _) in &tab.location_ancestors {
        assert!(matches!(ancestor, Location::Search(_, term, ..) if term == "re"));
    }
    Ok(())
}

#[tokio::test]
async fn a_row_tells_whether_the_search_still_runs() -> io::Result<()> {
    let dir = TempDir::new()?;
    put(dir.path(), &["report.txt", "notes.txt"]);
    let finished = crate::fl!("search-finished");
    let mut tab = content_search_tab(dir.path(), "content:text");
    assert!(tab_shows(&tab, &crate::fl!("searching"), None));

    // Results alone do not mean that the search is done
    let progress = tab.begin_search_for_test();
    let found = Location::Path(dir.path().to_owned())
        .scan(IconSizes::default())
        .1;
    tab.update(
        Message::SearchResults(tab.location.clone(), found),
        Modifiers::empty(),
    );
    progress.set(1200, 0);
    let names = crate::fl!("search-running-names", checked = 1200);
    assert!(tab_shows(&tab, &names, None));
    progress.set(1200, 340);
    let contents = crate::fl!("search-running-contents", checked = 1200, read = 340);
    assert!(tab_shows(&tab, &contents, Some("search-running")));
    assert!(!tab_shows(&tab, &finished, None));

    finish(&mut tab).await;
    assert!(tab_shows(&tab, &finished, Some("search-finished")));
    assert!(!tab_shows(&tab, &contents, None));

    // No term, no search
    type_term(&mut tab, "");
    assert!(!tab_shows(&tab, &finished, None));
    let folder = Location::Path(dir.path().to_owned());
    tab.change_location(&folder, None);
    assert!(!tab_shows(&tab, &finished, None));
    Ok(())
}

#[tokio::test]
async fn a_long_search_shows_its_counts_anew_without_results() -> io::Result<()> {
    let dir = TempDir::new()?;
    put(dir.path(), &["one.txt", "two.txt", "three.txt"]);
    let _hold = crate::scan::SearchHold::after(dir.path(), 1);
    let tab = content_search_tab(dir.path(), "content:absent");
    let mut subscriptions = Subscriptions::new();
    subscriptions.track(tab.subscription());
    let mut redraws = 0;
    while redraws < 3 {
        match subscriptions.next().await {
            Message::SearchProgressed => redraws += 1,
            Message::SearchContext(..) => {}
            message => panic!("the search is held: {message:?}"),
        }
    }
    subscriptions.track(cosmic::iced::Subscription::none());
    subscriptions.ended().await;
    Ok(())
}
