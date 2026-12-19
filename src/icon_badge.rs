//! Badges drawn on the icon or thumbnail of a listed item.

use std::sync::LazyLock;

use cosmic::iced::widget::{Stack, container};
use cosmic::iced::{Background, Border, Length, alignment};
use cosmic::{Element, Theme, theme, widget};

use crate::git_status::GitBadge;

/// An arrow up and to the right, recolored like any symbolic icon.
static LINK_ARROW: LazyLock<widget::icon::Handle> = LazyLock::new(|| {
    widget::icon::from_svg_bytes(
        br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><path d="M5 2h9v9h-3V7.1l-6.9 6.9L2 11.9 8.9 5H5z"/></svg>"#
            .as_slice(),
    )
    .symbolic(true)
});

/// Width and height of a badge on an icon `icon_size` wide and high.
pub fn badge_size(icon_size: u16) -> f32 {
    (f32::from(icon_size) * 0.4).clamp(14.0, 28.0)
}

/// `icon`, which is `icon_size` wide and high, with an arrow in its lower left corner if
/// the item is a symbolic link and with `git_badge` in its lower right corner.
pub fn with_badges<'a, Message: 'a>(
    icon: widget::Icon,
    icon_size: u16,
    is_symlink: bool,
    git_badge: Option<GitBadge>,
) -> Element<'a, Message> {
    if !is_symlink && git_badge.is_none() {
        return icon.into();
    }
    let size = badge_size(icon_size);
    let width = f32::from(icon_size);
    // Side by side the two would cover each other on the smallest icons, where the arrow
    // goes above the other badge and both reach into the space around the icon
    let stacked = is_symlink && git_badge.is_some() && 2.0 * size > width;
    let height = if stacked { 2.0 * size } else { width };

    let corner = |badge, horizontal, vertical| {
        widget::container(badge)
            .width(Length::Fixed(width))
            .height(Length::Fixed(height))
            .align_x(horizontal)
            .align_y(vertical)
    };
    let link = is_symlink.then(|| {
        corner(
            link_badge(size),
            alignment::Horizontal::Left,
            if stacked {
                alignment::Vertical::Top
            } else {
                alignment::Vertical::Bottom
            },
        )
    });
    let git = git_badge.map(|badge| {
        corner(
            badge.view(size),
            alignment::Horizontal::Right,
            alignment::Vertical::Bottom,
        )
    });
    let icon = corner(
        icon.into(),
        alignment::Horizontal::Center,
        alignment::Vertical::Center,
    );
    let layers = [Some(icon), link, git].into_iter().flatten();
    Stack::with_children(layers.map(Element::from)).into()
}

/// The background of a badge, which stands out from the icon whatever its colors are.
pub fn badge_style(
    theme: &Theme,
    background: impl Into<cosmic::iced::Color>,
    foreground: impl Into<cosmic::iced::Color>,
    radius: f32,
) -> container::Style {
    let foreground = foreground.into();
    container::Style {
        icon_color: Some(foreground),
        text_color: Some(foreground),
        background: Some(Background::Color(background.into())),
        // Sets the badge off from a thumbnail of the same color
        border: Border {
            color: theme.cosmic().bg_color().into(),
            width: 1.0,
            radius: radius.into(),
        },
        ..container::Style::default()
    }
}

/// An arrow in the text color of the theme's background, told by its shape.
fn link_badge<'a, Message: 'a>(size: f32) -> Element<'a, Message> {
    let arrow = widget::icon::icon(LINK_ARROW.clone())
        .width(Length::Fixed(size * 0.7))
        .height(Length::Fixed(size * 0.7));
    widget::container(arrow)
        .center(Length::Fixed(size))
        .class(theme::Container::custom(move |theme| {
            let cosmic = theme.cosmic();
            badge_style(theme, cosmic.on_bg_color(), cosmic.bg_color(), size / 6.0)
        }))
        .into()
}
