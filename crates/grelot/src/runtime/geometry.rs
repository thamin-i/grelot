use grelot_config::Position;
use grelot_core::{Output, OutputInfo, Outputs};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}
impl Rect {
    pub fn right(self) -> i32 {
        self.x.saturating_add(self.w)
    }
    pub fn bottom(self) -> i32 {
        self.y.saturating_add(self.h)
    }
    pub fn contains(self, x: i32, y: i32) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }
    pub fn overlap(self, other: Self) -> Option<Self> {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let w = self.right().min(other.right()).saturating_sub(x);
        let h = self.bottom().min(other.bottom()).saturating_sub(y);
        (w > 0 && h > 0).then_some(Self { x, y, w, h })
    }
    pub fn area(self) -> i64 {
        i64::from(self.w) * i64::from(self.h)
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Monitor {
    pub id: Output,
    pub names: Vec<String>,
    pub rect: Rect,
    pub primary: bool,
    pub reservations: Vec<Rect>,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Desktop {
    pub monitors: Vec<Monitor>,
    pub pointer: Option<(i32, i32)>,
    pub focused: Option<Rect>,
    pub fullscreen: BTreeSet<Output>,
    pub i3_socket: Option<PathBuf>,
    pub own_windows: BTreeSet<u32>,
}
impl Desktop {
    pub fn root(rect: Rect) -> Self {
        Self {
            monitors: vec![Monitor {
                id: 0,
                names: vec!["screen".into()],
                rect,
                primary: true,
                reservations: vec![],
            }],
            ..Self::default()
        }
    }
    pub fn normalize(&mut self) {
        self.monitors.sort_by(|a, b| {
            (a.rect.x, a.rect.y, &a.names, a.id).cmp(&(b.rect.x, b.rect.y, &b.names, b.id))
        });
        let mut unique: Vec<Monitor> = Vec::new();
        for monitor in self.monitors.drain(..) {
            if let Some(old) = unique.iter_mut().find(|m| m.rect == monitor.rect) {
                old.names.extend(monitor.names);
                old.names.sort();
                old.names.dedup();
                old.primary |= monitor.primary;
            } else {
                unique.push(monitor);
            }
        }
        self.monitors = unique;
    }
    pub fn preserve_mirrors(&mut self, old: &Self) {
        let occupied: std::collections::BTreeSet<_> = self.monitors.iter().map(|m| m.id).collect();
        for m in &mut self.monitors {
            if old.monitors.iter().any(|previous| previous.id == m.id) {
                continue;
            }
            if let Some(previous) = old.monitors.iter().find(|previous| {
                previous.rect == m.rect
                    && !occupied.contains(&previous.id)
                    && previous.names.iter().any(|name| m.names.contains(name))
            }) {
                if self.fullscreen.remove(&m.id) {
                    self.fullscreen.insert(previous.id);
                }
                m.id = previous.id;
            }
        }
    }

    fn at(&self, x: i32, y: i32) -> Option<Output> {
        self.monitors
            .iter()
            .filter(|m| m.rect.contains(x, y))
            .min_by_key(|m| !m.primary)
            .map(|m| m.id)
    }
    pub fn pointer_output(&self) -> Option<Output> {
        let (x, y) = self.pointer?;
        self.at(x, y)
    }
    pub fn focused_output(&self) -> Option<Output> {
        let focus = self.focused?;
        self.monitors
            .iter()
            .enumerate()
            .filter_map(|(i, m)| {
                let area = m.rect.overlap(focus)?.area();
                Some(((area, m.primary, std::cmp::Reverse(i)), m.id))
            })
            .max()
            .map(|(_, id)| id)
    }
    pub fn fallback(&self) -> Option<Output> {
        self.monitors
            .iter()
            .find(|m| m.primary)
            .map(|m| m.id)
            .or_else(|| self.pointer_output())
            .or_else(|| self.monitors.first().map(|m| m.id))
    }
    pub fn route(&self, policy: &str, coords: Option<(i32, i32)>) -> Output {
        coords
            .and_then(|(x, y)| self.at(x, y))
            .or_else(|| match policy {
                "focused" => self.focused_output(),
                "primary" => self.monitors.iter().find(|m| m.primary).map(|m| m.id),
                "pointer" => self.pointer_output(),
                name => self
                    .monitors
                    .iter()
                    .find(|m| m.names.iter().any(|n| n == name))
                    .map(|m| m.id),
            })
            .or_else(|| self.fallback())
            .unwrap_or(0)
    }
    pub fn outputs(&self, counts: &BTreeMap<Output, usize>, max: usize) -> Outputs {
        Outputs {
            active: self
                .monitors
                .iter()
                .map(|m| {
                    (
                        m.id,
                        OutputInfo {
                            slots: counts.get(&m.id).copied().unwrap_or(max),
                            fullscreen: self.fullscreen.contains(&m.id),
                        },
                    )
                })
                .collect(),
            focused: self.focused_output(),
            fallback: self.fallback(),
        }
    }
}

pub fn right(position: Position) -> bool {
    matches!(position, Position::TopRight | Position::BottomRight)
}
pub fn bottom(position: Position) -> bool {
    matches!(position, Position::BottomLeft | Position::BottomRight)
}

fn segments(region: Rect, blockers: &[Rect], x: i32, width: i32, margin: i32) -> Vec<(i32, i32)> {
    let mut occupied: Vec<_> = blockers
        .iter()
        .filter_map(|r| {
            if r.x >= x + width || r.right() <= x {
                None
            } else {
                Rect {
                    y: r.y - margin,
                    h: r.h + 2 * margin,
                    ..*r
                }
                .overlap(region)
                .map(|r| (r.y, r.bottom()))
            }
        })
        .collect();
    occupied.sort_unstable();
    let mut cursor = region.y;
    let mut free = Vec::new();
    for (from, to) in occupied {
        if from > cursor {
            free.push((cursor, from));
        }
        cursor = cursor.max(to);
    }
    if cursor < region.bottom() {
        free.push((cursor, region.bottom()));
    }
    free
}

/// Find a lane wide enough for the stack. Only obstacles crossing that
/// footprint consume vertical space. Search the preferred edge first.
pub fn lane(
    m: &Monitor,
    preferred: i32,
    margin: i32,
    position: Position,
    min_height: i32,
) -> Option<Rect> {
    if m.rect.h <= 0 || m.rect.w <= 0 {
        return None;
    }
    for margin in [margin, 0] {
        let inset = margin.min((m.rect.w - 1) / 2).min((m.rect.h - 1) / 2);
        let area = Rect {
            x: m.rect.x + inset,
            y: m.rect.y + inset,
            w: m.rect.w - 2 * inset,
            h: m.rect.h - 2 * inset,
        };
        let wanted = preferred.min(area.w).max(1);
        let mut horizontal = vec![area.x, area.right()];
        for &r in &m.reservations {
            if let Some(r) = area.overlap(r) {
                horizontal.extend([
                    (r.x - inset).max(area.x),
                    (r.right() + inset).min(area.right()),
                ]);
            }
        }
        horizontal.sort_unstable();
        horizontal.dedup();
        let candidates = |width: i32| {
            let mut candidates = Vec::new();
            for &edge in &horizontal {
                let x = if right(position) { edge - width } else { edge };
                if x < area.x || x + width > area.right() {
                    continue;
                }
                let mut free = segments(area, &m.reservations, x, width, inset);
                if bottom(position) {
                    free.reverse();
                }
                if let Some((y, end)) = free.into_iter().find(|(y, end)| end - y >= min_height) {
                    let distance = if right(position) {
                        area.right() - x - width
                    } else {
                        x - area.x
                    };
                    let vertical = if bottom(position) {
                        area.bottom() - end
                    } else {
                        y - area.y
                    };
                    candidates.push((
                        (distance, vertical),
                        Rect {
                            x,
                            y,
                            w: width,
                            h: end - y,
                        },
                    ));
                }
            }
            candidates
                .into_iter()
                .min_by_key(|(score, _)| *score)
                .map(|(_, r)| r)
        };
        if let Some(r) = candidates(wanted) {
            return Some(r);
        }
        let mut narrower: Vec<_> = horizontal
            .iter()
            .flat_map(|x| horizontal.iter().map(move |end| end - x))
            .filter(|w| *w >= wanted.min(96) && *w < wanted)
            .collect();
        narrower.sort_unstable_by(|a, b| b.cmp(a));
        narrower.dedup();
        if let Some(r) = narrower.into_iter().find_map(candidates) {
            return Some(r);
        }
    }
    None
}

pub fn struts(values: &[u32], root: Rect) -> Vec<Rect> {
    if !matches!(values.len(), 4 | 12) {
        return vec![];
    }
    let mut rectangles = Vec::new();
    for (edge, &amount) in values[..4].iter().enumerate() {
        let vertical = edge < 2;
        let extent = if vertical { root.h } else { root.w };
        let axis = if vertical { root.w } else { root.h };
        if amount == 0 || amount > axis as u32 {
            continue;
        }
        let (start, end) = if values.len() == 12 {
            let from = values[4 + 2 * edge];
            let to = values[5 + 2 * edge];
            if from > to || from >= extent as u32 {
                continue;
            }
            (from as i32, to.saturating_add(1).min(extent as u32) as i32)
        } else {
            (0, extent)
        };
        let amount = amount as i32;
        rectangles.push(match edge {
            0 => Rect {
                x: root.x,
                y: root.y + start,
                w: amount,
                h: end - start,
            },
            1 => Rect {
                x: root.right() - amount,
                y: root.y + start,
                w: amount,
                h: end - start,
            },
            2 => Rect {
                x: root.x + start,
                y: root.y,
                w: end - start,
                h: amount,
            },
            _ => Rect {
                x: root.x + start,
                y: root.bottom() - amount,
                w: end - start,
                h: amount,
            },
        });
    }
    rectangles
}

#[cfg(test)]
mod tests {
    use super::*;
    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }
    fn monitor(id: Output, rect: Rect, primary: bool) -> Monitor {
        Monitor {
            id,
            names: vec![format!("Output-{id}")],
            rect,
            primary,
            reservations: vec![],
        }
    }
    #[test]
    fn exact_mirrors_spanning_focus_and_fallback() {
        let mut d = Desktop {
            monitors: vec![
                monitor(2, rect(640, 40, 640, 680), true),
                monitor(3, rect(640, 40, 640, 680), false),
                monitor(1, rect(0, 0, 640, 720), false),
            ],
            pointer: Some((50, 50)),
            focused: Some(rect(500, 100, 500, 400)),
            ..Desktop::default()
        };
        d.normalize();
        assert_eq!(d.monitors.len(), 2);
        assert_eq!(d.route("Output-3", None), 2);
        assert_eq!(d.route("focused", None), 2);
        assert_eq!(d.route("pointer", None), 1);
        assert_eq!(d.route("primary", Some((620, 30))), 1);
        assert_eq!(d.route("Output-1", Some((800, 90))), 2);
        assert_eq!(d.route("unavailable", None), 2);
        d.monitors[1].primary = false;
        assert_eq!(d.route("unavailable", None), 1);
        d.pointer = None;
        assert_eq!(d.route("unavailable", None), 1);
        assert_eq!(
            Desktop::root(rect(0, 0, 1280, 720)).route("focused", None),
            0
        );
    }
    #[test]
    fn local_panels_overlap_once_and_only_for_crossing_footprints() {
        let mut m = monitor(1, rect(0, 0, 640, 720), false);
        m.reservations = vec![
            rect(0, 0, 640, 28),
            rect(0, 0, 640, 28),
            rect(0, 695, 640, 25),
        ];
        let lane_top = lane(&m, 420, 16, Position::TopRight, 60).unwrap();
        assert_eq!(lane_top, rect(204, 44, 420, 635));
        // A panel changes the usable edge. Margins are applied there as well
        // by the stack layout when placing its first window.
        m.reservations = vec![rect(0, 0, 100, 28)];
        assert_eq!(lane(&m, 420, 16, Position::TopRight, 60).unwrap().y, 16);
        assert_eq!(lane(&m, 420, 16, Position::TopLeft, 60).unwrap().y, 44);
        let narrow = monitor(3, rect(640, 0, 170, 700), false);
        assert_eq!(
            lane(&narrow, 420, 16, Position::BottomRight, 60).unwrap().w,
            138
        );
        let obstructed = monitor(4, rect(640, 0, 320, 40), false);
        assert!(lane(&obstructed, 420, 16, Position::BottomRight, 60).is_none());
        let other = monitor(2, rect(640, 50, 640, 670), true);
        assert_eq!(lane(&other, 420, 16, Position::TopLeft, 60).unwrap().y, 66);
        assert_eq!(
            struts(
                &[0, 0, 28, 0, 0, 0, 0, 0, 0, 639, 0, 0],
                rect(0, 0, 1280, 720)
            ),
            [rect(0, 0, 640, 28)]
        );
    }
}
