//! Asking before closing what may still have something running in it.

use std::pin::Pin;

use gpui::{
    App, Context, EventEmitter, FocusHandle, Focusable, Global, KeyDownEvent, PromptButton, PromptHandle, PromptLevel,
    PromptResponse, RenderablePromptHandle, SharedString, Window, div, prelude::*,
};

use crate::theme;
use crate::zoom::rems_from_px;

/// The answers' places in the dialog.
const CANCEL: usize = 0;
const CLOSE: usize = 1;

/// Asks title over the window, with detail below it, and runs then if the answer is close.
/// While something's being asked already, it does nothing: that's to be answered first.
pub fn confirm_close(
    title: &str,
    detail: &str,
    close: &str,
    window: &mut Window,
    cx: &mut App,
    then: impl FnOnce(&mut Window, &mut App) + 'static,
) {
    if window.has_active_prompt() {
        return;
    }
    // The apps' own, as Linux has none, and the one GPUI draws there takes no keys.
    cx.set_prompt_builder(dialog);
    let answers = [PromptButton::cancel("Cancel"), PromptButton::ok(close.to_owned())];
    let answer = window.prompt(PromptLevel::Warning, title, Some(detail), &answers, cx);
    window
        .spawn(cx, async move |cx| {
            if answer.await == Ok(CLOSE) {
                cx.update(then).ok();
            }
        })
        .detach();
}

/// A check on a terminal, for whether something's running in it.
pub type RunningCheck = Pin<Box<dyn Future<Output = bool>>>;

/// Finds the checks on the window's terminals.
type FindChecks = dyn Fn(&App) -> Vec<RunningCheck>;

struct WindowChecks {
    running: Box<FindChecks>,
    /// Counts the files with changes that aren't saved.
    unsaved: Box<dyn Fn(&App) -> usize>,
}

impl Global for WindowChecks {}

/// Has the app's window, as it's closed, ask first if any of the checks finds something running, or
/// there are files unsaved.
pub fn check_on_close(
    window: &Window,
    cx: &mut App,
    running: impl Fn(&App) -> Vec<RunningCheck> + 'static,
    unsaved: impl Fn(&App) -> usize + 'static,
) {
    cx.set_global(WindowChecks {
        running: Box::new(running),
        unsaved: Box::new(unsaved),
    });
    // Closed from outside it, as by the desktop.
    window.on_window_should_close(cx, |window, cx| {
        close_window(window, cx);
        false
    });
}

/// Closes the window, asking first if something's running in it, or isn't saved.
pub fn close_window(window: &mut Window, cx: &mut App) {
    window
        .spawn(cx, async move |cx| {
            // Not before: the window's view, which they read, may be what's closing it.
            let checks = cx.update(|_, cx| cx.try_global::<WindowChecks>().map(|checks| (checks.running)(cx)));
            let mut running = 0;
            for check in checks.ok().flatten().unwrap_or_default() {
                running += usize::from(check.await);
            }
            cx.update(|window, cx| {
                let checks = cx.try_global::<WindowChecks>();
                let unsaved = checks.map_or(0, |checks| (checks.unsaved)(cx));
                ask_to_close_window(running, unsaved, window, cx)
            })
            .ok();
        })
        .detach();
}

fn ask_to_close_window(running: usize, unsaved: usize, window: &mut Window, cx: &mut App) {
    let running = match running {
        0 => None,
        1 => Some("A command or a file transfer may still be running. Closing the window ends it.".to_owned()),
        n => Some(format!(
            "{n} commands or file transfers may still be running. Closing the window ends them."
        )),
    };
    let unsaved = match unsaved {
        0 => None,
        1 => Some("A file has changes that aren't saved. Closing the window loses them.".to_owned()),
        n => Some(format!(
            "{n} files have changes that aren't saved. Closing the window loses them."
        )),
    };
    let details: Vec<String> = unsaved.into_iter().chain(running).collect();
    if details.is_empty() {
        return window.remove_window();
    }
    let detail = details.join(" ");
    confirm_close("Close the window?", &detail, "Close Window", window, cx, |window, _| {
        window.remove_window()
    });
}

/// The dialog a question is asked in, over the window.
struct Dialog {
    title: SharedString,
    detail: Option<SharedString>,
    answers: Vec<PromptButton>,
    /// The answer Enter gives: Cancel at first, so that an Enter meant for the terminal
    /// doesn't close it.
    selected: usize,
    focus: FocusHandle,
}

fn dialog(
    _: PromptLevel,
    title: &str,
    detail: Option<&str>,
    answers: &[PromptButton],
    handle: PromptHandle,
    window: &mut Window,
    cx: &mut App,
) -> RenderablePromptHandle {
    let dialog = cx.new(|cx| Dialog {
        title: title.to_owned().into(),
        detail: detail.map(|detail| detail.to_owned().into()),
        answers: answers.to_vec(),
        selected: CANCEL,
        focus: cx.focus_handle(),
    });
    handle.with_view(dialog, window, cx)
}

impl EventEmitter<PromptResponse> for Dialog {}

impl Focusable for Dialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Dialog {
    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "escape" => cx.emit(PromptResponse(CANCEL)),
            // Not one held down since before the dialog.
            "enter" | "space" if !event.is_held => cx.emit(PromptResponse(self.selected)),
            "tab" | "left" | "right" => self.selected = if self.selected == CLOSE { CANCEL } else { CLOSE },
            _ => {}
        }
        cx.stop_propagation();
        cx.notify();
    }
}

impl Render for Dialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let answers = self.answers.iter().enumerate().map(|(index, answer)| {
            let selected = index == self.selected;
            div()
                .id(("answer", index))
                .flex()
                .items_center()
                .h(rems_from_px(30.))
                .px_3()
                .rounded_md()
                .border_1()
                .border_color(if selected { theme::foreground() } else { theme::border() })
                .when(index == CLOSE, |button| button.bg(theme::close_hover()))
                .hover(|button| button.opacity(0.85))
                .child(answer.label().clone())
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(PromptResponse(index))))
        });
        div()
            .size_full()
            // What's under it waits for the answer.
            .occlude()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .flex()
            .items_center()
            .justify_center()
            .font_family(".SystemUIFont")
            .text_sm()
            .text_color(theme::foreground())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .w(rems_from_px(400.))
                    .max_w_full()
                    .p_4()
                    .bg(theme::titlebar())
                    .border_1()
                    .border_color(theme::border())
                    .rounded_lg()
                    .shadow_lg()
                    .child(div().text_base().child(self.title.clone()))
                    .children(
                        self.detail
                            .clone()
                            .map(|detail| div().text_color(theme::muted()).child(detail)),
                    )
                    .child(div().flex().justify_end().gap_2().pt_2().children(answers)),
            )
    }
}
