//! A folder's images, one at a time, in place of the folder.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Result, bail};
use deskconn_daemon::{self as daemon, Machine};
use deskconn_ui::theme;
use deskconn_ui::widgets::{button, tooltip};
use gpui::{
    AnyElement, App, Context, EventEmitter, FocusHandle, Focusable, Image, ImageFormat, KeyDownEvent, ObjectFit,
    RenderImage, SharedString, SvgRenderer, Window, div, img, prelude::*,
};
use tokio::task::AbortHandle;

use crate::folder::{flatten, size_label};
use crate::kind;
use crate::source::{self, Entry};

/// The longest side an image is drawn with: as large as graphics cards have them.
const SIDE: i32 = 16384;

pub enum PreviewEvent {
    Download(Entry),
    /// Goes back to the folder, from the image at a path.
    Closed(String),
}

pub struct Preview {
    dir: PathBuf,
    machine: Machine,
    /// The folder's images, of which one is shown.
    entries: Vec<Entry>,
    at: usize,
    /// The image, once it's read, or why it can't be shown.
    image: Option<Result<Arc<RenderImage>, SharedString>>,
    reading: Option<AbortHandle>,
    focus: FocusHandle,
}

impl EventEmitter<PreviewEvent> for Preview {}

impl Focusable for Preview {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Preview {
    pub fn new(
        dir: PathBuf,
        machine: Machine,
        entries: Vec<Entry>,
        at: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        cx.on_release(Self::clear).detach();
        let mut preview = Self {
            dir,
            machine,
            entries,
            at,
            image: None,
            reading: None,
            focus,
        };
        preview.show(at, cx);
        preview
    }

    /// Lets go of the image, and of the one being read.
    fn clear(&mut self, cx: &mut App) {
        if let Some(reading) = self.reading.take() {
            reading.abort();
        }
        if let Some(Ok(image)) = self.image.take() {
            cx.drop_image(image, None);
        }
    }

    fn show(&mut self, at: usize, cx: &mut Context<Self>) {
        self.clear(cx);
        self.at = at;
        let (dir, machine, entry) = (self.dir.clone(), self.machine.clone(), self.entries[at].clone());
        let renderer = cx.svg_renderer();
        let read = daemon::runtime().spawn(async move {
            let data = source::read_image(&dir, &machine, &entry).await?;
            tokio::task::spawn_blocking(move || decode(&entry.name, data, renderer)).await?
        });
        self.reading = Some(read.abort_handle());
        cx.spawn(async move |this, cx| {
            let image = flatten(read.await).map_err(|err| err.to_string().into());
            this.update(cx, |this, cx| {
                // Unless another is to be shown by now.
                if this.at == at && this.image.is_none() {
                    this.image = Some(image);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn previous(&mut self, cx: &mut Context<Self>) {
        if let Some(at) = self.at.checked_sub(1) {
            self.show(at, cx);
        }
    }

    fn next(&mut self, cx: &mut Context<Self>) {
        if self.at + 1 < self.entries.len() {
            self.show(self.at + 1, cx);
        }
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        cx.emit(PreviewEvent::Closed(self.entries[self.at].path.clone()));
    }

    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        match event.keystroke.key.as_str() {
            "escape" => self.close(cx),
            "left" => self.previous(cx),
            "right" => self.next(cx),
            _ => return,
        }
        cx.stop_propagation();
    }
}

/// An image's file as it's drawn.
fn decode(name: &str, data: Vec<u8>, renderer: SvgRenderer) -> Result<Arc<RenderImage>> {
    let format = kind::image_format(name).unwrap_or(ImageFormat::Png);
    let Ok(image) = Image::from_bytes(format, data).to_image_data(renderer) else {
        bail!("{name} can't be shown: it may be damaged");
    };
    let size = image.size(0);
    if size.width.0 > SIDE || size.height.0 > SIDE {
        bail!("{name} is too large to be shown");
    }
    Ok(image)
}

impl Render for Preview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entry = &self.entries[self.at];
        let about = format!("{} of {} · {}", self.at + 1, self.entries.len(), size_label(entry.size));
        let text = |text: SharedString, color| div().p_4().text_sm().text_color(color).child(text).into_any_element();
        let image: AnyElement = match &self.image {
            None => text("Opening…".into(), theme::muted()),
            Some(Err(why)) => text(why.clone(), theme::error()),
            Some(Ok(image)) => img(image.clone())
                // For one that moves to go on from frame to frame.
                .id(("files-preview-image", self.at))
                .size_full()
                .object_fit(ObjectFit::ScaleDown)
                .into_any_element(),
        };
        let side = |button: gpui::Stateful<gpui::Div>, off: bool| {
            div()
                .flex()
                .flex_none()
                .items_center()
                .p_2()
                .child(button)
                .when(off, |side| side.invisible())
        };
        div()
            .id("files-preview")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .p_2()
                    .border_b_1()
                    .border_color(theme::border())
                    .text_sm()
                    .text_color(theme::foreground())
                    .child(
                        button("files-preview-close", "icons/arrow-left.svg")
                            .tooltip(tooltip("Back to the Folder"))
                            .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
                    )
                    .child(div().flex_1().min_w_0().truncate().child(entry.name.clone()))
                    .child(div().flex_none().text_xs().text_color(theme::muted()).child(about))
                    .child(
                        button("files-preview-download", "icons/download.svg")
                            .tooltip(tooltip("Download"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                cx.emit(PreviewEvent::Download(this.entries[this.at].clone()));
                            })),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .py_2()
                    .child(side(
                        button("files-preview-previous", "icons/arrow-left.svg")
                            .tooltip(tooltip("Previous Image"))
                            .on_click(cx.listener(|this, _, _, cx| this.previous(cx))),
                        self.at == 0,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(image),
                    )
                    .child(side(
                        button("files-preview-next", "icons/arrow-right.svg")
                            .tooltip(tooltip("Next Image"))
                            .on_click(cx.listener(|this, _, _, cx| this.next(cx))),
                        self.at + 1 == self.entries.len(),
                    )),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_not_an_image_is_told() {
        let decode = |name: &str, data: &[u8]| decode(name, data.to_vec(), SvgRenderer::new(Arc::new(())));
        // Two by one, black.
        let image = decode("a.bmp", &bmp()).unwrap();
        assert_eq!((image.size(0).width.0, image.size(0).height.0), (2, 1));
        let error = decode("a.png", b"not one").unwrap_err();
        assert_eq!(error.to_string(), "a.png can't be shown: it may be damaged");
    }

    fn bmp() -> Vec<u8> {
        let mut data = b"BM".to_vec();
        for number in [62_u32, 0, 54, 40, 2, 1, 0x0018_0001, 0, 8, 0, 0, 0, 0] {
            data.extend(number.to_le_bytes());
        }
        data.extend([0; 8]);
        data
    }
}
