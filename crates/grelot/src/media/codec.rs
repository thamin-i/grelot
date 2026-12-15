//! Encoded media is decoded only from the confined child entry point.
use super::{ANIMATED_PIXELS, AXIS, FRAMES, Failure, IMAGE_BYTES, PCM_BYTES, Result, wire::*};
use image::{AnimationDecoder, ImageDecoder, ImageFormat, ImageReader, RgbaImage};
use std::io::{BufReader, Cursor, Read, Write};

pub fn serve(mut input: impl Read, mut output: impl Write) -> Result<()> {
    let request = Request::read(&mut input)?;
    let mut bytes = vec![0; request.bytes as usize];
    input.read_exact(&mut bytes).map_err(|_| Failure::Invalid)?;
    if input.read(&mut [0]).map_err(|_| Failure::Invalid)? != 0 {
        return Err(Failure::Invalid);
    }
    let media = match request.kind {
        Kind::Image(spec) => Media::Image(decode_image(&bytes, spec)?),
        Kind::Sound => Media::Sound(audio(bytes)?),
    };
    media.write(&mut output)?;
    output.flush().map_err(|_| Failure::Reply)
}

fn resized(img: RgbaImage, w: u16, h: u16) -> Vec<u8> {
    let (source_w, source_h) = (img.width() as usize, img.height() as usize);
    let (w, h) = (usize::from(w), usize::from(h));
    if (source_w, source_h) == (w, h) {
        return img.into_raw();
    }
    let source = img.as_raw();
    let mut result = Vec::with_capacity(w * h * 4);
    let columns: Vec<_> = (0..w)
        .map(|x| (2 * x + 1) * source_w / (2 * w) * 4)
        .collect();
    for y in 0..h {
        let row = (2 * y + 1) * source_h / (2 * h) * source_w * 4;
        for column in &columns {
            let at = row + column;
            result.extend_from_slice(&source[at..at + 4]);
        }
    }
    result
}

fn limits() -> image::Limits {
    let mut v = image::Limits::default();
    v.max_image_width = Some(AXIS);
    v.max_image_height = Some(AXIS);
    v.max_alloc = Some(32 << 20);
    v
}
fn decode_image(bytes: &[u8], spec: ImageSpec) -> Result<Pixels> {
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return gif(bytes, spec);
    }
    if matches!(
        bytes.iter().copied().find(|b| !b.is_ascii_whitespace()),
        Some(b'<')
    ) || bytes.starts_with(b"\xef\xbb\xbf")
    {
        return svg(bytes, spec);
    }
    let format = image::guess_format(bytes).map_err(|_| Failure::Invalid)?;
    if !matches!(format, ImageFormat::Png | ImageFormat::Jpeg) {
        return Err(Failure::Invalid);
    }
    let reader = || ImageReader::with_format(Cursor::new(bytes), format);
    let mut info = reader();
    info.limits(limits());
    let (w, h) = info.into_dimensions().map_err(|_| Failure::Invalid)?;
    canvas(w, h)?;
    let (w, h) = scaled(w, h, spec);
    if usize::from(w) * usize::from(h) * 4 > IMAGE_BYTES {
        return Err(Failure::Limit);
    }
    let mut input = reader();
    input.limits(limits());
    let img = input.decode().map_err(|_| Failure::Invalid)?.into_rgba8();
    Ok(Pixels {
        width: w,
        height: h,
        frames: vec![(resized(img, w, h), 100)],
    })
}

struct GifInfo {
    w: u16,
    h: u16,
    delays: Vec<u32>,
}
fn inspect_gif(bytes: &[u8]) -> Result<GifInfo> {
    fn take<'a>(bytes: &mut &'a [u8], n: usize) -> Result<&'a [u8]> {
        let (chunk, remainder) = bytes.split_at_checked(n).ok_or(Failure::Invalid)?;
        *bytes = remainder;
        Ok(chunk)
    }
    fn skip(bytes: &mut &[u8]) -> Result<()> {
        loop {
            let len = take(bytes, 1)?[0];
            if len == 0 {
                return Ok(());
            }
            take(bytes, len.into())?;
        }
    }
    fn table(bytes: &mut &[u8], flags: u8) -> Result<()> {
        if flags & 0x80 != 0 {
            take(bytes, 3 * (2_usize << (flags & 7)))?;
        }
        Ok(())
    }
    fn word(bytes: &[u8], index: usize) -> u16 {
        u16::from_le_bytes([bytes[index], bytes[index + 1]])
    }
    let mut bytes = bytes.get(6..).ok_or(Failure::Invalid)?;
    let header = take(&mut bytes, 7)?;
    let (w, h) = (word(header, 0), word(header, 2));
    canvas(w.into(), h.into())?;
    table(&mut bytes, header[4])?;
    let mut delays = Vec::new();
    let mut delay = None;
    loop {
        match take(&mut bytes, 1)?[0] {
            0x3b if !delays.is_empty() => return Ok(GifInfo { w, h, delays }),
            0x21 => match take(&mut bytes, 1)?[0] {
                0xf9 => {
                    let body = take(&mut bytes, 6)?;
                    if body[0] != 4 || body[5] != 0 {
                        return Err(Failure::Invalid);
                    }
                    delay = Some(u32::from(word(body, 2)) * 10);
                }
                1 => {
                    skip(&mut bytes)?;
                    delay = None;
                }
                _ => skip(&mut bytes)?,
            },
            0x2c => {
                let rect = take(&mut bytes, 9)?;
                let (x, y, width, height) =
                    (word(rect, 0), word(rect, 2), word(rect, 4), word(rect, 6));
                if width == 0
                    || height == 0
                    || u32::from(x) + u32::from(width) > w.into()
                    || u32::from(y) + u32::from(height) > h.into()
                {
                    return Err(Failure::Invalid);
                }
                if delays.len() == FRAMES
                    || (delays.len() + 1) as u64 * u64::from(w) * u64::from(h) > ANIMATED_PIXELS
                {
                    return Err(Failure::Limit);
                }
                table(&mut bytes, rect[8])?;
                take(&mut bytes, 1)?;
                skip(&mut bytes)?;
                delays.push(delay.take().unwrap_or(100).max(20));
            }
            _ => return Err(Failure::Invalid),
        }
    }
}
fn gif(bytes: &[u8], spec: ImageSpec) -> Result<Pixels> {
    let info = inspect_gif(bytes)?;
    let (w, h) = scaled(info.w.into(), info.h.into(), spec);
    let count = if spec.multi { info.delays.len() } else { 1 };
    if usize::from(w) * usize::from(h) * 4 * count > IMAGE_BYTES {
        return Err(Failure::Limit);
    }
    let mut decoder = image::codecs::gif::GifDecoder::new(BufReader::new(Cursor::new(bytes)))
        .map_err(|_| Failure::Invalid)?;
    decoder.set_limits(limits()).map_err(|_| Failure::Limit)?;
    let mut decoded = decoder.into_frames();
    let mut frames = Vec::with_capacity(count);
    for delay in info.delays.into_iter().take(count) {
        let frame = decoded
            .next()
            .ok_or(Failure::Invalid)?
            .map_err(|_| Failure::Invalid)?;
        let img = frame.into_buffer();
        if img.dimensions() != (info.w.into(), info.h.into()) {
            return Err(Failure::Invalid);
        }
        frames.push((resized(img, w, h), delay));
    }
    if spec.multi && decoded.next().is_some() {
        return Err(Failure::Invalid);
    }
    Ok(Pixels {
        width: w,
        height: h,
        frames,
    })
}

fn svg(bytes: &[u8], spec: ImageSpec) -> Result<Pixels> {
    let text = std::str::from_utf8(bytes).map_err(|_| Failure::Invalid)?;
    let parsed = roxmltree::Document::parse_with_options(
        text,
        roxmltree::ParsingOptions {
            allow_dtd: false,
            nodes_limit: 65_536,
            ..Default::default()
        },
    )
    .map_err(|_| Failure::Invalid)?;
    if parsed.root_element().tag_name().name() != "svg" {
        return Err(Failure::Invalid);
    }
    for node in parsed.descendants() {
        // Count the private document root separately from SVG nesting.
        if node.ancestors().filter(|n| n.is_element()).take(65).count() > 64 || node.is_pi() {
            return Err(Failure::Limit);
        }
        if !node.is_element() {
            continue;
        }
        let name = node.tag_name().name();
        if matches!(name, "script" | "foreignObject" | "image" | "feImage") {
            return Err(Failure::Invalid);
        }
        if name == "style" {
            for text in node.children().filter_map(|n| n.text()) {
                css(text)?;
            }
        }
        for attribute in node.attributes() {
            let val = attribute.value();
            if matches!(attribute.name(), "href" | "src") && !val.starts_with('#') {
                return Err(Failure::Invalid);
            }
            css(val)?;
        }
    }
    drop(parsed);
    let opt = resvg::usvg::Options {
        image_href_resolver: resvg::usvg::ImageHrefResolver {
            resolve_data: Box::new(|_, _, _| None),
            resolve_string: Box::new(|_, _| None),
        },
        ..Default::default()
    };
    let tree = resvg::usvg::Tree::from_data(bytes, &opt).map_err(|_| Failure::Invalid)?;
    let size = tree.size();
    let (sw, sh) = (size.width(), size.height());
    if !sw.is_finite()
        || !sh.is_finite()
        || sw <= 0.0
        || sh <= 0.0
        || sw > AXIS as f32
        || sh > AXIS as f32
    {
        return Err(Failure::Limit);
    }
    let (sw, sh) = (sw.ceil() as u32, sh.ceil() as u32);
    canvas(sw, sh)?;
    let (w, h) = scaled(sw, sh, spec);
    if usize::from(w) * usize::from(h) * 4 > IMAGE_BYTES {
        return Err(Failure::Limit);
    }
    let mut pixmap = resvg::tiny_skia::Pixmap::new(w.into(), h.into()).ok_or(Failure::Limit)?;
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(
            f32::from(w) / size.width(),
            f32::from(h) / size.height(),
        ),
        &mut pixmap.as_mut(),
    );
    let mut pixels = pixmap.take();
    for p in pixels.chunks_exact_mut(4) {
        let alpha = u32::from(p[3]);
        if alpha > 0 {
            for c in &mut p[..3] {
                *c = ((u32::from(*c) * 255 + alpha / 2) / alpha).min(255) as u8;
            }
        }
    }
    Ok(Pixels {
        width: w,
        height: h,
        frames: vec![(pixels, 100)],
    })
}
fn css(value: &str) -> Result<()> {
    if value.contains('\\') {
        return Err(Failure::Invalid);
    }
    let folded = value.to_ascii_lowercase();
    if folded.contains("@import") {
        return Err(Failure::Invalid);
    }
    for (offset, _) in folded.match_indices("url(") {
        let (url, _) = value[offset + 4..]
            .split_once(')')
            .ok_or(Failure::Invalid)?;
        if !url.trim().trim_matches(['\'', '"']).starts_with('#') {
            return Err(Failure::Invalid);
        }
    }
    Ok(())
}

fn inspect_ogg(mut data: &[u8]) -> Result<()> {
    let mut eos = false;
    let mut serial = None;
    while !data.is_empty() {
        let header = data.get(..27).ok_or(Failure::Invalid)?;
        if &header[..5] != b"OggS\0" || eos {
            return Err(Failure::Invalid);
        }
        let current: &[u8] = &header[14..18];
        if serial.is_some_and(|s| s != current) {
            return Err(Failure::Invalid);
        }
        serial = Some(current);
        eos = header[5] & 4 != 0;
        let size = 27 + usize::from(header[26]);
        let lacing = data.get(27..size).ok_or(Failure::Invalid)?;
        let payload = lacing.iter().map(|n| usize::from(*n)).sum::<usize>();
        data = data.get(size + payload..).ok_or(Failure::Invalid)?;
    }
    if !eos {
        return Err(Failure::Invalid);
    }
    Ok(())
}
fn audio(bytes: Vec<u8>) -> Result<Pcm> {
    use symphonia::core::{
        audio::SampleBuffer,
        codecs::{CODEC_TYPE_VORBIS, DecoderOptions},
        errors::Error,
        formats::FormatOptions,
        io::MediaSourceStream,
        meta::MetadataOptions,
        probe::Hint,
    };
    let ogg = bytes.starts_with(b"OggS");
    if ogg {
        inspect_ogg(&bytes)?;
    } else {
        let header = bytes.get(..12).ok_or(Failure::Invalid)?;
        let length = u32::from_le_bytes(header[4..8].try_into().unwrap()) as usize;
        if &header[..4] != b"RIFF"
            || &header[8..] != b"WAVE"
            || length.saturating_add(8) > bytes.len()
        {
            return Err(Failure::Invalid);
        }
    }
    let source = MediaSourceStream::new(Box::new(Cursor::new(bytes)), Default::default());
    let mut input = symphonia::default::get_probe()
        .format(
            &Hint::new(),
            source,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .map_err(|_| Failure::Invalid)?
        .format;
    let track = input.default_track().ok_or(Failure::Invalid)?;
    if ogg && track.codec_params.codec != CODEC_TYPE_VORBIS {
        return Err(Failure::Invalid);
    }
    let id = track.id;
    let rate = track.codec_params.sample_rate.ok_or(Failure::Invalid)?;
    let channels = track.codec_params.channels.ok_or(Failure::Invalid)?.count();
    if !(8000..=48_000).contains(&rate) || !matches!(channels, 1 | 2) {
        return Err(Failure::Limit);
    }
    if track
        .codec_params
        .n_frames
        .is_some_and(|frames| frames > u64::from(rate) * 5)
    {
        return Err(Failure::Limit);
    }
    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .map_err(|_| Failure::Invalid)?;
    let mut pcm = Vec::new();
    let max = (rate as usize * 5 * channels * 2).min(PCM_BYTES);
    loop {
        let packet = match input.next_packet() {
            Ok(packet) => packet,
            Err(Error::IoError(err)) if err.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(_) => return Err(Failure::Invalid),
        };
        if packet.track_id() != id {
            continue;
        }
        let decoded = decoder.decode(&packet).map_err(|_| Failure::Invalid)?;
        if decoded.spec().rate != rate || decoded.spec().channels.count() != channels {
            return Err(Failure::Invalid);
        }
        if decoded.frames() == 0 {
            continue;
        }
        let incoming = decoded.frames().saturating_mul(channels).saturating_mul(2);
        if pcm.len().saturating_add(incoming) > max {
            return Err(Failure::Limit);
        }
        let mut samples = SampleBuffer::<i16>::new(decoded.frames() as u64, *decoded.spec());
        samples.copy_interleaved_ref(decoded);
        pcm.extend(
            samples
                .samples()
                .iter()
                .flat_map(|sample| sample.to_le_bytes()),
        );
    }
    if pcm.is_empty() {
        return Err(Failure::Invalid);
    }
    Ok(Pcm {
        rate,
        channels: channels as u8,
        bytes: pcm,
    })
}
