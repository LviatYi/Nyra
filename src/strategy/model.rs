use crate::{
    perception::types::{CaptureTarget, ImageCondition, Region},
    reaction::sdk_types::{ClickRepeatOption, ScreenPoint, UiCondition},
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Script {
    pub module: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub export: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(untagged)]
pub(crate) enum TipText {
    Static(String),
    Dynamic(Script),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Lifetime {
    #[default]
    WhileActive,
    Timed,
    UntilDismissed,
    Persistent,
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Presentation {
    #[serde(default)]
    pub lifetime: Lifetime,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<TipText>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visible: Option<Script>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refresh_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum MatchMode {
    All,
    Any,
    None,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Group {
    pub mode: MatchMode,
    pub conditions: Vec<Condition>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(untagged)]
pub(crate) enum Condition {
    Image(ImageCondition),
    Predicate(Predicate),
    Group(Group),
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub(crate) enum Predicate {
    Text {
        #[serde(default)]
        target: CaptureTarget,
        region: Region,
        contains: String,
    },
    Script {
        module: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        export: Option<String>,
    },
}

fn period() -> u64 {
    300
}
fn once() -> u32 {
    1
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub(crate) enum Trigger {
    Interval {
        seconds: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        show_time: Option<u64>,
    },
    Condition {
        group: Group,
        #[serde(default = "period")]
        poll_interval_ms: u64,
        #[serde(default = "once")]
        confirm: u32,
        #[serde(default = "once")]
        release: u32,
        #[serde(default)]
        cooldown_ms: u64,
    },
    Delay {
        duration_ms: u64,
    },
    Hotkey {
        key: String,
    },
}

impl Trigger {
    pub fn priority(&self) -> i32 {
        match self {
            Self::Condition { .. } | Self::Delay { .. } => 100,
            _ => 0,
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Step {
    pub id: String,
    #[serde(flatten)]
    pub action: StepAction,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub(crate) enum StepAction {
    Click {
        position: ScreenPoint,
        #[serde(skip_serializing_if = "Option::is_none")]
        repeat: Option<ClickRepeatOption>,
    },
    Drag {
        from: ScreenPoint,
        to: ScreenPoint,
        duration_ms: u64,
    },
    Delay {
        duration_ms: u64,
    },
    Wait {
        condition: UiCondition,
    },
    Log {
        message: String,
    },
    Script {
        module: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        export: Option<String>,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum RunOn {
    #[default]
    Manual,
    Enter,
    Active,
    Leave,
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Reaction {
    #[serde(default)]
    pub on: RunOn,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repeat_ms: Option<u64>,
    pub steps: Vec<Step>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Task {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<i32>,
    pub trigger: Trigger,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tip: Option<Presentation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reaction: Option<Reaction>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_start: Option<Script>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_selected: Option<Script>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_completed: Option<Script>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_failed: Option<Script>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_stop: Option<Script>,
}

impl Task {
    pub fn new(id: String) -> Self {
        Self {
            id,
            name: None,
            priority: None,
            trigger: Trigger::Interval {
                seconds: 60,
                show_time: Some(5),
            },
            tip: Some(Presentation::default()),
            reaction: None,
            on_start: None,
            on_selected: None,
            on_completed: None,
            on_failed: None,
            on_stop: None,
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Collection {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub tasks: Vec<Task>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}
