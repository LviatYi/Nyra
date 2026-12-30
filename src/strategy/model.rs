use super::expression::{Expr, ValueType};
use crate::{
    controller::events::ObservationCondition,
    reaction::sdk_types::{ClickRepeatOption, ScreenPoint, UiCondition},
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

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

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Presentation {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub when: Option<Expr>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bindings: Vec<Input>,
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

#[derive(Clone, Deserialize, Serialize)]
#[serde(untagged)]
pub(crate) enum Trigger {
    Schedule(Schedule),
    Condition(UiCondition),
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub(crate) enum Schedule {
    Interval {
        seconds: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        show_time: Option<u64>,
    },
    Hotkey {
        key: String,
    },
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
    Set {
        variable: String,
        value: Expr,
    },
    Branch {
        condition: Expr,
        then: Vec<Step>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        otherwise: Vec<Step>,
    },
    Script {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        inputs: Vec<Input>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        outputs: Vec<Output>,
        module: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        export: Option<String>,
    },
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Declaration {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub variables: Vec<Variable>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub flows: Vec<Flow>,
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trigger: Option<Trigger>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hotkey: Option<String>,
    #[serde(default)]
    pub tip: Presentation,
    #[serde(default)]
    pub steps: Vec<Step>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub observations: BTreeMap<String, ObservationCondition>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timer_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_start: Option<Script>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_observation: Option<Script>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_timer: Option<Script>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_selected: Option<Script>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_completed: Option<Script>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_failed: Option<Script>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_stop: Option<Script>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Collection {
    pub strategies: Vec<Declaration>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Variable {
    pub name: String,
    #[serde(rename = "type")]
    pub ty: ValueType,
    #[serde(default)]
    pub initial: serde_json::Value,
    #[serde(default)]
    pub persist: bool,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Input {
    pub name: String,
    pub value: Expr,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Output {
    pub name: String,
    #[serde(rename = "type")]
    pub ty: ValueType,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub(crate) enum Event {
    Start,
    Timer {
        #[serde(rename = "periodMs")]
        period_ms: u64,
    },
    Observation {
        #[serde(skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Flow {
    pub id: String,
    pub on: Event,
    pub steps: Vec<Step>,
}
