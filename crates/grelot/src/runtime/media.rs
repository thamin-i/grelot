use super::{Input, channel::Port, content};
use crate::{
    diagnostics::{Event, Fault, Sink},
    media::{
        audio::{Audio, Ticket},
        files,
        pool::{self, Cancel, Completion, Pool, Task},
        sources::{self, Raw, SoundSource, Sounds, Source},
        wire::{ImageSpec, Media},
    },
};
use grelot_config::{IconMode, Replace, Settings, SoundMode, SoundPreference};
use grelot_core::{self as core, Id, Output, Revision, Urgency, View};
use grelot_protocol::notifications::Notification;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

pub(super) struct Plan {
    main: Vec<Source>,
    actions: bool,
    sounds: Option<Sounds>,
    silence: bool,
    replacing: bool,
    escalated: bool,
    policy: Replace,
    cooldown: u64,
    attempted: Option<(u64, u64)>,
    requested: BTreeSet<content::Slot>,
    frames: Arc<content::Frames>,
}
impl Plan {
    pub fn new(
        n: &mut Notification,
        s: &Settings,
        previous: Option<Urgency>,
        urgency: Urgency,
    ) -> Self {
        let h = &mut n.hints;
        let raw = |value| Raw::from_wire(value).map(|p| Source::Raw(Arc::new(p)));
        let main = [
            h.image_data.take().and_then(raw),
            h.legacy_image_data.take().and_then(raw),
            h.image_path
                .as_deref()
                .and_then(|p| sources::image_source(p, true)),
            h.legacy_image_path
                .as_deref()
                .and_then(|p| sources::image_source(p, true)),
            sources::image_source(&n.app_icon, true),
            h.icon_data.take().and_then(raw),
            h.desktop_entry
                .as_deref()
                .filter(|n| files::name(n))
                .map(|n| Source::Desktop(n.into())),
        ]
        .into_iter()
        .flatten()
        .collect();
        let silence = h.suppress_sound.unwrap_or(false)
            || s.sound.mode == SoundMode::Off
            || s.sound.volume == 0.0;
        let sounds = (!silence)
            .then(|| {
                let (configured_file, urgency_event) = if s.sound.mode == SoundMode::Urgency {
                    let (file, event) = match urgency {
                        Urgency::Low => (&s.sound.low_file, &s.sound.low),
                        Urgency::Normal => (&s.sound.normal_file, &s.sound.normal),
                        Urgency::Critical => (&s.sound.critical_file, &s.sound.critical),
                    };
                    (
                        file.clone().map(SoundSource::File),
                        files::name(event).then(|| SoundSource::Event(event.clone())),
                    )
                } else {
                    (None, None)
                };
                let sender_file = h
                    .sound_file
                    .as_deref()
                    .and_then(files::local)
                    .map(SoundSource::File);
                let sender_event = h
                    .sound_name
                    .as_ref()
                    .filter(|name| files::name(name))
                    .map(|name| SoundSource::Event(name.clone()));
                let ordered = match s.sound.prefer {
                    SoundPreference::Sender => {
                        [sender_file, sender_event, configured_file, urgency_event]
                    }
                    SoundPreference::Configured => {
                        [configured_file, sender_file, sender_event, urgency_event]
                    }
                };
                Sounds {
                    sources: ordered.into_iter().flatten().collect(),
                    profile: "stereo",
                }
            })
            .filter(|sound| !sound.sources.is_empty());
        Self {
            main,
            actions: h.action_icons.unwrap_or(false),
            sounds,
            silence,
            replacing: previous.is_some(),
            escalated: previous
                .is_some_and(|p| p != Urgency::Critical && urgency == Urgency::Critical),
            policy: s.sound.on_replace,
            cooldown: s.sound.cooldown_ms,
            attempted: None,
            requested: BTreeSet::new(),
            frames: Arc::default(),
        }
    }
    pub fn raw_bytes(&self) -> u64 {
        self.main
            .iter()
            .filter_map(|s| match s {
                Source::Raw(p) => Some(p.len() as u64),
                _ => None,
            })
            .sum()
    }
    pub fn metadata_bytes(&self) -> u64 {
        let images = self
            .main
            .iter()
            .map(|s| match s {
                Source::Raw(_) => 0,
                Source::Local(p) => p.as_os_str().len(),
                Source::Theme(n) | Source::Desktop(n) => n.len(),
            })
            .sum::<usize>();
        let audio = self
            .sounds
            .iter()
            .flat_map(|plan| &plan.sources)
            .map(|source| match source {
                SoundSource::File(path) => path.as_os_str().len(),
                SoundSource::Event(name) => name.len(),
            })
            .sum::<usize>();
        (images + audio) as u64
    }
    fn can_play(&self, previous: Option<Start>, source: files::SourceKey, at: u64) -> bool {
        !self.replacing
            || match self.policy {
                Replace::Never => false,
                Replace::Always => true,
                Replace::Changed => {
                    self.escalated || previous.is_none_or(|start| start.source != source)
                }
                Replace::Cooldown => {
                    self.escalated
                        || previous
                            .is_none_or(|start| at.saturating_sub(start.when) >= self.cooldown)
                }
            }
    }
}

#[derive(Clone, Copy)]
struct Start {
    when: u64,
    source: files::SourceKey,
}
struct Playing {
    ticket: Ticket,
    source: files::SourceKey,
    output: Output,
}
type JobKey = (Revision, Option<content::Slot>);
struct Job {
    view: View,
    serial: u64,
    token: Cancel,
}
pub(super) struct Runtime {
    plans: BTreeMap<Revision, Plan>,
    jobs: BTreeMap<JobKey, Job>,
    job_serial: u64,
    playing: BTreeMap<Id, Vec<Playing>>,
    starts: BTreeMap<Id, Start>,
    pool: Option<Pool>,
    audio: Option<Audio>,
    empty: Arc<content::Frames>,
    log: Sink,
}
impl Runtime {
    pub fn new(settings: &Settings, log: Sink) -> Self {
        let pool = Pool::new()
            .inspect_err(|_| log.report(Event::Failure(Fault::Media)))
            .ok();
        let volume = if settings.sound.mode == SoundMode::Off {
            0.0
        } else {
            settings.sound.volume
        };
        let audio = Audio::new(volume, log.clone())
            .inspect_err(|_| log.report(Event::Failure(Fault::Audio)))
            .ok();
        Self {
            plans: BTreeMap::new(),
            jobs: BTreeMap::new(),
            job_serial: 0,
            playing: BTreeMap::new(),
            starts: BTreeMap::new(),
            pool,
            audio,
            empty: Arc::default(),
            log,
        }
    }
    pub fn configure(&mut self, old: &Settings, current: &Settings) {
        let mute = current.sound.mode == SoundMode::Off || current.sound.volume == 0.0;
        if old.sound.mode != current.sound.mode || old.sound.volume != current.sound.volume {
            if let Some(audio) = &self.audio {
                audio.set_gain(if mute { 0.0 } else { current.sound.volume });
            }
        }
        if mute && (old.sound.mode != SoundMode::Off && old.sound.volume != 0.0) {
            self.jobs.retain(|(_, slot), job| {
                if slot.is_none() {
                    pool::cancel(&job.token);
                }
                slot.is_some()
            });
            for plan in self.plans.values_mut() {
                plan.sounds = None;
                plan.attempted = None;
            }
            for clip in self.playing.values().flatten() {
                clip.ticket.cancel();
            }
        }
        if old.layout.icon_size != current.layout.icon_size {
            let main = content::Slot::Main;
            self.jobs.retain(|(_, slot), job| {
                if *slot == Some(main) {
                    pool::cancel(&job.token);
                    false
                } else {
                    true
                }
            });
            for plan in self.plans.values_mut() {
                plan.requested.remove(&main);
            }
        }
    }

    pub fn accept(&mut self, revision: Revision, mut plan: Plan, raw_retained: bool) {
        if !raw_retained {
            plan.main.retain(|source| !matches!(source, Source::Raw(_)));
        }
        if let Some(clips) = self.playing.get(&revision.id) {
            for clip in clips {
                if plan.silence {
                    clip.ticket.cancel();
                } else {
                    clip.ticket.cancel_pending();
                }
            }
        }
        self.plans.insert(revision, plan);
    }
    pub fn frames(&self, revision: Revision) -> Arc<content::Frames> {
        self.plans
            .get(&revision)
            .map_or_else(|| self.empty.clone(), |p| p.frames.clone())
    }
    fn collect_starts(&mut self) {
        for (&id, clips) in &mut self.playing {
            clips.retain(|clip| {
                if let Some(when) = clip.ticket.confirmed_at() {
                    let current = self.starts.entry(id).or_insert(Start {
                        when,
                        source: clip.source,
                    });
                    if when >= current.when {
                        *current = Start {
                            when,
                            source: clip.source,
                        };
                    }
                }
                !clip.ticket.finished()
            });
        }
        self.playing.retain(|_, clips| !clips.is_empty());
    }
    pub fn reconcile(&mut self, engine: &core::Engine) {
        self.collect_starts();
        self.starts.retain(|id, _| engine.item(*id).is_some());
        for (&id, clips) in &self.playing {
            for clip in clips {
                if engine.media_suppressed(id)
                    || engine
                        .item(id)
                        .is_some_and(|item| item.notice().output != clip.output)
                {
                    clip.ticket.cancel();
                }
            }
        }
        self.plans.retain(|revision, _| {
            engine
                .item(revision.id)
                .is_some_and(|item| item.revision() == *revision)
        });
        self.jobs.retain(|(revision, slot), job| {
            if engine.item(revision.id).and_then(core::Item::view) == Some(job.view) {
                return true;
            }
            pool::cancel(&job.token);
            if let Some(slot) = slot {
                if let Some(plan) = self.plans.get_mut(revision) {
                    plan.requested.remove(slot);
                }
            }
            false
        });
    }
    fn submit(
        &mut self,
        view: View,
        slot: Option<content::Slot>,
        task: Task,
        port: &Port<Input>,
    ) -> bool {
        let Some(pool) = &self.pool else {
            return false;
        };
        let Some(reply) = port.reserve(true) else {
            return false;
        };
        self.job_serial += 1;
        let serial = self.job_serial;
        let Some(token) = pool.submit(task, move |result| {
            reply.send(Input::MediaDecoded(view, slot, serial, result));
        }) else {
            return false;
        };
        self.jobs.insert(
            (view.revision, slot),
            Job {
                view,
                serial,
                token,
            },
        );
        true
    }
    pub fn show_images(
        &mut self,
        engine: &core::Engine,
        parsed: &BTreeMap<Revision, Arc<content::Content>>,
        settings: &Settings,
        port: &Port<Input>,
    ) {
        use content::{MediaSource, Slot};
        for item in engine.items() {
            let Some(view) = item.view() else {
                continue;
            };
            let Some(plan) = self.plans.get(&view.revision) else {
                continue;
            };
            let mut wants = Vec::new();
            if !plan.main.is_empty() && !plan.requested.contains(&Slot::Main) {
                let size = settings.layout.icon_size.clamp(1, 2048) as u16;
                wants.push((Slot::Main, plan.main.clone(), size, size));
            }
            if plan.actions {
                for (i, action) in item.notice().actions.iter().enumerate().take(32) {
                    let slot = Slot::Action(i);
                    if !plan.requested.contains(&slot)
                        && files::name(&action.key)
                        && action.key != "default"
                    {
                        wants.push((slot, vec![Source::Theme(action.key.clone())], 16, 16));
                    }
                }
            }
            if let Some(content) = parsed.get(&view.revision) {
                for (i, image) in content.images.iter().enumerate() {
                    let slot = Slot::Inline(i);
                    if plan.requested.contains(&slot) {
                        continue;
                    }
                    let source = match &image.source {
                        Some(MediaSource::Local(path)) => Source::Local(path.clone()),
                        Some(MediaSource::Theme(name)) => Source::Theme(name.clone()),
                        None => continue,
                    };
                    wants.push((slot, vec![source], 200, 100));
                }
            }
            for (slot, sources, width, height) in wants {
                let spec = ImageSpec {
                    width,
                    height,
                    multi: settings.behavior.icon_mode == IconMode::Multi,
                };
                if !self.submit(view, Some(slot), Task::Image { sources, spec }, port) {
                    return;
                }
                self.plans
                    .get_mut(&view.revision)
                    .unwrap()
                    .requested
                    .insert(slot);
            }
        }
    }
    pub fn first_display(
        &mut self,
        engine: &core::Engine,
        revision: Revision,
        at: u64,
        port: &Port<Input>,
    ) {
        let Some(session) = self.audio.as_ref().and_then(Audio::session) else {
            return;
        };
        let Some(view) = engine
            .item(revision.id)
            .and_then(core::Item::view)
            .filter(|v| v.revision == revision)
        else {
            return;
        };
        let Some(plan) = self.plans.get_mut(&revision) else {
            return;
        };
        let Some(mut sounds) = plan.sounds.take() else {
            return;
        };
        if plan.replacing && plan.policy == Replace::Never {
            return;
        }
        sounds.profile = self.audio.as_ref().unwrap().output_profile();
        plan.attempted = Some((at, session));
        self.submit(view, None, Task::Sound(sounds), port);
    }
    pub fn done(
        &mut self,
        engine: &mut core::Engine,
        view: View,
        slot: Option<content::Slot>,
        serial: u64,
        result: Completion,
        at: u64,
    ) -> bool {
        let revision = view.revision;
        if !self
            .jobs
            .get(&(revision, slot))
            .is_some_and(|job| job.view == view && job.serial == serial)
        {
            return false;
        }
        self.jobs.remove(&(revision, slot));
        let Some(item) = engine
            .item(revision.id)
            .filter(|item| item.view() == Some(view))
        else {
            return false;
        };
        let Ok(Some((media, source))) = result.result else {
            if result.result.is_err() {
                self.log.report(Event::Failure(Fault::Media));
            }
            return false;
        };
        match (media, slot, source) {
            (Media::Image(pixels), Some(slot), _) => {
                let bytes = pixels
                    .frames
                    .iter()
                    .map(|(p, _)| p.len() as u64)
                    .sum::<u64>();
                let previous = self.plans[&revision]
                    .frames
                    .get(&slot)
                    .map_or(0, |sequence| {
                        sequence
                            .0
                            .iter()
                            .map(|(frame, _)| frame.rgba.len() as u64)
                            .sum()
                    });
                let effects = engine.step(
                    at,
                    core::Event::AccountImages {
                        view,
                        bytes: item
                            .decoded_image_bytes()
                            .saturating_sub(previous)
                            .saturating_add(bytes),
                    },
                );
                if !effects.contains(&core::Effect::ImagesAdmitted(view)) {
                    return false;
                }
                let plan = self.plans.get_mut(&revision).unwrap();
                Arc::make_mut(&mut plan.frames).insert(
                    slot,
                    content::Sequence(
                        pixels
                            .frames
                            .into_iter()
                            .map(|(p, ms)| {
                                (
                                    content::Frame {
                                        width: pixels.width,
                                        height: pixels.height,
                                        rgba: Arc::new(p),
                                    },
                                    ms,
                                )
                            })
                            .collect(),
                    ),
                );
                true
            }
            (Media::Sound(pcm), None, Some(source)) => {
                self.collect_starts();
                let plan = &self.plans[&revision];
                if let Some((attempted, session)) = plan.attempted {
                    if plan.can_play(self.starts.get(&revision.id).copied(), source, attempted) {
                        let output = item.notice().output;
                        if let Some(ticket) = self
                            .audio
                            .as_ref()
                            .and_then(|audio| audio.play(revision, output, pcm, session))
                        {
                            self.playing.entry(revision.id).or_default().push(Playing {
                                ticket,
                                source,
                                output,
                            });
                        }
                    }
                }
                false
            }
            _ => false,
        }
    }
    pub fn stop_all(&mut self, port: &Port<Input>, generation: u64) -> bool {
        for job in self.jobs.values() {
            pool::cancel(&job.token);
        }
        for clip in self.playing.values().flatten() {
            clip.ticket.cancel();
        }
        let Some(reply) = port.reserve(true) else {
            return false;
        };
        if let Some(audio) = &self.audio {
            audio.suppress(move || {
                reply.send(Input::AudioStopped(generation));
            });
            true
        } else {
            reply.send(Input::AudioStopped(generation))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cooldown_counts_from_confirmed_start_and_uses_the_first_display_time() {
        let mut media = Notification {
            app_name: "Test".into(),
            replaces_id: 1,
            app_icon: String::new(),
            summary: "Sound".into(),
            body: String::new(),
            actions: Vec::new(),
            hints: Default::default(),
            expire_timeout: 0,
        };
        let source = files::SourceKey {
            device: 1,
            inode: 5,
        };
        let another = files::SourceKey {
            device: 1,
            inode: 8,
        };
        let initial = Some(Start { when: 0, source });
        let mut settings = grelot_config::builtins().settings;
        settings.sound.on_replace = Replace::Cooldown;
        let mut plan = Plan::new(&mut media, &settings, Some(Urgency::Low), Urgency::Normal);
        assert!(!plan.can_play(initial, another, 1999));
        assert!(plan.can_play(initial, another, 2000));
        assert!(plan.can_play(None, source, 0));
        plan.escalated = true;
        assert!(plan.can_play(initial, source, 0));
        plan.policy = Replace::Never;
        assert!(!plan.can_play(initial, source, 2000));
        plan.policy = Replace::Changed;
        plan.escalated = false;
        assert!(!plan.can_play(initial, source, 2000));
        assert!(plan.can_play(initial, another, 1000));
    }
}
