//! Views of running operations: a row of the operations panel and the body of the footer.
//!
//! They take plain values, so they can be drawn without an application.

use cosmic::iced::advanced::text::{Ellipsize, EllipsizeHeightLimit, Wrapping};
use cosmic::iced::{Alignment, Length};
use cosmic::widget::{self, icon};
use cosmic::{Element, cosmic_theme, theme};

use super::progress_text::{ProgressText, RateText, Rates, progress_text};
use super::{Controller, Operation};
use crate::app::{ContextPage, Message};
use crate::fl;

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

/// Speed and time left side by side, or the paused state in their place.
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

/// Operation `id` as a row of the operations panel: bar, controls, title and details.
pub fn pending_row<'a>(
    id: u64,
    op: &Operation,
    controller: &Controller,
    rates: &Rates,
) -> Element<'a, Message> {
    //TODO: get height from theme?
    let progress_bar_height = Length::Fixed(4.0);
    let progress = controller.progress();
    let detail = progress_text(&controller.snapshot(), rates, controller.state());
    widget::column::with_children([
        widget::row::with_children([
            widget::determinate_linear(progress)
                .width(Length::Fill)
                .girth(progress_bar_height)
                .into(),
            if controller.is_paused() {
                widget::tooltip(
                    widget::button::icon(icon::from_name("media-playback-start-symbolic"))
                        .on_press(Message::PendingPause(id, false))
                        .padding(8),
                    widget::text::body(fl!("resume")),
                    widget::tooltip::Position::Top,
                )
                .into()
            } else {
                widget::tooltip(
                    widget::button::icon(icon::from_name("media-playback-pause-symbolic"))
                        .on_press(Message::PendingPause(id, true))
                        .padding(8),
                    widget::text::body(fl!("pause")),
                    widget::tooltip::Position::Top,
                )
                .into()
            },
            widget::tooltip(
                widget::button::icon(icon::from_name("window-close-symbolic"))
                    .on_press(Message::PendingCancel(id))
                    .padding(8),
                widget::text::body(fl!("cancel")),
                widget::tooltip::Position::Top,
            )
            .into(),
        ])
        .align_y(Alignment::Center)
        .into(),
        widget::text::body(op.pending_text(progress, controller.state())).into(),
        progress_detail(detail),
    ])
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
