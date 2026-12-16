use grelot::diagnostics;
#[path = "../../../support/streams.rs"]
mod streams;
use diagnostics::{Event, Writer};
use std::{io::Write, process::ExitCode};

fn main() -> ExitCode {
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--decode-media-v1")) {
        std::panic::set_hook(Box::new(|_| {}));
        return if grelot::media::decoder_child() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    // SAFETY: this is the first operation. No worker or native library is active.
    let Ok((mut stdout, stderr)) = (unsafe { streams::isolate() }) else {
        return ExitCode::FAILURE;
    };
    if std::env::args_os().skip(1).eq(["--version"]) {
        return ExitCode::from(u8::from(
            writeln!(stdout, "grelot {}", env!("CARGO_PKG_VERSION")).is_err(),
        ));
    }
    let writer = Writer::start(stderr, false);
    let panic_sink = writer.sink.clone();
    std::panic::set_hook(Box::new(move |_| panic_sink.report(Event::Panic)));
    let config = grelot_config::startup(grelot_config::current_config().as_deref());
    let valid_config = config.allows_retention_cleanup();
    if let grelot_config::Origin::Invalid(problem) = config.origin {
        writer.sink.report(Event::ConfigFallback(problem));
    }
    let success = grelot::runtime::run_with_config(
        config.candidate.settings,
        valid_config,
        writer.sink.clone(),
    );
    writer.shutdown();
    if success {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
