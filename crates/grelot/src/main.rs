use grelot::diagnostics;
#[path = "../../../support/streams.rs"]
mod streams;
use diagnostics::{Event, Writer};
use std::process::ExitCode;

fn main() -> ExitCode {
    // SAFETY: this is the first operation. No worker or native library is active.
    let Ok((_, stderr)) = (unsafe { streams::isolate() }) else {
        return ExitCode::FAILURE;
    };
    let writer = Writer::start(stderr, false);
    let panic_sink = writer.sink.clone();
    std::panic::set_hook(Box::new(move |_| panic_sink.report(Event::Panic)));
    let config = grelot_config::startup(grelot_config::current_config().as_deref());
    if let grelot_config::Origin::Invalid(problem) = config.origin {
        writer.sink.report(Event::ConfigFallback(problem));
    }
    // Real service ownership begins at M04.
    writer.sink.report(Event::Unavailable);
    writer.shutdown();
    ExitCode::FAILURE
}
