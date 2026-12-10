//! Scrollbars for what scrolls by a `ScrollHandle`, as a list does, looking and behaving as
//! the terminal's does: a thin, faint thumb at the right edge (or, scrolling sideways, the bottom
//! edge), brighter under the mouse and while it's dragged, that's there only while there's more
//! than fits.

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    Axis, Bounds, Hitbox, HitboxBehavior, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    Pixels, Point, Rems, ScrollHandle, Styled, Window, canvas, fill, hsla, point, px, rems, size,
};

use crate::zoom::{rems_from_px, to_pixels};

/// The thumb's width, its least height, and the room around it.
const WIDTH: Rems = rems_from_px(6.);
const MIN_THUMB: Rems = rems_from_px(48.);
const MARGIN: Rems = rems_from_px(2.);

/// Where the thumb was grabbed, from its start, while it's dragged: kept by its owner, across
/// redraws.
#[derive(Clone, Default)]
pub struct ScrollbarDrag(Rc<Cell<Option<Pixels>>>);

/// The scrollbar's track and thumb, and how far there is to scroll.
#[derive(Clone, Copy)]
struct Bar {
    axis: Axis,
    track: Bounds<Pixels>,
    thumb: Bounds<Pixels>,
    /// The thumb's thickness, as it's zoomed.
    width: Pixels,
    /// How far the content scrolls, at most.
    range: Pixels,
}

/// The scrollbar of what handle scrolls, for the right edge of the element it scrolls, over it:
/// put it in a relatively positioned element around that one.
pub fn scrollbar(handle: ScrollHandle, drag: &ScrollbarDrag) -> impl IntoElement {
    let thickness = rems(WIDTH.0 + MARGIN.0 * 2.);
    bar_element(Axis::Vertical, handle, drag)
        .top_0()
        .right_0()
        .bottom_0()
        .w(thickness)
}

/// The scrollbar of what handle scrolls sideways, for the bottom edge of the element it scrolls,
/// over it, leaving the corner to a scrollbar at its right edge: put it in a relatively
/// positioned element around that one.
pub fn horizontal_scrollbar(handle: ScrollHandle, drag: &ScrollbarDrag) -> impl IntoElement {
    let thickness = rems(WIDTH.0 + MARGIN.0 * 2.);
    bar_element(Axis::Horizontal, handle, drag)
        .left_0()
        .right(thickness)
        .bottom_0()
        .h(thickness)
}

fn bar_element(axis: Axis, handle: ScrollHandle, drag: &ScrollbarDrag) -> gpui::Canvas<Option<(Bar, Hitbox)>> {
    let drag = drag.clone();
    let painted = handle.clone();
    canvas(
        move |bounds, window, _| {
            let bar = bar(axis, &handle, bounds, window)?;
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
}

/// The coordinate along axis.
fn along(axis: Axis, point: Point<Pixels>) -> Pixels {
    match axis {
        Axis::Vertical => point.y,
        Axis::Horizontal => point.x,
    }
}

/// The bar for bounds, if there's more than fits.
fn bar(axis: Axis, handle: &ScrollHandle, bounds: Bounds<Pixels>, window: &Window) -> Option<Bar> {
    let (width, margin) = (to_pixels(WIDTH, window), to_pixels(MARGIN, window));
    let range = along(axis, handle.max_offset());
    let viewport = match axis {
        Axis::Vertical => handle.bounds().size.height,
        Axis::Horizontal => handle.bounds().size.width,
    };
    if range <= px(0.) || viewport <= px(0.) {
        return None;
    }
    let track = match axis {
        // Kept off the bottom edge, where the window's corner may be rounded, as the terminal's is.
        Axis::Vertical => Bounds::new(
            point(bounds.right() - margin - width, bounds.top() + margin),
            size(width, bounds.size.height - margin * 2. - px(4.)),
        ),
        Axis::Horizontal => Bounds::new(
            point(bounds.left() + margin, bounds.bottom() - margin - width),
            size(bounds.size.width - margin * 2., width),
        ),
    };
    let track_length = along(axis, track.size.into());
    let length = (track_length * (viewport / (viewport + range)))
        .max(to_pixels(MIN_THUMB, window))
        .min(track_length);
    let scrolled = (-along(axis, handle.offset())).clamp(px(0.), range);
    let start = along(axis, track.origin) + (track_length - length) * (scrolled / range);
    let thumb = match axis {
        Axis::Vertical => Bounds::new(point(track.left(), start), size(width, length)),
        Axis::Horizontal => Bounds::new(point(start, track.top()), size(length, width)),
    };
    Some(Bar {
        axis,
        track,
        thumb,
        width,
        range,
    })
}

/// Scrolls to where the thumb, grabbed at grab and dragged to at, is on the track.
fn scroll_to(handle: &ScrollHandle, bar: Bar, grab: Pixels, at: Pixels) {
    let room = along(bar.axis, bar.track.size.into()) - along(bar.axis, bar.thumb.size.into());
    let fraction = if room > px(0.) {
        ((at - grab - along(bar.axis, bar.track.origin)) / room).clamp(0., 1.)
    } else {
        1.
    };
    let offset = handle.offset();
    let to = -(bar.range * fraction);
    handle.set_offset(match bar.axis {
        Axis::Vertical => point(offset.x, to),
        Axis::Horizontal => point(to, offset.y),
    });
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
                let at = along(bar.axis, event.position);
                let (start, length) = (
                    along(bar.axis, bar.thumb.origin),
                    along(bar.axis, bar.thumb.size.into()),
                );
                // Where it's grabbed, or its middle, moved there, when the track is clicked.
                let grab = if start <= at && at <= start + length {
                    at - start
                } else {
                    length / 2.
                };
                drag.0.set(Some(grab));
                scroll_to(&handle, bar, grab, at);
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
                scroll_to(&moved, bar, grab, along(bar.axis, event.position));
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
