use super::geometry::Rect;
use grelot_config::{Easing, Transition};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    pub rect: Rect,
    pub opacity: f64,
}
#[derive(Clone, Copy, Debug)]
pub struct Tween<T> {
    pub from: T,
    pub to: T,
    pub start: u64,
    pub duration: u64,
    pub easing: Easing,
}
impl<T> Tween<T> {
    pub fn running(&self, now: u64) -> bool {
        self.duration != 0 && now.saturating_sub(self.start) < self.duration
    }
    pub fn fraction(&self, now: u64) -> f64 {
        if !self.running(now) {
            return 1.0;
        }
        let t = now.saturating_sub(self.start) as f64 / self.duration as f64;
        match self.easing {
            Easing::Linear => t,
            Easing::EaseOut => 1.0 - (1.0 - t).powi(3),
        }
    }
}
impl Tween<f64> {
    pub fn sample(&self, now: u64) -> f64 {
        self.from + (self.to - self.from) * self.fraction(now)
    }
}
impl Tween<Sample> {
    pub fn sample(&self, now: u64) -> Sample {
        let t = self.fraction(now);
        let sample =
            |a: i32, b: i32| (f64::from(a) + (f64::from(b) - f64::from(a)) * t).round() as i32;
        Sample {
            rect: Rect {
                x: sample(self.from.rect.x, self.to.rect.x),
                y: sample(self.from.rect.y, self.to.rect.y),
                w: sample(self.from.rect.w, self.to.rect.w),
                h: sample(self.from.rect.h, self.to.rect.h),
            },
            opacity: self.from.opacity + (self.to.opacity - self.from.opacity) * t,
        }
    }
}
pub fn edge(rect: Rect, transition: Transition, compositor: bool, distance: i32) -> Sample {
    let mut sample = Sample { rect, opacity: 1.0 };
    if matches!(transition, Transition::Slide | Transition::FadeSlide) {
        sample.rect.x = sample.rect.x.saturating_add(distance);
    }
    if compositor && matches!(transition, Transition::Fade | Transition::FadeSlide) {
        sample.opacity = 0.0;
    }
    sample
}
pub fn path(from: Sample, to: Sample, start: u64, duration: u64, easing: Easing) -> Tween<Sample> {
    Tween {
        from,
        to,
        start,
        duration: if from == to { 0 } else { duration },
        easing,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn change_progress_from_current_value_and_drop_only_fade() {
        let r = Rect {
            x: 20,
            y: 10,
            w: 400,
            h: 100,
        };
        for compositor in [true, false] {
            for transition in [
                Transition::None,
                Transition::Fade,
                Transition::Slide,
                Transition::FadeSlide,
            ] {
                let s = edge(r, transition, compositor, 12);
                assert_eq!(
                    s.rect.x,
                    if matches!(transition, Transition::Slide | Transition::FadeSlide) {
                        32
                    } else {
                        20
                    }
                );
                assert_eq!(
                    s.opacity,
                    if compositor && matches!(transition, Transition::Fade | Transition::FadeSlide)
                    {
                        0.0
                    } else {
                        1.0
                    }
                );
                let instant = path(
                    s,
                    Sample {
                        rect: r,
                        opacity: 1.0,
                    },
                    100,
                    0,
                    Easing::Linear,
                );
                assert!(!instant.running(100));
                assert_eq!(instant.sample(100).rect, r);
            }
        }
        let old = Tween {
            from: 0.0,
            to: 100.0,
            start: 0,
            duration: 100,
            easing: Easing::Linear,
        };
        let reversed = Tween {
            from: old.sample(65),
            to: 10.0,
            start: 65,
            duration: 100,
            easing: Easing::Linear,
        };
        assert_eq!(reversed.sample(65), 65.0);
        assert!(reversed.sample(115) < 65.0);
        assert_eq!(reversed.sample(177), 10.0);
    }
}
