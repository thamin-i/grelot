use super::*;

impl Engine {
    fn check_scope(&self, output: Option<Output>) -> Result<(), Error> {
        if self.locked() {
            return Err(Error::Locked);
        }
        if output.is_some_and(|o| !self.outputs.active.contains_key(&o)) {
            return Err(Error::UnknownOutput);
        }
        Ok(())
    }

    fn target(&self, target: &Target, allow_hidden: bool) -> Result<Id, Error> {
        self.check_scope(target.output)?;
        let in_scope = |item: &Item| target.output.is_none_or(|o| o == item.notice.output);
        if let Some(id) = target.id {
            return self
                .items
                .get(&id)
                .filter(|item| in_scope(item) && (allow_hidden || item.input_ready()))
                .map(|_| id)
                .ok_or(Error::NoTarget);
        }
        if let Some(id) = self
            .selected
            .filter(|id| self.items[id].input_ready() && in_scope(&self.items[id]))
        {
            return Ok(id);
        }
        let policy = self.settings.targeting;
        self.items
            .values()
            .filter(|item| {
                let focused = matches!(
                    policy,
                    TargetPolicy::NewestFocused | TargetPolicy::OldestFocused
                );
                item.input_ready()
                    && in_scope(item)
                    && (!focused
                        || target.output.is_some()
                        || self.outputs.focused == Some(item.notice.output))
            })
            .max_by_key(|item| match policy {
                TargetPolicy::NewestFocused | TargetPolicy::NewestGlobal => (0, item.arrival),
                TargetPolicy::OldestFocused | TargetPolicy::OldestGlobal => {
                    (0, u64::MAX - item.arrival)
                }
                TargetPolicy::HighestUrgency => (item.notice.urgency as u8, item.arrival),
            })
            .map(|i| i.revision.id)
            .ok_or(Error::NoTarget)
    }

    pub(super) fn select(&mut self, selected: Option<Id>, effects: &mut Vec<Effect>) {
        self.selected = selected;
        self.selected_action = None;
        self.publish_selection(effects);
    }

    pub(super) fn publish_selection(&mut self, effects: &mut Vec<Effect>) {
        self.selection_generation = self.serial();
        effects.push(Effect::Selection {
            view: self.selected.and_then(|id| self.items[&id].view),
            action: self.selected_action.clone(),
            generation: self.selection_generation,
        });
    }
    pub(super) fn selection_is_valid(&self) -> bool {
        self.selected
            .is_none_or(|id| self.items.get(&id).is_some_and(|item| item.view.is_some()))
    }

    fn navigate(&self, output: Option<Output>, direction: Navigation) -> Result<Id, Error> {
        let id = self.target(&Target { id: None, output }, false)?;
        if self.selected != Some(id) {
            return Ok(id);
        }
        let stack = self.stack(self.items[&id].notice.output);
        let mut visible: Vec<_> = stack
            .iter()
            .map(|view| view.revision.id)
            .filter(|id| self.items[id].input_ready())
            .collect();
        if direction == Navigation::Previous {
            visible.reverse();
        }
        let index = visible.iter().position(|v| *v == id).unwrap();
        Ok(visible[(index + 1) % visible.len()])
    }

    fn dismiss(&mut self, id: Id, excluding: &BTreeSet<Id>, effects: &mut Vec<Effect>) {
        let neighbor = if self.selected == Some(id) {
            let item = &self.items[&id];
            let stack = self.stack(item.notice.output);
            stack
                .iter()
                .position(|v| v.revision.id == id)
                .and_then(|index| {
                    stack[index + 1..]
                        .iter()
                        .chain(stack[..index].iter().rev())
                        .map(|v| v.revision.id)
                        .find(|other| {
                            !excluding.contains(other)
                                && self.items.get(other).is_some_and(Item::input_ready)
                        })
                })
        } else {
            None
        };
        if self.selected == Some(id) {
            self.select(neighbor, effects);
        }
        self.close(id, Reason::Dismissed, effects);
    }

    fn invoke(
        &mut self,
        id: Id,
        key: String,
        token: Option<String>,
        effects: &mut Vec<Effect>,
    ) -> Result<(), Error> {
        if self.locked() {
            return Err(Error::Locked);
        }
        let item = self.items.get(&id).ok_or(Error::NoTarget)?;
        let recipient = item
            .owner
            .filter(|_| item.notice.actions.iter().any(|a| a.key == key))
            .ok_or(Error::ActionUnavailable)?;
        let resident = item.notice.resident;
        if let Some(token) = token.filter(|s| !s.is_empty()) {
            effects.push(Effect::ActivationToken {
                recipient,
                id,
                token,
            });
        }
        effects.push(Effect::ActionInvoked { recipient, id, key });
        if !resident {
            if self.selected == Some(id) {
                self.select(None, effects);
            }
            self.close(id, Reason::Dismissed, effects);
        }
        Ok(())
    }

    fn set_pending(&mut self, open: bool, effects: &mut Vec<Effect>) {
        if self.pending_open == open {
            return;
        }
        self.pending_open = open;
        self.pending_generation = self.serial();
        effects.push(Effect::Pending {
            open,
            generation: self.pending_generation,
        });
    }
    fn pending_input(&self, generation: u64) -> bool {
        self.pending_open && !self.locked() && self.pending_generation == generation
    }

    fn change_suppression(&mut self, effects: &mut Vec<Effect>) {
        let wanted = self.auto_locked || !self.holds.is_empty();
        match (wanted, self.locked()) {
            (true, false) => {
                let generation = self.serial();
                self.suppression = Some(Suppression {
                    generation,
                    ui: false,
                    audio: false,
                });
                if self.selected.is_some() {
                    self.select(None, effects);
                }
                self.set_pending(false, effects);
                effects.push(Effect::HideAll(generation));
                effects.push(Effect::StopAudio(generation));
            }
            (false, true) => {
                let generation = self.suppression.take().unwrap().generation;
                effects.push(Effect::SuppressionEnded(generation));
            }
            _ => {}
        }
    }

    fn acknowledge(&mut self, generation: u64, ui: bool, effects: &mut Vec<Effect>) {
        if let Some(s) = self
            .suppression
            .as_mut()
            .filter(|s| s.generation == generation)
        {
            if ui {
                s.ui = true;
            } else {
                s.audio = true;
            }
            if s.ui && s.audio {
                let mut ready: Vec<_> = self
                    .holds
                    .iter_mut()
                    .filter_map(|(hold, pending)| {
                        pending
                            .take()
                            .map(|(sequence, request)| (sequence, request, hold.clone()))
                    })
                    .collect();
                ready.sort_unstable_by_key(|(sequence, _, _)| *sequence);
                for (_, request, hold) in ready {
                    Self::reply(effects, request, Ok(Reply::Hold(hold)));
                }
            }
        }
    }

    pub(super) fn interaction(&mut self, event: Event, effects: &mut Vec<Effect>) {
        match event {
            Event::Focus { request, target } => {
                let result = self.target(&target, false).map(|id| {
                    self.select(Some(id), effects);
                    Reply::Done
                });
                Self::reply(effects, request, result);
            }
            Event::Navigate {
                request,
                output,
                direction,
            } => {
                let result = self.navigate(output, direction).map(|id| {
                    self.select(Some(id), effects);
                    Reply::Done
                });
                Self::reply(effects, request, result);
            }
            Event::ExitInteraction => {
                if self.selected.is_some() {
                    self.select(None, effects);
                }
            }
            Event::Expandable { view, expandable } => {
                if let Some(item) = self
                    .items
                    .get_mut(&view.revision.id)
                    .filter(|i| i.matches_view(view))
                {
                    item.expandable = expandable;
                    if !expandable && std::mem::take(&mut item.expanded) {
                        effects.push(Effect::Expand {
                            view,
                            expanded: false,
                        });
                    }
                }
            }
            Event::ToggleExpand { request, target } => {
                let result = self.target(&target, false).and_then(|id| {
                    let item = self.items.get_mut(&id).unwrap();
                    if !item.expandable {
                        return Err(Error::ActionUnavailable);
                    }
                    item.expanded = !item.expanded;
                    effects.push(Effect::Expand {
                        view: item.view.unwrap(),
                        expanded: item.expanded,
                    });
                    Ok(Reply::Done)
                });
                Self::reply(effects, request, result);
            }
            Event::ShowActions { request, target } => {
                let result = self.target(&target, false).and_then(|id| {
                    let item = &self.items[&id];
                    if item.owner.is_none() || item.notice.actions.is_empty() {
                        return Err(Error::ActionUnavailable);
                    }
                    let view = item.view.unwrap();
                    self.select(Some(id), effects);
                    effects.push(Effect::ActionPicker(view));
                    // The view reports its menu pause when it opens.
                    Ok(Reply::Done)
                });
                Self::reply(effects, request, result);
            }
            Event::SelectAction {
                view,
                generation,
                key,
            } => {
                let id = view.revision.id;
                if self.selected == Some(id)
                    && self.selection_generation == generation
                    && self.items.get(&id).is_some_and(|item| {
                        item.matches_view(view)
                            && item.input_ready()
                            && key
                                .as_ref()
                                .is_none_or(|key| item.notice.actions.iter().any(|a| &a.key == key))
                    })
                {
                    self.selected_action = key;
                    self.publish_selection(effects);
                }
            }
            Event::Dismiss { request, target } => {
                let result = self.target(&target, true).map(|id| {
                    self.dismiss(id, &BTreeSet::new(), effects);
                    Reply::Done
                });
                Self::reply(effects, request, result);
            }
            Event::DismissView(view) => {
                if self
                    .items
                    .get(&view.revision.id)
                    .is_some_and(|i| i.matches_view(view) && i.input_ready())
                {
                    self.dismiss(view.revision.id, &BTreeSet::new(), effects);
                }
            }
            Event::DismissAll { request, output } => {
                let result = self.check_scope(output).map(|()| {
                    let victims: BTreeSet<_> = self
                        .items()
                        .filter(|i| i.input_ready() && output.is_none_or(|o| o == i.notice.output))
                        .map(|i| i.revision.id)
                        .collect();
                    for &id in &victims {
                        self.dismiss(id, &victims, effects);
                    }
                    Reply::Dismissed(victims.len())
                });
                Self::reply(effects, request, result);
            }
            Event::OpenPending { request } => {
                let result = self.check_scope(None).map(|()| {
                    if self.selected.is_some() {
                        self.select(None, effects);
                    }
                    self.set_pending(true, effects);
                    Reply::Done
                });
                Self::reply(effects, request, result);
            }
            Event::ClosePending => self.set_pending(false, effects),
            Event::DismissPending {
                revision,
                generation,
            } => {
                if self.pending_input(generation)
                    && self
                        .items
                        .get(&revision.id)
                        .is_some_and(|i| i.revision == revision && !i.notice.transient)
                {
                    self.dismiss(revision.id, &BTreeSet::new(), effects);
                }
            }
            Event::DismissAllPending { generation } => {
                if self.pending_input(generation) {
                    let victims: BTreeSet<_> =
                        self.pending().map(|item| item.revision.id).collect();
                    for &id in &victims {
                        self.dismiss(id, &victims, effects);
                    }
                    if let Some((&last, _)) = self.recovered.last_key_value() {
                        effects.push(Effect::DeleteRecoveredThrough(last));
                    }
                }
            }
            Event::InstallRecovered(rows) => {
                for row in rows {
                    self.recovered.insert(row.row, row);
                }
                effects.push(Effect::PendingChanged);
            }
            Event::RemoveRecovered(rows) => {
                let mut changed = false;
                for row in rows {
                    changed |= self.recovered.remove(&row).is_some();
                }
                if changed {
                    effects.push(Effect::PendingChanged);
                }
            }
            Event::DismissRecovered { row, generation } => {
                if self.pending_input(generation) && self.recovered.contains_key(&row) {
                    effects.push(Effect::DeleteRecovered(row));
                }
            }
            Event::DismissReplay(row) => {
                if !self.locked() && self.recovered.contains_key(&row) {
                    effects.push(Effect::DeleteRecovered(row));
                }
            }
            Event::Invoke {
                request,
                target,
                token,
            } => {
                let result = self
                    .target(&target, false)
                    .and_then(|id| self.invoke(id, "default".into(), token, effects))
                    .map(|()| Reply::Done);
                Self::reply(effects, request, result);
            }
            Event::Action { source, key, token } => {
                let view_valid = |view: View| {
                    self.items
                        .get(&view.revision.id)
                        .is_some_and(|i| i.matches_view(view) && i.input_ready())
                };
                let target = match source {
                    ActionSource::Toast(view) if view_valid(view) => Some(view.revision.id),
                    ActionSource::Selection { view, generation }
                        if view_valid(view)
                            && self.selection_generation == generation
                            && self.selected == Some(view.revision.id) =>
                    {
                        Some(view.revision.id)
                    }
                    ActionSource::Pending {
                        revision,
                        generation,
                    } if self.pending_input(generation)
                        && self
                            .items
                            .get(&revision.id)
                            .is_some_and(|i| i.revision == revision && !i.notice.transient) =>
                    {
                        Some(revision.id)
                    }
                    _ => None,
                };
                if let Some(id) = target {
                    let _ = self.invoke(id, key, token, effects);
                }
            }
            Event::Acquire { request, hold } => {
                if hold.is_empty()
                    || hold.contains(['\n', '\r', '\0'])
                    || self.holds.contains_key(&hold)
                {
                    Self::reply(effects, request, Err(Error::InvalidArgs));
                } else if self.suppression.as_ref().is_some_and(|s| s.ui && s.audio) {
                    self.holds.insert(hold.clone(), None);
                    Self::reply(effects, request, Ok(Reply::Hold(hold)));
                } else {
                    let sequence = self.serial();
                    self.holds.insert(hold, Some((sequence, request)));
                    self.change_suppression(effects);
                }
            }
            Event::CheckHold { request, hold } => {
                let status = match self.holds.get(&hold) {
                    None => HoldState::Absent,
                    Some(Some(_)) => HoldState::Pending,
                    Some(None) => HoldState::Active,
                };
                Self::reply(effects, request, Ok(Reply::HoldStatus(status)));
            }
            Event::Release { request, hold } => {
                if let Some(pending) = self.holds.remove(&hold) {
                    if let Some((_, waiting)) = pending {
                        Self::reply(effects, waiting, Err(Error::Cancelled));
                    }
                    self.change_suppression(effects);
                    Self::reply(effects, request, Ok(Reply::Done));
                } else {
                    Self::reply(effects, request, Err(Error::AccessDenied));
                }
            }
            Event::AutomaticLock(locked) => {
                self.auto_locked = locked;
                self.change_suppression(effects);
            }
            Event::UiSuppressed(generation) => self.acknowledge(generation, true, effects),
            Event::AudioSuppressed(generation) => self.acknowledge(generation, false, effects),
            _ => unreachable!("event handled by the lifecycle dispatcher"),
        }
    }
}
