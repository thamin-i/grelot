//! F02. Send owned data across bounded queues, waking only the intended loop.
use glib::{ControlFlow, MainContext, MainLoop, Priority};
use std::sync::mpsc::{TrySendError, sync_channel};
use std::thread;

fn wake(ctx: &MainContext, f: impl FnOnce() + Send + 'static) {
    let mut once = Some(f);
    glib::idle_source_new(None, Priority::DEFAULT, move || {
        once.take().unwrap()();
        ControlFlow::Break
    })
    .attach(Some(ctx));
}

fn main() {
    let ui = MainContext::default();
    let service = MainContext::new();
    let ui_loop = MainLoop::new(Some(&ui), false);
    let svc_loop = MainLoop::new(Some(&service), false);
    let ui_id = thread::current().id();
    let (request, incoming) = sync_channel(1);
    let (response, replies) = sync_channel(1);
    let reply_loop = ui_loop.clone();
    let target = service.clone();
    let running = svc_loop.clone();
    let worker = thread::spawn(move || {
        service.with_thread_default(|| running.run()).unwrap();
    });
    let svc_id = worker.thread().id();
    assert_ne!(svc_id, ui_id);
    wake(&ui, move || {
        assert!(reply_loop.context().is_owner());
        request
            .try_send((String::from("owned"), reply_loop.clone()))
            .unwrap();
        assert!(matches!(
            request.try_send((String::new(), reply_loop)),
            Err(TrySendError::Full(_))
        ));
        wake(&target, move || {
            assert!(svc_loop.context().is_owner());
            assert_eq!(thread::current().id(), svc_id);
            let (data, notify) = incoming.try_recv().unwrap();
            response.try_send(data).unwrap();
            wake(&notify.context(), move || {
                assert!(notify.context().is_owner());
                assert_eq!(thread::current().id(), ui_id);
                assert_eq!(replies.try_recv().unwrap(), "owned");
                notify.quit();
            });
            svc_loop.quit();
        });
    });
    ui_loop.run();
    worker.join().unwrap();
}
