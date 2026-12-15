use std::{collections::BTreeMap, num::NonZeroU32, sync::Arc};

pub type Id = NonZeroU32;
pub type Sender = u64;
pub type Request = u64;
pub type Output = u64;
pub type Millis = u64;
pub type Row = u64;

/// The process-local revision serial never repeats, even when an ID wraps.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Revision {
    pub id: Id,
    pub serial: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct View {
    pub revision: Revision,
    pub generation: u64,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Job {
    pub revision: Revision,
    pub generation: u64,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Urgency {
    Low,
    Normal,
    Critical,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum State {
    Waiting,
    Visible,
    Retained,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum Reason {
    Expired = 1,
    Dismissed = 2,
    Client = 3,
    Superseded = 4,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Hover {
    Always,
    DefaultOnly,
    Never,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Fullscreen {
    CriticalOnly,
    Show,
    Suppress,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Stack {
    OldestFirst,
    NewestFirst,
    UrgencyFirst,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TargetPolicy {
    NewestFocused,
    OldestFocused,
    NewestGlobal,
    OldestGlobal,
    HighestUrgency,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Pause {
    Hover,
    Expanded,
    Menu,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HoldState {
    Pending,
    Active,
    Absent,
}
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Target {
    pub id: Option<Id>,
    pub output: Option<Output>,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Navigation {
    Next,
    Previous,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Limits {
    pub count: u32,
    pub bytes: u64,
    pub critical_count: u32,
    pub critical_bytes: u64,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            count: 1000,
            bytes: 64 << 20,
            critical_count: 10,
            critical_bytes: 2 << 20,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Settings {
    pub default_timeout: u32,
    pub critical_respect_timeout: bool,
    pub stack_tags: bool,
    pub max_visible: usize,
    pub limits: Limits,
    pub hover: Hover,
    pub fullscreen: Fullscreen,
    pub stack: Stack,
    pub targeting: TargetPolicy,
    pub persistent: bool,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            default_timeout: 5000,
            critical_respect_timeout: false,
            stack_tags: true,
            max_visible: 5,
            limits: Limits::default(),
            hover: Hover::Always,
            fullscreen: Fullscreen::CriticalOnly,
            stack: Stack::OldestFirst,
            targeting: TargetPolicy::NewestFocused,
            persistent: false,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OutputInfo {
    pub slots: usize,
    pub fullscreen: bool,
}
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Outputs {
    pub active: BTreeMap<Output, OutputInfo>,
    pub focused: Option<Output>,
    /// Resolved from primary, pointer, position/name or synthetic screen.
    pub fallback: Option<Output>,
}
impl Outputs {
    pub(crate) fn resolve(&self, output: Output) -> Output {
        if self.active.contains_key(&output) {
            output
        } else {
            self.fallback
                .filter(|key| self.active.contains_key(key))
                .unwrap_or(output)
        }
    }
}

/// Actual owned buffer size is charged to the notification budget.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Image(pub Arc<[u8]>);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Action {
    pub key: String,
    pub label: String,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Notice {
    pub app_name: String,
    pub summary: String,
    pub body: String,
    pub category: Option<String>,
    /// M02 resolves alias priority before constructing a notice.
    pub tag: Option<String>,
    pub actions: Vec<Action>,
    pub urgency: Urgency,
    pub resident: bool,
    pub transient: bool,
    pub timeout: i32,
    pub output: Output,
    pub image: Option<Image>,
    /// Additional owned payload bytes held by the adapter for this revision.
    pub adapter_bytes: u64,
    /// Optional raw pixel bytes held at notification admission.
    pub raw_image_bytes: u64,
}
impl Notice {
    pub fn bytes_without_image(&self) -> u64 {
        [&self.app_name, &self.summary, &self.body]
            .into_iter()
            .chain(self.category.iter())
            .chain(self.tag.iter())
            .chain(
                self.actions
                    .iter()
                    .flat_map(|action| [&action.key, &action.label]),
            )
            .fold(self.adapter_bytes, |total, text| {
                total.saturating_add(text.len() as u64)
            })
    }
    pub fn bytes(&self) -> u64 {
        self.bytes_without_image()
            .saturating_add(self.raw_image_bytes)
            .saturating_add(self.image.as_ref().map_or(0, |img| img.0.len() as u64))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Recovered {
    pub row: Row,
    pub app_name: String,
    pub summary: String,
    pub plain_body: String,
    pub original_timestamp: u64,
    pub urgency: Urgency,
    pub category: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    InvalidArgs,
    StaleReplacement,
    UnknownClose,
    AccessDenied,
    LimitsExceeded,
    NoTarget,
    UnknownOutput,
    Locked,
    ActionUnavailable,
    Cancelled,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Reply {
    Accepted(Revision),
    Done,
    Dismissed(usize),
    Hold(String),
    HoldStatus(HoldState),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ActionSource {
    Toast(View),
    Selection { view: View, generation: u64 },
    Pending { revision: Revision, generation: u64 },
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Event {
    Notify {
        request: Request,
        sender: Sender,
        replaces: Option<Id>,
        notice: Notice,
        wall_timestamp: u64,
    },
    Close {
        request: Request,
        sender: Sender,
        id: Id,
    },
    Disconnect(Sender),
    Outputs(Outputs),
    Settings(Settings),
    Reconfigure {
        settings: Settings,
        outputs: Outputs,
    },
    Presented(View),
    Pause {
        view: View,
        reason: Pause,
        active: bool,
    },
    Expandable {
        view: View,
        expandable: bool,
    },
    ToggleExpand {
        request: Request,
        target: Target,
    },
    ShowActions {
        request: Request,
        target: Target,
    },
    Suspend(bool),
    Wake(crate::Deadline),
    Focus {
        request: Request,
        target: Target,
    },
    Navigate {
        request: Request,
        output: Option<Output>,
        direction: Navigation,
    },
    ExitInteraction,
    SelectAction {
        view: View,
        generation: u64,
        key: Option<String>,
    },
    Dismiss {
        request: Request,
        target: Target,
    },
    DismissView(View),
    DismissAll {
        request: Request,
        output: Option<Output>,
    },
    OpenPending {
        request: Request,
    },
    ClosePending,
    DismissPending {
        revision: Revision,
        generation: u64,
    },
    DismissAllPending {
        generation: u64,
    },
    InstallRecovered(Vec<Recovered>),
    RemoveRecovered(Vec<Row>),
    DismissReplay(Row),
    DismissRecovered {
        row: Row,
        generation: u64,
    },
    Invoke {
        request: Request,
        target: Target,
        token: Option<String>,
    },
    Action {
        source: ActionSource,
        key: String,
        token: Option<String>,
    },
    Acquire {
        request: Request,
        hold: String,
    },
    CheckHold {
        request: Request,
        hold: String,
    },
    Release {
        request: Request,
        hold: String,
    },
    AutomaticLock(bool),
    UiSuppressed(u64),
    AudioSuppressed(u64),
    DecodeImage(Revision),
    AccountImages {
        view: View,
        bytes: u64,
    },
    ImageReady {
        job: Job,
        image: Option<Image>,
    },
    StorageResult {
        job: Job,
        saved: bool,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Effect {
    Reply(Request, Result<Reply, Error>),
    /// Render or atomically replace using the current notice and its view token.
    Show {
        view: View,
        output: Output,
        replacing: Option<View>,
    },
    Hide(View),
    InheritSlot {
        revision: Revision,
        previous: View,
    },
    Restack {
        output: Output,
        views: Vec<View>,
    },
    Selection {
        view: Option<View>,
        action: Option<String>,
        generation: u64,
    },
    Pending {
        open: bool,
        generation: u64,
    },
    PendingChanged,
    Expand {
        view: View,
        expanded: bool,
    },
    ActionPicker(View),
    CapacityWarning,
    Closed {
        recipient: Sender,
        id: Id,
        reason: Reason,
    },
    ActivationToken {
        recipient: Sender,
        id: Id,
        token: String,
    },
    ActionInvoked {
        recipient: Sender,
        id: Id,
        key: String,
    },
    FirstDisplay(Revision),
    HideAll(u64),
    StopAudio(u64),
    SuppressionEnded(u64),
    DecodeImage(Job),
    RefreshImage(View),
    ImagesAdmitted(View),
    /// The adapter reads the revision and projects only allowed saved fields.
    Save {
        job: Job,
        original_timestamp: u64,
        lifetime: u64,
    },
    /// Use the lifetime key (original arrival serial) in the storage worker.
    InvalidateSaved(u64),
    DeleteRecovered(Row),
    DeleteRecoveredThrough(Row),
    Deadline(Option<crate::Deadline>),
}
