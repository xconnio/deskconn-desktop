//! The frame of a window that draws its own decorations, as the apps' windows do: rounded, with
//! a border and a shadow, resize handles at its edges, a title bar to move it by, and buttons to
//! minimize, maximize and close it, as the desktop lays them out.

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    AnyElement, App, Bounds, BoxShadow, CursorStyle, Decorations, HitboxBehavior, MouseButton, MouseDownEvent, Pixels,
    Rems, ResizeEdge, Stateful, Tiling, Window, WindowButton, WindowButtonLayout, WindowControlArea, canvas, div, hsla,
    point, prelude::*, px,
};

use crate::confirm::close_window;
use crate::theme;
use crate::widgets::tooltip;

/// The room around a window that draws its own decorations, for its shadow and its resize
/// handles.
pub const SHADOW: Pixels = px(10.);
/// How far past its border such a window can be grabbed to resize it, and how much further at
/// its corners.
const RESIZE_INSIDE: Pixels = px(3.);
const RESIZE_CORNER: Pixels = px(8.);
/// The rounding of such a window's corners.
pub const ROUNDING: Pixels = px(10.);

/// A title bar's height. Tabs in it stand on its bottom.
pub const TITLE_BAR_HEIGHT: Rems = crate::zoom::rems_from_px(42.);

/// A title bar, or the part of one beside a sidebar: a row with a line along its bottom, which
/// moves the window by its empty room. Its corners that are the window's are rounded with it.
pub fn title_bar(id: &'static str, drag: &WindowDrag, tiling: Option<Tiling>, corners: Corners) -> Stateful<gpui::Div> {
    let bar = div()
        .id(id)
        .flex()
        .flex_row()
        .items_center()
        .flex_none()
        .h(TITLE_BAR_HEIGHT)
        .w_full()
        .relative()
        .bg(theme::titlebar())
        .when_some(tiling, |bar, tiling| rounded(bar, tiling, corners))
        // The line under it, drawn first so that an active tab goes over it, into what's below.
        .child(
            div()
                .absolute()
                .bottom_0()
                .left_0()
                .w_full()
                .h(px(1.))
                .bg(theme::border()),
        );
    draggable(bar, drag)
}

/// How the window is tiled, if it draws its own decorations; none if the desktop draws them.
pub fn tiling(window: &Window) -> Option<Tiling> {
    match window.window_decorations() {
        Decorations::Client { tiling } => Some(tiling),
        Decorations::Server => None,
    }
}

/// The window's buttons as the desktop lays them out, on platforms that leave drawing them to
/// the app; none on macOS, which draws its own.
pub fn button_layout(cx: &App) -> Option<WindowButtonLayout> {
    (!cfg!(target_os = "macos")).then(|| cx.button_layout().unwrap_or(DEFAULT_BUTTONS))
}

/// Frames content as the whole of the window: rounded, with a border, and a shadow in the room
/// around it, but for the sides against a screen edge or another window; and with handles to
/// resize it by. Content goes as it is in a window the desktop draws.
pub fn frame<E: IntoElement + Styled + FluentBuilder>(content: E, window: &mut Window) -> AnyElement {
    let tiling = tiling(window);
    window.set_client_inset(if tiling.is_some() { SHADOW } else { px(0.) });
    let Some(tiling) = tiling else {
        return content.into_any_element();
    };
    let content = rounded(content, tiling, Corners::ALL)
        .border_color(theme::border())
        .when(!tiling.top, |div| div.border_t_1())
        .when(!tiling.bottom, |div| div.border_b_1())
        .when(!tiling.left, |div| div.border_l_1())
        .when(!tiling.right, |div| div.border_r_1())
        .when(!tiling.is_tiled(), |div| {
            div.shadow(vec![BoxShadow {
                color: hsla(0., 0., 0., 0.4),
                offset: point(px(0.), px(0.)),
                blur_radius: SHADOW / 2.,
                spread_radius: px(0.),
                inset: false,
            }])
        });
    div()
        .id("window")
        .relative()
        .size_full()
        .when(!tiling.top, |div| div.pt(SHADOW))
        .when(!tiling.bottom, |div| div.pb(SHADOW))
        .when(!tiling.left, |div| div.pl(SHADOW))
        .when(!tiling.right, |div| div.pr(SHADOW))
        .child(content)
        .child(resize_handles(tiling))
        .into_any_element()
}

/// Which of an element's corners are the window's, to be rounded with it.
#[derive(Clone, Copy)]
pub struct Corners {
    pub top_left: bool,
    pub top_right: bool,
    pub bottom_left: bool,
    pub bottom_right: bool,
}

impl Corners {
    pub const ALL: Self = Self {
        top_left: true,
        top_right: true,
        bottom_left: true,
        bottom_right: true,
    };
    pub const TOP: Self = Self {
        top_left: true,
        top_right: true,
        bottom_left: false,
        bottom_right: false,
    };
}

/// Rounds element's corners that are the window's, but for those against a screen edge or
/// another window.
pub fn rounded<E: Styled + FluentBuilder>(element: E, tiling: Tiling, corners: Corners) -> E {
    element
        .when(corners.top_left && !tiling.top && !tiling.left, |e| {
            e.rounded_tl(ROUNDING)
        })
        .when(corners.top_right && !tiling.top && !tiling.right, |e| {
            e.rounded_tr(ROUNDING)
        })
        .when(corners.bottom_left && !tiling.bottom && !tiling.left, |e| {
            e.rounded_bl(ROUNDING)
        })
        .when(corners.bottom_right && !tiling.bottom && !tiling.right, |e| {
            e.rounded_br(ROUNDING)
        })
}

/// Whether the mouse was pressed on a title bar, to move the window once it's dragged.
#[derive(Clone, Default)]
pub struct WindowDrag(Rc<Cell<bool>>);

/// Has element, a title bar or its empty room, move the window when it's dragged, maximize it on
/// a double click, and open the window menu on a right click. What's on it that has clicks of
/// its own stops them reaching it.
pub fn draggable(element: Stateful<gpui::Div>, drag: &WindowDrag) -> Stateful<gpui::Div> {
    movable(element, drag).on_click(|event, window, _| {
        if event.click_count() == 2 {
            if cfg!(target_os = "macos") {
                window.titlebar_double_click();
            } else if cfg!(target_os = "linux") || cfg!(target_os = "freebsd") {
                window.zoom_window();
            }
        }
    })
}

/// Makes an element move the window when it's dragged, and open the window menu on a right
/// click, as a title bar does.
fn movable(element: Stateful<gpui::Div>, drag: &WindowDrag) -> Stateful<gpui::Div> {
    let (down, up, out, moved) = (drag.0.clone(), drag.0.clone(), drag.0.clone(), drag.0.clone());
    element
        .window_control_area(WindowControlArea::Drag)
        // The window moves once the mouse drags it, so that a double click reaches the app.
        .on_mouse_down(MouseButton::Left, move |_, _, _| down.set(true))
        .on_mouse_up(MouseButton::Left, move |_, _, _| up.set(false))
        .on_mouse_down_out(move |_, _, _| out.set(false))
        .on_mouse_move(move |_, window, _| {
            if moved.take() {
                window.start_window_move();
            }
        })
        .on_mouse_down(MouseButton::Right, |event, window, _| {
            window.show_window_menu(event.position)
        })
}

/// The buttons where the desktop doesn't say: minimize, maximize and close, on the right.
pub const DEFAULT_BUTTONS: WindowButtonLayout = WindowButtonLayout {
    left: [None; 3],
    right: [
        Some(WindowButton::Minimize),
        Some(WindowButton::Maximize),
        Some(WindowButton::Close),
    ],
};

/// Which end of the titlebar buttons are at.
#[derive(Clone, Copy, PartialEq)]
pub enum Side {
    Left,
    Right,
}

/// The buttons to minimize, maximize and close the window, for platforms that leave drawing them
/// to the app: those of one side of the desktop's layout, in its order, leaving out what the
/// window can't do. The button in the corner is rounded with the window.
pub fn window_controls(
    buttons: &[Option<WindowButton>],
    side: Side,
    tiling: Option<Tiling>,
    window: &Window,
) -> impl IntoElement {
    let can = window.window_controls();
    let buttons: Vec<_> = buttons
        .iter()
        .flatten()
        .copied()
        .filter(|button| match button {
            WindowButton::Minimize => can.minimize,
            WindowButton::Maximize => can.maximize,
            WindowButton::Close => true,
        })
        .collect();
    let corner = tiling.is_some_and(|tiling| {
        !tiling.top
            && match side {
                Side::Left => !tiling.left,
                Side::Right => !tiling.right,
            }
    });
    let last = buttons.len().saturating_sub(1);
    div()
        .flex()
        .flex_row()
        .flex_none()
        .h_full()
        .children(buttons.into_iter().enumerate().map(|(index, button)| {
            let (label, name, area) = match button {
                WindowButton::Minimize => ("—", "Minimize", WindowControlArea::Min),
                WindowButton::Maximize if window.is_maximized() => ("❐", "Restore Down", WindowControlArea::Max),
                WindowButton::Maximize => ("□", "Maximize", WindowControlArea::Max),
                WindowButton::Close => ("✕", "Close", WindowControlArea::Close),
            };
            let control = div()
                .id(button.id())
                .flex()
                .items_center()
                .justify_center()
                .w(crate::zoom::rems_from_px(46.))
                .h_full()
                .text_color(theme::muted())
                .window_control_area(area)
                .tooltip(tooltip(name))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .when(corner && side == Side::Left && index == 0, |c| c.rounded_tl(ROUNDING))
                .when(corner && side == Side::Right && index == last, |c| {
                    c.rounded_tr(ROUNDING)
                })
                .child(label);
            match button {
                WindowButton::Minimize => control
                    .hover(|c| c.bg(theme::tab_hover()))
                    .on_click(|_, window, _| window.minimize_window()),
                WindowButton::Maximize => control
                    .hover(|c| c.bg(theme::tab_hover()))
                    .on_click(|_, window, _| window.zoom_window()),
                WindowButton::Close => control
                    .hover(|c| c.bg(theme::close_hover()).text_color(theme::foreground()))
                    .on_click(|_, window, cx| close_window(window, cx)),
            }
        }))
}

/// Lets a window that draws its own decorations be resized from its edges: from the room around
/// it, or just inside its border. Each edge and corner has a hitbox of its own, so that the
/// pointer takes the right shape wherever it goes. Corners reach further, to be easier to grab,
/// and sides against a screen edge or another window don't resize.
fn resize_handles(tiling: Tiling) -> impl IntoElement {
    canvas(
        move |_, window, _| {
            let size = window.viewport_size();
            let side = SHADOW + RESIZE_INSIDE;
            let corner = side + RESIZE_CORNER;
            let (w, h) = (size.width, size.height);
            let area = |x, y, width, height| Bounds::new(point(x, y), gpui::size(width, height));
            let mut areas = Vec::new();
            if !tiling.top {
                areas.push((ResizeEdge::Top, area(px(0.), px(0.), w, side)));
            }
            if !tiling.bottom {
                areas.push((ResizeEdge::Bottom, area(px(0.), h - side, w, side)));
            }
            if !tiling.left {
                areas.push((ResizeEdge::Left, area(px(0.), px(0.), side, h)));
            }
            if !tiling.right {
                areas.push((ResizeEdge::Right, area(w - side, px(0.), side, h)));
            }
            // Last, so that they're over the sides.
            if !tiling.top && !tiling.left {
                areas.push((ResizeEdge::TopLeft, area(px(0.), px(0.), corner, corner)));
            }
            if !tiling.top && !tiling.right {
                areas.push((ResizeEdge::TopRight, area(w - corner, px(0.), corner, corner)));
            }
            if !tiling.bottom && !tiling.left {
                areas.push((ResizeEdge::BottomLeft, area(px(0.), h - corner, corner, corner)));
            }
            if !tiling.bottom && !tiling.right {
                areas.push((ResizeEdge::BottomRight, area(w - corner, h - corner, corner, corner)));
            }
            areas
                .into_iter()
                .map(|(edge, bounds)| (edge, window.insert_hitbox(bounds, HitboxBehavior::BlockMouse)))
                .collect::<Vec<_>>()
        },
        |_, handles, window, _| {
            for (edge, hitbox) in &handles {
                window.set_cursor_style(resize_cursor(*edge), hitbox);
            }
            window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                if !phase.bubble() || event.button != MouseButton::Left {
                    return;
                }
                if let Some((edge, _)) = handles.iter().rev().find(|(_, hitbox)| hitbox.is_hovered(window)) {
                    window.start_window_resize(*edge);
                    cx.stop_propagation();
                }
            });
        },
    )
    .absolute()
    .size_full()
}

fn resize_cursor(edge: ResizeEdge) -> CursorStyle {
    match edge {
        ResizeEdge::Top | ResizeEdge::Bottom => CursorStyle::ResizeUpDown,
        ResizeEdge::Left | ResizeEdge::Right => CursorStyle::ResizeLeftRight,
        ResizeEdge::TopLeft | ResizeEdge::BottomRight => CursorStyle::ResizeUpLeftDownRight,
        ResizeEdge::TopRight | ResizeEdge::BottomLeft => CursorStyle::ResizeUpRightDownLeft,
    }
}
