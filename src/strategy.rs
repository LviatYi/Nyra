mod document;
pub(crate) mod expression;
mod model;

use expression::{Expr, Types, ValueType, Values};

pub(crate) use document::Document;
pub(crate) use model::*;

use crate::{
    controller::events::ObservationCondition,
    job::{Job, Jobs, Tip, TipReaction, is_valid_tip_color, parse_hotkey},
    perception::{self, types::TextObservation},
    reaction::sdk_types::UiCondition,
};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq, PartialOrd, Ord)]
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
    Visible,
    OnStop,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Binding {
    strategy_id: String,
    module: String,
    export: String,
}

pub(crate) type Plan = std::sync::Arc<[(String, Operation)]>;

pub(crate) enum Operation {
    Native(StepAction),
    Script {
        binding: usize,
        inputs: Vec<Input>,
        outputs: Vec<Output>,
    },
    Set(String, Expr),
    Branch {
        condition: Expr,
        then: Plan,
        otherwise: Plan,
    },
}

pub(crate) fn requires_worker(plan: &Plan) -> bool {
    plan.iter().any(|(_, op)| match op {
        Operation::Set(..) => false,
        Operation::Branch {
            then, otherwise, ..
        } => requires_worker(then) || requires_worker(otherwise),
        _ => true,
    })
}

pub(crate) struct CompiledFlow {
    pub id: String,
    pub on: Event,
    pub plan: Plan,
    pub requires_worker: bool,
}

pub(crate) struct Strategy {
    pub id: String,
    pub observations: BTreeMap<String, ObservationCondition>,
    pub timer_ms: Option<u64>,
    pub tip_refresh_ms: Option<u64>,
    pub callbacks: BTreeMap<Hook, usize>,
    pub steps: Plan,
    pub flows: Vec<CompiledFlow>,
    pub variables: Vec<Variable>,
    pub state: Values,
    pub when: Option<Expr>,
    pub template: String,
    pub bindings: Vec<Input>,
    pub uses_storage: bool,
    pub text: String,
}

impl Strategy {
    pub fn has(&self, hook: Hook) -> bool {
        self.callbacks.contains_key(&hook)
    }
}

#[derive(Default)]
pub(crate) struct Registry {
    pub entries: Vec<Strategy>,
    indices: BTreeMap<String, usize>,
}

pub(crate) struct Project {
    pub registry: Registry,
    pub jobs: Jobs,
    pub bindings: Vec<Binding>,
    pub timeout_ms: u64,
    pub standalone: bool,
}

impl Project {
    pub fn load(entry: &Path, script: Option<&Path>) -> Result<Self, String> {
        let base = entry.parent().ok_or("Expected a project file")?;
        let collection = if let Some(path) = script {
            let action = StepAction::Script {
                inputs: Vec::new(),
                outputs: Vec::new(),
                module: path.to_str().ok_or("Invalid script path")?.to_owned(),
                export: None,
            };
            Collection {
                strategies: vec![Declaration {
                    id: "standalone".into(),
                    steps: vec![Step {
                        id: "main".into(),
                        action,
                    }],
                    ..Default::default()
                }],
                timeout_ms: None,
            }
        } else {
            Document::open(entry)?.collection
        };
        Self::compile(collection, script.is_some(), &|path| {
            base.join(path).is_file()
        })
    }

    pub(crate) fn compile(
        collection: Collection,
        standalone: bool,
        exists: &dyn Fn(&str) -> bool,
    ) -> Result<Self, String> {
        let timeout_ms = collection.timeout_ms.unwrap_or(30_000);
        if timeout_ms == 0 || collection.strategies.is_empty() {
            return Err("Expected at least one strategy and a positive timeoutMs".into());
        }
        let mut registry = Registry::default();
        let mut jobs = Vec::new();
        let mut bindings = Vec::new();
        let mut keys = BTreeMap::new();
        for (index, declaration) in collection.strategies.into_iter().enumerate() {
            let id = declaration.id.clone();
            if id.trim().is_empty() || registry.indices.insert(id.clone(), index).is_some() {
                return Err(format!(
                    "strategies[{index}] requires a unique non-empty id: {id}"
                ));
            }
            let (mut strategy, job) = declaration
                .compile(exists, &mut bindings)
                .map_err(|error| format!("Strategy '{id}': {error}"))?;
            if let Some(reaction) = &job.tip().reaction {
                let key = reaction.hotkey.id();
                if let Some(global) = keys.insert(key, reaction.global)
                    && (global || reaction.global)
                {
                    return Err(format!("Conflicting global hotkey {}", reaction.hotkey));
                }
            }
            if standalone {
                strategy.text.clear();
            } else {
                jobs.push(job);
            }
            registry.entries.push(strategy);
        }
        Ok(Self {
            registry,
            jobs: Jobs { jobs },
            bindings,
            timeout_ms,
            standalone,
        })
    }
}

impl Registry {
    pub fn executable(&self, id: &str) -> Option<usize> {
        self.indices
            .get(id)
            .copied()
            .filter(|&i| !self.entries[i].steps.is_empty())
    }
}

fn validate_condition(
    exists: &dyn Fn(&str) -> bool,
    condition: &UiCondition,
) -> Result<(), String> {
    if let UiCondition::Image(image) = condition {
        perception::validate_condition(image)?;
        if !exists(&image.template) {
            return Err(format!("Missing image template {}", image.template));
        }
    }
    Ok(())
}

fn unique<'a>(names: impl Iterator<Item = &'a str>, kind: &str) -> Result<(), String> {
    let mut seen = BTreeSet::new();
    for name in names {
        if name.trim().is_empty() || name.contains(['.', '{', '}']) || !seen.insert(name) {
            return Err(format!("Invalid or duplicate {kind} name '{name}'"));
        }
    }
    Ok(())
}

fn validate_inputs(inputs: &[Input], types: &Types) -> Result<(), String> {
    unique(inputs.iter().map(|v| v.name.as_str()), "input")?;
    for input in inputs {
        input
            .value
            .infer(types)
            .map_err(|e| format!("{}: {e}", input.name))?;
    }
    Ok(())
}

impl Step {
    fn compile(
        steps: Vec<Self>,
        exists: &dyn Fn(&str) -> bool,
        bind: &mut impl FnMut(Script) -> Result<usize, String>,
        mut scope: Types,
        ids: &mut BTreeSet<String>,
    ) -> Result<Plan, String> {
        let mut plan = Vec::with_capacity(steps.len());
        for Step { id, action } in steps {
            if id.trim().is_empty() || !ids.insert(id.clone()) {
                return Err(format!("Expected a unique non-empty step id: '{id}'"));
            }
            let operation = match action {
                StepAction::Script {
                    module,
                    export,
                    inputs,
                    outputs,
                } => {
                    validate_inputs(&inputs, &scope).map_err(|e| format!("Step '{id}': {e}"))?;
                    unique(outputs.iter().map(|v| v.name.as_str()), "output")?;
                    for output in &outputs {
                        scope.insert(format!("out.{id}.{}", output.name), output.ty);
                    }
                    let binding =
                        bind(Script { module, export }).map_err(|e| format!("Step '{id}': {e}"))?;
                    Operation::Script {
                        binding,
                        inputs,
                        outputs,
                    }
                }
                StepAction::Set { variable, value } => {
                    let key = format!("var.{variable}");
                    let ty = scope
                        .get(&key)
                        .ok_or_else(|| format!("Step '{id}': unknown variable '{variable}'"))?;
                    value
                        .check(&scope, *ty)
                        .map_err(|e| format!("Step '{id}': {e}"))?;
                    Operation::Set(key, value)
                }
                StepAction::Branch {
                    condition,
                    then,
                    otherwise,
                } => {
                    condition
                        .check(&scope, ValueType::Boolean)
                        .map_err(|e| format!("Step '{id}': {e}"))?;
                    Operation::Branch {
                        condition,
                        then: Self::compile(then, exists, bind, scope.clone(), ids)?,
                        otherwise: Self::compile(otherwise, exists, bind, scope.clone(), ids)?,
                    }
                }
                StepAction::Click {
                    repeat: Some(ref repeat),
                    ..
                } if repeat.count == 0 => {
                    return Err(format!("Step '{id}': repeat.count must be positive"));
                }
                StepAction::Log { ref message } if message.encode_utf16().count() > 2000 => {
                    return Err(format!(
                        "Step '{id}': log message exceeds 2000 UTF-16 code units"
                    ));
                }
                native => {
                    if let StepAction::Wait { condition } = &native {
                        validate_condition(exists, condition)
                            .map_err(|e| format!("Step '{id}': {e}"))?;
                    }
                    Operation::Native(native)
                }
            };
            plan.push((id, operation));
        }
        Ok(plan.into())
    }
}

impl Declaration {
    fn validate(&self, exists: &dyn Fn(&str) -> bool) -> Result<(), String> {
        if self
            .tip
            .color
            .as_deref()
            .is_some_and(|color| !is_valid_tip_color(color))
        {
            return Err("tip.color must use #RRGGBB".into());
        }
        for (name, period) in [
            ("timerMs", self.timer_ms),
            ("tip.refreshMs", self.tip.refresh_ms),
        ] {
            if period.is_some_and(|ms| !(10..=9_007_199_254_740_991).contains(&ms)) {
                return Err(format!("{name} must be a safe integer of at least 10 ms"));
            }
        }
        if self.timer_ms.is_some() != self.on_timer.is_some() {
            return Err("timerMs and onTimer must be declared together".into());
        }
        unique(self.variables.iter().map(|v| v.name.as_str()), "variable")?;
        unique(self.flows.iter().map(|f| f.id.as_str()), "flow")?;
        for var in &self.variables {
            if !var.initial.is_null() && !var.ty.accepts(&var.initial) {
                return Err(format!("Invalid initial value of '{}'", var.name));
            }
        }
        for flow in &self.flows {
            if let Event::Timer { period_ms } = flow.on
                && !(10..=9_007_199_254_740_991).contains(&period_ms)
            {
                return Err(format!(
                    "Flow '{}' requires periodMs of at least 10 ms",
                    flow.id
                ));
            }
            if let Event::Observation { name } = &flow.on
                && (self.observations.is_empty()
                    || name
                        .as_ref()
                        .is_some_and(|n| !self.observations.contains_key(n)))
            {
                return Err(format!(
                    "Flow '{}' requires an existing observation",
                    flow.id
                ));
            }
        }
        let types = expression::sources(self);
        if let Some(condition) = &self.tip.when {
            condition
                .check(&types, ValueType::Boolean)
                .map_err(|e| format!("tip.when: {e}"))?;
        }
        if !self.tip.bindings.is_empty()
            || matches!(&self.tip.text, Some(TipText::Static(text)) if text.contains("${"))
        {
            validate_inputs(&self.tip.bindings, &types)?;
            let Some(TipText::Static(text)) = &self.tip.text else {
                return Err("tip.bindings require a text template".into());
            };
            for part in text.split("${").skip(1) {
                let (key, _) = part.split_once('}').ok_or("Unclosed tip placeholder")?;
                if !self.tip.bindings.iter().any(|b| b.name == key) {
                    return Err(format!("Unknown tip binding '{key}'"));
                }
            }
        }
        for (name, observation) in &self.observations {
            if name.trim().is_empty() || name == "trigger" {
                return Err("Observation names cannot be empty or 'trigger'".into());
            }
            match observation {
                ObservationCondition::Ui(condition) => validate_condition(exists, condition)?,
                ObservationCondition::Text(TextObservation::Text {
                    region,
                    target,
                    poll_interval_ms,
                }) => {
                    perception::validate_target(target)?;
                    if region.width == 0 || region.height == 0 || *poll_interval_ms == Some(0) {
                        return Err(format!("Invalid text observation '{name}'"));
                    }
                }
            }
        }
        Ok(())
    }

    fn compile(
        self,
        exists: &dyn Fn(&str) -> bool,
        bindings: &mut Vec<Binding>,
    ) -> Result<(Strategy, Job), String> {
        self.validate(exists)?;
        let scope = expression::sources(&self);
        let first = bindings.len();
        let mut bind = |script: Script| {
            let export = script.export.unwrap_or_else(|| "default".into());
            let module = script.module;
            let path = Path::new(&module);
            if !matches!(
                path.extension().and_then(|ext| ext.to_str()),
                Some("ts" | "mts")
            ) || !exists(&module)
                || export.trim().is_empty()
            {
                return Err(format!("Invalid script reference {module}#{export}"));
            }
            let index = bindings.len();
            bindings.push(Binding {
                strategy_id: self.id.clone(),
                module,
                export,
            });
            Ok(index)
        };
        let mut callbacks = BTreeMap::new();
        let mut text = self.name.unwrap_or_else(|| self.id.clone());
        match self.tip.text {
            Some(TipText::Static(value)) => text = value,
            Some(TipText::Dynamic(script)) => {
                callbacks.insert(Hook::TipText, bind(script)?);
            }
            None => {}
        }
        if text.trim().is_empty() {
            return Err("Expected a non-empty tip or name".into());
        }
        if self.tip.refresh_ms.is_some()
            && self.tip.when.is_none()
            && self.tip.bindings.is_empty()
            && self.tip.visible.is_none()
            && !callbacks.contains_key(&Hook::TipText)
        {
            return Err("tip.refreshMs requires dynamic text or visibility".into());
        }
        for (hook, script) in [
            (Hook::OnStart, self.on_start),
            (Hook::OnObservation, self.on_observation),
            (Hook::OnTimer, self.on_timer),
            (Hook::OnSelected, self.on_selected),
            (Hook::OnCompleted, self.on_completed),
            (Hook::OnFailed, self.on_failed),
            (Hook::OnStop, self.on_stop),
            (Hook::Visible, self.tip.visible),
        ] {
            if let Some(script) = script {
                callbacks.insert(hook, bind(script)?);
            }
        }
        let steps = Step::compile(
            self.steps,
            exists,
            &mut bind,
            scope.clone(),
            &mut BTreeSet::new(),
        )?;
        let mut flows = Vec::new();
        for Flow { id, on, steps } in self.flows {
            let plan = Step::compile(
                steps,
                exists,
                &mut bind,
                scope.clone(),
                &mut BTreeSet::new(),
            )
            .map_err(|e| format!("Flow '{id}': {e}"))?;
            flows.push(CompiledFlow {
                id,
                on,
                requires_worker: requires_worker(&plan),
                plan,
            });
        }
        let uses_storage = bindings.len() > first || self.variables.iter().any(|v| v.persist);
        let (key, global) = match &self.trigger {
            Some(Trigger::Schedule(Schedule::Hotkey { key })) => {
                if self.hotkey.is_some() {
                    return Err("Specify either trigger.key or hotkey".into());
                }
                (Some(key), true)
            }
            _ => (self.hotkey.as_ref(), false),
        };
        if steps.is_empty()
            && (key.is_some()
                || [Hook::OnSelected, Hook::OnCompleted, Hook::OnFailed]
                    .iter()
                    .any(|hook| callbacks.contains_key(hook)))
        {
            return Err("Hotkeys and reaction callbacks require steps".into());
        }
        let reaction = match key {
            Some(key) => Some(TipReaction {
                hotkey: parse_hotkey(key).map_err(|e| format!("hotkey: {e}"))?,
                id: self.id.clone(),
                global,
            }),
            None => None,
        };
        let tip = Tip {
            text: text.clone(),
            color: self.tip.color,
            icon: self.tip.icon,
            reaction,
        };
        let job = match self.trigger {
            Some(Trigger::Schedule(Schedule::Interval { seconds, show_time })) => {
                if seconds == 0 || show_time == Some(0) {
                    return Err("interval and showTime must be positive".into());
                }
                Job::Interval {
                    tip,
                    interval: seconds,
                    show_time: Some(show_time.unwrap_or(seconds)),
                }
            }
            Some(Trigger::Condition(condition)) => {
                validate_condition(exists, &condition)?;
                Job::Initiative { tip, condition }
            }
            None | Some(Trigger::Schedule(Schedule::Hotkey { .. })) => Job::Interval {
                tip,
                interval: 0,
                show_time: None,
            },
        };
        Ok((
            Strategy {
                id: self.id,
                observations: self.observations,
                timer_ms: self.timer_ms,
                tip_refresh_ms: self.tip.refresh_ms,
                callbacks,
                flows,
                variables: self.variables,
                state: Values::new(),
                when: self.tip.when,
                template: text.clone(),
                bindings: self.tip.bindings,
                uses_storage,
                steps,
                text,
            },
            job,
        ))
    }
}
