use super::compress_dialog_tests::app_in;
use super::*;
use cosmic::iced::mouse::Event as MouseEvent;
use cosmic::iced::{Event, Point, Size};

/// Centers of the header buttons: icons of 32 px, 4 px apart.
const GRID: Point = Point::new(16.0, 16.0);
const LIST: Point = Point::new(52.0, 16.0);
const SORT: Point = Point::new(88.0, 16.0);
const SPLIT: Point = Point::new(124.0, 16.0);

type HeaderUi<'a> = iced_test::Simulator<'a, Message, cosmic::Theme, cosmic::Renderer>;

/// The right end of the header, at the left edge of a window with room for a menu.
fn header(app: &App) -> HeaderUi<'_> {
    iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        Size::new(700.0, 700.0),
        widget::row::with_children(app.header_end()),
    )
}

fn click(ui: &mut HeaderUi<'_>, at: Point) {
    let moved = || Event::Mouse(MouseEvent::CursorMoved { position: at });
    ui.point_at(at);
    let _ = ui.simulate([moved()]);
    let _ = ui.simulate(iced_test::simulator::click());
    let _ = ui.simulate([moved()]);
}

/// Clicks each point in turn and applies what that sends.
fn press(app: &mut App, points: &[Point]) -> Vec<Message> {
    let mut ui = header(app);
    for &at in points {
        click(&mut ui, at);
    }
    let messages: Vec<_> = ui.into_messages().collect();
    for message in messages.clone() {
        let _ = app.update(message);
    }
    messages
}

fn save_header(app: &App, points: &[Point], name: &str) {
    if let Some(dir) = std::env::var_os("KTASK_ARTIFACT_DIR") {
        let mut ui = header(app);
        for &at in points {
            click(&mut ui, at);
        }
        ui.snapshot(&cosmic::Theme::dark())
            .expect("render the header")
            .matches_image(PathBuf::from(dir).join(format!("{name}.png")))
            .expect("write the header render");
    }
}

fn view(app: &App, entity: Entity) -> tab::View {
    app.tab_model.data::<Tab>(entity).unwrap().config.view
}

#[test]
fn header_buttons_switch_the_view_and_the_split_of_the_focused_pane() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_in(tmp.path());
    let left = app.tab_model.active();
    save_header(&app, &[], "header-list");

    press(&mut app, &[SPLIT]);
    let split = app.split_panes().expect("the button splits the window");
    let right = split.other();
    let folder = |entity: Entity| app.tab_model.data::<Tab>(entity).unwrap().location.clone();
    assert_eq!(
        folder(right),
        folder(left),
        "the new pane shows the same folder"
    );

    press(&mut app, &[GRID]);
    assert_eq!(view(&app, left), tab::View::Grid);
    save_header(&app, &[], "header-grid-split");
    press(&mut app, &[LIST]);
    assert_eq!(view(&app, left), tab::View::List);

    let _ = app.update(Message::SplitFocus(right));
    press(&mut app, &[GRID]);
    assert_eq!(view(&app, right), tab::View::Grid);
    assert_eq!(view(&app, left), tab::View::List);

    press(&mut app, &[SPLIT]);
    assert!(
        app.split_panes().is_none(),
        "pressed again, it closes the split"
    );
    assert!(app.tab_model.is_active(right));
}

#[test]
fn the_sort_button_sorts_by_a_column_and_then_reverses_it() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let _runtime = runtime.enter();
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_in(tmp.path());
    let entity = app.tab_model.active();
    let sort = |app: &App| {
        let (column, ascending, _) = app.tab_model.data::<Tab>(entity).unwrap().sort_options();
        (column, ascending)
    };
    assert_eq!(sort(&app), (tab::HeadingOptions::Name, true));
    save_header(&app, &[SORT], "header-sort-menu");

    // The menu opens below the button, with rows 36 px apart
    let modified = Point::new(120.0, 90.0);
    press(&mut app, &[SORT, modified]);
    assert_eq!(sort(&app), (tab::HeadingOptions::Modified, false));
    press(&mut app, &[SORT, modified]);
    assert_eq!(sort(&app), (tab::HeadingOptions::Modified, true));
}

#[test]
fn a_condensed_header_offers_no_split_but_can_close_one() {
    let splits = |condensed: bool, split_view: bool| {
        let mut ui = iced_test::Simulator::new(menu::quick_access(
            None,
            condensed,
            None,
            &HashMap::new(),
            split_view,
        ));
        click(&mut ui, SPLIT);
        ui.into_messages()
            .any(|message| matches!(message, Message::SplitToggle))
    };
    assert!(splits(false, false));
    assert!(!splits(true, false));
    assert!(splits(true, true));
}
