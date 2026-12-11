//! The account screen: who's signed in on this machine, and signing in and out, which the local
//! daemon does, as it does for `desk auth login`. A login goes on while the screen is closed, as
//! the user approves it in their browser.

use std::path::PathBuf;

use anyhow::Result;
use deskconn_terminal::account::{Account, Daemon, LoginPrompt, Status};
use deskconn_ui::theme;
use deskconn_ui::widgets::{button, tooltip};
use deskconn_ui::zoom::rems_from_px;
use gpui::{
    App, ClipboardItem, Context, EventEmitter, FocusHandle, Focusable, KeyDownEvent, MouseButton, SharedString, Task,
    Window, div, prelude::*,
};
use tokio::sync::{mpsc, oneshot};

/// What the account screen tells the window.
pub enum AccountEvent {
    /// The screen was closed: the app under it is to have the keys back unless something else
    /// took them, which closes it too.
    Dismissed { refocus: bool },
    /// Someone signed in or out: the machines to list are others now.
    Changed,
}

/// What the screen shows.
enum Screen {
    /// Asking the daemon who's signed in.
    Checking,
    /// The daemon can't be asked: it isn't running, or it's too old to sign in.
    Unavailable(String),
    /// No one is signed in; expired says it's because the login's key expired.
    SignedOut {
        expired: bool,
    },
    /// A login is starting, until the daemon says where to approve it.
    Starting,
    /// A login waits to be approved, there.
    Waiting(LoginPrompt),
    SignedIn(Status),
    SigningOut,
}

pub struct AccountView {
    focus: FocusHandle,
    /// The CLI's configuration directory, where the daemon's socket is.
    dir: Option<PathBuf>,
    screen: Screen,
    /// The daemon's version, once it's said.
    version: Option<String>,
    /// What went wrong last, said under what the screen shows.
    error: Option<String>,
    /// Whether the account signed in to has no machines yet, for a hint to attach this one.
    no_machines: bool,
    /// Gives up the login under way.
    cancel: Option<oneshot::Sender<()>>,
    /// What the screen waits on: a check, a login or a logout.
    task: Option<Task<()>>,
}

impl EventEmitter<AccountEvent> for AccountView {}

impl Focusable for AccountView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl AccountView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        cx.on_focus_out(&focus, window, |view, _, _, cx| {
            if !view.signing_in() {
                cx.emit(AccountEvent::Dismissed { refocus: false })
            }
        })
        .detach();
        let (dir, screen) = match deskconn_terminal::account::config_dir() {
            Ok(dir) => (Some(dir), Screen::Checking),
            Err(err) => (None, Screen::Unavailable(format!("{err:#}"))),
        };
        let mut view = Self {
            focus,
            dir,
            screen,
            version: None,
            error: None,
            no_machines: false,
            cancel: None,
            task: None,
        };
        view.refresh(cx);
        view
    }

    /// What the sidebar calls the account entry: who's signed in, or what to do.
    pub fn label(&self) -> SharedString {
        match &self.screen {
            Screen::SignedIn(status) => status_label(status),
            Screen::Starting | Screen::Waiting(_) => "Signing In…".into(),
            Screen::SigningOut => "Signing Out…".into(),
            Screen::Checking | Screen::Unavailable(_) => "Account".into(),
            Screen::SignedOut { .. } => "Sign In".into(),
        }
    }

    /// Asks the daemon again who's signed in, as `desk auth` may have changed it since, unless a
    /// login or logout is under way.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if matches!(self.screen, Screen::Starting | Screen::Waiting(_) | Screen::SigningOut) {
            return;
        }
        let Some(dir) = self.dir.clone() else {
            return;
        };
        let checking = deskconn_terminal::runtime().spawn(async move {
            let daemon = Daemon::connect(&dir).await?;
            let version = daemon.version().await?;
            let status = daemon.status().await?;
            anyhow::Ok((version, status))
        });
        self.task = Some(cx.spawn(async move |this, cx| {
            let checked = checking.await.unwrap_or_else(|err| Err(err.into()));
            this.update(cx, |view, cx| {
                match checked {
                    Ok((version, status)) => {
                        view.version = Some(version);
                        view.show_status(status, cx);
                    }
                    Err(err) => view.screen = Screen::Unavailable(format!("{err:#}")),
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// Shows status, telling the window if who's signed in changed.
    fn show_status(&mut self, status: Status, cx: &mut Context<Self>) {
        let was = match &self.screen {
            Screen::SignedIn(was) => Some(was.authid.clone()),
            _ => None,
        };
        let now = status.signed_in.then(|| status.authid.clone());
        self.screen = if status.signed_in {
            Screen::SignedIn(status)
        } else {
            Screen::SignedOut {
                expired: status.expired,
            }
        };
        if was != now {
            cx.emit(AccountEvent::Changed);
        }
    }

    /// Starts a login: the screen shows the page to approve it at, to open from there, and its
    /// code until it's approved.
    fn sign_in(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = self.dir.clone() else {
            return;
        };
        self.error = None;
        self.no_machines = false;
        self.screen = Screen::Starting;
        let (prompts, mut prompted) = mpsc::unbounded_channel();
        let (cancel, canceled) = oneshot::channel();
        self.cancel = Some(cancel);
        let login = deskconn_terminal::runtime().spawn(login(dir, prompts, canceled));
        self.task = Some(cx.spawn(async move |this, cx| {
            if let Some(prompt) = prompted.recv().await {
                let shown = this.update(cx, |view, cx| {
                    view.screen = Screen::Waiting(prompt);
                    cx.notify();
                });
                if shown.is_err() {
                    return;
                }
            }
            let finished = login.await.unwrap_or_else(|err| Err(err.into()));
            this.update(cx, |view, cx| {
                view.cancel = None;
                match finished {
                    Ok(Some(account)) => {
                        view.no_machines = account.machines.is_empty();
                        view.show_status(signed_in(account), cx);
                    }
                    Ok(None) => view.screen = Screen::SignedOut { expired: false },
                    Err(err) => {
                        view.error = Some(format!("{err:#}"));
                        view.screen = Screen::SignedOut { expired: false };
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// Gives up the login under way.
    fn cancel_sign_in(&mut self, cx: &mut Context<Self>) {
        if let Some(cancel) = self.cancel.take() {
            let _ = cancel.send(());
        }
        cx.notify();
    }

    fn sign_out(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = self.dir.clone() else {
            return;
        };
        let Screen::SignedIn(status) = std::mem::replace(&mut self.screen, Screen::SigningOut) else {
            return;
        };
        self.error = None;
        self.no_machines = false;
        let logout = deskconn_terminal::runtime().spawn(async move { Daemon::connect(&dir).await?.logout().await });
        self.task = Some(cx.spawn(async move |this, cx| {
            let done = logout.await.unwrap_or_else(|err| Err(err.into()));
            this.update(cx, |view, cx| {
                match done {
                    Ok(()) => view.show_status(Status::default(), cx),
                    Err(err) => {
                        view.error = Some(format!("{err:#}"));
                        view.screen = Screen::SignedIn(status);
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// Whether a login is under way.
    fn signing_in(&self) -> bool {
        matches!(self.screen, Screen::Starting | Screen::Waiting(_))
    }

    fn dismiss(&mut self, cx: &mut Context<Self>) {
        cx.emit(AccountEvent::Dismissed { refocus: true });
    }

    fn key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key == "escape" {
            self.dismiss(cx);
            cx.stop_propagation();
        }
    }

    fn render_body(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let text = |text: SharedString| div().text_sm().text_color(theme::foreground()).child(text);
        let hint = |text: SharedString| div().text_xs().text_color(theme::muted()).child(text);
        let body = div().flex().flex_col().gap_3().px_4().py_4();
        match &self.screen {
            Screen::Checking => body.child(hint("Checking who's signed in…".into())),
            Screen::Unavailable(why) => body
                .child(text("Can't reach the deskconn daemon".into()))
                .child(hint(why.clone().into()))
                .child(
                    row().child(
                        action("account-retry", "Try Again", false).on_click(cx.listener(|view, _, _, cx| {
                            view.screen = Screen::Checking;
                            view.refresh(cx);
                            cx.notify();
                        })),
                    ),
                ),
            Screen::SignedOut { expired } => body
                .child(text(if *expired {
                    "Your login expired".into()
                } else {
                    "Not signed in".into()
                }))
                .child(hint(
                    "Sign in to reach your account's machines. This machine works without it.".into(),
                ))
                .child(row().child(
                    action("account-sign-in", "Sign In", true).on_click(cx.listener(|view, _, _, cx| view.sign_in(cx))),
                )),
            Screen::Starting => body
                .child(hint("Starting the login…".into()))
                .child(row().child(cancel_button(cx))),
            Screen::Waiting(prompt) => {
                let url = prompt.url.clone();
                let link_url = prompt.url.clone();
                let code = prompt.code.clone();
                body.child(text("Approve the login in your browser".into()))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_1()
                            .text_xs()
                            .text_color(theme::muted())
                            .child("Open")
                            .child(
                                div()
                                    .id("account-link")
                                    .text_color(theme::foreground())
                                    .underline()
                                    .cursor_pointer()
                                    .child(SharedString::from(prompt.url.clone()))
                                    .on_click(move |_, _, cx| cx.open_url(&link_url)),
                            )
                            .child("and enter this code:"),
                    )
                    .child(
                        div()
                            .text_xl()
                            .font_family(".SystemUIFont")
                            .text_color(theme::foreground())
                            .child(SharedString::from(prompt.code.clone())),
                    )
                    .child(
                        row()
                            .child(
                                action("account-open", "Open Page", true).on_click(move |_, _, cx| cx.open_url(&url)),
                            )
                            .child(action("account-copy", "Copy Code", false).on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(code.clone()))
                            }))
                            .child(cancel_button(cx)),
                    )
                    .child(hint("Waiting for approval…".into()))
            }
            Screen::SignedIn(status) => body
                .child(text(status_label(status)))
                .when(!status.name.is_empty(), |body| {
                    body.child(hint(status.authid.clone().into()))
                })
                .when(self.no_machines, |body| {
                    body.child(hint(
                        "Your account has no machines yet: attach this one with `desk machine attach`.".into(),
                    ))
                })
                .child(
                    row().child(
                        action("account-sign-out", "Sign Out", false)
                            .on_click(cx.listener(|view, _, _, cx| view.sign_out(cx))),
                    ),
                ),
            Screen::SigningOut => body.child(hint("Signing out…".into())),
        }
        .when_some(self.error.clone(), |body, error| {
            body.child(div().text_xs().text_color(theme::error()).child(error))
        })
        .into_any_element()
    }
}

impl Render for AccountView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("account")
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
            // A click outside closes it, but not while a login waits: that click is most often
            // the one back into the window, from approving it in the browser.
            .on_mouse_down_out(cx.listener(|view, _, _, cx| {
                if !view.signing_in() {
                    view.dismiss(cx)
                }
            }))
            // Clicks inside stay here, rather than reach the terminal under it.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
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
                    .child(div().text_color(theme::foreground()).child("Account"))
                    .child(
                        button("close-account", "icons/close.svg")
                            .tooltip(tooltip("Close"))
                            .on_click(cx.listener(|view, _, _, cx| view.dismiss(cx))),
                    ),
            )
            .child(self.render_body(cx))
            .when_some(self.version.clone(), |screen, version| {
                screen.child(
                    div()
                        .px_4()
                        .pb_3()
                        .text_xs()
                        .text_color(theme::muted())
                        .child(SharedString::from(format!("deskconn daemon {version}"))),
                )
            })
    }
}

/// Has the daemon in dir sign in, sending where to approve the login to prompts, until it's
/// approved, returning the account, or canceled, returning none.
async fn login(
    dir: PathBuf,
    prompts: mpsc::UnboundedSender<LoginPrompt>,
    mut canceled: oneshot::Receiver<()>,
) -> Result<Option<Account>> {
    let daemon = Daemon::connect(&dir).await?;
    let login = daemon.login().await?;
    tokio::select! {
        prompt = login.prompt() => {
            let _ = prompts.send(prompt?);
        }
        _ = &mut canceled => {
            login.cancel().await;
            return Ok(None);
        }
    }
    tokio::select! {
        account = login.finish() => Ok(Some(account?)),
        _ = canceled => {
            login.cancel().await;
            Ok(None)
        }
    }
}

/// The status of being signed in to account.
fn signed_in(account: Account) -> Status {
    Status {
        signed_in: true,
        authid: account.authid,
        name: account.name,
        expired: false,
    }
}

fn status_label(status: &Status) -> SharedString {
    status.label().to_owned().into()
}

/// The screen's buttons, in a row.
fn row() -> gpui::Div {
    div().flex().flex_wrap().items_center().gap_2()
}

/// A button that says what it does; primary is the one to press.
fn action(id: &'static str, label: &'static str, primary: bool) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .px_3()
        .py_1p5()
        .rounded_md()
        .border_1()
        .border_color(theme::border())
        .text_sm()
        .text_color(theme::foreground())
        .when(primary, |button| button.bg(theme::tab_active()))
        .hover(|button| button.bg(theme::tab_hover()))
        .child(label)
}

fn cancel_button(cx: &mut Context<AccountView>) -> gpui::Stateful<gpui::Div> {
    action("account-cancel", "Cancel", false).on_click(cx.listener(|view, _, _, cx| view.cancel_sign_in(cx)))
}
