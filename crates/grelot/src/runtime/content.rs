//! Validated live text and a separate, content-only persistence projection.
use std::{ops::Range, path::Path, sync::Arc};
use url::Url;

pub const MAX_BODY: usize = 64 * 1024;
const MAX_NODES: u32 = 4096;
const MAX_DEPTH: usize = 32;
const MAX_ATTRIBUTES: usize = 16;
const MAX_DESTINATIONS: usize = 256;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Format {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    pub range: Range<usize>,
    pub format: Format,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub range: Range<usize>,
    pub url: Option<Url>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Inline {
    pub range: Range<usize>,
    pub source: Option<MediaSource>,
    pub alt: String,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MediaSource {
    Local(std::path::PathBuf),
    Theme(String),
}

/// Local resources are only described here. The decoder owns opening and validation.
pub fn local_image(input: &str, theme_allowed: bool) -> Option<MediaSource> {
    if input.is_empty() || input.contains('\0') {
        return None;
    }
    if Path::new(input).is_absolute() && !input.starts_with("//") {
        return Some(MediaSource::Local(input.into()));
    }
    if let Ok(url) = Url::parse(input) {
        return (url.scheme() == "file"
            && url.host_str().is_none_or(|h| h == "localhost")
            && url.query().is_none()
            && url.fragment().is_none())
        .then(|| url.to_file_path().ok().map(MediaSource::Local))
        .flatten();
    }
    (theme_allowed && !input.contains(['/', '\\', ':']) && !matches!(input, "." | ".."))
        .then(|| MediaSource::Theme(input.into()))
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Content {
    pub text: String,
    pub spans: Vec<Span>,
    pub links: Vec<Link>,
    pub images: Vec<Inline>,
    pub saved_body: String,
    pub inert: bool,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Slot {
    Main,
    Inline(usize),
    Action(usize),
}
#[derive(Clone, Debug)]
pub struct Frame {
    pub width: u16,
    pub height: u16,
    /// Straight RGBA in row-major order. Alpha is converted for Cairo on the UI.
    pub rgba: Arc<[u8]>,
}
impl Frame {
    pub fn valid(&self) -> bool {
        self.width > 0
            && self.height > 0
            && usize::from(self.width) * usize::from(self.height) * 4 == self.rgba.len()
    }
    pub fn fit(&self, w: i32, h: i32) -> (i32, i32) {
        let scale = (f64::from(w) / f64::from(self.width))
            .min(f64::from(h) / f64::from(self.height))
            .min(1.0);
        (
            (f64::from(self.width) * scale).round().max(1.0) as i32,
            (f64::from(self.height) * scale).round().max(1.0) as i32,
        )
    }
}
/// All frames for one slot use the first frame's logical dimensions.
#[derive(Clone, Debug)]
pub struct Sequence(pub Vec<(Frame, u32)>);

impl From<Frame> for Sequence {
    fn from(frame: Frame) -> Self {
        Self(vec![(frame, 0)])
    }
}
impl Sequence {
    pub fn first(&self) -> Option<&Frame> {
        self.0
            .first()
            .map(|(frame, _)| frame)
            .filter(|frame| frame.valid())
    }
    /// The delay is measured from the first presentation, independent of
    /// toast motion. A late wake samples the current frame directly.
    pub fn sample(&self, elapsed: u64, multi: bool) -> Option<(usize, &Frame, Option<u64>)> {
        let first = self.first()?;
        if !multi || self.0.len() < 2 {
            return Some((0, first, None));
        }
        let length = self.0.iter().fold(0_u64, |sum, (_, ms)| {
            sum.saturating_add(u64::from((*ms).max(20)))
        });
        let phase = elapsed % length;
        let mut end = 0_u64;
        for (index, (frame, ms)) in self.0.iter().enumerate() {
            end = end.saturating_add(u64::from((*ms).max(20)));
            if phase < end {
                let frame = if frame.width == first.width
                    && frame.height == first.height
                    && frame.valid()
                {
                    frame
                } else {
                    first
                };
                return Some((index, frame, Some(elapsed.saturating_add(end - phase))));
            }
        }
        Some((0, first, None))
    }
}

/// These slots are transferred only for their current notification revision.
/// Missing or refused slots use the renderable alternative text or label.
pub type Frames = std::collections::BTreeMap<Slot, Sequence>;

pub fn prefix(s: &str, bytes: usize) -> &str {
    let mut end = s.len().min(bytes);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}
pub fn web(s: &str) -> Option<Url> {
    // Require a genuine absolute web URL, including its authority delimiter.
    let scheme = s.split_once("://")?.0;
    if !(scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http"))
        || s.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return None;
    }
    let url = Url::parse(s).ok()?;
    url.host_str().filter(|h| !h.is_empty())?;
    Some(url)
}
pub fn permitted(url: &Url, schemes: &[String]) -> bool {
    matches!(url.scheme(), "http" | "https")
        && url.has_host()
        && schemes.iter().any(|s| s == url.scheme())
}

pub fn parse(input: &str, truncated: bool, detect: bool) -> Content {
    let fallback = || Content {
        text: prefix(input, MAX_BODY).replace('\0', "�"),
        inert: true,
        ..Content::default()
    };
    if truncated || input.len() > MAX_BODY || input.contains('\0') {
        return fallback();
    }
    let markup = input
        .as_bytes()
        .windows(2)
        .any(|w| w[0] == b'<' && (w[1].is_ascii_alphabetic() || b"/!?".contains(&w[1])));
    let entities = ["&amp;", "&lt;", "&gt;", "&quot;", "&apos;", "&#"]
        .iter()
        .any(|x| input.contains(x));
    let mut body = if markup || entities {
        let wrapped = format!("<grelot>{input}</grelot>");
        let options = roxmltree::ParsingOptions {
            allow_dtd: false,
            nodes_limit: MAX_NODES,
            ..Default::default()
        };
        let Ok(tree) = roxmltree::Document::parse_with_options(&wrapped, options) else {
            return fallback();
        };
        let mut content = Content::default();
        for child in tree.root_element().children() {
            if convert(child, &mut content, Format::default(), false, false, 0).is_none() {
                return fallback();
            }
        }
        content.saved_body = content.text.clone();
        content
    } else {
        Content {
            text: input.into(),
            saved_body: input.into(),
            ..Content::default()
        }
    };
    if detect && append_detected(&mut body).is_none() {
        return fallback();
    }
    body.links.sort_by_key(|l| l.range.start);
    body
}

fn convert(
    node: roxmltree::Node<'_, '_>,
    body: &mut Content,
    mut style: Format,
    anchor: bool,
    inert: bool,
    depth: usize,
) -> Option<()> {
    if depth > MAX_DEPTH || node.attributes().len() > MAX_ATTRIBUTES || body.text.len() > MAX_BODY {
        return None;
    }
    if node.is_pi() {
        return None;
    }
    if node.is_text() {
        let start = body.text.len();
        body.text.push_str(node.text()?);
        if style != Format::default() {
            body.spans.push(Span {
                range: start..body.text.len(),
                format: style,
            });
        }
        if inert {
            body.links.push(Link {
                range: start..body.text.len(),
                url: None,
            });
        }
        return Some(());
    }
    if !node.is_element() {
        return Some(());
    }
    let tag = if node.tag_name().namespace().is_none() {
        node.tag_name().name()
    } else {
        ""
    };
    let begin = body.text.len();
    let starts_link = !anchor && !inert && tag == "a";
    let inert = inert || matches!(tag, "script" | "style");
    match tag {
        "b" if !inert => style.bold = true,
        "i" if !inert => style.italic = true,
        "u" if !inert => style.underline = true,
        "img" if !inert => {
            if body.images.len() >= MAX_DESTINATIONS || node.children().next().is_some() {
                return None;
            }
            let alt = node.attribute("alt").unwrap_or("").to_string();
            body.text.push_str(&alt);
            let source = node.attribute("src").and_then(|s| local_image(s, false));
            body.images.push(Inline {
                range: begin..body.text.len(),
                source,
                alt,
            });
            return Some(());
        }
        _ => {}
    }
    for child in node.children() {
        convert(child, body, style, anchor || starts_link, inert, depth + 1)?;
    }
    if starts_link && begin < body.text.len() {
        if body.links.len() >= MAX_DESTINATIONS {
            return None;
        }
        let url = node.attribute("href").and_then(web);
        body.links.push(Link {
            range: begin..body.text.len(),
            url,
        });
    }
    Some(())
}

fn append_detected(body: &mut Content) -> Option<()> {
    let mut pos = 0;
    while let Some(offset) = body.text[pos..].find(['h', 'H']) {
        let start = pos + offset;
        pos = start + 1;
        let rest = &body.text[start..];
        if !["https://", "http://"].iter().any(|s| {
            rest.get(..s.len())
                .is_some_and(|p| p.eq_ignore_ascii_case(s))
        }) {
            continue;
        }
        if body.text[..start]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '@' | '/' | '='))
        {
            continue;
        }
        let end = rest
            .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\''))
            .unwrap_or(rest.len());
        let mut dest = rest[..end].trim_end_matches(['.', ',', ';', ':', '!', '?']);
        while let Some(c) = dest.chars().next_back() {
            let open = match c {
                ')' => '(',
                ']' => '[',
                '}' => '{',
                _ => break,
            };
            if dest.matches(c).count() <= dest.matches(open).count() {
                break;
            }
            dest = &dest[..dest.len() - 1];
        }
        let end = start + dest.len();
        if body
            .links
            .iter()
            .any(|l| l.range.start < end && start < l.range.end)
            || body
                .images
                .iter()
                .any(|l| l.range.start < end && start < l.range.end)
        {
            continue;
        }
        if let Some(url) = web(dest) {
            if body.links.len() >= MAX_DESTINATIONS {
                return None;
            }
            body.links.push(Link {
                range: start..end,
                url: Some(url),
            });
            pos = end;
        }
    }
    Some(())
}

pub fn requires_confirmation(
    link: &Link,
    label: &str,
    complete: bool,
    mode: grelot_config::Confirmation,
) -> bool {
    use grelot_config::Confirmation::*;
    match mode {
        Always => true,
        Never => false,
        Conditional => !complete || link.url.as_ref().is_none_or(|url| url.as_str() != label),
    }
}

pub fn close_after_open(
    policy: grelot_config::OnOpen,
    resident: bool,
    actions: bool,
    links: usize,
) -> bool {
    use grelot_config::OnOpen::*;
    !resident
        && match policy {
            Keep => false,
            Dismiss => true,
            Smart => links == 1 && !actions,
        }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_markup_projection_and_link_detection() {
        let m = parse(
            r#"<b>R&amp;D <i>x</i></b><u>&#x4f;</u> <a href="https://example.test/hidden">Report</a><img src="/private/test.png" alt="Photo"/>"#,
            false,
            true,
        );
        assert_eq!(m.text, "R&D xO ReportPhoto");
        assert_eq!(m.saved_body, m.text);
        assert!(m.spans.iter().any(|s| s.format.bold && s.format.italic));
        assert!(m.spans.iter().any(|s| s.format.underline));
        assert_eq!(&m.text[m.links[0].range.clone()], "Report");
        assert_eq!(m.images[0].alt, "Photo");
        let p = parse(
            "R&D: 2 < 3 (https://example.test/a_(b)?x=1&y=2).",
            false,
            true,
        );
        assert!(p.saved_body.ends_with("2)."));
        assert_eq!(
            &p.text[p.links[0].range.clone()],
            "https://example.test/a_(b)?x=1&y=2"
        );
        assert!(parse(&p.text, false, false).links.is_empty());
        for malformed in [
            "<a href='https://example.test/'>good</a><b>",
            "<!DOCTYPE a><a/>",
            "<?xml version='1.0'?><a/>",
            "<img src='/private/file'",
            &format!("{}x{}", "<b>".repeat(40), "</b>".repeat(40)),
        ] {
            let c = parse(malformed, false, true);
            assert!(c.inert);
            assert!(c.links.is_empty() && c.images.is_empty() && c.saved_body.is_empty());
            assert_eq!(c.text, malformed);
        }
        let p = parse(
            r#"<a href="file:///private/no">https://example.test/</a><a href="https://example.test/"><img src="https://example.test/image" alt="Visible"/></a>"#,
            false,
            true,
        );
        assert!(p.links[0].url.is_none());
        assert!(p.images[0].source.is_none());
    }
    #[test]
    fn post_launch_policy_keeps_residents_and_counts_hidden_actions() {
        use grelot_config::OnOpen::*;
        for mode in [Keep, Smart, Dismiss] {
            assert!(!close_after_open(mode, true, false, 1));
            for (actions, links) in [(false, 1), (true, 1), (false, 2), (true, 2)] {
                assert_eq!(
                    close_after_open(mode, false, actions, links),
                    mode == Dismiss || mode == Smart && !actions && links == 1
                );
            }
        }
    }

    #[test]
    fn confirmation_and_source_policy() {
        let url = web("https://example.test/path").unwrap();
        let link = Link {
            range: 0..1,
            url: Some(url.clone()),
        };
        assert!(permitted(&url, &["https".into()]));
        assert!(!permitted(&url, &["http".into()]));
        assert!(!requires_confirmation(
            &link,
            url.as_str(),
            true,
            grelot_config::Confirmation::Conditional
        ));
        assert!(requires_confirmation(
            &link,
            url.as_str(),
            false,
            grelot_config::Confirmation::Conditional
        ));
        assert!(requires_confirmation(
            &link,
            "label",
            true,
            grelot_config::Confirmation::Conditional
        ));
        assert!(requires_confirmation(
            &link,
            url.as_str(),
            true,
            grelot_config::Confirmation::Always
        ));
        assert!(!requires_confirmation(
            &link,
            "label",
            false,
            grelot_config::Confirmation::Never
        ));
        for uri in [
            "http:/test",
            "file:///tmp/x",
            "https:///",
            "https://example.test/a b",
        ] {
            assert!(web(uri).is_none());
        }
        assert!(local_image("file://remote/tmp/file", false).is_none());
        assert!(local_image("file:///tmp/file", false).is_some());
        assert!(local_image("icon", true).is_some());
    }
}
