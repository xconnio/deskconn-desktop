//! The settings screen: what `settings.json` holds, to change with the mouse and keys. Changes
//! take effect, and are saved, as they're made.

use gpui::{
    App, Context, EventEmitter, FocusHandle, Focusable, KeyDownEvent, MouseButton, SharedString, Window, actions, div,
    prelude::*, px,
};

use crate::settings::Settings;
use crate::terminal_view::set_font_size;
use crate::theme::{self, Theme};
use deskconn_ui::widgets::{button, tooltip};
use deskconn_ui::zoom::rems_from_px;

actions!(workspace, [OpenSettings]);

/// The settings screen was closed.
pub struct Dismissed {
    /// Whether the app under it is to have the keys back: not when something else took them,
    /// which closes the screen too.
    pub refocus: bool,
}

pub struct SettingsView {
    focus: FocusHandle,
    /// The scrollback field, and the number in it while it's being typed.
    field: FocusHandle,
    draft: String,
    /// Whether what's in the field is all selected, for what's typed to replace it.
    selected: bool,
}

impl EventEmitter<Dismissed> for SettingsView {}

impl Focusable for SettingsView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl SettingsView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let field = cx.focus_handle();
        cx.on_focus(&field, window, |view, _, cx| {
            view.selected = true;
            cx.notify();
        })
        .detach();
        cx.on_blur(&field, window, |view, _, cx| view.commit(cx)).detach();
        let focus = cx.focus_handle();
        // Whatever takes the keys from it, as a tab clicked or a palette opened, is done with it.
        cx.on_focus_out(&focus, window, |view, _, _, cx| {
            view.commit(cx);
            cx.emit(Dismissed { refocus: false });
        })
        .detach();
        Self {
            focus,
            field,
            draft: Settings::get(cx).scrollback_lines.to_string(),
            selected: false,
        }
    }

    /// Takes the number typed as the scrollback, or puts the one there was back.
    pub fn commit(&mut self, cx: &mut Context<Self>) {
        if let Ok(lines) = self.draft.parse::<usize>() {
            let lines = lines.min(Settings::MAX_SCROLLBACK_LINES);
            Settings::update(cx, |settings| settings.scrollback_lines = lines);
        }
        self.draft = Settings::get(cx).scrollback_lines.to_string();
        self.selected = false;
        cx.notify();
    }

    fn dismiss(&mut self, cx: &mut Context<Self>) {
        self.commit(cx);
        cx.emit(Dismissed { refocus: true });
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let m = &keystroke.modifiers;
        if m.control || m.alt || m.platform {
            return;
        }
        let editing = self.field.is_focused(window);
        match keystroke.key.as_str() {
            "escape" => {
                // What's typed and not taken goes, rather than be taken on the way out.
                self.draft = Settings::get(cx).scrollback_lines.to_string();
                cx.emit(Dismissed { refocus: true });
            }
            "enter" if editing => {
                self.commit(cx);
                self.focus.focus(window, cx);
            }
            "backspace" if editing => {
                if self.selected {
                    self.draft.clear();
                } else {
                    self.draft.pop();
                }
                self.selected = false;
            }
            _ if editing => match keystroke.key_char.as_deref() {
                Some(digit) if digit.len() == 1 && digit.chars().all(|c| c.is_ascii_digit()) => {
                    if self.selected {
                        self.draft.clear();
                        self.selected = false;
                    }
                    // Enough digits for the most there can be.
                    if self.draft.len() < 7 {
                        self.draft.push_str(digit);
                    }
                }
                _ => return,
            },
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn render_theme(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let current = Settings::get(cx).theme;
        let choices = Theme::ALL.map(|choice| {
            let picked = choice == current;
            div()
                .id(choice.label())
                .px_3()
                .py_1()
                .rounded_md()
                .text_sm()
                .when(picked, |choice| {
                    choice.bg(theme::tab_active()).text_color(theme::foreground())
                })
                .when(!picked, |choice| {
                    choice
                        .text_color(theme::muted())
                        .hover(|choice| choice.bg(theme::tab_hover()).text_color(theme::foreground()))
                })
                .child(choice.label())
                .on_click(cx.listener(move |_, _, _, cx| Settings::update(cx, |settings| settings.theme = choice)))
        });
        div()
            .flex()
            .gap_1()
            .p(rems_from_px(2.))
            .rounded_lg()
            .border_1()
            .border_color(theme::border())
            .children(choices)
    }

    fn render_font_size(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let size = Settings::get(cx).font_size;
        let (min, max) = Settings::FONT_SIZES;
        let step = |id: &'static str, icon: &'static str, label: &'static str, by: f32, enabled: bool| {
            button(id, icon)
                .tooltip(tooltip(label))
                .when(!enabled, |button| button.opacity(0.4))
                .when(enabled, |button| {
                    button.on_click(move |_, _, cx| set_font_size(Settings::get(cx).font_size + by, cx))
                })
        };
        div()
            .flex()
            .items_center()
            .gap_1()
            .child(step("smaller", "icons/minus.svg", "Smaller", -1., size > min))
            .child(
                div()
                    .w(rems_from_px(40.))
                    .text_center()
                    .text_sm()
                    .text_color(theme::foreground())
                    .child(SharedString::from(format!("{size}"))),
            )
            .child(step("larger", "icons/plus.svg", "Larger", 1., size < max))
    }

    fn render_scrollback(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let editing = self.field.is_focused(window);
        let text = div()
            .text_color(theme::foreground())
            .when(editing && self.selected, |text| text.bg(theme::selection()))
            .child(SharedString::from(self.draft.clone()));
        let caret = div().w(px(1.)).h(rems_from_px(16.)).bg(theme::foreground());
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .id("scrollback")
                    .track_focus(&self.field)
                    .flex()
                    .items_center()
                    .justify_end()
                    .w(rems_from_px(96.))
                    .h(rems_from_px(28.))
                    .px_2()
                    .rounded_md()
                    .border_1()
                    .border_color(if editing { theme::muted() } else { theme::border() })
                    .bg(theme::background())
                    .text_sm()
                    .cursor_text()
                    // A click in the field leaves what's typed there as it is.
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(text)
                    .when(editing && !self.selected, |field| field.child(caret))
                    .on_click(cx.listener(|view, _, window, cx| {
                        if !view.field.is_focused(window) {
                            view.field.focus(window, cx);
                        }
                    })),
            )
            .child(div().text_sm().text_color(theme::muted()).child("lines"))
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let row = |label: &'static str, hint: &'static str, control: gpui::AnyElement| {
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_6()
                .px_4()
                .py_3()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .child(div().text_sm().text_color(theme::foreground()).child(label))
                        .child(div().text_xs().text_color(theme::muted()).child(hint)),
                )
                .child(control)
        };
        let theme_row = row(
            "Theme",
            "The colors of the app and its terminals",
            self.render_theme(cx).into_any_element(),
        );
        let font_row = row(
            "Font Size",
            "The terminals' text, in pixels",
            self.render_font_size(cx).into_any_element(),
        );
        let scrollback_row = row(
            "Scrollback",
            "The history each terminal keeps",
            self.render_scrollback(window, cx).into_any_element(),
        );
        div()
            .id("settings")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .occlude()
            .w(rems_from_px(480.))
            .max_w_full()
            .flex()
            .flex_col()
            .bg(theme::titlebar())
            .border_1()
            .border_color(theme::border())
            .rounded_lg()
            .shadow_lg()
            .on_mouse_down_out(cx.listener(|view, _, _, cx| view.dismiss(cx)))
            // Clicks inside stay here, rather than reach the terminal under it; one off the field
            // is done with it.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _, window, cx| {
                    cx.stop_propagation();
                    if view.field.is_focused(window) {
                        view.focus.focus(window, cx);
                    }
                }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .pl_4()
                    .pr_2()
                    .py_2()
                    .border_b_1()
                    .border_color(theme::border())
                    .child(div().text_color(theme::foreground()).child("Settings"))
                    .child(
                        button("close-settings", "icons/close.svg")
                            .tooltip(tooltip("Close"))
                            .on_click(cx.listener(|view, _, _, cx| view.dismiss(cx))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .py_1()
                    .child(theme_row)
                    .child(font_row)
                    .child(scrollback_row),
            )
    }
}
