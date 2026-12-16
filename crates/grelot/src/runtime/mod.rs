//! The main context owns X11. A separate service context owns the bus and engine.
mod channel;
mod content;
mod discover;
mod geometry;
mod i3;
mod interaction;
mod layout;
mod logind;
mod media;
mod motion;
mod reload;
mod service;
mod x11;

use crate::diagnostics::{Event, Sink};
use gio::prelude::SocketExt;
use glib::{ControlFlow, MainContext, MainLoop, Priority};
use grelot_config::Settings;
use grelot_core::{Action, Id, Output, Pause, Revision, Urgency, View};
use std::collections::BTreeMap;
use std::{
    cell::RefCell,
    os::fd::OwnedFd,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

#[derive(Clone, Debug, Default)]
struct Decoration {
    progress: Option<i32>,
    action_icons: bool,
    previous_slot: Option<View>,
}
#[derive(Clone)]
struct Toast {
    view: Option<View>,
    revision: Revision,
    lifetime: u64,
    output: Output,
    app: String,
    summary: String,
    content: Arc<content::Content>,
    urgency: Urgency,
    connected: bool,
    actions: Vec<Action>,
    progress: Option<i32>,
    media: Decoration,
    frames: Arc<content::Frames>,
}
struct Draw {
    toasts: Vec<Toast>,
    epoch: u64,
    reply: channel::Permit<Input>,
}
enum Input {
    Drawn {
        epoch: u64,
        views: Vec<View>,
        mounted: Vec<Id>,
        fit: BTreeMap<Output, usize>,
        completes: bool,
        closed_menus: Vec<View>,
        expandable: Vec<(View, bool)>,
    },
    Dismiss(View),
    Pause {
        view: View,
        reason: Pause,
        active: bool,
    },
    Action {
        view: View,
        key: String,
        token: Option<String>,
    },
    OpenLink {
        view: View,
        index: usize,
        content: Arc<content::Content>,
    },
    Desktop(geometry::Desktop),
    I3 {
        epoch: u64,
        rules: Vec<i3::Rule>,
    },
    SuppressionFailed,
    Parsed {
        revision: Revision,
        generation: u64,
        content: Arc<content::Content>,
    },
    Reloaded(Box<reload::Validated>),
    SettingsApplied(u64),
    MediaDecoded(
        View,
        Option<content::Slot>,
        u64,
        crate::media::pool::Completion,
    ),
    AudioStopped(u64),
    FocusResult {
        generation: u64,
        active: bool,
    },
    Interaction(grelot_core::Event),
    Selected {
        view: View,
        generation: u64,
        event: Box<Input>,
    },
    Storage(crate::storage::ResultEvent),
    RecoveryCleared {
        generation: u64,
        cleared: bool,
    },
    PendingDrawn {
        generation: Option<u64>,
        opened: bool,
    },
}
#[derive(Clone)]
struct Stop {
    requested: Arc<AtomicBool>,
    failed: Arc<AtomicBool>,
    ui: MainLoop,
    service: MainLoop,
    log: Sink,
    x_socket: Arc<OwnedFd>,
}
impl Stop {
    fn fail(&self, event: Event) {
        self.failed.store(true, Ordering::Release);
        self.log.report(event);
        self.request();
    }
    fn request(&self) {
        if self.requested.swap(true, Ordering::AcqRel) {
            return;
        }
        // Waking GLib alone cannot interrupt an X11 round trip against a
        // grabbed server. Shut down the socket through a duplicate descriptor.
        if let Ok(fd) = self.x_socket.try_clone() {
            if let Ok(socket) = gio::Socket::from_fd(fd) {
                let _ = socket.shutdown(true, true);
            }
        }
        for loop_ in [&self.ui, &self.service] {
            let loop_ = loop_.clone();
            let context = loop_.context();
            glib::source::idle_source_new(Some("grelot-stop"), Priority::HIGH, move || {
                loop_.quit();
                ControlFlow::Break
            })
            .attach(Some(&context));
        }
    }
    fn requested(&self) -> bool {
        self.requested.load(Ordering::Acquire)
    }
}

pub fn run(settings: Settings, log: Sink) -> bool {
    run_with_config(settings, true, log)
}

pub fn run_with_config(settings: Settings, valid_config: bool, log: Sink) -> bool {
    let settings = Arc::new(settings);
    let Ok(Ok(display)) = std::panic::catch_unwind(|| x11::Display::open(settings.clone())) else {
        log.report(Event::DisplayUnavailable);
        return false;
    };
    let Ok(x_socket) = display.socket() else {
        log.report(Event::DisplayUnavailable);
        return false;
    };
    let desktop = display.desktop().clone();
    let ui = MainContext::default();
    let service = MainContext::new();
    let stop = Stop {
        requested: Arc::new(AtomicBool::new(false)),
        failed: Arc::new(AtomicBool::new(false)),
        ui: MainLoop::new(Some(&ui), false),
        service: MainLoop::new(Some(&service), false),
        log,
        x_socket: Arc::new(x_socket),
    };
    let Ok((outgoing, draws)) = channel::pair::<Draw>() else {
        stop.fail(Event::ChannelFailure);
        return false;
    };
    let Ok((incoming, events)) = channel::pair::<Input>() else {
        stop.fail(Event::ChannelFailure);
        return false;
    };
    let Ok((safety, safety_events)) = channel::pair::<Input>() else {
        stop.fail(Event::ChannelFailure);
        return false;
    };
    let Ok((ui_port, ui_events)) = channel::pair::<(u64, interaction::Command)>() else {
        stop.fail(Event::ChannelFailure);
        return false;
    };
    let display = Rc::new(RefCell::new(display));
    let epoch = Arc::new(AtomicU64::new(0));
    let selection_epoch = Arc::new(AtomicU64::new(0));
    let presentation_epoch = Arc::new(AtomicU64::new(0));
    let (x_events, event_source) = x11::Events::attach(
        &ui,
        display.clone(),
        incoming.clone(),
        epoch.clone(),
        stop.clone(),
    );
    let controller = interaction::Controller::new(
        display.clone(),
        incoming.clone(),
        epoch.clone(),
        selection_epoch.clone(),
        presentation_epoch.clone(),
        settings.clone(),
    );
    let control_source = ui_events.attach(&ui, {
        let controller = controller.clone();
        let x_events = x_events.clone();
        move |(generation, command)| {
            controller.command(generation, command);
            x_events.schedule();
            x_events.animate();
        }
    });
    let draw_source = draws.attach(&ui, {
        let controller = controller.clone();
        let display = display.clone();
        let stop = stop.clone();
        let epoch = epoch.clone();
        let x_events = x_events.clone();
        move |draw| {
            if stop.requested() {
                return;
            }
            let result = display.borrow_mut().draw(draw.epoch, &draw.toasts, || {
                epoch.load(Ordering::Acquire) == draw.epoch && !stop.requested()
            });
            match result {
                Ok(result) => {
                    if !draw.reply.send(result) {
                        stop.fail(Event::ChannelFailure);
                    }
                    controller.refresh();
                    x_events.schedule();
                    x_events.animate();
                }
                Err(_) if !stop.requested() => stop.fail(Event::DisplayUnavailable),
                Err(_) => {}
            }
        }
    });
    let signal_sources = [libc::SIGINT, libc::SIGTERM].map(|signal| {
        let stop = stop.clone();
        let source = glib::source::unix_signal_source_new(
            signal,
            Some("grelot-signal"),
            Priority::HIGH,
            move || {
                stop.request();
                ControlFlow::Break
            },
        );
        source.attach(Some(&service));
        source
    });

    let worker_stop = stop.clone();
    let worker = std::thread::spawn(move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            service.with_thread_default(|| {
                service::run(
                    &service,
                    settings,
                    valid_config,
                    desktop,
                    service::Link {
                        frames: outgoing,
                        ui: ui_port,
                        completions: incoming,
                        events,
                        safety,
                        safety_events,
                        epoch,
                        selection_epoch,
                        presentation_epoch,
                    },
                    worker_stop.clone(),
                )
            })
        }));
        match result {
            Ok(Ok(Ok(()))) => worker_stop.request(),
            Ok(Ok(Err(e))) => worker_stop.fail(e),
            _ => worker_stop.fail(Event::BusUnavailable),
        }
    });
    stop.ui.run();
    for source in [&event_source, &draw_source, &control_source]
        .into_iter()
        .chain(signal_sources.iter())
    {
        source.destroy();
    }
    controller.shutdown();
    x_events.cancel();
    // All window resources are owned by this connection.
    display.borrow_mut().clear();
    stop.request();
    worker.join().is_ok() && !stop.failed.load(Ordering::Acquire)
}

fn id(view: View) -> Id {
    view.revision.id
}
