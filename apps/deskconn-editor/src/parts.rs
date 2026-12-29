//! Small parts the editor's views share.

use std::cell::Cell;
use std::rc::Rc;

use deskconn_daemon::Machine;
use deskconn_ui::field::Field;
use deskconn_ui::theme;
use deskconn_ui::zoom::rems_from_px;
use gpui::{
    AnyElement, Bounds, Context, Div, FocusHandle, MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, SharedString,
    Stateful, StyledText, TextLayout, Window, canvas, div, fill, prelude::*, px, size,
};

/// The font of the text: the terminal's, which DeskConn loads.
pub const CODE_FONT: &str = "JetBrains Mono";

/// The colors of what's changed, the web editor's: green for what's new, blue for what's changed,
/// and red for what's gone.
pub fn added() -> gpui::Hsla {
    gpui::rgb(0x7ec699).into()
}

pub fn modified() -> gpui::Hsla {
    gpui::rgb(0x7fb4e0).into()
}

pub fn removed() -> gpui::Hsla {
    gpui::rgb(0xf07178).into()
}

/// A folder's icon, in a tree.
pub fn folder() -> gpui::Hsla {
    gpui::rgb(0x75a3d1).into()
}

/// The name of the folder a tree's of.
pub fn heading() -> gpui::Hsla {
    gpui::rgb(0xa6a6a1).into()
}

/// A line's number.
pub fn number() -> gpui::Hsla {
    gpui::rgb(0x75715e).into()
}

/// Amber, for what isn't saved, and in the tree what git ignores.
pub fn amber() -> gpui::Hsla {
    gpui::rgb(0xf59e0b).into()
}

/// How far a field's text is scrolled across, for the cursor to be in view.
pub type FieldScroll = Rc<Cell<Pixels>>;

/// A text field: its text, its cursor while it has the keys, and what's selected; or what it's for,
/// while it's empty. A click puts the cursor there, and a drag selects. get finds the field in the
/// view it's in; its keys are for that to handle.
pub fn text_field<V: 'static>(
    id: &'static str,
    (field, focus, scroll): (&Field, &FocusHandle, &FieldScroll),
    placeholder: &'static str,
    get: impl Fn(&mut V) -> Option<&mut Field> + Clone + 'static,
    window: &Window,
    cx: &mut Context<V>,
) -> Stateful<Div> {
    let focused = focus.is_focused(window);
    let text = StyledText::new(field.text.clone());
    let layout = text.layout().clone();
    let (at, handle) = (get.clone(), focus.clone());
    let index = |layout: &TextLayout, position| match layout.index_for_position(position) {
        Ok(index) | Err(index) => index,
    };
    let pressed = layout.clone();
    let press = cx.listener(move |this, event: &MouseDownEvent, window, cx| {
        handle.focus(window, cx);
        let Some(field) = at(this) else { return };
        let offset = index(&pressed, event.position).min(field.text.len());
        match event.click_count {
            1 => field.place(offset),
            2 => field.select_word(offset),
            _ => field.select_all(),
        }
        cx.stop_propagation();
        cx.notify();
    });
    let dragged = layout.clone();
    let drag = cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
        let Some(field) = get(this).filter(|_| event.pressed_button == Some(MouseButton::Left)) else {
            return;
        };
        // Only what was pressed here.
        if field.anchor.is_some() {
            field.move_to(index(&dragged, event.position).min(field.text.len()), true);
            cx.notify();
        }
    });
    let (selection, cursor) = (field.selection(), field.cursor);
    let (behind, scrolled) = (layout.clone(), scroll.clone());
    let selected = canvas(
        |_, _, _| {},
        move |_, _, window, _| {
            let Some((start, end)) = selection else { return };
            let places = (behind.position_for_index(start), behind.position_for_index(end));
            if let (Some(start), Some(end)) = places {
                let size = size(end.x - start.x, behind.line_height());
                window.paint_quad(fill(Bounds::new(start, size), theme::selection()));
            }
        },
    );
    let caret = canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let Some(place) = layout.position_for_index(cursor).filter(|_| focused) else {
                return;
            };
            window.paint_quad(fill(
                Bounds::new(place, size(px(1.), layout.line_height())),
                theme::foreground(),
            ));
            // The next frame has it in view, if this doesn't.
            let over = (place.x + px(2.) - bounds.right()).max(px(0.)) + (place.x - bounds.left()).min(px(0.));
            if over != px(0.) {
                scrolled.set((scrolled.get() + over).max(px(0.)));
                window.on_next_frame(|window, _| window.refresh());
            }
        },
    );
    div()
        .id(id)
        .track_focus(focus)
        .flex()
        .items_center()
        .h(rems_from_px(28.))
        .px_2()
        .rounded_md()
        .border_1()
        .border_color(if focused { theme::accent() } else { theme::border() })
        .bg(theme::background())
        .text_sm()
        .text_color(theme::foreground())
        .cursor_text()
        .on_mouse_down(MouseButton::Left, press)
        .on_mouse_move(drag)
        .child(
            div()
                .relative()
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .items_center()
                .overflow_hidden()
                .whitespace_nowrap()
                .child(selected.absolute().size_full())
                .when(field.text.is_empty(), |line| {
                    line.child(div().absolute().text_color(theme::muted()).child(placeholder))
                })
                .child(div().flex_none().ml(-scroll.get()).child(text))
                .child(caret.absolute().size_full()),
        )
}

/// What's dragged to a pane: a tab that's open, or a file from the tree.
pub struct Dragged {
    pub what: DraggedItem,
    pub label: SharedString,
}

pub enum DraggedItem {
    /// By its id.
    Tab(usize),
    File(Machine, String),
}

/// What's shown by the mouse as something's dragged.
pub struct DragLabel(pub SharedString);

impl Render for DragLabel {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(theme::border())
            .bg(theme::titlebar())
            .text_sm()
            .text_color(theme::foreground())
            .child(self.0.clone())
    }
}

/// A button with a label, brighter when it's the main one, or it's on.
pub fn text_button(id: impl Into<gpui::ElementId>, label: impl Into<SharedString>, main: bool) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .px_3()
        .h(rems_from_px(28.))
        .flex()
        .items_center()
        .rounded_md()
        .text_sm()
        .border_1()
        .border_color(theme::border())
        .text_color(theme::foreground())
        .when(main, |button| button.bg(theme::foreground().opacity(0.12)))
        .hover(|button| button.bg(theme::foreground().opacity(0.18)))
        .child(label.into())
}

/// Something said in place of what would be shown.
pub fn message(text: impl Into<SharedString>) -> AnyElement {
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .p_4()
        .text_sm()
        .text_center()
        .text_color(theme::muted())
        .child(text.into())
        .into_any_element()
}
