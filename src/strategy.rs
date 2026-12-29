use crate::{
    controller::events::ObservationCondition,
    job::{Job, Jobs, Tip, TipReaction, is_valid_tip_color, parse_hotkey},
    reaction::sdk_types::UiCondition,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Hook {
    OnStart,
    OnObservation,
    OnTimer,
    OnSelected,
    Execute,
    OnCompleted,
    OnFailed,
    TipText,
    OnStop,
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Trigger {
    Interval {
        kind: IntervalKind,
        seconds: u64,
        #[serde(rename = "showTime")]
        show_time: u64,
    },
    Condition(UiCondition),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum IntervalKind {
    Interval,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Declaration {
    id: String,
    trigger: Trigger,
    callbacks: BTreeSet<Hook>,
    tip_text: Option<String>,
    tip_refresh_ms: Option<u64>,
    timer_ms: Option<u64>,
    #[serde(default)]
    observations: BTreeMap<String, ObservationCondition>,
    hotkey: Option<String>,
    color: Option<String>,
    icon: Option<String>,
}

pub(crate) struct Strategy {
    pub id: String,
    pub observations: BTreeMap<String, ObservationCondition>,
    pub timer_ms: Option<u64>,
    pub tip_refresh_ms: Option<u64>,
    pub callbacks: BTreeSet<Hook>,
    pub text: String,
}

impl Strategy {
    pub fn has(&self, hook: Hook) -> bool {
        self.callbacks.contains(&hook)
    }
}

#[derive(Default)]
pub(crate) struct Registry {
    pub entries: Vec<Strategy>,
    indices: BTreeMap<String, usize>,
}

impl Registry {
    pub fn register(
        declarations: Vec<Declaration>,
        standalone: bool,
    ) -> Result<(Self, Jobs), String> {
        let mut registry = Self::default();
        let mut jobs = Vec::new();
        if standalone {
            if !declarations.is_empty() {
                return Err("Standalone scripts cannot register strategies".into());
            }
            registry.entries.push(Strategy {
                id: "standalone".into(),
                observations: BTreeMap::new(),
                timer_ms: None,
                tip_refresh_ms: None,
                callbacks: BTreeSet::from([Hook::Execute]),
                text: String::new(),
            });
            registry.indices.insert("standalone".into(), 0);
        } else if declarations.is_empty() {
            return Err("The project must define at least one strategy".into());
        }
        for (index, declaration) in declarations.into_iter().enumerate() {
            let id = &declaration.id;
            if id.trim().is_empty() || registry.indices.insert(id.clone(), index).is_some() {
                return Err(format!(
                    "strategies[{index}] requires a unique, non-empty id: {id}"
                ));
            }
            let (strategy, job) = declaration
                .compile()
                .map_err(|error| format!("strategies[{index}]: {error}"))?;
            registry.entries.push(strategy);
            jobs.push(job);
        }
        Ok((registry, Jobs { jobs }))
    }

    pub fn executable(&self, id: &str) -> Option<usize> {
        self.indices
            .get(id)
            .copied()
            .filter(|&i| self.entries[i].has(Hook::Execute))
    }
}

impl Declaration {
    fn compile(self) -> Result<(Strategy, Job), String> {
        let dynamic = self.callbacks.contains(&Hook::TipText);
        if dynamic == self.tip_text.is_some()
            || self.tip_text.as_ref().is_some_and(|s| s.trim().is_empty())
        {
            return Err("tipText must be a non-empty string or a function".into());
        }
        if self
            .color
            .as_deref()
            .is_some_and(|color| !is_valid_tip_color(color))
        {
            return Err("color must use #RRGGBB".into());
        }
        for (name, period) in [
            ("timerMs", self.timer_ms),
            ("tipRefreshMs", self.tip_refresh_ms),
        ] {
            if period.is_some_and(|ms| !(10..=9_007_199_254_740_991).contains(&ms)) {
                return Err(format!("{name} must be a safe integer of at least 10 ms"));
            }
        }
        if self.tip_refresh_ms.is_some() && !dynamic {
            return Err("tipRefreshMs requires a tipText function".into());
        }
        if self.timer_ms.is_some() != self.callbacks.contains(&Hook::OnTimer) {
            return Err("timerMs and onTimer must be declared together".into());
        }
        if !self.observations.is_empty() && !self.callbacks.contains(&Hook::OnObservation) {
            return Err("observations require onObservation".into());
        }
        if self
            .observations
            .keys()
            .any(|name| name.trim().is_empty() || name == "trigger")
        {
            return Err("observation names cannot be empty or 'trigger'".into());
        }
        if self.hotkey.is_some() != self.callbacks.contains(&Hook::Execute) {
            return Err("reaction requires hotkey and execute".into());
        }
        if self.hotkey.is_none()
            && [Hook::OnSelected, Hook::OnCompleted, Hook::OnFailed]
                .iter()
                .any(|hook| self.callbacks.contains(hook))
        {
            return Err("reaction callbacks require a reaction".into());
        }
        let reaction = match self.hotkey {
            Some(key) => Some(TipReaction {
                hotkey: parse_hotkey(&key).map_err(|e| format!("reaction.hotkey: {e}"))?,
                id: self.id.clone(),
            }),
            None => None,
        };
        let text = self.tip_text.unwrap_or_default();
        let tip = Tip {
            text: text.clone(),
            color: self.color,
            icon: self.icon,
            reaction,
        };
        let job = match self.trigger {
            Trigger::Interval {
                kind: IntervalKind::Interval,
                seconds,
                show_time,
            } => {
                if seconds == 0 || show_time == 0 {
                    return Err("interval and showTime must be positive".into());
                }
                Job::Interval {
                    tip,
                    interval: seconds,
                    show_time: Some(show_time),
                }
            }
            Trigger::Condition(condition) => Job::Initiative { tip, condition },
        };
        let strategy = Strategy {
            id: self.id,
            observations: self.observations,
            timer_ms: self.timer_ms,
            tip_refresh_ms: self.tip_refresh_ms,
            callbacks: self.callbacks,
            text,
        };
        Ok((strategy, job))
    }
}
