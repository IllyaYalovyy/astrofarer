//! Views of running and interrupted operations: rows of the operations panel and the body of
//! the footer.
//!
//! They take plain values, so they can be drawn without an application.

use cosmic::iced::advanced::text::{Ellipsize, EllipsizeHeightLimit, Wrapping};
use cosmic::iced::{Alignment, Length};
use cosmic::widget::{self, icon};
use cosmic::{Element, cosmic_theme, theme};

use super::progress_text::{Phase, ProgressText, RateText, Rates, progress_text};
use super::{Controller, ControllerState, InterruptedCopy, Operation};
use crate::app::{ContextPage, Message};
use crate::location::SearchLocation;
use crate::tab::{self, SearchActivity};
use crate::{fl, format_size};
use cosmic::widget::segmented_button::Entity;

/// A line of text that stays on one line, cut at its end when it does not fit.
fn detail_line<'a>(text: String) -> widget::Text<'a, cosmic::Theme, cosmic::Renderer> {
    widget::text::caption(text)
        .wrapping(Wrapping::None)
        .ellipsize(Ellipsize::End(EllipsizeHeightLimit::Lines(1)))
}

/// Two cells of a fixed share of the row, so that what is in one never moves the other when
/// its number changes width.
fn detail_cells<'a>(first: Option<String>, second: Option<String>) -> Option<Element<'a, Message>> {
    if first.is_none() && second.is_none() {
        return None;
    }
    let cell = |text: Option<String>| -> Element<'a, Message> {
        match text {
            Some(text) => widget::container(detail_line(text))
                .width(Length::FillPortion(1))
                .into(),
            None => widget::space::horizontal()
                .width(Length::FillPortion(1))
                .into(),
        }
    };
    Some(widget::row::with_children([cell(first), cell(second)]).into())
}

/// Speed and time left side by side, or the state of a pause in their place.
fn rate_row<'a>(text: RateText) -> Element<'a, Message> {
    if let Some(paused) = text.paused {
        return detail_line(paused).into();
    }
    detail_cells(text.speed, text.remaining)
        .unwrap_or_else(|| widget::space::vertical().height(0).into())
}

/// The lines under the title of an operation in the operations panel.
fn progress_detail<'a>(text: ProgressText) -> Element<'a, Message> {
    let mut lines = widget::column::with_capacity(3);
    if let Some(row) = detail_cells(text.bytes, text.files) {
        lines = lines.push(row);
    }
    if !text.rates.is_empty() {
        lines = lines.push(rate_row(text.rates));
    }
    if let Some(item) = text.item {
        lines = lines.push(detail_line(item));
    }
    lines.into()
}

/// A line of text that wraps, inside a long name too.
fn wrapped<'a>(text: widget::Text<'a, cosmic::Theme, cosmic::Renderer>) -> Element<'a, Message> {
    text.wrapping(Wrapping::WordOrGlyph).into()
}

/// Operation `id` as a row of the operations panel: what it is, its phase, bar and controls, and
/// details. The controls act on this operation only.
pub fn pending_row<'a>(
    id: u64,
    op: &Operation,
    controller: &Controller,
    rates: &Rates,
) -> Element<'a, Message> {
    //TODO: get height from theme?
    let progress_bar_height = Length::Fixed(4.0);
    let progress = controller.progress();
    let state = controller.state();
    let status = controller.status();
    let snapshot = controller.snapshot();
    let mut detail = progress_text(&snapshot, rates, status);

    let mut column = widget::column::with_capacity(4);
    if let Some((title, activity)) = op.job() {
        let phase = Phase::of(&snapshot, status).text(&activity, progress);
        // The phase line says so already
        detail.rates.paused = None;
        column = column
            .push(wrapped(widget::text::body(title)))
            .push(wrapped(widget::text::caption(phase)));
    } else {
        column = column.push(wrapped(widget::text::body(
            op.pending_text(progress, status),
        )));
    }

    // An operation that was told to stop can no longer be paused, resumed or cancelled. A
    // disabled icon button looks like an enabled one, so the buttons go, and their room stays.
    let mut controls = widget::row::with_capacity(3)
        .push(
            widget::determinate_linear(progress)
                .width(Length::Fill)
                .girth(progress_bar_height),
        )
        .align_y(Alignment::Center);
    if matches!(state, ControllerState::Running | ControllerState::Paused) {
        let paused = state == ControllerState::Paused;
        let (pause_icon, pause_label) = if paused {
            ("media-playback-start-symbolic", fl!("resume"))
        } else {
            ("media-playback-pause-symbolic", fl!("pause"))
        };
        controls = controls
            .push(widget::tooltip(
                widget::button::icon(icon::from_name(pause_icon))
                    .on_press(Message::PendingPause(id, !paused))
                    .padding(8),
                widget::text::body(pause_label),
                widget::tooltip::Position::Top,
            ))
            .push(widget::tooltip(
                widget::button::icon(icon::from_name("window-close-symbolic"))
                    .on_press(Message::PendingCancel(id))
                    .padding(8),
                widget::text::body(fl!("cancel")),
                widget::tooltip::Position::Top,
            ));
    } else {
        // Two buttons of a 16 px icon with 8 px of padding
        controls = controls.push(
            widget::space::horizontal()
                .width(Length::Fixed(64.0))
                .height(Length::Fixed(32.0)),
        );
    }

    column.push(controls).push(progress_detail(detail)).into()
}

/// An interrupted copy as a row of the operations panel: what it was, how far it got, and the
/// choice to continue or discard it.
pub fn interrupted_row<'a>(copy: &InterruptedCopy) -> Element<'a, Message> {
    let cosmic_theme::Spacing { space_xxs, .. } = theme::spacing();
    let mut column = widget::column::with_capacity(4);
    if let Some((title, _)) = Operation::ResumeCopy(copy.clone()).job() {
        column = column.push(wrapped(widget::text::body(title)));
    }
    column
        .push(wrapped(widget::text::caption(
            copy.destination.display().to_string(),
        )))
        .push(detail_line(match &copy.tree {
            Some(tree) => fl!("interrupted-tree-progress", files = tree.files),
            None => fl!(
                "interrupted-copy-progress",
                done = format_size(copy.copied),
                total = format_size(copy.size)
            ),
        }))
        .push(
            widget::row::with_capacity(3)
                .push(widget::space::horizontal())
                .push(
                    widget::button::standard(fl!("discard"))
                        .on_press(Message::DiscardCopy(copy.clone())),
                )
                .push(
                    widget::button::suggested(fl!("resume"))
                        .on_press(Message::ResumeCopy(copy.clone())),
                )
                .spacing(space_xxs),
        )
        .into()
}

/// A running content search of the tab `entity` as a row of the operations panel: what and
/// where it searches, how far it got, and Stop, which stops this search only.
pub fn search_row<'a>(entity: Entity, search: &SearchActivity) -> Element<'a, Message> {
    let scope = match &search.scope {
        SearchLocation::Path(path) => path.display().to_string(),
        SearchLocation::Recents => fl!("recents"),
        SearchLocation::Trash => fl!("trash"),
    };
    widget::column::with_capacity(2)
        .push(
            widget::row::with_capacity(2)
                .push(
                    widget::container(wrapped(widget::text::body(fl!(
                        "search-activity",
                        term = search.term.as_str(),
                        scope = scope
                    ))))
                    .width(Length::Fill),
                )
                .push(widget::tooltip(
                    widget::button::icon(icon::from_name("window-close-symbolic"))
                        .on_press(Message::TabMessage(Some(entity), tab::Message::SearchStop))
                        .padding(8),
                    widget::text::body(fl!("stop-search")),
                    widget::tooltip::Position::Top,
                ))
                .align_y(Alignment::Center),
        )
        .push(detail_line(fl!(
            "search-activity-progress",
            checked = search.checked,
            read = search.read,
            found = search.found
        )))
        .into()
}

/// The footer while operations run: bar, controls, `title`, and speed and time left of all
/// `running` operations together.
pub fn footer_body<'a>(
    title: String,
    total_progress: f32,
    all_paused: bool,
    running: usize,
    rates: RateText,
) -> Element<'a, Message> {
    let cosmic_theme::Spacing {
        space_xs, space_s, ..
    } = theme::spacing();

    //TODO: get height from theme?
    let progress_bar_height = Length::Fixed(4.0);
    let progress_bar = widget::determinate_linear(total_progress)
        .width(Length::Fill)
        .girth(progress_bar_height);

    widget::layer_container(widget::column::with_children([
        widget::row::with_children([
            progress_bar.into(),
            if all_paused {
                widget::tooltip(
                    widget::button::icon(icon::from_name("media-playback-start-symbolic"))
                        .on_press(Message::PendingPauseAll(false))
                        .padding(8),
                    widget::text::body(fl!("resume")),
                    widget::tooltip::Position::Top,
                )
                .into()
            } else {
                widget::tooltip(
                    widget::button::icon(icon::from_name("media-playback-pause-symbolic"))
                        .on_press(Message::PendingPauseAll(true))
                        .padding(8),
                    widget::text::body(fl!("pause")),
                    widget::tooltip::Position::Top,
                )
                .into()
            },
            widget::tooltip(
                widget::button::icon(icon::from_name("window-close-symbolic"))
                    .on_press(Message::PendingCancelAll)
                    .padding(8),
                widget::text::body(fl!("cancel")),
                widget::tooltip::Position::Top,
            )
            .into(),
        ])
        .align_y(Alignment::Center)
        .into(),
        widget::text::body(title).into(),
        if running > 0 {
            rate_row(rates)
        } else {
            widget::space::vertical().height(0).into()
        },
        widget::space::vertical().height(space_s).into(),
        widget::row::with_children([
            widget::button::link(fl!("details"))
                .on_press(Message::ToggleContextPage(ContextPage::EditHistory))
                .padding(0)
                .trailing_icon(true)
                .into(),
            widget::space::horizontal().into(),
            widget::button::standard(fl!("dismiss"))
                .on_press(Message::PendingDismiss)
                .into(),
        ])
        .align_y(Alignment::Center)
        .into(),
    ]))
    .padding([8, space_xs])
    .layer(cosmic_theme::Layer::Primary)
    .into()
}
