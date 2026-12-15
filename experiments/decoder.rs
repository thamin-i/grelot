//! F06. Single-job Linux child. Only synthetic fixture bytes reach this probe.
use std::io::{Cursor, Read};
use symphonia::core::{
    audio::{AudioBufferRef, Signal},
    codecs::DecoderOptions,
    formats::FormatOptions,
    io::MediaSourceStream,
    meta::MetadataOptions,
    probe::Hint,
};

#[link(name = "seccomp")]
unsafe extern "C" {
    fn seccomp_init(default: u32) -> *mut libc::c_void;
    fn seccomp_rule_add(ctx: *mut libc::c_void, action: u32, syscall: i32, count: u32, ...) -> i32;
    fn seccomp_load(ctx: *mut libc::c_void) -> i32;
    fn seccomp_release(ctx: *mut libc::c_void);
}

fn confine() {
    assert!(std::env::vars_os().next().is_none());
    // SAFETY: Linux close_range affects only this single-use, single-threaded
    // process. No owned Rust resources other than stdio exist at entry.
    unsafe {
        assert_eq!(
            libc::syscall(libc::SYS_close_range, 3_u32, u32::MAX, 0_u32),
            0
        );
    }
    for (resource, limit) in [
        (libc::RLIMIT_AS, 256 << 20),
        (libc::RLIMIT_CPU, 1),
        (libc::RLIMIT_CORE, 0),
    ] {
        let limits = libc::rlimit {
            rlim_cur: limit,
            rlim_max: limit,
        };
        // SAFETY: valid constant and initialized rlimit valid for this call.
        assert_eq!(unsafe { libc::setrlimit(resource, &limits) }, 0);
    }
    // SAFETY: no_new_privs takes only integer arguments. The filter is
    // exclusively owned here. Every rule has zero argument predicates.
    unsafe {
        assert_eq!(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0), 0);
        let filter = seccomp_init(libc::SECCOMP_RET_ERRNO | libc::EPERM as u32);
        assert!(!filter.is_null());
        for syscall in [
            libc::SYS_read,
            libc::SYS_write,
            libc::SYS_close,
            libc::SYS_exit,
            libc::SYS_exit_group,
            libc::SYS_brk,
            libc::SYS_mmap,
            libc::SYS_munmap,
            libc::SYS_mremap,
            libc::SYS_mprotect,
            libc::SYS_madvise,
            libc::SYS_futex,
            libc::SYS_rt_sigreturn,
            libc::SYS_rt_sigprocmask,
            libc::SYS_sigaltstack,
            libc::SYS_clock_gettime,
            libc::SYS_getrandom,
            libc::SYS_sched_yield,
        ] {
            assert_eq!(
                seccomp_rule_add(filter, libc::SECCOMP_RET_ALLOW, syscall as i32, 0),
                0
            );
        }
        assert_eq!(seccomp_load(filter), 0);
        seccomp_release(filter);
    }
    assert_eq!(
        std::fs::File::open("/dev/null").unwrap_err().raw_os_error(),
        Some(libc::EPERM)
    );
    assert_eq!(
        std::net::UdpSocket::bind("127.0.0.1:0")
            .unwrap_err()
            .raw_os_error(),
        Some(libc::EPERM)
    );
    assert_eq!(
        std::process::Command::new("/bin/true")
            .status()
            .unwrap_err()
            .raw_os_error(),
        Some(libc::EPERM)
    );
}

fn audio(bytes: Vec<u8>) {
    let source = MediaSourceStream::new(Box::new(Cursor::new(bytes)), Default::default());
    let mut format = symphonia::default::get_probe()
        .format(
            &Hint::new(),
            source,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .unwrap()
        .format;
    let track = format.default_track().unwrap();
    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .unwrap();
    let packet = format.next_packet().unwrap();
    let pcm = decoder.decode(&packet).unwrap();
    assert_eq!(pcm.spec().rate, 8000);
    assert_eq!(pcm.spec().channels.count(), 1);
    assert_eq!(pcm.frames(), 80);
    let AudioBufferRef::S16(samples) = pcm else {
        panic!("PCM type")
    };
    assert!(samples.chan(0).iter().all(|&sample| sample == 321));
    println!("wav 80 321");
}
fn main() {
    std::panic::set_hook(Box::new(|_| eprintln!("fixture rejected")));
    confine();
    const MAX: u64 = 8 << 20;
    let mut bytes = Vec::new();
    std::io::stdin()
        .take(MAX + 1)
        .read_to_end(&mut bytes)
        .unwrap();
    assert!(bytes.len() as u64 <= MAX);
    if bytes.starts_with(b"RIFF") {
        audio(bytes);
    } else if bytes.starts_with(b"<svg") {
        let options = resvg::usvg::Options::default();
        let tree = resvg::usvg::Tree::from_data(&bytes, &options).unwrap();
        assert_eq!(tree.size().to_int_size().width(), 2);
        let mut pixels = resvg::tiny_skia::Pixmap::new(2, 1).unwrap();
        resvg::render(
            &tree,
            resvg::tiny_skia::Transform::identity(),
            &mut pixels.as_mut(),
        );
        assert_eq!(pixels.data(), [255, 0, 0, 255, 255, 0, 0, 255]);
        println!("svg 2 1");
    } else {
        let mut reader = image::ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .unwrap();
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(4096);
        limits.max_image_height = Some(4096);
        limits.max_alloc = Some(16 << 20);
        reader.limits(limits);
        let pixels = reader.decode().unwrap().into_rgba8();
        assert_eq!(pixels.dimensions(), (2, 1));
        assert_eq!(pixels.as_raw(), &[255, 0, 0, 255, 255, 0, 0, 255]);
        println!("raster 2 1");
    }
}
