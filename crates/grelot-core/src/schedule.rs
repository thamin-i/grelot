use crate::{Millis, Request, Revision};
use std::collections::{BTreeSet, VecDeque};

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Deadline {
    pub due: Millis,
    /// Orders equal deadlines and distinguishes restarts of the same timer.
    pub generation: u64,
    pub revision: Revision,
}

pub const DISPATCH_LIMIT: usize = 64;
const CAPACITY: usize = 256;
const RESERVED: usize = 32;

/// A FIFO for the adapter to protect with its own synchronization. Reserve
/// completion space before dispatching work. Reservation alone has no order.
#[derive(Debug)]
pub struct BatchQueue<T> {
    events: VecDeque<T>,
    completions: BTreeSet<Request>,
}
impl<T> Default for BatchQueue<T> {
    fn default() -> Self {
        Self {
            events: VecDeque::new(),
            completions: BTreeSet::new(),
        }
    }
}
impl<T> BatchQueue<T> {
    pub fn push(&mut self, event: T, control: bool) -> Result<(), T> {
        let limit = if control {
            CAPACITY
        } else {
            CAPACITY - RESERVED
        };
        if self.events.len() + self.completions.len() >= limit {
            return Err(event);
        }
        self.events.push_back(event);
        Ok(())
    }
    pub fn reserve(&mut self, request: Request) -> bool {
        self.events.len() + self.completions.len() < CAPACITY && self.completions.insert(request)
    }
    pub fn complete(&mut self, request: Request, event: T) -> Result<(), T> {
        if !self.completions.remove(&request) {
            return Err(event);
        }
        self.events.push_back(event);
        Ok(())
    }
    pub fn cancel(&mut self, request: Request) -> bool {
        self.completions.remove(&request)
    }
    pub fn dispatch(&mut self) -> Vec<T> {
        self.events
            .drain(..self.events.len().min(DISPATCH_LIMIT))
            .collect()
    }
    pub fn has_events(&self) -> bool {
        !self.events.is_empty()
    }
}
