use crate::*;
use std::collections::{BTreeMap, BTreeSet};

mod delivery;
mod interaction;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Expiration {
    Retain,
    Close,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Budget {
    remaining: Millis,
    end: Expiration,
    running: Option<(Millis, Deadline)>,
}
impl Budget {
    fn from_notice(n: &Notice, s: Settings) -> Option<Self> {
        if n.timeout == 0
            || (n.resident && n.transient)
            || (n.urgency == Urgency::Critical && (n.timeout == -1 || !s.critical_respect_timeout))
        {
            return None;
        }
        let remaining = if n.timeout == -1 {
            s.default_timeout as u64
        } else {
            n.timeout as u64
        };
        let end = if n.resident || (n.timeout == -1 && !n.transient) {
            Expiration::Retain
        } else {
            Expiration::Close
        };
        Some(Self {
            remaining,
            end,
            running: None,
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Item {
    revision: Revision,
    arrival: u64,
    original_timestamp: u64,
    owner: Option<Sender>,
    notice: Notice,
    state: State,
    view: Option<View>,
    replacing: Option<View>,
    confirmed: bool,
    budget: Option<Budget>,
    hover: bool,
    expanded: bool,
    expandable: bool,
    menu: bool,
    sound_eligible: bool,
    image_job: Option<Job>,
    decoded_image_bytes: u64,
    storage_job: Option<Job>,
    saved_or_pending: bool,
}
impl Item {
    pub fn revision(&self) -> Revision {
        self.revision
    }
    /// A reserved view remains waiting for status and input until presentation.
    pub fn state(&self) -> State {
        if self.state == State::Visible && !self.confirmed {
            State::Waiting
        } else {
            self.state
        }
    }
    pub fn owner(&self) -> Option<Sender> {
        self.owner
    }
    pub fn notice(&self) -> &Notice {
        &self.notice
    }
    pub fn view(&self) -> Option<View> {
        self.view
    }
    pub fn decoded_image_bytes(&self) -> u64 {
        self.decoded_image_bytes
    }
    pub fn confirmed(&self) -> bool {
        self.confirmed
    }
    pub fn arrival(&self) -> u64 {
        self.arrival
    }
    fn matches_view(&self, view: View) -> bool {
        self.view == Some(view)
    }
    fn input_ready(&self) -> bool {
        self.state == State::Visible && self.confirmed
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Suppression {
    generation: u64,
    ui: bool,
    audio: bool,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Engine {
    settings: Settings,
    outputs: Outputs,
    items: BTreeMap<Id, Item>,
    recovered: BTreeMap<Row, Recovered>,
    deadlines: BTreeSet<Deadline>,
    last_id: u32,
    serial: u64,
    now: Millis,
    suspended: bool,
    selected: Option<Id>,
    selected_action: Option<String>,
    selection_generation: u64,
    pending_open: bool,
    pending_generation: u64,
    auto_locked: bool,
    holds: BTreeMap<String, Option<(u64, Request)>>,
    suppression: Option<Suppression>,
    stacks: BTreeMap<Output, Vec<View>>,
}

impl Engine {
    pub fn new(settings: Settings, outputs: Outputs) -> Self {
        Self {
            settings,
            outputs,
            ..Self::default()
        }
    }
    pub fn item(&self, id: Id) -> Option<&Item> {
        self.items.get(&id)
    }
    pub fn items(&self) -> impl Iterator<Item = &Item> {
        self.items.values()
    }
    pub fn pending(&self) -> impl Iterator<Item = &Item> {
        self.items().filter(|item| !item.notice.transient)
    }
    pub fn recovered(&self) -> impl DoubleEndedIterator<Item = &Recovered> {
        self.recovered.values()
    }
    pub fn stack(&self, output: Output) -> &[View] {
        self.stacks.get(&output).map_or(&[], Vec::as_slice)
    }
    pub fn selected(&self) -> Option<Id> {
        self.selected
    }
    pub fn selected_action(&self) -> Option<&str> {
        self.selected_action.as_deref()
    }
    pub fn selection(&self) -> Option<(View, u64)> {
        let view = self.item(self.selected?)?.view()?;
        Some((view, self.selection_generation))
    }
    pub fn pending_generation(&self) -> Option<u64> {
        self.pending_open.then_some(self.pending_generation)
    }
    pub fn pending_open(&self) -> bool {
        self.pending_open
    }
    pub fn locked(&self) -> bool {
        self.suppression.is_some()
    }
    pub fn next_deadline(&self) -> Option<Deadline> {
        self.deadlines.first().copied()
    }
    pub fn remaining(&self, id: Id) -> Option<Millis> {
        let b = self.item(id)?.budget?;
        Some(
            b.remaining
                .saturating_sub(b.running.map_or(0, |(start, _)| self.now - start)),
        )
    }

    fn serial(&mut self) -> u64 {
        self.serial = self
            .serial
            .checked_add(1)
            .expect("lifecycle serial exhausted");
        self.serial
    }
    fn reply(effects: &mut Vec<Effect>, request: Request, result: Result<Reply, Error>) {
        effects.push(Effect::Reply(request, result));
    }
    fn cancel_timer(&mut self, id: Id) {
        let Some(b) = self
            .items
            .get_mut(&id)
            .and_then(|item| item.budget.as_mut())
        else {
            return;
        };
        if let Some((start, deadline)) = b.running.take() {
            self.deadlines.remove(&deadline);
            b.remaining = b.remaining.saturating_sub(self.now - start);
        }
    }
    fn timer_should_run(&self, item: &Item) -> bool {
        let hover_paused = item.hover
            && match self.settings.hover {
                Hover::Always => true,
                Hover::DefaultOnly => item.notice.timeout == -1,
                Hover::Never => false,
            };
        item.input_ready()
            && !self.suspended
            && !hover_paused
            && !item.expanded
            && !item.menu
            && self.selected != Some(item.revision.id)
    }

    fn update_timers(&mut self) {
        let updates: Vec<_> = self.deadline_changes().collect();
        for (id, revision, remaining, run) in updates {
            if run {
                let deadline = Deadline {
                    due: self.now.saturating_add(remaining),
                    generation: self.serial(),
                    revision,
                };
                self.items
                    .get_mut(&id)
                    .unwrap()
                    .budget
                    .as_mut()
                    .unwrap()
                    .running = Some((self.now, deadline));
                self.deadlines.insert(deadline);
            } else {
                self.cancel_timer(id);
            }
        }
    }

    fn deadline_changes(&self) -> impl Iterator<Item = (Id, Revision, Millis, bool)> + '_ {
        self.items.values().filter_map(|item| {
            let b = item.budget?;
            let run = self.timer_should_run(item);
            (run != b.running.is_some()).then_some((
                item.revision.id,
                item.revision,
                b.remaining,
                run,
            ))
        })
    }

    fn expire(&mut self, wake: Deadline, effects: &mut Vec<Effect>) {
        if self.next_deadline() != Some(wake) {
            return;
        }
        for _ in 0..DISPATCH_LIMIT {
            let Some(deadline) = self.next_deadline().filter(|d| d.due <= self.now) else {
                break;
            };
            let id = deadline.revision.id;
            let end = self.items[&id].budget.unwrap().end;
            match end {
                Expiration::Retain => {
                    self.hide(id, effects);
                    let item = self.items.get_mut(&id).unwrap();
                    item.state = State::Retained;
                    item.budget = None;
                }
                Expiration::Close => self.close(id, Reason::Expired, effects),
            }
        }
    }

    /// The timestamp is an observed monotonic millisecond value. Suspend and
    /// resume events stop and restart visible timers on the same timeline.
    /// Due timers run only when their wake event reaches the head of the queue.
    pub fn step(&mut self, at: Millis, event: Event) -> Vec<Effect> {
        self.now = self.now.max(at);
        let mut effects = Vec::new();
        let before = self.next_deadline();
        let early_wake = matches!(event, Event::Wake(d) if Some(d) == before && d.due > self.now);
        match event {
            Event::Notify {
                request,
                sender,
                replaces,
                notice,
                wall_timestamp,
            } => {
                let result = self.notify(sender, replaces, notice, wall_timestamp, &mut effects);
                Self::reply(&mut effects, request, result.map(Reply::Accepted));
            }
            Event::Close {
                request,
                sender,
                id,
            } => {
                let result = match self.items.get(&id) {
                    None => Err(Error::UnknownClose),
                    Some(i) if i.owner.is_some_and(|o| o != sender) => Err(Error::AccessDenied),
                    Some(_) => {
                        self.close(id, Reason::Client, &mut effects);
                        Ok(Reply::Done)
                    }
                };
                Self::reply(&mut effects, request, result);
            }
            Event::Disconnect(sender) => {
                for item in self
                    .items
                    .values_mut()
                    .filter(|item| item.owner == Some(sender))
                {
                    item.owner = None;
                }
            }
            Event::Outputs(outputs) => self.outputs = outputs,
            Event::Settings(settings) => self.settings = settings,
            Event::Reconfigure { settings, outputs } => {
                self.settings = settings;
                self.outputs = outputs;
            }
            Event::Presented(view) => self.presented(view, &mut effects),
            Event::Pause {
                view,
                reason,
                active,
            } => {
                if let Some(i) = self
                    .items
                    .get_mut(&view.revision.id)
                    .filter(|i| i.matches_view(view) && i.input_ready())
                {
                    match reason {
                        Pause::Hover => i.hover = active,
                        Pause::Expanded => i.expanded = active,
                        Pause::Menu => i.menu = active,
                    }
                }
            }
            Event::Suspend(value) => self.suspended = value,
            Event::Wake(deadline) => self.expire(deadline, &mut effects),
            Event::AccountImages { view, bytes } => self.account_images(view, bytes, &mut effects),
            Event::DecodeImage(revision) => self.request_image(revision, &mut effects),
            Event::ImageReady { job, image } => self.image_ready(job, image, &mut effects),
            Event::StorageResult { job, saved } => {
                if let Some(i) = self
                    .items
                    .get_mut(&job.revision.id)
                    .filter(|i| i.storage_job == Some(job))
                {
                    i.storage_job = None;
                    // A failed replace may leave the preceding committed copy.
                    // Keep the invalidation obligation until deletion or close.
                    i.saved_or_pending |= saved;
                }
            }
            event => self.interaction(event, &mut effects),
        }
        self.reconcile(&mut effects);
        self.update_timers();
        let after = self.next_deadline();
        if before != after || early_wake {
            effects.push(Effect::Deadline(after));
        }
        effects
    }

    /// Usable by the replay harness and debug adapters after each commit.
    pub fn check_invariants(&self) -> bool {
        let mut assigned = BTreeSet::new();
        let stacks_valid = self.stacks.iter().all(|(output, views)| {
            views.len() <= self.slots(*output)
                && views.iter().all(|view| {
                    self.items.get(&view.revision.id).is_some_and(|item| {
                        assigned.insert(view.revision.id)
                            && item.view == Some(*view)
                            && item.notice.output == *output
                            && item.state == State::Visible
                            && self.eligible(item)
                    })
                })
        });
        let mut timers = BTreeSet::new();
        stacks_valid
            && self.selection_is_valid()
            && self.deadline_changes().next().is_none()
            && (!self.locked() || !self.pending_open)
            && self.items.iter().all(|(&id, item)| {
                let view_ok = (item.state == State::Visible) == assigned.contains(&id)
                    && item.view.is_some() == assigned.contains(&id)
                    && (!item.confirmed || item.view.is_some());
                let timer_ok =
                    item.budget
                        .and_then(|budget| budget.running)
                        .is_none_or(|(start, d)| {
                            start <= self.now
                                && d.revision == item.revision
                                && !self.suspended
                                && item.input_ready()
                                && timers.insert(d)
                        });
                id == item.revision.id
                    && item.replacing.is_none()
                    && view_ok
                    && timer_ok
                    && (item.state != State::Retained || item.budget.is_none())
            })
            && timers == self.deadlines
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_wrap_skips_live_ids_and_rejects_old_lifetime_effects() {
        let outputs = Outputs {
            active: BTreeMap::from([(
                1,
                OutputInfo {
                    slots: 5,
                    fullscreen: false,
                },
            )]),
            focused: Some(1),
            fallback: Some(1),
        };
        let mut engine = Engine::new(
            Settings {
                persistent: true,
                ..Settings::default()
            },
            outputs,
        );
        let fresh = || Event::Notify {
            request: 1,
            sender: 1,
            replaces: None,
            wall_timestamp: 0,
            notice: Notice {
                app_name: "app".into(),
                summary: "".into(),
                body: "".into(),
                category: None,
                tag: None,
                actions: vec![],
                urgency: Urgency::Normal,
                resident: false,
                transient: false,
                timeout: 10,
                output: 1,
                image: None,
                adapter_bytes: 0,
                raw_image_bytes: 0,
            },
        };
        let step = |core: &mut Engine, event| {
            let effects = core.step(0, event);
            assert!(core.check_invariants());
            effects
        };
        let accepted = |effects: &[Effect]| {
            effects
                .iter()
                .find_map(|effect| match *effect {
                    Effect::Reply(_, Ok(Reply::Accepted(v))) => Some(v),
                    _ => None,
                })
                .unwrap()
        };
        let one = accepted(&step(&mut engine, fresh()));
        let two_effects = step(&mut engine, fresh());
        let two = accepted(&two_effects);
        let old_storage = two_effects
            .iter()
            .find_map(|e| match *e {
                Effect::Save { job, .. } => Some(job),
                _ => None,
            })
            .unwrap();
        let old_view = engine.item(two.id).unwrap().view().unwrap();
        step(&mut engine, Event::Presented(old_view));
        let old_timer = engine.next_deadline().unwrap();
        let old_media = step(&mut engine, Event::DecodeImage(two))
            .iter()
            .find_map(|e| match *e {
                Effect::DecodeImage(job) => Some(job),
                _ => None,
            })
            .unwrap();
        step(
            &mut engine,
            Event::Close {
                request: 2,
                sender: 1,
                id: two.id,
            },
        );
        engine.last_id = u32::MAX - 1;
        let edge = accepted(&step(&mut engine, fresh()));
        assert_eq!(edge.id.get(), u32::MAX);
        let reused = accepted(&step(&mut engine, fresh()));
        assert_eq!(one.id.get(), 1);
        assert_eq!(reused.id, two.id);
        assert_ne!(reused.serial, two.serial);
        let before = engine.clone();
        for stale in [
            Event::Presented(old_view),
            Event::DismissView(old_view),
            Event::Wake(old_timer),
            Event::ImageReady {
                job: old_media,
                image: Some(Image(vec![7; 3].into())),
            },
            Event::StorageResult {
                job: old_storage,
                saved: true,
            },
        ] {
            assert!(step(&mut engine, stale).is_empty());
            assert_eq!(engine, before);
        }
        println!(
            "WRAP last={} skipped_zero=true skipped_live={} reused={}",
            edge.id, one.id, reused.id
        );
    }
}
