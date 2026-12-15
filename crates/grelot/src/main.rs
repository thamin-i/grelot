//! M01 build target. Never register or activate a desktop service.
#![forbid(unsafe_code)]

fn main() -> std::process::ExitCode {
    eprintln!("grelot: development build (M01), no commands available");
    std::process::ExitCode::FAILURE
}
