//! Asking for a name, or a path, over the app: a new folder's, a file's new one, or where to go.

use deskconn_ui::field::Field;
use deskconn_ui::theme;
use deskconn_ui::zoom::rems_from_px;
use gpui::{
    AnyElement, App, Context, EventEmitter, FocusHandle, Focusable, KeyDownEvent, MouseButton, SharedString, Window,
    div, prelude::*, px,
};

/// What comes of asking: what was typed, or nothing.
pub enum DialogEvent {
    Entered(String),
    Dismissed,
}

pub struct NameDialog {
    title: SharedString,
    field: Field,
    focus: FocusHandle,
}

impl EventEmitter<DialogEvent> for NameDialog {}

impl Focusable for NameDialog {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl NameDialog {
    /// A dialog that starts from text, with its first selected bytes selected, to type over.
    pub fn new(
        title: impl Into<SharedString>,
        text: &str,
        selected: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut field = Field::new(text);
        field.home(false);
        field.move_to(selected, true);
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        Self {
            title: title.into(),
            field,
            focus,
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let text = self.field.text.trim();
        match event.keystroke.key.as_str() {
            "escape" => cx.emit(DialogEvent::Dismissed),
            "enter" if !text.is_empty() => cx.emit(DialogEvent::Entered(text.to_owned())),
            _ if self.field.key_down(event, cx) => {}
            // Not for the name: let the window's shortcuts have it.
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// What's typed, with the cursor and what's selected.
    fn render_text(&self) -> Vec<AnyElement> {
        let field = &self.field;
        let text = |text: &str| div().flex_none().child(text.to_owned());
        let caret = || div().flex_none().w(px(1.)).h(rems_from_px(16.)).bg(theme::foreground());
        let (start, end) = field.selection().unwrap_or((field.cursor, field.cursor));
        vec![
            text(&field.text[..start]).into_any_element(),
            div().children((field.cursor == start).then(caret)).into_any_element(),
            text(&field.text[start..end]).bg(theme::selection()).into_any_element(),
            div()
                .children((field.cursor == end && start != end).then(caret))
                .into_any_element(),
            text(&field.text[end..]).into_any_element(),
        ]
    }
}

impl Render for NameDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("files-dialog")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .occlude()
            .w(rems_from_px(420.))
            .max_w_full()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .bg(theme::titlebar())
            .border_1()
            .border_color(theme::border())
            .rounded_lg()
            .shadow_lg()
            .text_sm()
            .text_color(theme::foreground())
            .on_mouse_down_out(cx.listener(|_, _, _, cx| cx.emit(DialogEvent::Dismissed)))
            // Clicks inside stay with the dialog, rather than reach the files under it.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(div().text_color(theme::muted()).child(self.title.clone()))
            .child(
                div()
                    .flex()
                    .items_center()
                    .h(rems_from_px(30.))
                    .px_2()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .rounded_md()
                    .border_1()
                    .border_color(theme::muted())
                    .bg(theme::background())
                    .children(self.render_text()),
            )
    }
}
