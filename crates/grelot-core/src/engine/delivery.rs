use super::*;
use std::cmp::Reverse;

impl Engine {
    fn allocate(&self) -> Option<Id> {
        let mut candidate = self.last_id;
        // A free value appears after at most one pass over the occupied IDs.
        for _ in 0..=self.items.len() {
            candidate = candidate.wrapping_add(1).max(1);
            let id = Id::new(candidate).unwrap();
            if !self.items.contains_key(&id) {
                return Some(id);
            }
        }
        None
    }

    fn predecessor(&self, sender: Sender, notice: &Notice) -> Option<Id> {
        let tag = notice.tag.as_deref().filter(|s| !s.is_empty())?;
        if notice.app_name.is_empty() {
            return None;
        }
        self.items
            .values()
            .filter(|item| {
                let old = &item.notice;
                old.urgency != Urgency::Critical
                    && !old.resident
                    && old.app_name == notice.app_name
                    && old.tag.as_deref() == Some(tag)
                    && item.owner.is_none_or(|owner| owner == sender)
            })
            .max_by_key(|item| item.arrival)
            .map(|item| item.revision.id)
    }

    fn fits(&self, exclude: Option<Id>, incoming: &Notice, decoded_image_bytes: u64) -> bool {
        let ordinary = incoming.urgency != Urgency::Critical;
        let mut count = 1_u64;
        let mut bytes = u128::from(incoming.bytes()) + u128::from(decoded_image_bytes);
        let mut ordinary_count = u64::from(ordinary);
        let mut ordinary_bytes = if ordinary { bytes } else { 0 };
        for item in self
            .items()
            .filter(|item| Some(item.revision.id) != exclude)
        {
            let size = u128::from(item.notice.bytes()) + u128::from(item.decoded_image_bytes);
            count += 1;
            bytes += size;
            if item.notice.urgency != Urgency::Critical {
                ordinary_count += 1;
                ordinary_bytes += size;
            }
        }
        let limits = self.settings.limits;
        count <= u64::from(limits.count)
            && bytes <= u128::from(limits.bytes)
            && ordinary_count <= u64::from(limits.count.saturating_sub(limits.critical_count))
            && ordinary_bytes <= u128::from(limits.bytes.saturating_sub(limits.critical_bytes))
    }

    pub(super) fn notify(
        &mut self,
        sender: Sender,
        replaces: Option<Id>,
        mut notice: Notice,
        wall_timestamp: u64,
        effects: &mut Vec<Effect>,
    ) -> Result<Revision, Error> {
        if notice.timeout < -1 {
            return Err(Error::InvalidArgs);
        }
        // A disabled tag remains unrecognized for the lifetime of this
        // revision, even if a later configuration enables tag matching.
        if !self.settings.stack_tags {
            notice.tag = None;
        }
        let predecessor = if let Some(id) = replaces {
            let item = self.items.get(&id).ok_or(Error::StaleReplacement)?;
            if item.owner.is_some_and(|owner| owner != sender) {
                return Err(Error::AccessDenied);
            }
            None
        } else {
            self.predecessor(sender, &notice)
        };
        let excluded = replaces.or(predecessor);
        if !self.fits(excluded, &notice, 0) {
            notice.image = None;
            notice.raw_image_bytes = 0;
            if !self.fits(excluded, &notice, 0) {
                if !self.locked() {
                    effects.push(Effect::CapacityWarning)
                }
                return Err(Error::LimitsExceeded);
            }
        }
        let id = replaces
            .or_else(|| self.allocate())
            .ok_or(Error::LimitsExceeded)?;
        if replaces.is_none() {
            self.last_id = id.get();
        }
        notice.output = self.outputs.resolve(notice.output);
        let serial = self.serial();
        let revision = Revision { id, serial };
        let inherited = predecessor.and_then(|id| {
            let item = &self.items[&id];
            item.view.filter(|_| item.notice.output == notice.output)
        });
        if let Some(old) = predecessor {
            self.close(old, Reason::Superseded, effects);
        }
        if let Some(view) = inherited {
            effects.push(Effect::InheritSlot {
                revision,
                previous: view,
            });
        }
        self.cancel_timer(id);
        let old = self.items.remove(&id);
        let arrival = old.as_ref().map_or(serial, |item| item.arrival);
        let original_timestamp = old
            .as_ref()
            .map_or(wall_timestamp, |item| item.original_timestamp);
        let old_view = old.as_ref().and_then(|item| item.view);
        if self.selected == Some(id) {
            let unchanged = self.selected_action.as_ref().is_some_and(|key| {
                let previous = old
                    .as_ref()
                    .and_then(|item| item.notice.actions.iter().find(|action| &action.key == key));
                previous.is_some()
                    && previous == notice.actions.iter().find(|action| &action.key == key)
            });
            if !unchanged {
                self.selected_action = None;
            }
        }
        let replacing = old_view.filter(|_| old.as_ref().unwrap().notice.output == notice.output);
        if replacing.is_none() {
            if let Some(old_view) = old_view {
                effects.push(Effect::Hide(old_view));
                if self.selected == Some(id) {
                    self.select(None, effects);
                }
            }
        }
        let save = self.settings.persistent && !notice.transient;
        let storage_job = save.then_some(Job {
            revision,
            generation: serial,
        });
        if save {
            effects.push(Effect::Save {
                job: storage_job.unwrap(),
                original_timestamp,
                lifetime: arrival,
            });
        } else if old.as_ref().is_some_and(|item| item.saved_or_pending) {
            effects.push(Effect::InvalidateSaved(arrival));
        }
        let pending_changed =
            !notice.transient || old.as_ref().is_some_and(|item| !item.notice.transient);
        let budget = Budget::from_notice(&notice, self.settings);
        self.items.insert(
            id,
            Item {
                revision,
                arrival,
                original_timestamp,
                owner: Some(sender),
                notice,
                state: if replacing.is_some() || inherited.is_some() {
                    State::Visible
                } else {
                    State::Waiting
                },
                view: None,
                replacing,
                confirmed: false,
                budget,
                hover: false,
                expanded: false,
                expandable: false,
                menu: false,
                sound_eligible: true,
                image_job: None,
                decoded_image_bytes: 0,
                storage_job,
                saved_or_pending: save,
            },
        );
        if pending_changed {
            effects.push(Effect::PendingChanged);
        }
        Ok(revision)
    }

    pub(super) fn hide(&mut self, id: Id, effects: &mut Vec<Effect>) {
        self.cancel_timer(id);
        let item = self.items.get_mut(&id).unwrap();
        if let Some(view) = item.view.take().or_else(|| item.replacing.take()) {
            effects.push(Effect::Hide(view));
        }
        item.confirmed = false;
        item.hover = false;
        item.expanded = false;
        item.expandable = false;
        item.menu = false;
        if item.state == State::Visible {
            item.state = State::Waiting;
        }
    }

    pub(super) fn close(&mut self, id: Id, reason: Reason, effects: &mut Vec<Effect>) {
        self.hide(id, effects);
        let item = self.items.remove(&id).unwrap();
        if self.selected == Some(id) {
            self.select(None, effects);
        }
        if item.saved_or_pending {
            effects.push(Effect::InvalidateSaved(item.arrival));
        }
        if !item.notice.transient {
            effects.push(Effect::PendingChanged);
        }
        if let Some(recipient) = item.owner {
            effects.push(Effect::Closed {
                recipient,
                id,
                reason,
            });
        }
    }

    fn suppressed(&self, item: &Item) -> bool {
        self.locked()
            || self
                .outputs
                .active
                .get(&item.notice.output)
                .is_some_and(|output| {
                    output.fullscreen
                        && match self.settings.fullscreen {
                            Fullscreen::Show => false,
                            Fullscreen::CriticalOnly => item.notice.urgency != Urgency::Critical,
                            Fullscreen::Suppress => true,
                        }
                })
    }

    pub(super) fn slots(&self, output: Output) -> usize {
        self.outputs
            .active
            .get(&output)
            .map_or(0, |info| info.slots.min(self.settings.max_visible))
    }
    pub(super) fn eligible(&self, item: &Item) -> bool {
        !self.suppressed(item) && item.state != State::Retained
    }

    pub(super) fn presented(&mut self, view: View, effects: &mut Vec<Effect>) {
        if let Some(item) = self
            .items
            .get_mut(&view.revision.id)
            .filter(|item| item.matches_view(view) && !item.confirmed)
        {
            item.confirmed = true;
            if std::mem::take(&mut item.sound_eligible) {
                effects.push(Effect::FirstDisplay(view.revision));
            }
        }
    }

    pub(super) fn reconcile(&mut self, effects: &mut Vec<Effect>) {
        let moved: Vec<_> = self
            .items
            .iter()
            .filter_map(|(&id, item)| {
                let next = self.outputs.resolve(item.notice.output);
                (next != item.notice.output).then_some((id, next))
            })
            .collect();
        for (id, output) in moved {
            self.hide(id, effects);
            self.items.get_mut(&id).unwrap().notice.output = output;
            if self.selected == Some(id) {
                self.select(None, effects);
            }
        }

        let mut groups: BTreeMap<_, Vec<Id>> = BTreeMap::new();
        let mut hidden = Vec::new();
        let mut suppressed = Vec::new();
        for (&id, item) in &self.items {
            if self.suppressed(item) {
                suppressed.push(id);
            }
            if self.eligible(item) && self.slots(item.notice.output) > 0 {
                groups.entry(item.notice.output).or_default().push(id);
            } else if item.state == State::Visible {
                hidden.push(id);
            }
        }
        for id in suppressed {
            let item = self.items.get_mut(&id).unwrap();
            item.sound_eligible = false;
            item.image_job = None;
        }
        for id in hidden {
            self.hide(id, effects);
        }

        let mut stacks = BTreeMap::new();
        for (output, ids) in groups {
            let order = self.admit(output, ids, effects);
            let mut views = Vec::with_capacity(order.len());
            for id in order {
                let item = &self.items[&id];
                let view = if let Some(view) = item.view {
                    view
                } else {
                    let view = View {
                        revision: item.revision,
                        generation: self.serial(),
                    };
                    let item = self.items.get_mut(&id).unwrap();
                    item.state = State::Visible;
                    item.view = Some(view);
                    effects.push(Effect::Show {
                        view,
                        output,
                        replacing: item.replacing.take(),
                    });
                    view
                };
                views.push(view);
            }
            if self.stack(output) != views {
                effects.push(Effect::Restack {
                    output,
                    views: views.clone(),
                });
            }
            stacks.insert(output, views);
        }
        for output in self
            .stacks
            .keys()
            .filter(|output| !stacks.contains_key(output))
        {
            effects.push(Effect::Restack {
                output: *output,
                views: Vec::new(),
            });
        }
        self.stacks = stacks;
        if !self.selection_is_valid() {
            self.select(None, effects);
        } else if let Some(id) = self.selected {
            // A replacement may preserve selection but invalidates old input.
            if let Some(view) = self.items[&id].view {
                if effects
                    .iter()
                    .any(|e| matches!(e,Effect::Show{view:v,..} if *v==view))
                {
                    self.publish_selection(effects);
                }
            }
        }
    }

    fn admit(&mut self, output: Output, ids: Vec<Id>, effects: &mut Vec<Effect>) -> Vec<Id> {
        let limit = self.slots(output);
        let priority = |id: &Id| self.items[id].notice.urgency == Urgency::Critical;
        let (mut visible, mut waiting): (Vec<_>, Vec<_>) = ids
            .into_iter()
            .partition(|id| self.items[id].state == State::Visible);
        let admission = |id: &Id| (Reverse(priority(id)), self.items[id].arrival);
        visible.sort_unstable_by_key(admission);
        waiting.sort_unstable_by_key(admission);

        let mut hidden = visible.split_off(visible.len().min(limit));
        // Critical waiters take free slots first and then preempt the oldest
        // visible ordinary item. Ordinary waiters never displace a view.
        for id in waiting {
            if visible.len() < limit {
                visible.push(id);
            } else if priority(&id) {
                if let Some(index) = visible.iter().position(|v| !priority(v)) {
                    hidden.push(std::mem::replace(&mut visible[index], id));
                }
            } else {
                break;
            }
        }
        for id in hidden {
            self.hide(id, effects);
        }
        visible.sort_unstable_by_key(|id| {
            let item = &self.items[id];
            match self.settings.stack {
                Stack::OldestFirst => (0, item.arrival),
                Stack::NewestFirst => (0, u64::MAX - item.arrival),
                Stack::UrgencyFirst => (
                    Urgency::Critical as u8 - item.notice.urgency as u8,
                    item.arrival,
                ),
            }
        });
        visible
    }

    pub(super) fn account_images(&mut self, view: View, bytes: u64, effects: &mut Vec<Effect>) {
        let id = view.revision.id;
        let Some(item) = self
            .items
            .get(&id)
            .filter(|i| i.matches_view(view) && !self.suppressed(i))
        else {
            return;
        };
        if bytes < item.decoded_image_bytes || self.fits(Some(id), &item.notice, bytes) {
            self.items.get_mut(&id).unwrap().decoded_image_bytes = bytes;
            effects.push(Effect::ImagesAdmitted(view));
        }
    }

    pub fn media_suppressed(&self, id: Id) -> bool {
        self.items.get(&id).is_none_or(|item| self.suppressed(item))
    }

    pub(super) fn request_image(&mut self, revision: Revision, effects: &mut Vec<Effect>) {
        if !self
            .items
            .get(&revision.id)
            .is_some_and(|i| i.revision == revision && !self.suppressed(i))
        {
            return;
        }
        let job = Job {
            revision,
            generation: self.serial(),
        };
        self.items.get_mut(&revision.id).unwrap().image_job = Some(job);
        effects.push(Effect::DecodeImage(job));
    }

    pub(super) fn image_ready(
        &mut self,
        job: Job,
        image: Option<Image>,
        effects: &mut Vec<Effect>,
    ) {
        let id = job.revision.id;
        let Some(item) = self.items.get_mut(&id).filter(|i| i.image_job == Some(job)) else {
            return;
        };
        item.image_job = None;
        let Some(image) = image else { return };
        let decoded = item.decoded_image_bytes;
        let mut proposed = item.notice.clone();
        proposed.image = Some(image);
        if self.fits(Some(id), &proposed, decoded) {
            let item = self.items.get_mut(&id).unwrap();
            item.notice.image = proposed.image;
            if let Some(view) = item.view {
                effects.push(Effect::RefreshImage(view));
            }
        }
    }
}
