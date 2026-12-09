//! A scrollbar for what scrolls by a `ScrollHandle`, as a list does, looking and behaving as
//! the terminal's does: a thin, faint thumb at the right edge, brighter under the mouse and
//! while it's dragged, that's there only while there's more than fits.

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    Bounds, Hitbox, HitboxBehavior, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    Rems, ScrollHandle, Styled, Window, canvas, fill, hsla, point, px, rems, size,
};

use crate::zoom::{rems_from_px, to_pixels};

/// The thumb's width, its least height, and the room around it.
const WIDTH: Rems = rems_from_px(6.);
const MIN_THUMB: Rems = rems_from_px(48.);
const MARGIN: Rems = rems_from_px(2.);

/// Where the thumb was grabbed, from its top, while it's dragged: kept by its owner, across
/// redraws.
#[derive(Clone, Default)]
pub struct ScrollbarDrag(Rc<Cell<Option<Pixels>>>);

/// The scrollbar's track and thumb, and how far there is to scroll.
#[derive(Clone, Copy)]
struct Bar {
    track: Bounds<Pixels>,
    thumb: Bounds<Pixels>,
    /// The thumb's width, as it's zoomed.
    width: Pixels,
    /// How far the content scrolls, at most.
    range: Pixels,
}

/// The scrollbar of what handle scrolls, for the right edge of the element it scrolls, over it:
/// put it in a relatively positioned element around that one.
pub fn scrollbar(handle: ScrollHandle, drag: &ScrollbarDrag) -> impl IntoElement {
    let drag = drag.clone();
    let painted = handle.clone();
    canvas(
        move |bounds, window, _| {
            let bar = bar(&handle, bounds, window)?;
            // The whole strip beside the content, so that the thumb's easy to grab.
            let hitbox = window.insert_hitbox(bounds, HitboxBehavior::BlockMouse);
            Some((bar, hitbox))
        },
        move |_, layout, window, _| {
            let Some((bar, hitbox)) = layout else {
                // Nothing to scroll: a drag that was under way is over.
                drag.0.set(None);
                return;
            };
            paint(bar, hitbox, painted.clone(), drag.clone(), window);
        },
    )
    .absolute()
    .top_0()
    .right_0()
    .bottom_0()
    .w(rems(WIDTH.0 + MARGIN.0 * 2.))
}

/// The bar for bounds, if there's more than fits.
fn bar(handle: &ScrollHandle, bounds: Bounds<Pixels>, window: &Window) -> Option<Bar> {
    let (width, margin) = (to_pixels(WIDTH, window), to_pixels(MARGIN, window));
    let range = handle.max_offset().y;
    let viewport = handle.bounds().size.height;
    if range <= px(0.) || viewport <= px(0.) {
        return None;
    }
    // Kept off the bottom edge, where the window's corner may be rounded, as the terminal's is.
    let track = Bounds::new(
        point(bounds.right() - margin - width, bounds.top() + margin),
        size(width, bounds.size.height - margin * 2. - px(4.)),
    );
    let track_height = track.size.height;
    let height = (track_height * (viewport / (viewport + range)))
        .max(to_pixels(MIN_THUMB, window))
        .min(track_height);
    let scrolled = (-handle.offset().y).clamp(px(0.), range);
    let top = track.top() + (track_height - height) * (scrolled / range);
    Some(Bar {
        track,
        thumb: Bounds::new(point(track.left(), top), size(width, height)),
        width,
        range,
    })
}

/// Scrolls to where the thumb, grabbed at grab and dragged to y, is on the track.
fn scroll_to(handle: &ScrollHandle, bar: Bar, grab: Pixels, y: Pixels) {
    let room = bar.track.size.height - bar.thumb.size.height;
    let fraction = if room > px(0.) {
        ((y - grab - bar.track.top()) / room).clamp(0., 1.)
    } else {
        1.
    };
    let offset = handle.offset();
    handle.set_offset(point(offset.x, -(bar.range * fraction)));
}

/// Paints the thumb, and lets it be dragged, or the track clicked to scroll there.
fn paint(bar: Bar, hitbox: Hitbox, handle: ScrollHandle, drag: ScrollbarDrag, window: &mut Window) {
    let dragging = drag.0.get().is_some();
    let opacity = if dragging {
        0.5
    } else if hitbox.is_hovered(window) {
        0.35
    } else {
        0.2
    };
    window.paint_quad(fill(bar.thumb, hsla(0., 0., 1., opacity)).corner_radii(bar.width / 2.));

    {
        let (handle, drag) = (handle.clone(), drag.clone());
        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
            if phase.bubble() && event.button == MouseButton::Left && hitbox.is_hovered(window) {
                let y = event.position.y;
                // Where it's grabbed, or its middle, moved there, when the track is clicked.
                let grab = if bar.thumb.top() <= y && y <= bar.thumb.bottom() {
                    y - bar.thumb.top()
                } else {
                    bar.thumb.size.height / 2.
                };
                drag.0.set(Some(grab));
                scroll_to(&handle, bar, grab, y);
                window.refresh();
                cx.stop_propagation();
            }
        });
    }
    if let Some(grab) = drag.0.get() {
        // The drag goes on wherever the mouse goes, until it's let go.
        let moved = handle.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, _| {
            if phase.bubble() {
                scroll_to(&moved, bar, grab, event.position.y);
                window.refresh();
            }
        });
        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, _| {
            if phase.bubble() && event.button == MouseButton::Left {
                drag.0.set(None);
                window.refresh();
            }
        });
    }
}
