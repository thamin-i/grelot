pub mod audio;
mod codec;
pub mod files;
#[allow(unsafe_code)]
mod linux;
pub mod pool;
pub mod sources;
pub mod wire;

pub const INPUT: usize = 8 << 20;
pub const IMAGE_BYTES: usize = 8 << 20;
pub const STAGING: usize = 32 << 20;
pub const CHILDREN: usize = 2;
pub const WAITING: usize = 32;
pub const AXIS: u32 = 4096;
pub const PIXELS: u64 = 4_194_304;
pub const FRAMES: usize = 120;
pub const ANIMATED_PIXELS: u64 = 64_000_000;
pub const PCM_BYTES: usize = 2 << 20;
pub const STREAMS: usize = 4;
pub const PLAYBACK_BYTES: usize = 8 << 20;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Failure {
    Local,
    Invalid,
    Limit,
    Setup,
    Timeout,
    Reply,
    Cancelled,
}
pub type Result<T> = std::result::Result<T, Failure>;

pub fn decoder_child() -> bool {
    if std::env::vars_os().next().is_some() {
        return false;
    }
    if linux::confine().is_err() {
        return false;
    }
    let input = std::io::stdin().lock();
    use std::io::Write;
    let mut output = std::io::stdout().lock();
    if output
        .write_all(&wire::READY)
        .and_then(|_| output.flush())
        .is_err()
    {
        return false;
    }
    codec::serve(input, output).is_ok()
}
