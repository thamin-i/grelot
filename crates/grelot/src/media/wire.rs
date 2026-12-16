//! Fixed-length, little-endian decoder headers. No paths or labels cross them.
use super::{AXIS, FRAMES, Failure, IMAGE_BYTES, INPUT, PCM_BYTES, PIXELS, Result};
use std::io::{Read, Write};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ImageSpec {
    pub width: u16,
    pub height: u16,
    pub multi: bool,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    Image(ImageSpec),
    Sound,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Request {
    pub kind: Kind,
    pub bytes: u32,
}
pub struct Pixels {
    pub width: u16,
    pub height: u16,
    pub frames: Vec<(Vec<u8>, u32)>,
}
pub struct Pcm {
    pub rate: u32,
    pub channels: u8,
    pub bytes: Vec<u8>,
}
pub enum Media {
    Image(Pixels),
    Sound(Pcm),
}
const TAG: [u8; 4] = *b"GRL1";
pub(super) const READY: [u8; 8] = *b"GRL1RDY0";

pub fn canvas(w: u32, h: u32) -> Result<()> {
    if w == 0 || h == 0 || w > AXIS || h > AXIS || u64::from(w) * u64::from(h) > PIXELS {
        return Err(Failure::Limit);
    }
    Ok(())
}
pub fn scaled(w: u32, h: u32, s: ImageSpec) -> (u16, u16) {
    if w <= u32::from(s.width) && h <= u32::from(s.height) {
        return (w as u16, h as u16);
    }
    let ratio = (f64::from(s.width) / f64::from(w)).min(f64::from(s.height) / f64::from(h));
    (
        ((f64::from(w) * ratio).round().max(1.0) as u16).min(s.width),
        ((f64::from(h) * ratio).round().max(1.0) as u16).min(s.height),
    )
}

impl Request {
    pub fn encode(self) -> [u8; 14] {
        let mut bytes = [0; 14];
        bytes[..4].copy_from_slice(&TAG);
        if let Kind::Image(s) = self.kind {
            bytes[4] = 1;
            bytes[5] = u8::from(s.multi);
            bytes[6..8].copy_from_slice(&s.width.to_le_bytes());
            bytes[8..10].copy_from_slice(&s.height.to_le_bytes());
        } else {
            bytes[4] = 2;
        }
        bytes[10..].copy_from_slice(&self.bytes.to_le_bytes());
        bytes
    }
    pub fn read(source: &mut impl Read) -> Result<Self> {
        let mut header = [0; 14];
        exact(source, &mut header)?;
        if header[..4] != TAG {
            return Err(Failure::Reply);
        }
        let kind = match header[4] {
            1 if header[5] <= 1 => {
                let spec = ImageSpec {
                    width: word(&header, 6),
                    height: word(&header, 8),
                    multi: header[5] == 1,
                };
                canvas(spec.width.into(), spec.height.into())?;
                Kind::Image(spec)
            }
            2 if header[5..10] == [0; 5] => Kind::Sound,
            _ => return Err(Failure::Reply),
        };
        let bytes = dword(&header, 10);
        if bytes == 0 || bytes as usize > INPUT {
            return Err(Failure::Limit);
        }
        Ok(Self { kind, bytes })
    }
}
fn word(buf: &[u8], i: usize) -> u16 {
    u16::from_le_bytes(buf[i..i + 2].try_into().unwrap())
}
fn dword(buf: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(buf[i..i + 4].try_into().unwrap())
}
fn exact(source: &mut impl Read, dst: &mut [u8]) -> Result<()> {
    source.read_exact(dst).map_err(|_| Failure::Reply)
}
fn write(out: &mut impl Write, bytes: &[u8]) -> Result<()> {
    out.write_all(bytes).map_err(|_| Failure::Reply)
}

fn pixel_len(w: u16, h: u16, count: usize) -> Result<usize> {
    canvas(w.into(), h.into())?;
    let stride = usize::from(w) * usize::from(h) * 4;
    if count == 0 || count > FRAMES || stride.saturating_mul(count) > IMAGE_BYTES {
        return Err(Failure::Limit);
    }
    Ok(stride)
}
fn sample_len(rate: u32, channels: u8, count: u32) -> Result<usize> {
    if !(8000..=48_000).contains(&rate)
        || !matches!(channels, 1 | 2)
        || count == 0
        || count > rate * 5
    {
        return Err(Failure::Limit);
    }
    let bytes = count as usize * usize::from(channels) * 2;
    if bytes > PCM_BYTES {
        return Err(Failure::Limit);
    }
    Ok(bytes)
}
impl Media {
    pub fn read(source: &mut impl Read, kind: Kind) -> Result<Self> {
        let mut header = [0; 14];
        exact(source, &mut header)?;
        if header[..4] != TAG {
            return Err(Failure::Reply);
        }
        match (kind, header[4]) {
            (Kind::Image(spec), 1) => {
                let (w, h) = (word(&header, 6), word(&header, 8));
                let count = dword(&header, 10) as usize;
                if header[5] != 0
                    || w > spec.width
                    || h > spec.height
                    || (!spec.multi && count != 1)
                {
                    return Err(Failure::Reply);
                }
                let bytes = pixel_len(w, h, count)?;
                let mut frames = Vec::with_capacity(count);
                for _ in 0..count {
                    let mut ms = [0; 4];
                    exact(source, &mut ms)?;
                    let ms = u32::from_le_bytes(ms);
                    if !(20..=655_350).contains(&ms) {
                        return Err(Failure::Reply);
                    }
                    let mut pixels = vec![0; bytes];
                    exact(source, &mut pixels)?;
                    frames.push((pixels, ms));
                }
                Ok(Self::Image(Pixels {
                    width: w,
                    height: h,
                    frames,
                }))
            }
            (Kind::Sound, 2) => {
                let rate = dword(&header, 6);
                let channels = header[5];
                let mut bytes = vec![0; sample_len(rate, channels, dword(&header, 10))?];
                exact(source, &mut bytes)?;
                Ok(Self::Sound(Pcm {
                    rate,
                    channels,
                    bytes,
                }))
            }
            _ => Err(Failure::Reply),
        }
    }

    pub fn write(&self, out: &mut impl Write) -> Result<()> {
        match self {
            Self::Image(p) => {
                let size = pixel_len(p.width, p.height, p.frames.len())?;
                write(out, &TAG)?;
                write(out, &[1, 0])?;
                write(out, &p.width.to_le_bytes())?;
                write(out, &p.height.to_le_bytes())?;
                write(out, &(p.frames.len() as u32).to_le_bytes())?;
                for (bytes, ms) in &p.frames {
                    if bytes.len() != size {
                        return Err(Failure::Reply);
                    }
                    write(out, &ms.to_le_bytes())?;
                    write(out, bytes)?;
                }
                Ok(())
            }
            Self::Sound(p) => {
                if !matches!(p.channels, 1 | 2) {
                    return Err(Failure::Invalid);
                }
                let frames = p.bytes.len() / (usize::from(p.channels) * 2);
                if sample_len(p.rate, p.channels, frames as u32)? != p.bytes.len() {
                    return Err(Failure::Invalid);
                }
                write(out, &TAG)?;
                write(out, &[2, p.channels])?;
                write(out, &p.rate.to_le_bytes())?;
                write(out, &(frames as u32).to_le_bytes())?;
                write(out, &p.bytes)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn short_and_oversized_headers_and_replies_are_rejected() {
        let kind = Kind::Image(ImageSpec {
            width: 2048,
            height: 2048,
            multi: true,
        });
        let mut header = Request { kind, bytes: 120 }.encode();
        for n in 0..14 {
            assert!(Request::read(&mut &header[..n]).is_err());
        }
        assert_eq!(Request::read(&mut &header[..]).unwrap().kind, kind);
        header[10..].copy_from_slice(&((INPUT + 1) as u32).to_le_bytes());
        assert_eq!(Request::read(&mut &header[..]).err(), Some(Failure::Limit));
        header[5] = 0;
        header[10..].copy_from_slice(&1_u32.to_le_bytes());
        assert_eq!(
            Media::read(&mut &header[..], kind).err(),
            Some(Failure::Limit)
        );
        let p = Media::Image(Pixels {
            width: 1,
            height: 1,
            frames: vec![(vec![0, 20, 90, 255], 100)],
        });
        let mut bytes = Vec::new();
        p.write(&mut bytes).unwrap();
        assert!(Media::read(&mut &bytes[..], kind).is_ok());
        bytes[14] = 0;
        assert_eq!(
            Media::read(&mut &bytes[..], kind).err(),
            Some(Failure::Reply)
        );
    }
}
