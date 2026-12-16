use super::{
    Toast,
    content::{self, Content, Frame, Frames, Slot},
    geometry::Rect,
};
use grelot_config::{Settings, Style};
use grelot_core::Urgency;
use pangocairo::{functions, pango};
use std::ops::Range;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const MAX_WORD_WRAP_BYTES: usize = 4 * 1024;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Target {
    Body,
    Dismiss,
    Expand,
    More,
    Action(usize),
    Link(usize),
    Inert,
    Open,
    Copy,
    Cancel,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Interaction {
    pub expanded: bool,
    pub scroll: i32,
    pub menu: bool,
    pub all_actions: bool,
    pub keyboard: Option<Target>,
    pub menu_offset: usize,
    pub prompt: Option<usize>,
    pub prompt_scroll: i32,
    pub preview: Option<usize>,
}
#[derive(Clone)]
struct Control {
    rect: Rect,
    label: String,
    target: Target,
}

pub struct Prepared {
    pub w: i32,
    pub h: i32,
    pub radius: i32,
    pub clipped: bool,
    pub scroll_limit: i32,
    pub prompt_limit: i32,
    pub visible_menu: usize,
    app: pango::Layout,
    app_rect: Rect,
    title: pango::Layout,
    body: pango::Layout,
    body_area: Rect,
    body_y: i32,
    flows: Vec<(usize, Range<usize>)>,
    images: Vec<(usize, Range<usize>, Frame)>,
    image_ranges: Vec<Range<usize>>,
    main: Option<(Rect, Frame)>,
    scroll: i32,
    progress: Option<(Rect, Rect)>,
    overlay: Option<(Rect, pango::Layout, i32)>,
    controls: Vec<Control>,
    keyboard: Option<Target>,
}

impl Prepared {
    pub fn release_media(&mut self) {
        self.images.clear();
        self.main = None;
    }
}

pub fn style(s: &Settings, urgency: Urgency) -> &Style {
    match urgency {
        Urgency::Low => &s.theme.low,
        Urgency::Normal => &s.theme.normal,
        Urgency::Critical => &s.theme.critical,
    }
}
fn color(s: &str) -> (f64, f64, f64) {
    let rgb = u32::from_str_radix(s.trim_start_matches('#'), 16).unwrap_or(0);
    (
        ((rgb >> 16) & 255) as f64 / 255.0,
        ((rgb >> 8) & 255) as f64 / 255.0,
        (rgb & 255) as f64 / 255.0,
    )
}
fn source(c: &cairo::Context, s: &str) {
    let (r, g, b) = color(s);
    c.set_source_rgb(r, g, b);
}
fn rect(c: &cairo::Context, r: Rect) {
    c.rectangle(r.x.into(), r.y.into(), r.w.into(), r.h.into());
}
fn against(c: &cairo::Context, region: Rect) {
    c.rectangle(
        region.x.into(),
        region.y.into(),
        region.w.max(0).into(),
        region.h.max(0).into(),
    );
    c.clip();
}
fn number(value: u64, cap: i32) -> i32 {
    value.min(cap.max(0) as u64) as i32
}
fn radius_path(c: &cairo::Context, r: Rect, rad: i32) {
    // Pango painting leaves a current drawing point. A separate path keeps
    // Cairo from connecting the first arc to that point.
    c.new_path();
    let rad = rad.max(0).min(r.w / 2).min(r.h / 2);
    if rad == 0 {
        rect(c, r);
        return;
    }
    let v = f64::from(rad);
    let angle = std::f64::consts::FRAC_PI_2;
    for (i, (x, y)) in [
        (r.right() - rad, r.y + rad),
        (r.right() - rad, r.bottom() - rad),
        (r.x + rad, r.bottom() - rad),
        (r.x + rad, r.y + rad),
    ]
    .into_iter()
    .enumerate()
    {
        c.arc(
            x.into(),
            y.into(),
            v,
            (i as f64 - 1.0) * angle,
            i as f64 * angle,
        );
    }
    c.close_path();
}
fn label(
    c: &cairo::Context,
    text: &str,
    style: &Style,
    width: i32,
    bold: bool,
    lines: Option<i32>,
) -> pango::Layout {
    let l = functions::create_layout(c);
    let mut font = pango::FontDescription::from_string(&style.font);
    if bold {
        font.set_weight(pango::Weight::Bold);
    }
    l.set_font_description(Some(&font));
    l.set_text(text);
    if width > 0 {
        l.set_width(width * pango::SCALE);
        // WordChar can repeatedly search the same long run before falling
        // back to a grapheme break. Keep layout work bounded without changing
        // the text or the byte ranges used for links and inline images.
        let wrap = if text.len() > MAX_WORD_WRAP_BYTES
            && text
                .split_whitespace()
                .any(|word| word.len() > MAX_WORD_WRAP_BYTES)
        {
            pango::WrapMode::Char
        } else {
            pango::WrapMode::WordChar
        };
        l.set_wrap(wrap);
        if let Some(lines) = lines {
            l.set_height(-lines);
            l.set_ellipsize(pango::EllipsizeMode::End);
        }
    }
    l
}
fn block(c: &cairo::Context, layout: &pango::Layout, x: i32, y: i32) {
    c.move_to(x.into(), y.into());
    functions::show_layout(c, layout);
}
fn line_limit(layout: &pango::Layout, count: usize) -> i32 {
    let mut iter = layout.iter();
    for _ in 1..count {
        if !iter.next_line() {
            return layout.pixel_size().1;
        }
    }
    let (_, line) = iter.line_extents();
    (line.y() + line.height() + pango::SCALE - 1) / pango::SCALE
}
fn attr(list: &pango::AttrList, attribute: impl Into<pango::Attribute>, range: Range<usize>) {
    let mut a = attribute.into();
    a.set_start_index(range.start as u32);
    a.set_end_index(range.end as u32);
    list.insert(a);
}

struct BodyRun {
    text: String,
    attributes: pango::AttrList,
    links: Vec<(usize, Range<usize>)>,
    images: Vec<(usize, Range<usize>, Frame)>,
    image_ranges: Vec<Range<usize>>,
}
fn body_content(body: &Content, frames: &Frames, width: i32, schemes: &[String]) -> BodyRun {
    let attributes = pango::AttrList::new();
    let mut text = String::new();
    let mut images = Vec::new();
    let mut replacements = Vec::new();
    let mut end = 0;
    for (index, image) in body.images.iter().enumerate() {
        let Some(frame) = frames
            .get(&Slot::Inline(index))
            .and_then(content::Sequence::first)
            .filter(|frame| image.source.is_some() && frame.valid())
        else {
            continue;
        };
        text.push_str(&body.text[end..image.range.start]);
        let start = text.len();
        text.push('￼');
        end = image.range.end;
        let (w, h) = frame.fit(width.clamp(1, 200), 100);
        let shape = pango::Rectangle::new(0, -h * pango::SCALE, w * pango::SCALE, h * pango::SCALE);
        let range = start..text.len();
        attr(
            &attributes,
            pango::AttrShape::new(&shape, &shape),
            range.clone(),
        );
        replacements.push((image.range.clone(), range.clone()));
        images.push((index, range, frame.clone()));
    }
    text.push_str(&body.text[end..]);
    let offset = |original: usize| {
        let mut delta = 0_isize;
        for (old, new) in &replacements {
            if original < old.start {
                break;
            }
            if original < old.end {
                return new.start;
            }
            delta += new.len() as isize - old.len() as isize;
        }
        original.saturating_add_signed(delta)
    };
    let translate = |range: &Range<usize>| offset(range.start)..offset(range.end);
    for span in &body.spans {
        if span.format.bold {
            attr(
                &attributes,
                pango::AttrInt::new_weight(pango::Weight::Bold),
                translate(&span.range),
            );
        }
        if span.format.italic {
            attr(
                &attributes,
                pango::AttrInt::new_style(pango::Style::Italic),
                translate(&span.range),
            );
        }
        if span.format.underline {
            attr(
                &attributes,
                pango::AttrInt::new_underline(pango::Underline::Single),
                translate(&span.range),
            );
        }
    }
    let mut links = Vec::new();
    for (index, link) in body.links.iter().enumerate() {
        let range = translate(&link.range);
        if link
            .url
            .as_ref()
            .is_some_and(|url| content::permitted(url, schemes))
        {
            attr(
                &attributes,
                pango::AttrColor::new_foreground(0x9292, 0xbfbf, 0xffff),
                range.clone(),
            );
            attr(
                &attributes,
                pango::AttrInt::new_underline(pango::Underline::Single),
                range.clone(),
            );
        }
        links.push((index, range));
    }
    BodyRun {
        text,
        attributes,
        links,
        images,
        image_ranges: body
            .images
            .iter()
            .map(|img| translate(&img.range))
            .collect(),
    }
}
fn inset(s: &Settings, style: &Style, width: i32) -> i32 {
    let accent = [&s.theme.low, &s.theme.normal, &s.theme.critical]
        .into_iter()
        .map(|t| t.accent_width)
        .max()
        .unwrap_or(0);
    number(
        s.layout
            .padding
            .saturating_add(style.border_width)
            .saturating_add(accent),
        width / 4,
    )
}

pub fn natural(c: &cairo::Context, s: &Settings, toast: &Toast, max: i32) -> i32 {
    let style = style(s, toast.urgency);
    let inset = inset(s, style, max);
    let heading = label(c, &toast.summary, style, 0, true, None)
        .pixel_size()
        .0;
    let app = label(c, &toast.app, style, 0, false, None).pixel_size().0 + 34;
    let body = label(c, &toast.content.text, style, 0, false, None)
        .pixel_size()
        .0;
    let buttons: i32 = toast
        .actions
        .iter()
        .filter(|a| a.key != "default")
        .take(s.layout.max_visible_actions as usize)
        .map(|a| {
            label(c, &a.label, style, 0, false, None)
                .pixel_size()
                .0
                .saturating_add(18)
        })
        .fold(0, i32::saturating_add);
    let icon = if toast
        .frames
        .get(&Slot::Main)
        .and_then(content::Sequence::first)
        .is_some()
    {
        number(s.layout.icon_size, max / 3) + 8
    } else {
        0
    };
    heading
        .max(app)
        .max(body)
        .max(buttons)
        .saturating_add(2 * inset + icon)
}

fn action_row(
    c: &cairo::Context,
    style: &Style,
    toast: &Toast,
    limit: usize,
    available: i32,
) -> Vec<(Target, String, i32)> {
    if !toast.connected {
        return Vec::new();
    }
    let explicit: Vec<_> = toast
        .actions
        .iter()
        .enumerate()
        .filter(|(_, a)| a.key != "default")
        .collect();
    let width = |title: &str| {
        label(c, title, style, 0, false, None)
            .pixel_size()
            .0
            .saturating_add(18)
    };
    let mut row = Vec::new();
    let mut used = 0_i32;
    for (i, (index, a)) in explicit.iter().enumerate().take(limit) {
        let w = width(&a.label);
        let trailing = if i + 1 < explicit.len() {
            width("More") + 4
        } else {
            0
        };
        if i + 1 == limit && trailing > 0
            || used.saturating_add(w).saturating_add(trailing) > available
        {
            break;
        }
        row.push((Target::Action(*index), a.label.clone(), w));
        used = used.saturating_add(w + 4);
    }
    if row.len() < explicit.len() {
        row.push((
            Target::More,
            "More".into(),
            width("More").min((available - used).max(1)),
        ));
    }
    row
}

pub fn prepare(
    c: &cairo::Context,
    s: &Settings,
    toast: &Toast,
    state: &Interaction,
    w: i32,
    available: i32,
) -> Prepared {
    let style = style(s, toast.urgency);
    let margin = inset(s, style, w);
    let inner = (w - 2 * margin).max(1);
    let hard = if state.expanded {
        s.layout.expanded_max_height
    } else {
        s.layout.max_height
    };
    let cap = number(hard, available).max(1);
    let control_h = 28;
    let show_label = style.show_urgency_label;
    let urgency = match toast.urgency {
        Urgency::Low => "Low",
        Urgency::Normal => "Normal",
        Urgency::Critical => "Critical",
    };
    let app_text = match (toast.app.is_empty(), show_label) {
        (true, true) => urgency.to_owned(),
        (false, true) => format!("{} · {urgency}", toast.app),
        _ => toast.app.clone(),
    };
    let app_rect = Rect {
        x: margin,
        y: margin,
        w: (inner - 32).max(1),
        h: control_h,
    };
    let app = label(c, &app_text, style, app_rect.w, false, Some(1));
    let main = toast
        .frames
        .get(&Slot::Main)
        .and_then(content::Sequence::first)
        .map(|frame| {
            let size = number(s.layout.icon_size, inner / 3);
            let (w, h) = frame.fit(size, size);
            (
                Rect {
                    x: margin,
                    y: margin + control_h,
                    w,
                    h,
                },
                frame.clone(),
            )
        });
    let content_x = main.as_ref().map_or(margin, |(r, _)| r.right() + 8);
    let text_width = (inner - (content_x - margin)).max(1);
    let title = label(c, &toast.summary, style, text_width, true, None);
    let title_height = if toast.summary.is_empty() {
        0
    } else {
        title.pixel_size().1 + 3
    };
    let body_run = body_content(
        &toast.content,
        &toast.frames,
        text_width,
        &s.links.allowed_schemes,
    );
    let body = label(c, &body_run.text, style, text_width, false, None);
    body.set_attributes(Some(&body_run.attributes));
    let body_height = if body_run.text.is_empty() {
        0
    } else {
        body.pixel_size().1
    };
    let total = title_height.saturating_add(body_height);
    let nominal = if state.expanded || body_height == 0 {
        total
    } else {
        title_height.saturating_add(line_limit(
            &body,
            s.layout.max_body_lines.min(4096) as usize,
        ))
    };
    let rows = action_row(
        c,
        style,
        toast,
        s.layout.max_visible_actions.min(128) as usize,
        inner,
    );
    let row_height = if rows.is_empty() { 0 } else { control_h + 4 };
    let show_progress = s.progress.enabled && toast.progress.is_some();
    let bar_height = number(s.progress.height, (cap / 5).max(1));
    let progress_height = if show_progress {
        bar_height.max(if s.progress.show_percentage { 18 } else { 0 }) + 6
    } else {
        0
    };
    let prompt_h = if state.prompt.is_some() {
        (cap / 2).clamp(34, 116)
    } else {
        0
    };
    let header = margin + control_h;
    let bottom = margin + row_height + progress_height + prompt_h;
    let body_cap = (cap - header - bottom).max(0);
    let clipped = total > body_cap || nominal < total;
    let expand_h = if clipped || state.expanded {
        control_h + 4
    } else {
        0
    };
    let content_height = nominal
        .max(main.as_ref().map_or(0, |(r, _)| r.h))
        .min((body_cap - expand_h).max(0));
    let body_area = Rect {
        x: content_x,
        y: header,
        w: text_width,
        h: content_height,
    };
    let scroll_limit = (total - content_height).max(0);
    let scroll = if state.expanded {
        state.scroll.clamp(0, scroll_limit)
    } else {
        0
    };
    let mut y = header + content_height;
    let mut controls = vec![Control {
        rect: Rect {
            x: w - margin - 28,
            y: margin,
            w: 28,
            h: control_h,
        },
        label: "×".into(),
        target: Target::Dismiss,
    }];
    if expand_h > 0 {
        controls.push(Control {
            rect: Rect {
                x: margin,
                y,
                w: inner.min(128),
                h: control_h,
            },
            label: if state.expanded {
                "Show less"
            } else {
                "Show more"
            }
            .into(),
            target: Target::Expand,
        });
        y += expand_h;
    }
    let progress = show_progress.then(|| {
        let full = Rect {
            x: margin,
            y: y + 2,
            w: inner,
            h: progress_height - 4,
        };
        let track = Rect {
            x: full.x,
            y: full.y + (full.h - bar_height) / 2,
            w: (full.w - if s.progress.show_percentage { 46 } else { 0 }).max(1),
            h: bar_height,
        };
        y += progress_height;
        (full, track)
    });
    let mut bx = margin;
    for (target, text, width) in rows {
        controls.push(Control {
            rect: Rect {
                x: bx,
                y,
                w: width,
                h: control_h,
            },
            label: text,
            target,
        });
        bx += width + 4;
    }
    y += row_height;
    let mut overlay = None;
    let mut visible_menu = 0;
    let mut prompt_limit = 0;
    if state.menu {
        controls.retain(|control| control.target == Target::Dismiss);
        let body = Rect {
            x: margin,
            y: header,
            w: inner,
            h: (y - header).max(0),
        };
        let mut list_y = body.y;
        for (index, a) in toast
            .actions
            .iter()
            .enumerate()
            .filter(|(_, a)| state.all_actions || a.key != "default")
            .skip(state.menu_offset)
        {
            if list_y + control_h > body.bottom() {
                break;
            }
            controls.push(Control {
                rect: Rect {
                    x: margin,
                    y: list_y,
                    w: inner,
                    h: control_h,
                },
                label: a.label.clone(),
                target: Target::Action(index),
            });
            visible_menu += 1;
            list_y += control_h;
        }
        overlay = Some((body, label(c, "", style, inner, false, None), 0));
    } else if let Some(index) = state.prompt {
        if let Some(url) = toast.content.links.get(index).and_then(|l| l.url.as_ref()) {
            let label = label(c, url.as_str(), style, inner, false, None);
            let area = Rect {
                x: margin,
                y,
                w: inner,
                h: (prompt_h - control_h).max(0),
            };
            prompt_limit = (label.pixel_size().1 - area.h).max(0);
            overlay = Some((area, label, state.prompt_scroll.clamp(0, prompt_limit)));
            let by = y + prompt_h - control_h;
            for (index, (target, title)) in [
                (Target::Open, "Open"),
                (Target::Copy, "Copy URL"),
                (Target::Cancel, "Cancel"),
            ]
            .into_iter()
            .enumerate()
            {
                controls.push(Control {
                    rect: Rect {
                        x: margin + index as i32 * (inner / 3),
                        y: by,
                        w: (inner / 3 - 2).max(1),
                        h: control_h,
                    },
                    label: title.into(),
                    target,
                });
            }
            y += prompt_h;
        }
    } else if let Some(index) = state.preview {
        if let Some(url) = toast.content.links.get(index).and_then(|l| l.url.as_ref()) {
            // Draw the preview over a fixed-height strip. No layout or
            // pointer target moves when the destination appears.
            overlay = Some((
                Rect {
                    x: margin,
                    y: (y - 22).max(header),
                    w: inner,
                    h: 22,
                },
                label(c, url.as_str(), style, inner, false, Some(1)),
                0,
            ));
        }
    }
    Prepared {
        w,
        h: (y + margin).min(cap).max(1),
        radius: number(style.corner_radius, w / 2),
        clipped,
        scroll_limit,
        prompt_limit,
        visible_menu,
        app,
        app_rect,
        title,
        body,
        body_area,
        body_y: header + title_height,
        flows: body_run.links,
        images: body_run.images,
        image_ranges: body_run.image_ranges,
        main,
        scroll,
        progress,
        overlay,
        controls,
        keyboard: state.keyboard.clone(),
    }
}

impl Prepared {
    fn body_hit(&self, x: i32, y: i32) -> Option<usize> {
        if !self.body_area.contains(x, y) {
            return None;
        }
        let y = y + self.scroll - self.body_y;
        if y < 0 {
            return None;
        }
        let point = ((x - self.body_area.x) * pango::SCALE, y * pango::SCALE);
        let (inside, index, _) = self.body.xy_to_index(point.0, point.1);
        if !inside || index < 0 {
            return None;
        }
        let index = index as usize;
        let pos = self.body.index_to_pos(index as i32);
        if !pixel_rect(pos, self.body_area.x, self.body_y - self.scroll)
            .contains(x, y + self.body_y - self.scroll)
        {
            return None;
        }
        Some(index)
    }
    pub fn hit(&self, x: i32, y: i32, menu: bool, prompt: bool) -> Target {
        for ctl in self.controls.iter().rev() {
            if ctl.rect.contains(x, y) {
                if menu && !matches!(ctl.target, Target::Action(_) | Target::Dismiss) {
                    return Target::Cancel;
                }
                if prompt
                    && !matches!(
                        ctl.target,
                        Target::Open | Target::Copy | Target::Cancel | Target::Dismiss
                    )
                {
                    return Target::Cancel;
                }
                return ctl.target.clone();
            }
        }
        if menu || prompt {
            return Target::Cancel;
        }
        if let Some(index) = self.body_hit(x, y) {
            if self.image_ranges.iter().any(|r| r.contains(&index)) {
                return Target::Inert;
            }
            if let Some((link, _)) = self.flows.iter().find(|(_, r)| r.contains(&index)) {
                return Target::Link(*link);
            }
        }
        Target::Body
    }

    pub fn fully_visible(&self, index: usize) -> bool {
        let Some((_, range)) = self.flows.iter().find(|(i, _)| *i == index) else {
            return false;
        };
        if range.is_empty()
            || self
                .image_ranges
                .iter()
                .any(|img| img.start < range.end && range.start < img.end)
        {
            return false;
        }
        let text = self.body.text();
        let Some(label) = text.get(range.clone()) else {
            return false;
        };
        label.char_indices().all(|(byte, _)| {
            let p = pixel_rect(
                self.body.index_to_pos((range.start + byte) as i32),
                self.body_area.x,
                self.body_y - self.scroll,
            );
            p.x >= self.body_area.x
                && p.right() <= self.body_area.right()
                && p.y >= self.body_area.y
                && p.bottom() <= self.body_area.bottom()
        })
    }

    pub fn control_targets(&self) -> impl Iterator<Item = Target> + '_ {
        self.controls.iter().map(|control| control.target.clone())
    }
    pub fn control_label(&self, target: &Target) -> Option<&str> {
        self.controls
            .iter()
            .find(|c| &c.target == target)
            .map(|c| match c.target {
                Target::Dismiss => "Dismiss notification",
                _ => c.label.as_str(),
            })
    }
    pub fn scroll_to_link(&self, index: usize) -> Option<i32> {
        let (_, range) = self.flows.iter().find(|(i, _)| *i == index)?;
        let area = pixel_rect(
            self.body.index_to_pos(range.start as i32),
            self.body_area.x,
            self.body_y,
        );
        let top = self.body_area.y + self.scroll;
        let bottom = self.body_area.bottom() + self.scroll;
        Some(
            if area.y < top {
                area.y - self.body_area.y
            } else if area.bottom() > bottom {
                area.bottom() - self.body_area.bottom()
            } else {
                self.scroll
            }
            .clamp(0, self.scroll_limit),
        )
    }

    pub fn render(
        &self,
        s: &Settings,
        toast: &Toast,
        progress: f64,
        rounded: bool,
        elapsed: u64,
    ) -> Result<Vec<u8>> {
        let mut surface = cairo::ImageSurface::create(cairo::Format::Rgb24, self.w, self.h)?;
        {
            let c = cairo::Context::new(&surface)?;
            let style = style(s, toast.urgency);
            let area = Rect {
                x: 0,
                y: 0,
                w: self.w,
                h: self.h,
            };
            radius_path(&c, area, if rounded { self.radius } else { 0 });
            c.clip();
            source(&c, &style.background);
            c.paint()?;
            if style.border_width > 0 {
                source(&c, &style.border);
                c.set_line_width((style.border_width.min(16) * 2) as f64);
                radius_path(&c, area, if rounded { self.radius } else { 0 });
                c.stroke()?;
            }
            source(&c, &style.accent);
            rect(
                &c,
                Rect {
                    x: 0,
                    y: 0,
                    w: number(style.accent_width, self.w / 3),
                    h: self.h,
                },
            );
            c.fill()?;
            source(&c, &style.text);
            block(&c, &self.app, self.app_rect.x, self.app_rect.y);
            let multi = s.behavior.icon_mode == grelot_config::IconMode::Multi;
            let sample = |slot| {
                toast
                    .frames
                    .get(&slot)
                    .and_then(|sequence| sequence.sample(elapsed, multi))
                    .map(|(_, frame, _)| frame)
            };
            if let Some((r, frame)) = &self.main {
                draw_frame(&c, *r, sample(Slot::Main).unwrap_or(frame))?;
            }
            c.save()?;
            against(&c, self.body_area);
            block(
                &c,
                &self.title,
                self.body_area.x,
                self.body_area.y - self.scroll,
            );
            block(&c, &self.body, self.body_area.x, self.body_y - self.scroll);
            for (index, range, first) in &self.images {
                let frame = sample(Slot::Inline(*index)).unwrap_or(first);
                let p = pixel_rect(
                    self.body.index_to_pos(range.start as i32),
                    self.body_area.x,
                    self.body_y - self.scroll,
                );
                let (w, h) = frame.fit(self.body_area.w.clamp(1, 200), 100);
                draw_frame(
                    &c,
                    Rect {
                        x: p.x,
                        y: p.bottom() - h,
                        w,
                        h,
                    },
                    frame,
                )?;
            }
            c.restore()?;
            if let Some((whole, track)) = self.progress {
                let radius = number(s.progress.corner_radius, track.h / 2);
                if let Some(face) = s.progress.background.as_deref() {
                    source(&c, face);
                } else {
                    // A tinted border can equal the urgency accent. Derive
                    // the default track from background and text instead.
                    let (r, g, b) = color(&style.background);
                    let (tr, tg, tb) = color(&style.text);
                    c.set_source_rgb(
                        r * 0.75 + tr * 0.25,
                        g * 0.75 + tg * 0.25,
                        b * 0.75 + tb * 0.25,
                    );
                }
                radius_path(&c, track, radius);
                c.fill()?;
                c.save()?;
                radius_path(&c, track, radius);
                c.clip();
                let width =
                    (f64::from(track.w) * progress.clamp(0.0, 100.0) / 100.0).round() as i32;
                source(
                    &c,
                    s.progress.foreground.as_deref().unwrap_or(&style.accent),
                );
                rect(&c, Rect { w: width, ..track });
                c.fill()?;
                c.restore()?;
                if s.progress.show_percentage {
                    source(&c, &style.text);
                    let value = format!("{}%", toast.progress.unwrap_or(0));
                    block(
                        &c,
                        &label(&c, &value, style, 44, false, Some(1)),
                        whole.right() - 44,
                        whole.y,
                    );
                }
            }
            // Menus and confirmation occupy an exclusive input layer.
            if let Some((region, overlay, scroll)) = &self.overlay {
                c.save()?;
                against(&c, *region);
                source(&c, &style.background);
                c.paint()?;
                source(&c, &style.text);
                block(&c, overlay, region.x, region.y - scroll);
                c.restore()?;
            }
            if let Some(target) = &self.keyboard {
                source(&c, &style.text);
                c.set_line_width(2.0);
                radius_path(
                    &c,
                    Rect {
                        x: 2,
                        y: 2,
                        w: self.w - 4,
                        h: self.h - 4,
                    },
                    self.radius,
                );
                c.stroke()?;
                if let Target::Link(index) = target {
                    if let Some((_, range)) = self.flows.iter().find(|(i, _)| i == index) {
                        let positions = [range.start, range.end.saturating_sub(1)];
                        c.save()?;
                        against(&c, self.body_area);
                        let start = pixel_rect(
                            self.body.index_to_pos(positions[0] as i32),
                            self.body_area.x,
                            self.body_y - self.scroll,
                        );
                        let end = pixel_rect(
                            self.body.index_to_pos(positions[1] as i32),
                            self.body_area.x,
                            self.body_y - self.scroll,
                        );
                        let w = if start.y == end.y {
                            (end.right() - start.x).max(4)
                        } else {
                            self.body_area.right() - start.x
                        };
                        rect(&c, Rect { w, ..start });
                        c.stroke()?;
                        c.restore()?;
                    }
                }
            }
            for ctl in &self.controls {
                let r = ctl.rect;
                source(&c, &style.border);
                radius_path(&c, Rect { h: r.h - 2, ..r }, 4);
                c.fill()?;
                source(&c, &style.text);
                if self.keyboard.as_ref() == Some(&ctl.target) {
                    c.set_line_width(2.0);
                    radius_path(
                        &c,
                        Rect {
                            x: r.x + 1,
                            y: r.y + 1,
                            w: r.w - 2,
                            h: r.h - 4,
                        },
                        4,
                    );
                    c.stroke()?;
                }
                let mut label_x = r.x + 5;
                if let Target::Action(index) = ctl.target {
                    if toast.media.action_icons {
                        if let Some(frame) = sample(Slot::Action(index)) {
                            let (w, h) = frame.fit(16, r.h - 4);
                            draw_frame(
                                &c,
                                Rect {
                                    x: label_x,
                                    y: r.y + (r.h - h) / 2,
                                    w,
                                    h,
                                },
                                frame,
                            )?;
                            label_x += w + 4;
                        }
                    }
                }
                let layout = label(
                    &c,
                    &ctl.label,
                    style,
                    (r.right() - label_x - 5).max(1),
                    false,
                    Some(1),
                );
                block(
                    &c,
                    &layout,
                    label_x,
                    r.y + (r.h - layout.pixel_size().1) / 2,
                );
            }
        }
        let pixels = surface.data()?.to_vec();
        Ok(pixels)
    }
}

fn pixel_rect(p: pango::Rectangle, x: i32, y: i32) -> Rect {
    let scale = pango::SCALE;
    let x1 = p.x().min(p.x() + p.width()).div_euclid(scale);
    let x2 = (p.x().max(p.x() + p.width()) + scale - 1).div_euclid(scale);
    let y1 = p.y().div_euclid(scale);
    let y2 = (p.y() + p.height() + scale - 1).div_euclid(scale);
    Rect {
        x: x + x1,
        y: y + y1,
        w: x2 - x1,
        h: y2 - y1,
    }
}

fn draw_frame(c: &cairo::Context, r: Rect, frame: &Frame) -> Result<()> {
    let pixels = frame
        .rgba
        .chunks_exact(4)
        .flat_map(|p| {
            let premul = |color: u8| ((u16::from(color) * u16::from(p[3]) + 127) / 255) as u8;
            u32::from_be_bytes([p[3], premul(p[0]), premul(p[1]), premul(p[2])]).to_ne_bytes()
        })
        .collect::<Vec<_>>();
    let surface = cairo::ImageSurface::create_for_data(
        pixels,
        cairo::Format::ARgb32,
        frame.width.into(),
        frame.height.into(),
        i32::from(frame.width) * 4,
    )?;
    c.save()?;
    against(c, r);
    c.translate(r.x.into(), r.y.into());
    c.scale(
        f64::from(r.w) / f64::from(frame.width),
        f64::from(r.h) / f64::from(frame.height),
    );
    c.set_source_surface(&surface, 0.0, 0.0)?;
    c.paint()?;
    c.restore()?;
    Ok(())
}

pub fn capacity(settings: &Settings, width: u16, height: u16) -> Result<Vec<u8>> {
    let mut surface =
        cairo::ImageSurface::create(cairo::Format::Rgb24, width.into(), height.into())?;
    {
        let c = cairo::Context::new(&surface)?;
        let style = &settings.theme.normal;
        source(&c, &style.background);
        c.paint()?;
        source(&c, &style.text);
        let heading = label(
            &c,
            "Notification capacity reached",
            style,
            i32::from(width) - 20,
            true,
            Some(1),
        );
        block(&c, &heading, 10, 9);
        let area = Rect {
            x: 10,
            y: 36,
            w: (i32::from(width) - 20).max(1),
            h: 28,
        };
        source(&c, &style.border);
        radius_path(&c, area, 4);
        c.fill()?;
        source(&c, &style.text);
        let button = label(&c, "Open Pending", style, area.w - 16, false, Some(1));
        block(&c, &button, area.x + 8, area.y + 4);
    }
    Ok(surface.data()?.to_vec())
}

pub fn recovery_card(
    settings: &Settings,
    width: u16,
    height: u16,
    summary: &str,
    text: &str,
    replay: bool,
) -> Result<Vec<u8>> {
    let mut surface =
        cairo::ImageSurface::create(cairo::Format::Rgb24, width.into(), height.into())?;
    {
        let c = cairo::Context::new(&surface)?;
        let style = if replay {
            &settings.theme.critical
        } else {
            &settings.theme.normal
        };
        source(&c, &style.background);
        c.paint()?;
        source(&c, &style.text);
        let width = i32::from(width);
        let title = label(&c, summary, style, (width - 20).max(1), true, Some(1));
        block(&c, &title, 10, 8);
        let body = label(
            &c,
            text,
            style,
            (width - 20).max(1),
            false,
            Some(if replay { 3 } else { 1 }),
        );
        block(&c, &body, 10, 30);
        if !replay {
            for (index, caption) in ["Open Pending", "Dismiss"].into_iter().enumerate() {
                let area = Rect {
                    x: 8 + index as i32 * (width / 2),
                    y: 58,
                    w: (width / 2 - 16).max(1),
                    h: 26,
                };
                source(&c, &style.border);
                radius_path(&c, area, 4);
                c.fill()?;
                source(&c, &style.text);
                let button = label(&c, caption, style, (area.w - 8).max(1), false, Some(1));
                block(&c, &button, area.x + 5, area.y + 3);
            }
        }
    }
    Ok(surface.data()?.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::Decoration;
    use grelot_core::{Action, Id, Revision};
    use std::sync::Arc;

    fn toast(text: &str) -> Toast {
        Toast {
            view: None,
            revision: Revision {
                id: Id::new(1).unwrap(),
                serial: 1,
            },
            lifetime: 1,
            output: 1,
            app: "".into(),
            summary: "literal <b>Résumé</b>".into(),
            content: Arc::new(content::parse(text, false, true)),
            urgency: Urgency::Normal,
            connected: true,
            actions: vec![],
            progress: None,
            media: Decoration::default(),
            frames: Arc::default(),
        }
    }
    fn cairo() -> cairo::Context {
        cairo::Context::new(cairo::ImageSurface::create(cairo::Format::Rgb24, 1, 1).unwrap())
            .unwrap()
    }
    #[test]
    fn dismiss_control_exposes_its_action_name() {
        let c = cairo();
        let settings = grelot_config::builtins().settings;
        let layout = prepare(
            &c,
            &settings,
            &toast("Body"),
            &Interaction::default(),
            420,
            720,
        );
        assert_eq!(
            layout.control_label(&Target::Dismiss),
            Some("Dismiss notification")
        );
    }
    #[test]
    fn four_lines_expand_caps_scroll_and_typed_hits() {
        let c = cairo();
        let s = grelot_config::builtins().settings;
        let four = toast("one\ntwo\nthree\nfour");
        let five = toast("one\ntwo\nthree\nfour\nfive");
        let state = Interaction::default();
        assert!(!prepare(&c, &s, &four, &state, 420, 720).clipped);
        let clipped = prepare(&c, &s, &five, &state, 420, 720);
        assert!(clipped.clipped && clipped.h <= 320);
        let long = toast(
            &"a long line of inline content with emoji 🐱, Arabic أهلا, accented e\u{301}\n"
                .repeat(90),
        );
        let expanded = Interaction {
            expanded: true,
            scroll: i32::MAX,
            ..state.clone()
        };
        let e = prepare(&c, &s, &long, &expanded, 420, 720);
        assert_eq!(e.w, 420);
        assert_eq!(e.h, 600);
        assert!(e.scroll_limit > 0 && e.scroll == e.scroll_limit);
        let l = toast(r#"<a href="https://example.test/">https://example.test/</a>"#);
        let full = prepare(&c, &s, &l, &state, 420, 720);
        assert!(full.fully_visible(0));
        assert_eq!(
            full.hit(full.body_area.x + 4, full.body_y + 6, false, false),
            Target::Link(0)
        );
        assert_eq!(full.hit(full.w - 20, 20, false, false), Target::Dismiss);
        let narrow = prepare(&c, &s, &l, &state, 144, 82);
        assert!(!narrow.fully_visible(0));
    }
    #[test]
    fn overflow_and_controlled_frames_preserve_slot_identity() {
        let c = cairo();
        let mut settings = grelot_config::builtins().settings;
        let mut t = toast(r#"<img src="/fixture.gif" alt="image missing"/> <b>notice</b>"#);
        for index in 0..3 {
            t.actions.push(Action {
                key: format!("key-{index}"),
                label: format!("Action {index}"),
            });
        }
        let style = style(&settings, t.urgency);
        let row = action_row(&c, style, &t, 3, 382);
        assert_eq!(row.len(), 3);
        assert_eq!(row[2].0, Target::Action(2));
        t.actions.push(Action {
            key: "other".into(),
            label: "More content".into(),
        });
        let row = action_row(&c, style, &t, 3, 382);
        assert_eq!(
            row.iter().map(|b| b.0.clone()).collect::<Vec<_>>(),
            [Target::Action(0), Target::Action(1), Target::More]
        );
        assert_eq!(action_row(&c, style, &t, 1, 382)[0].0, Target::More);
        assert_eq!(action_row(&c, style, &t, 3, 22)[0].0, Target::More);
        let state = Interaction::default();
        let missing = prepare(&c, &settings, &t, &state, 420, 720);
        assert_eq!(missing.body.text(), "image missing notice");
        assert!(missing.main.is_none());
        t.media.action_icons = true;
        let frame = Frame {
            width: 240,
            height: 120,
            rgba: vec![255; 240 * 120 * 4].into(),
        };
        let frames = Arc::make_mut(&mut t.frames);
        frames.insert(Slot::Main, frame.clone().into());
        frames.insert(Slot::Inline(0), frame.clone().into());
        frames.insert(
            Slot::Action(0),
            Frame {
                width: 16,
                height: 16,
                rgba: vec![0; 16 * 16 * 4].into(),
            }
            .into(),
        );
        assert_eq!(frame.fit(200, 100), (200, 100));
        assert_eq!(frame.fit(32, 32), (32, 16));
        let ready = prepare(&c, &settings, &t, &state, 420, 720);
        assert_eq!(ready.main.as_ref().unwrap().0.w, 32);
        assert!(ready.body.text().starts_with('￼'));
        assert_eq!(ready.images.len(), 1);
        assert_eq!(
            ready.render(&settings, &t, 0.0, true, 0).unwrap().len(),
            (ready.w * ready.h * 4) as usize
        );
        t.progress = Some(65);
        let progress = prepare(&c, &settings, &t, &state, 420, 720);
        assert!(progress.progress.is_some());
        let empty = progress.render(&settings, &t, 0.0, true, 0).unwrap();
        let full = progress.render(&settings, &t, 100.0, true, 0).unwrap();
        assert_ne!(empty, full);
        let (_, track) = progress.progress.unwrap();
        for (index, (a, b)) in empty.chunks_exact(4).zip(full.chunks_exact(4)).enumerate() {
            let x = (index % progress.w as usize) as i32;
            let y = (index / progress.w as usize) as i32;
            if !track.contains(x, y) {
                assert_eq!(a, b, "progress escaped its track at ({x}, {y})");
            }
        }
        t.urgency = Urgency::Critical;
        let critical = prepare(&c, &settings, &t, &state, 420, 720);
        let empty = critical.render(&settings, &t, 0.0, true, 0).unwrap();
        let full = critical.render(&settings, &t, 100.0, true, 0).unwrap();
        assert_ne!(
            empty, full,
            "the critical track must contrast with its accent"
        );
        t.urgency = Urgency::Normal;
        let rounded = ready.render(&settings, &t, 0.0, true, 0).unwrap();
        let fallback = ready.render(&settings, &t, 0.0, false, 0).unwrap();
        assert_ne!(&rounded[..3], &fallback[..3]);
        settings.progress.height = 10;
        settings.progress.foreground = Some("#ff3f2a".into());
        settings.progress.background = Some("#102030".into());
        settings.progress.show_percentage = false;
        let styled = prepare(&c, &settings, &t, &state, 420, 720);
        let (whole, track) = styled.progress.unwrap();
        assert_eq!(whole.w, track.w);
        assert_eq!(track.h, 10);
        let pixels = styled.render(&settings, &t, 65.0, false, 0).unwrap();
        let pixel = |x: i32, y: i32| {
            let i = ((y * styled.w + x) * 4) as usize;
            u32::from_ne_bytes(pixels[i..i + 4].try_into().unwrap()) & 0xffffff
        };
        assert_eq!(pixel(track.x + 10, track.y + 5), 0xff3f2a);
        assert_eq!(pixel(track.right() - 10, track.y + 5), 0x102030);
        settings.progress.enabled = false;
        assert!(
            prepare(&c, &settings, &t, &state, 420, 720)
                .progress
                .is_none()
        );
    }
    #[test]
    fn icon_clock_stays_independent_of_toast_animation() {
        let c = cairo();
        let mut settings = grelot_config::builtins().settings;
        settings.animation.enabled = false;
        let mut t = toast("Animated icon fixture");
        let pixels = |red| Frame {
            width: 32,
            height: 32,
            rgba: [red, 0, 0, 255].repeat(32 * 32).into(),
        };
        let frames = Arc::make_mut(&mut t.frames);
        frames.insert(
            Slot::Main,
            content::Sequence(vec![(pixels(20), 50), (pixels(210), 100)]),
        );
        let layout = prepare(&c, &settings, &t, &Interaction::default(), 420, 720);
        let sample = t.frames[&Slot::Main].sample(530, true).unwrap();
        assert_eq!((sample.0, sample.2), (1, Some(600)));
        let first = layout.render(&settings, &t, 0.0, true, 0).unwrap();
        assert_ne!(first, layout.render(&settings, &t, 0.0, true, 530).unwrap());
        settings.behavior.icon_mode = grelot_config::IconMode::Static;
        assert_eq!(first, layout.render(&settings, &t, 0.0, true, 530).unwrap());
    }
}
