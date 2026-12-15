//! Fault injection stays out of the service binary.
#[path = "../../../support/streams.rs"]
mod streams;
use grelot::diagnostics::{Event, Fault, Writer};
fn main() {
    // SAFETY: single-threaded startup before GLib use.
    let (_, stderr) = unsafe { streams::isolate() }.unwrap();
    let writer = Writer::start(stderr, true);
    let sink = writer.sink.clone();
    std::panic::set_hook(Box::new(move |_| sink.report(Event::Panic)));
    if std::env::args().nth(1).is_some() {
        for n in 0..100_000 {
            writer.sink.report(Event::Dispatch(n))
        }
        writer.shutdown();
        return;
    }
    assert!(std::env::var_os("G_DBUS_DEBUG").is_none());
    glib::log_structured_array(
        glib::LogLevel::Warning,
        &[glib::LogField::new(
            glib::gstr!("MESSAGE"),
            b"PRIVATE raw native",
        )],
    );
    println!("PRIVATE native debug");
    eprintln!("PRIVATE raw error");
    // Make a real call on the disposable bus with an inherited debug request.
    let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).unwrap();
    let _ = bus.emit_signal(
        None,
        "/test/Probe",
        "test.Probe",
        "Diagnostic",
        Some(&glib::variant::ToVariant::to_variant(&("PRIVATE payload",))),
    );
    bus.flush_sync(gio::Cancellable::NONE).unwrap();
    let _ = std::panic::catch_unwind(|| panic!("PRIVATE panic"));
    for _ in 0..7 {
        writer.sink.report(Event::Failure(Fault::Media));
    }
    writer.sink.report(Event::Recovered(Fault::Media));
    writer.sink.report(Event::Retention(3));
    writer.sink.report(Event::Dispatch(1));
    writer.shutdown();
}
