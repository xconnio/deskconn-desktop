//! The management app: the account's machines, with the deskconn version each runs, to update
//! them and detach them. The local daemon does the work; a machine updates itself once told to,
//! and is followed until it's back on the new version.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use deskconn_daemon::manage::{Presence, Update, UpdateState, Version, same_version};
use deskconn_daemon::{self as daemon, Daemon, Machine};
use deskconn_ui::confirm::confirm_close;
use deskconn_ui::scrollbar::{ScrollbarDrag, scrollbar};
use deskconn_ui::theme;
use deskconn_ui::widgets::{button, tooltip};
use deskconn_ui::zoom::rems_from_px;
use gpui::{
    AnyElement, Context, EventEmitter, FocusHandle, FontWeight, Hsla, MouseButton, ScrollHandle, SharedString,
    Stateful, Window, div, prelude::*,
};
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep, timeout};

/// How long a machine has to say its version, connecting to it included.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(20);
/// How often a machine is asked how its update is going.
const POLL_EVERY: Duration = Duration::from_secs(1);
/// How long a machine being updated may go without answering, as it does while restarting.
const RESTART_TIMEOUT: Duration = Duration::from_secs(180);
/// How long an update may take in all.
const UPDATE_TIMEOUT: Duration = Duration::from_secs(600);

const OWNER: &str = "owner";

/// What the management app tells the window.
pub enum ManagementEvent {
    /// The account's machines may be others now.
    MachinesChanged,
}

/// What's known of a machine.
#[derive(Clone, Debug, PartialEq)]
enum Status {
    Checking,
    Known(Presence),
    /// It couldn't be asked, and why.
    Unknown(String),
}

/// What's being done to a machine, or how it went.
#[derive(Clone, Debug, PartialEq)]
enum Activity {
    Updating,
    Restarting,
    Updated,
    UpdateFailed(String),
    Detaching,
    DetachFailed(String),
}

impl Activity {
    fn under_way(&self) -> bool {
        matches!(self, Self::Updating | Self::Restarting | Self::Detaching)
    }
}

/// Whether a machine can be updated, or why not.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Updatable {
    Yes,
    UpToDate,
    Offline,
    /// It can't update itself: `desk self update` is to be run there.
    Manually,
    NotOwner,
    /// Its version, or the latest one, isn't known.
    Unknown,
}

struct Row {
    machine: Machine,
    status: Status,
    activity: Option<Activity>,
}

impl Row {
    fn busy(&self) -> bool {
        self.activity.as_ref().is_some_and(Activity::under_way)
    }

    fn owned(&self) -> bool {
        // A daemon that doesn't say the role leaves it to the machine and the account to refuse.
        self.machine.role.is_empty() || self.machine.role == OWNER
    }

    fn updatable(&self, latest: Option<&str>) -> Updatable {
        match &self.status {
            Status::Checking | Status::Unknown(_) => Updatable::Unknown,
            Status::Known(Presence::Offline) => Updatable::Offline,
            Status::Known(Presence::TooOld(_)) => Updatable::Manually,
            Status::Known(Presence::Online(version)) => match latest {
                None => Updatable::Unknown,
                Some(latest) if same_version(&version.version, latest) => Updatable::UpToDate,
                // This machine is its user's to update, whoever's account it's on.
                Some(_) if !self.machine.local && !self.owned() => Updatable::NotOwner,
                Some(_) if !version.can_update => Updatable::Manually,
                Some(_) => Updatable::Yes,
            },
        }
    }
}

/// How updating every machine went.
#[derive(Debug, Default, PartialEq)]
struct Summary {
    updated: usize,
    failed: usize,
    skipped: usize,
}

impl Summary {
    fn text(&self) -> String {
        format!(
            "Update finished: {} updated, {} failed, {} skipped",
            self.updated, self.failed, self.skipped
        )
    }
}

/// An update of every machine that's under way.
struct UpdateAll {
    /// The machines still being updated, and this one, which waits for them.
    waiting: Vec<String>,
    this_machine: Option<String>,
    summary: Summary,
}

/// What asking for the machines finds, as it's found.
enum Found {
    Machines(Listing),
    Latest(Result<String>),
    Status(String, Status),
}

struct Listing {
    machines: Vec<Machine>,
    signed_in: bool,
    /// What's wrong with the list, if it isn't the account's as it is now.
    problem: Option<String>,
}

pub struct ManagementApp {
    dir: PathBuf,
    rows: Vec<Row>,
    signed_in: bool,
    /// Whether the machines are being listed.
    loading: bool,
    /// Which listing is the last asked for: what others find is dropped.
    generation: usize,
    /// The latest release's version, once it's known.
    latest: Option<String>,
    problem: Option<String>,
    latest_problem: Option<String>,
    updating_all: Option<UpdateAll>,
    summary: Option<Summary>,
    focus: FocusHandle,
    scroll: ScrollHandle,
    scroll_drag: ScrollbarDrag,
}

impl EventEmitter<ManagementEvent> for ManagementApp {}

impl ManagementApp {
    /// The app's name, as a list of apps shows it.
    pub const NAME: &str = "Management";

    pub fn new(cx: &mut Context<Self>) -> Self {
        let mut app = Self {
            dir: PathBuf::new(),
            rows: Vec::new(),
            signed_in: false,
            loading: false,
            generation: 0,
            latest: None,
            problem: None,
            latest_problem: None,
            updating_all: None,
            summary: None,
            focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            scroll_drag: ScrollbarDrag::default(),
        };
        match daemon::config_dir() {
            Ok(dir) => {
                app.dir = dir;
                app.refresh(cx);
            }
            Err(err) => app.problem = Some(format!("{err:#}")),
        }
        app
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
    }

    /// Lists the machines again and asks each its version, but for those something's being done
    /// to, which are followed already.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        self.loading = true;
        let generation = self.generation;
        let busy = self.rows.iter().filter(|row| row.busy()).map(|row| key(&row.machine));
        let (found, mut finds) = mpsc::unbounded_channel();
        daemon::runtime().spawn(look(self.dir.clone(), busy.collect(), found));
        cx.spawn(async move |this, cx| {
            while let Some(found) = finds.recv().await {
                let current = this.update(cx, |app, cx| {
                    if app.generation == generation {
                        app.found(found, cx);
                    }
                    app.generation == generation
                });
                if !matches!(current, Ok(true)) {
                    return;
                }
            }
        })
        .detach();
        cx.notify();
    }

    fn found(&mut self, found: Found, cx: &mut Context<Self>) {
        match found {
            Found::Machines(listing) => {
                self.loading = false;
                self.signed_in = listing.signed_in;
                self.problem = listing.problem;
                self.rows = merge(std::mem::take(&mut self.rows), listing.machines);
                cx.emit(ManagementEvent::MachinesChanged);
            }
            Found::Latest(Ok(version)) => {
                self.latest = Some(version);
                self.latest_problem = None;
            }
            Found::Latest(Err(err)) => self.latest_problem = Some(format!("Can't check the latest release: {err:#}")),
            Found::Status(key, status) => {
                if let Some(row) = self.row(&key)
                    && !row.busy()
                {
                    row.status = status;
                }
            }
        }
        cx.notify();
    }

    fn row(&mut self, key: &str) -> Option<&mut Row> {
        self.rows.iter_mut().find(|row| self::key(&row.machine) == key)
    }

    /// Whether every machine has been asked its version, for updating all to know which to.
    fn checked(&self) -> bool {
        !self.loading && self.rows.iter().all(|row| row.status != Status::Checking)
    }

    /// The machines there are to update, by key.
    fn outdated(&self) -> Vec<&Row> {
        self.rows
            .iter()
            .filter(|row| !row.busy() && row.updatable(self.latest.as_deref()) == Updatable::Yes)
            .collect()
    }

    fn update_machine(&mut self, key: String, cx: &mut Context<Self>) {
        let dir = self.dir.clone();
        let Some(row) = self.row(&key) else {
            // Gone from the account meanwhile.
            self.update_finished(&key, None, cx);
            return;
        };
        if row.busy() {
            return;
        }
        row.activity = Some(Activity::Updating);
        let (progress, mut progressed) = mpsc::unbounded_channel();
        let updating = daemon::runtime().spawn(update(dir, row.machine.clone(), progress));
        cx.spawn(async move |this, cx| {
            while let Some(activity) = progressed.recv().await {
                let shown = this.update(cx, |app, cx| {
                    if let Some(row) = app.row(&key) {
                        row.activity = Some(activity);
                    }
                    cx.notify();
                });
                if shown.is_err() {
                    return;
                }
            }
            let updated = updating.await.unwrap_or_else(|err| Err(err.into()));
            this.update(cx, |app, cx| {
                let succeeded = updated.is_ok();
                if let Some(row) = app.row(&key) {
                    match updated {
                        Ok(version) => {
                            row.activity = Some(Activity::Updated);
                            // The latest there is, which may be newer than when it was last checked.
                            let latest = version.version.clone();
                            row.status = Status::Known(Presence::Online(version));
                            app.latest = Some(latest);
                        }
                        Err(err) => row.activity = Some(Activity::UpdateFailed(format!("{err:#}"))),
                    }
                }
                app.update_finished(&key, Some(succeeded), cx);
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Updates every machine that's out of date, this one after the others are done: it
    /// restarts the daemon the others are reached through.
    fn update_all(&mut self, cx: &mut Context<Self>) {
        if self.updating_all.is_some() || !self.checked() {
            return;
        }
        let (this_machine, others): (Vec<&Row>, Vec<&Row>) =
            self.outdated().into_iter().partition(|row| row.machine.local);
        let this_machine = this_machine.first().map(|row| key(&row.machine));
        let waiting: Vec<_> = others.iter().map(|row| key(&row.machine)).collect();
        let total = waiting.len() + usize::from(this_machine.is_some());
        if total == 0 {
            return;
        }
        self.summary = None;
        self.updating_all = Some(UpdateAll {
            waiting: waiting.clone(),
            this_machine,
            summary: Summary {
                skipped: self.rows.len() - total,
                ..Summary::default()
            },
        });
        for key in waiting {
            self.update_machine(key, cx);
        }
        self.continue_update_all(cx);
    }

    /// Counts a machine's update in the one of every machine, if it's part of it: whether it
    /// succeeded, or none if the machine is gone.
    fn update_finished(&mut self, key: &str, succeeded: Option<bool>, cx: &mut Context<Self>) {
        if let Some(all) = &mut self.updating_all
            && let Some(index) = all.waiting.iter().position(|waiting| waiting == key)
        {
            all.waiting.remove(index);
            match succeeded {
                Some(true) => all.summary.updated += 1,
                Some(false) => all.summary.failed += 1,
                None => all.summary.skipped += 1,
            }
            self.continue_update_all(cx);
        }
        cx.notify();
    }

    /// Goes on to this machine once the others are done, and then to the summary.
    fn continue_update_all(&mut self, cx: &mut Context<Self>) {
        let Some(all) = &mut self.updating_all else {
            return;
        };
        if !all.waiting.is_empty() {
            return;
        }
        match all.this_machine.take() {
            Some(key) => {
                all.waiting.push(key.clone());
                self.update_machine(key, cx);
            }
            None => self.summary = self.updating_all.take().map(|all| all.summary),
        }
    }

    fn ask_to_detach(&mut self, key: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.row(&key) else {
            return;
        };
        let title = format!("Detach {}?", row.machine.label());
        let detail = if row.machine.local {
            "This is the machine you're using. It will be removed from your account, and none of your other \
             devices, nor anyone you share it with, can reach it until you attach it again here with \
             `desk machine attach`."
        } else {
            "It will be removed from your account, and can't be reached, by you or anyone you share it with, \
             until it's attached again on the machine itself with `desk machine attach`."
        };
        let app = cx.weak_entity();
        confirm_close(&title, detail, "Detach", window, cx, move |_, cx| {
            app.update(cx, |app, cx| app.detach(key, cx)).ok();
        });
    }

    fn detach(&mut self, key: String, cx: &mut Context<Self>) {
        let dir = self.dir.clone();
        let Some(row) = self.row(&key).filter(|row| !row.busy()) else {
            return;
        };
        row.activity = Some(Activity::Detaching);
        let machine = row.machine.clone();
        let detaching = daemon::runtime().spawn(async move { Daemon::connect(&dir).await?.detach(&machine).await });
        cx.spawn(async move |this, cx| {
            let detached = detaching.await.unwrap_or_else(|err| Err(err.into()));
            this.update(cx, |app, cx| {
                match detached {
                    Ok(()) => {
                        app.rows.retain(|row| self::key(&row.machine) != key);
                        // This machine is still listed, no longer the account's.
                        app.refresh(cx);
                    }
                    Err(err) => {
                        if let Some(row) = app.row(&key) {
                            row.activity = Some(Activity::DetachFailed(format!("{err:#}")));
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// The app's row in the title bar: its name, and what's done to all the machines.
    pub fn title_row(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let updating = self.updating_all.is_some();
        let enabled = !updating && self.checked() && !self.outdated().is_empty();
        div()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap_2()
            .px_3()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .text_color(theme::foreground())
                    .child(Self::NAME),
            )
            .child(
                action(
                    "update-all",
                    if updating { "Updating All…" } else { "Update All" },
                    enabled,
                )
                .when(enabled, |button| {
                    button.on_click(cx.listener(|app, _, _, cx| app.update_all(cx)))
                }),
            )
            .child(
                button("refresh-machines", "icons/refresh.svg")
                    .tooltip(tooltip("Refresh"))
                    .on_click(cx.listener(|app, _, _, cx| {
                        app.summary = None;
                        app.refresh(cx);
                    })),
            )
            .into_any_element()
    }

    fn render_row(&self, index: usize, row: &Row, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let latest = self.latest.as_deref();
        let updatable = row.updatable(latest);
        let (dot, state, version) = describe(&row.status);
        let detail = [
            Some(state.to_owned()),
            version.map(|v| v.trim_start_matches('v').to_owned()),
        ]
        .into_iter()
        .flatten()
        .chain(match updatable {
            Updatable::UpToDate => Some("Up to date".to_owned()),
            Updatable::Yes | Updatable::NotOwner | Updatable::Manually => latest
                .filter(|_| version.is_some())
                .map(|latest| format!("{} available", latest.trim_start_matches('v'))),
            Updatable::Offline | Updatable::Unknown => None,
        })
        .collect::<Vec<_>>()
        .join(" · ");
        let note = match (&row.activity, &row.status) {
            (Some(activity), _) => Some(activity_text(activity)),
            (None, Status::Unknown(why)) if !why.is_empty() => Some((why.clone(), theme::muted())),
            _ => None,
        };

        let busy = row.busy();
        let update_key = key(&row.machine);
        let detach_key = update_key.clone();
        let can_update = updatable == Updatable::Yes && !busy;
        let update = action(("update", index), update_label(updatable), can_update)
            .when(can_update, |button| {
                button.on_click(cx.listener(move |app, _, _, cx| {
                    app.summary = None;
                    app.update_machine(update_key.clone(), cx);
                }))
            })
            .when_some(why_not(updatable), |button, why| button.tooltip(tooltip(why)));
        // Only the account's machines can be detached from it.
        let attached = self.signed_in && !row.machine.authid.is_empty();
        let can_detach = row.owned() && !busy;
        let detach = attached.then(|| {
            action(("detach", index), "Detach", can_detach)
                .when(can_detach, |button| {
                    button.on_click(cx.listener(move |app, _, window, cx| {
                        app.ask_to_detach(detach_key.clone(), window, cx);
                    }))
                })
                .when(!row.owned(), |button| {
                    button.tooltip(tooltip("Only the machine's owner can detach it"))
                })
        });

        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_3()
            .px_4()
            .py_3()
            .border_b_1()
            .border_color(theme::border())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w(rems_from_px(200.))
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().size(rems_from_px(8.)).flex_none().rounded_full().bg(dot))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme::foreground())
                                    .child(SharedString::from(row.machine.label().to_owned())),
                            )
                            .when(row.machine.local, |name| {
                                name.child(
                                    div()
                                        .flex_none()
                                        .px_1p5()
                                        .rounded_md()
                                        .bg(theme::tab_active())
                                        .text_xs()
                                        .text_color(theme::muted())
                                        .child("This machine"),
                                )
                            }),
                    )
                    .child(div().text_xs().text_color(theme::muted()).child(detail))
                    .children(note.map(|(note, color)| div().text_xs().text_color(color).child(note))),
            )
            .child(div().flex().flex_none().gap_2().child(update).children(detach))
    }
}

impl Render for ManagementApp {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let line = |text: String, color: Hsla| div().px_4().py_2().text_xs().text_color(color).child(text);
        let rows: Vec<_> = (self.rows.iter().enumerate())
            .map(|(index, row)| self.render_row(index, row, cx).into_any_element())
            .collect();
        let signed_out = !self.signed_in && !self.loading && self.problem.is_none();
        div()
            .id("management")
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .children(self.problem.clone().map(|problem| line(problem, theme::error())))
            .children(self.latest_problem.clone().map(|problem| line(problem, theme::error())))
            .children(self.summary.as_ref().map(|summary| {
                let color = if summary.failed > 0 {
                    theme::error()
                } else {
                    theme::foreground()
                };
                line(summary.text(), color)
            }))
            .when(self.loading && self.rows.is_empty(), |body| {
                body.child(line("Listing your machines…".to_owned(), theme::muted()))
            })
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .id("management-machines")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .children(rows)
                            .when(signed_out, |list| {
                                list.child(line(
                                    "Sign in, from Account in the sidebar, to manage your account's machines."
                                        .to_owned(),
                                    theme::muted(),
                                ))
                            }),
                    )
                    .child(scrollbar(self.scroll.clone(), &self.scroll_drag)),
            )
    }
}

/// What a machine is known by here. This machine is always the same one, attached or not.
fn key(machine: &Machine) -> String {
    if machine.local {
        String::new()
    } else {
        machine.authid.clone()
    }
}

/// The rows of machines, keeping what's known of those in rows already. How something done to
/// one went is shown until the machines are listed again.
fn merge(mut rows: Vec<Row>, machines: Vec<Machine>) -> Vec<Row> {
    machines
        .into_iter()
        .map(|machine| {
            let known = rows.iter().position(|row| key(&row.machine) == key(&machine));
            match known.map(|index| rows.swap_remove(index)) {
                Some(row) => Row {
                    activity: row.activity.filter(Activity::under_way),
                    status: row.status,
                    machine,
                },
                None => Row {
                    machine,
                    status: Status::Checking,
                    activity: None,
                },
            }
        })
        .collect()
}

/// A status's color, what it's called, and the version, if it's known.
fn describe(status: &Status) -> (Hsla, &'static str, Option<&str>) {
    match status {
        Status::Checking => (theme::border(), "Checking…", None),
        Status::Unknown(_) => (theme::border(), "Not answering", None),
        Status::Known(Presence::Offline) => (theme::border(), "Offline", None),
        Status::Known(Presence::TooOld(version)) => (theme::accent(), "Online", version.as_deref()),
        Status::Known(Presence::Online(version)) => (theme::accent(), "Online", Some(&version.version)),
    }
}

fn activity_text(activity: &Activity) -> (String, Hsla) {
    match activity {
        Activity::Updating => ("Updating…".to_owned(), theme::foreground()),
        Activity::Restarting => ("Restarting…".to_owned(), theme::foreground()),
        Activity::Updated => ("Updated".to_owned(), theme::foreground()),
        Activity::UpdateFailed(why) => (format!("Update failed: {why}"), theme::error()),
        Activity::Detaching => ("Detaching…".to_owned(), theme::foreground()),
        Activity::DetachFailed(why) => (format!("Detach failed: {why}"), theme::error()),
    }
}

fn update_label(updatable: Updatable) -> &'static str {
    match updatable {
        Updatable::Manually => "Update manually",
        _ => "Update",
    }
}

fn why_not(updatable: Updatable) -> Option<&'static str> {
    match updatable {
        Updatable::Manually => Some("It can't update itself: run `desk self update` on that machine"),
        Updatable::NotOwner => Some("Only the machine's owner can update it"),
        Updatable::Offline => Some("The machine is offline"),
        Updatable::Yes | Updatable::UpToDate | Updatable::Unknown => None,
    }
}

/// A button that says what it does, faint while it's not enabled.
fn action(id: impl Into<gpui::ElementId>, label: &'static str, enabled: bool) -> Stateful<gpui::Div> {
    div()
        .id(id)
        .flex_none()
        .px_3()
        .py_1()
        .rounded_md()
        .border_1()
        .border_color(theme::border())
        .text_sm()
        .text_color(if enabled { theme::foreground() } else { theme::muted() })
        .when(enabled, |button| button.hover(|button| button.bg(theme::tab_hover())))
        .when(!enabled, |button| button.opacity(0.6))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(label)
}

/// Lists the machines, then finds the latest release and asks each machine its version, all at
/// once, but for the busy ones, sending what it finds as it does.
async fn look(dir: PathBuf, busy: Vec<String>, found: mpsc::UnboundedSender<Found>) {
    let (listing, reachable) = list(&dir).await;
    let machines = listing.machines.clone();
    let _ = found.send(Found::Machines(listing));
    if !reachable {
        for machine in &machines {
            let _ = found.send(Found::Status(key(machine), Status::Unknown(String::new())));
        }
        return;
    }
    let (latest_dir, latest) = (dir.clone(), found.clone());
    tokio::spawn(async move {
        let version = async { Daemon::connect(&latest_dir).await?.latest_version().await };
        let _ = latest.send(Found::Latest(version.await));
    });
    for machine in machines {
        if busy.contains(&key(&machine)) {
            continue;
        }
        let (dir, found) = (dir.clone(), found.clone());
        tokio::spawn(async move {
            let status = match ask(&dir, &machine).await {
                Ok(presence) => Status::Known(presence),
                Err(err) => Status::Unknown(format!("{err:#}")),
            };
            let _ = found.send(Found::Status(key(&machine), status));
        });
    }
}

/// The machines, the account's as they are now if someone's signed in, and whether the daemon
/// can be reached. Whatever fails, the machines last saved are listed.
async fn list(dir: &Path) -> (Listing, bool) {
    let mut listing = Listing {
        machines: Vec::new(),
        signed_in: false,
        problem: None,
    };
    let mut reachable = false;
    let refreshed = async {
        let daemon = Daemon::connect(dir).await?;
        reachable = true;
        listing.signed_in = daemon.status().await?.signed_in;
        if listing.signed_in {
            daemon
                .refresh_machines()
                .await
                .map_err(|err| anyhow!("Can't list your account's machines, so these may be out of date: {err:#}"))?;
        }
        anyhow::Ok(())
    };
    if let Err(err) = refreshed.await {
        listing.problem = Some(format!("{err:#}"));
    }
    match daemon::machines(dir) {
        Ok(machines) => listing.machines = machines,
        Err(err) => listing.problem = Some(format!("{err:#}")),
    }
    (listing, reachable)
}

async fn ask(dir: &Path, machine: &Machine) -> Result<Presence> {
    let asked = async { Daemon::connect(dir).await?.presence(machine).await };
    match timeout(ANSWER_TIMEOUT, asked).await {
        Ok(presence) => presence,
        Err(_) => bail!("it didn't answer in time"),
    }
}

/// Where an update is, by the machine's last answer.
#[derive(Debug, PartialEq)]
enum Step {
    Going(Activity),
    /// It's back, on the new version.
    Done(Version),
    Failed(String),
}

/// Reads the answer of a machine that's updating to target. None is one that didn't answer, or
/// not as one that's updating does: it's restarting.
fn step(target: &str, answer: Option<Version>) -> Step {
    let Some(version) = answer else {
        return Step::Going(Activity::Restarting);
    };
    match &version.update {
        Some(Update {
            state: UpdateState::Failed,
            error,
            ..
        }) => Step::Failed(error.clone()),
        Some(Update {
            state: UpdateState::Restarting,
            ..
        }) => Step::Going(Activity::Restarting),
        Some(_) => Step::Going(Activity::Updating),
        None if same_version(&version.version, target) => Step::Done(version),
        None => Step::Failed(format!("it still runs {}", version.version)),
    }
}

/// Updates machine and follows it, sending how it goes to progress, until it's back on the new
/// version, which it returns. Each question is asked on a connection of its own, as updating this
/// machine restarts the daemon they go through.
async fn update(dir: PathBuf, machine: Machine, progress: mpsc::UnboundedSender<Activity>) -> Result<Version> {
    let started = Daemon::connect(&dir).await?.update(&machine).await?;
    let Some(update) = &started.update else {
        // There's nothing newer.
        return Ok(started);
    };
    let mut target = update.version.clone();
    let start = Instant::now();
    let mut answered = start;
    loop {
        sleep(POLL_EVERY).await;
        let answer = match ask(&dir, &machine).await {
            Ok(Presence::Online(version)) => Some(version),
            _ => None,
        };
        if let Some(version) = &answer {
            answered = Instant::now();
            // One started elsewhere just before may not have known yet what it's to.
            if let Some(update) = &version.update
                && !update.version.is_empty()
            {
                target = update.version.clone();
            }
        }
        match step(&target, answer) {
            Step::Done(version) => return Ok(version),
            Step::Failed(why) => bail!(why),
            Step::Going(activity) => {
                let _ = progress.send(activity);
            }
        }
        if answered.elapsed() > RESTART_TIMEOUT {
            bail!("it hasn't come back since restarting");
        }
        if start.elapsed() > UPDATE_TIMEOUT {
            bail!("it's taking too long");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LATEST: &str = "v0.2.0";

    fn machine(authid: &str, role: &str, local: bool) -> Machine {
        Machine {
            authid: authid.to_owned(),
            name: authid.to_owned(),
            realm: format!("realm-{authid}"),
            alias: String::new(),
            role: role.to_owned(),
            local,
        }
    }

    fn version(version: &str, update: Option<(UpdateState, &str)>) -> Version {
        Version {
            version: version.to_owned(),
            can_update: true,
            update: update.map(|(state, error)| Update {
                state,
                version: LATEST.to_owned(),
                error: error.to_owned(),
            }),
        }
    }

    fn row(role: &str, local: bool, presence: Presence) -> Row {
        Row {
            machine: machine("office", role, local),
            status: Status::Known(presence),
            activity: None,
        }
    }

    #[test]
    fn only_what_can_be_is_updated() {
        let old = || Presence::Online(version("0.1.0", None));
        let check = |row: Row| row.updatable(Some(LATEST));
        assert_eq!(check(row("owner", false, old())), Updatable::Yes);
        assert_eq!(check(row("", false, old())), Updatable::Yes);
        assert_eq!(check(row("admin", false, old())), Updatable::NotOwner);
        assert_eq!(check(row("member", true, old())), Updatable::Yes);
        assert_eq!(check(row("owner", false, Presence::Offline)), Updatable::Offline);
        assert_eq!(check(row("owner", false, Presence::TooOld(None))), Updatable::Manually);
        let current = Presence::Online(version("0.2.0", None));
        assert_eq!(check(row("owner", false, current)), Updatable::UpToDate);
        let unmanaged = Presence::Online(Version {
            can_update: false,
            ..version("0.1.0", None)
        });
        assert_eq!(check(row("owner", false, unmanaged)), Updatable::Manually);
        assert_eq!(row("owner", false, old()).updatable(None), Updatable::Unknown);
    }

    #[test]
    fn an_update_is_done_once_the_new_version_answers() {
        let going = |state| step(LATEST, Some(version("0.1.0", Some((state, "")))));
        assert_eq!(going(UpdateState::Updating), Step::Going(Activity::Updating));
        assert_eq!(going(UpdateState::Restarting), Step::Going(Activity::Restarting));
        assert_eq!(step(LATEST, None), Step::Going(Activity::Restarting));
        let new = version("0.2.0", None);
        assert_eq!(step(LATEST, Some(new.clone())), Step::Done(new));
        assert_eq!(
            step(LATEST, Some(version("0.1.0", Some((UpdateState::Failed, "disk full"))))),
            Step::Failed("disk full".to_owned())
        );
        assert_eq!(
            step(LATEST, Some(version("0.1.0", None))),
            Step::Failed("it still runs 0.1.0".to_owned())
        );
    }

    #[test]
    fn listing_again_keeps_what_is_under_way() {
        let mut updating = row("owner", false, Presence::Offline);
        updating.activity = Some(Activity::Restarting);
        let mut failed = row("owner", true, Presence::Offline);
        failed.activity = Some(Activity::UpdateFailed("disk full".to_owned()));
        let gone = Row {
            machine: machine("gone", "owner", false),
            ..row("owner", false, Presence::Offline)
        };
        // This machine is the same one once it's no longer attached.
        let listed = vec![
            machine("", "", true),
            machine("office", "owner", false),
            machine("new", "owner", false),
        ];
        let rows = merge(vec![updating, gone, failed], listed);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].activity, None);
        assert_eq!(rows[0].status, Status::Known(Presence::Offline));
        assert_eq!(rows[1].activity, Some(Activity::Restarting));
        assert_eq!(rows[2].status, Status::Checking);
    }
}
