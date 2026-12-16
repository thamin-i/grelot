mod control;
mod send;
#[path = "../../../support/streams.rs"]
mod streams;
use grelotctl::{Category, Failure, Success, guarded};
use std::{io::Write, process::ExitCode};

fn main() -> ExitCode {
    // SAFETY: first operation in the process, before any worker or bus setup.
    let Ok((mut out, mut err)) = (unsafe { streams::isolate() }) else {
        return ExitCode::FAILURE;
    };
    let mut args = std::env::args_os().skip(1).collect::<Vec<_>>();
    if args == ["--version"] {
        return ExitCode::from(u8::from(
            writeln!(out, "grelotctl {}", env!("CARGO_PKG_VERSION")).is_err(),
        ));
    }
    let n = args.len();
    args.retain(|a| a != "--json");
    let json = n != args.len();
    let output = guarded(json, || {
        if n - args.len() > 1 {
            return Err(Failure::Local(Category::Usage));
        }
        match args.as_slice() {
            [config, validate] if config == "config" && validate == "validate" => {
                grelot_config::load(grelot_config::current_config().as_deref())
                    .map(|_| Success::Done)
                    .map_err(Failure::Config)
            }
            [command, rest @ ..] if command == "send" => send::run(rest),
            _ => control::run(&args, json, &err),
        }
    });
    ExitCode::from(output.write(&mut out, &mut err))
}
