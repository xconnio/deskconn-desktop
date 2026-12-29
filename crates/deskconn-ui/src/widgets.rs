//! Small parts the apps share: buttons, tooltips, and how a shortcut reads.

use std::rc::Rc;

use gpui::{
    Action, App, Context, MouseButton, MouseDownEvent, Pixels, Rems, SharedString, TextRun, Window, div, font,
    prelude::*, px, svg,
};

use crate::theme;
use crate::zoom::{rems_from_px, to_pixels};

/// The most of a label a tooltip shows: a tab's title, say, which programs can set to any length.
const TOOLTIP_CHARS: usize = 200;

/// A tooltip's widest, and the room around its text.
const TOOLTIP_WIDTH: Rems = rems_from_px(480.);
const TOOLTIP_PADDING: Rems = rems_from_px(8.);
const TOOLTIP_TEXT: Rems = rems_from_px(14.);
/// How far below the pointer's tip a tooltip goes, to be clear of the pointer.
const TOOLTIP_BELOW: Rems = rems_from_px(20.);

/// What a tooltip says, read as it's drawn: nothing while it's hidden, as when another
/// tooltip takes its place, or once what it was for is gone.
type TooltipText = Rc<dyn Fn(&App) -> Option<SharedString>>;

/// What something is, shown as the mouse rests on it: a tab's label in full, unless it's past a
/// few lines, or what a button does. It's centered below the pointer, or as near as fits.
struct Tooltip {
    text: TooltipText,
    /// Where the pointer was across the window when it showed: GPUI puts the tooltip there.
    pointer: Pixels,
}

/// Builds a tooltip that says text, for an element's `tooltip`.
pub fn tooltip(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView + 'static {
    let text = text.into();
    live_tooltip(move |_| Some(text.clone()))
}

/// Builds a tooltip that says what text gives as it's drawn, for an element's `tooltip`.
pub fn live_tooltip(
    text: impl Fn(&App) -> Option<SharedString> + 'static,
) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView + 'static {
    let text: TooltipText = Rc::new(text);
    move |window, cx| {
        let tooltip = Tooltip {
            text: text.clone(),
            pointer: window.mouse_position().x,
        };
        cx.new(|_| tooltip).into()
    }
}

/// How far left of GPUI's place for a tooltip it goes to be centered on the pointer, keeping
/// inside the window. GPUI puts it just right of the pointer, or left of it if it doesn't fit.
fn tooltip_shift(pointer: Pixels, width: Pixels, window: Pixels) -> Pixels {
    let mut placed = pointer + px(1.);
    if placed + width > window {
        placed = if pointer - width - px(1.) >= px(0.) {
            pointer - width - px(1.)
        } else {
            px(0.)
        };
    }
    let centered = (pointer - width / 2.).min(window - width).max(px(0.));
    placed - centered
}

/// The label on one line, without control characters, cut short with an ellipsis if it's past
/// what a tooltip shows.
fn shortened(label: &str) -> SharedString {
    let label = label
        .split(char::is_control)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    match label.char_indices().nth(TOOLTIP_CHARS) {
        Some((end, _)) => format!("{}…", &label[..end]).into(),
        None => label.into(),
    }
}

impl Render for Tooltip {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(label) = (self.text)(cx) else {
            return div();
        };
        let label = shortened(&label);
        let run = TextRun {
            len: label.len(),
            font: font(".SystemUIFont"),
            color: theme::foreground(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let text = window
            .text_system()
            .shape_line(label.clone(), to_pixels(TOOLTIP_TEXT, window), &[run], None);
        // Its width is set to what's measured, rounded up so that the text isn't wrapped for a
        // fraction of a pixel, so as to know how far to move it to be centered.
        let padding = to_pixels(TOOLTIP_PADDING, window);
        let width = (text.width.ceil() + (padding + px(1.)) * 2.).min(to_pixels(TOOLTIP_WIDTH, window));
        let shift = tooltip_shift(self.pointer, width, window.viewport_size().width);
        div().pt(TOOLTIP_BELOW).child(
            div()
                .relative()
                .left(-shift)
                .w(width)
                .px(TOOLTIP_PADDING)
                .py_1()
                .bg(theme::titlebar())
                .border_1()
                .border_color(theme::border())
                .rounded_md()
                .shadow_md()
                .font_family(".SystemUIFont")
                .text_size(TOOLTIP_TEXT)
                .text_color(theme::foreground())
                .line_clamp(3)
                .text_ellipsis()
                .child(label),
        )
    }
}

/// A small button, as in a title bar, with one of the icons of `Assets`.
pub fn button(id: impl Into<gpui::ElementId>, icon: &'static str) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .group("button")
        .flex()
        .items_center()
        .justify_center()
        .flex_none()
        .size(rems_from_px(28.))
        .rounded_md()
        .hover(|button| button.bg(theme::tab_hover()))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        // An icon's color is its own, not the button's.
        .child(
            svg()
                .path(icon)
                .size(rems_from_px(16.))
                .text_color(theme::muted())
                .group_hover("button", |icon| icon.text_color(theme::foreground())),
        )
}

/// Whether a press is for a menu: on macOS, a Control-click is a right click.
pub fn is_secondary(event: &MouseDownEvent) -> bool {
    event.button == MouseButton::Right
        || cfg!(target_os = "macos") && event.button == MouseButton::Left && event.modifiers.control
}

/// The keys an action is bound to, as a menu shows them.
pub fn action_label(action: &dyn Action, window: &Window) -> Option<String> {
    let binding = window.highest_precedence_binding_for_action(action)?;
    let keys: Vec<_> = binding.keystrokes().iter().map(shortcut_label).collect();
    Some(keys.join(" "))
}

/// How a menu shows a keystroke: "Ctrl+Shift+C", or "⇧⌘C" on macOS.
pub fn shortcut_label(keystroke: &gpui::KeybindingKeystroke) -> String {
    let m = keystroke.modifiers();
    let mut chars = keystroke.key().chars();
    let key: String = chars
        .next()
        .into_iter()
        .flat_map(char::to_uppercase)
        .chain(chars)
        .collect();
    if cfg!(target_os = "macos") {
        let symbols = [(m.control, "⌃"), (m.alt, "⌥"), (m.shift, "⇧"), (m.platform, "⌘")];
        symbols
            .iter()
            .filter(|(on, _)| *on)
            .map(|(_, symbol)| *symbol)
            .collect::<String>()
            + &key
    } else {
        let names = [
            (m.control, "Ctrl"),
            (m.alt, "Alt"),
            (m.shift, "Shift"),
            (m.platform, "Super"),
        ];
        let mut parts: Vec<_> = names.iter().filter(|(on, _)| *on).map(|(_, name)| *name).collect();
        parts.push(&key);
        parts.join("+")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tooltips_cut_long_labels_short() {
        let short = SharedString::from("office · vim notes.txt");
        assert_eq!(shortened(&short), short);
        assert_eq!(shortened("two\r\nlines\tand a tab"), "two lines and a tab");
        let long = SharedString::from("é".repeat(TOOLTIP_CHARS + 50));
        assert_eq!(shortened(&long), format!("{}…", "é".repeat(TOOLTIP_CHARS)));
    }

    #[test]
    fn tooltips_are_centered_on_the_pointer_within_the_window() {
        // GPUI puts it right of the pointer: it goes back half its width.
        assert_eq!(tooltip_shift(px(500.), px(100.), px(1000.)), px(51.));
        // Near the left edge, as far left as the window goes.
        assert_eq!(tooltip_shift(px(20.), px(100.), px(1000.)), px(21.));
        // Near the right edge, GPUI puts it left of the pointer, and it ends at the window's edge.
        assert_eq!(tooltip_shift(px(980.), px(100.), px(1000.)), px(-21.));
    }
}
