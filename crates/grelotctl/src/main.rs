//! M01 build target. Never register or activate a desktop service.
#![forbid(unsafe_code)]

fn main() -> std::process::ExitCode {
    eprintln!("grelotctl: development build (M01), no commands available");
    std::process::ExitCode::FAILURE
}
