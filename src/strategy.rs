mod document;
mod model;

pub(crate) use document::Document;
pub(crate) use model::*;

use crate::{
    job::{Job, Jobs, Tip, TipReaction, is_valid_tip_color, parse_hotkey},
    perception,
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
    Detect,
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
    Script(usize),
}

pub(crate) enum Detector {
    Image(crate::perception::types::ImageCondition),
    Text(
        crate::perception::types::CaptureTarget,
        crate::perception::types::Region,
        String,
    ),
    Script(usize),
}

pub(crate) enum Rule {
    Leaf(usize),
    Group(MatchMode, Vec<Rule>),
}

impl Rule {
    pub fn evaluate(&self, results: &[Option<bool>]) -> Option<bool> {
        match self {
            Self::Leaf(i) => results[*i],
            Self::Group(mode, children) => {
                let all = *mode == MatchMode::All;
                let invert = *mode == MatchMode::None;
                let mut result = Some(all ^ invert);
                for child in children {
                    match child.evaluate(results) {
                        Some(value) if value != all => return Some(value ^ invert),
                        None => result = None,
                        _ => {}
                    }
                }
                result
            }
        }
    }
}

pub(crate) struct Strategy {
    pub id: String,
    pub priority: i32,
    pub trigger: Trigger,
    pub rule: Option<Rule>,
    pub detectors: Vec<Detector>,
    pub presentation: Option<Presentation>,
    pub callbacks: BTreeMap<Hook, usize>,
    pub steps: Plan,
    pub on: RunOn,
    pub repeat_ms: Option<u64>,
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
    pub namespace: String,
}

impl Project {
    pub fn load(entry: &Path, script: Option<&Path>) -> Result<Self, String> {
        let base = entry.parent().ok_or("Expected a project file")?;
        let collection = if let Some(path) = script {
            let mut task = Task::new("standalone".into());
            task.tip = None;
            task.reaction = Some(Reaction {
                on: RunOn::Enter,
                steps: vec![Step {
                    id: "main".into(),
                    action: StepAction::Script {
                        module: path.to_str().ok_or("Invalid script path")?.to_owned(),
                        export: None,
                    },
                }],
                ..Default::default()
            });
            Collection {
                id: None,
                name: None,
                tasks: vec![task],
                timeout_ms: None,
            }
        } else {
            Document::open(entry)?.collection
        };
        let mut project = Self::compile(collection, script.is_some(), &|path| {
            base.join(path).is_file()
        })?;
        project.namespace = format!("tasks:{}", entry.file_name().unwrap().to_string_lossy());
        Ok(project)
    }

    pub(crate) fn compile(
        collection: Collection,
        standalone: bool,
        exists: &dyn Fn(&str) -> bool,
    ) -> Result<Self, String> {
        let timeout_ms = collection.timeout_ms.unwrap_or(30_000);
        if timeout_ms == 0 || collection.tasks.is_empty() {
            return Err("Expected at least one task and a positive timeoutMs".into());
        }
        let mut registry = Registry::default();
        let mut jobs = Vec::new();
        let mut bindings = Vec::new();
        let mut keys = BTreeMap::new();
        for (index, declaration) in collection.tasks.into_iter().enumerate() {
            let id = declaration.id.clone();
            if id.trim().is_empty() || registry.indices.insert(id.clone(), index).is_some() {
                return Err(format!(
                    "tasks[{index}] requires a unique non-empty id: {id}"
                ));
            }
            let (mut strategy, job) = declaration
                .compile(exists, &mut bindings)
                .map_err(|error| format!("Task '{id}': {error}"))?;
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
            namespace: String::new(),
        })
    }
}

impl Registry {
    pub fn executable(&self, id: &str) -> Option<usize> {
        self.indices.get(id).copied().filter(|&i| {
            !self.entries[i].steps.is_empty()
                || matches!(self.entries[i].trigger, Trigger::Hotkey { .. })
        })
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

impl Group {
    fn compile(
        &self,
        detectors: &mut Vec<Detector>,
        exists: &dyn Fn(&str) -> bool,
        bind: &mut impl FnMut(Script) -> Result<usize, String>,
    ) -> Result<Rule, String> {
        if self.conditions.is_empty() {
            return Err("感知组至少需要一个条件".into());
        }
        let mut rules = Vec::new();
        for condition in &self.conditions {
            let detector = match condition {
                Condition::Group(group) => {
                    rules.push(group.compile(detectors, exists, bind)?);
                    continue;
                }
                Condition::Image(image) => {
                    perception::validate_condition(image)?;
                    if !exists(&image.template) {
                        return Err(format!("找不到模板 {}", image.template));
                    }
                    Detector::Image(image.clone())
                }
                Condition::Predicate(Predicate::Text {
                    target,
                    region,
                    contains,
                }) => {
                    perception::validate_target(target)?;
                    if contains.trim().is_empty() || region.width == 0 || region.height == 0 {
                        return Err("请设置 OCR 区域和匹配文本".into());
                    }
                    Detector::Text(target.clone(), *region, contains.clone())
                }
                Condition::Predicate(Predicate::Script { module, export }) => {
                    Detector::Script(bind(Script {
                        module: module.clone(),
                        export: export.clone(),
                    })?)
                }
            };
            rules.push(Rule::Leaf(detectors.len()));
            detectors.push(detector);
        }
        Ok(Rule::Group(self.mode, rules))
    }
}

impl Step {
    fn compile(
        steps: Vec<Self>,
        exists: &dyn Fn(&str) -> bool,
        bind: &mut impl FnMut(Script) -> Result<usize, String>,
    ) -> Result<Plan, String> {
        let mut ids = BTreeSet::new();
        let mut plan = Vec::with_capacity(steps.len());
        for Step { id, action } in steps {
            if id.trim().is_empty() || !ids.insert(id.clone()) {
                return Err(format!("Expected a unique non-empty step id: '{id}'"));
            }
            let operation = match action {
                StepAction::Script { module, export } => Operation::Script(
                    bind(Script { module, export }).map_err(|e| format!("Step '{id}': {e}"))?,
                ),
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

fn valid_period(ms: u64) -> bool {
    (10..=9_007_199_254_740_991).contains(&ms)
}

impl Task {
    fn compile(
        self,
        exists: &dyn Fn(&str) -> bool,
        bindings: &mut Vec<Binding>,
    ) -> Result<(Strategy, Job), String> {
        if self.tip.is_none() && self.reaction.is_none() {
            return Err("请启用提示或配置策略执行".into());
        }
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
        let mut detectors = Vec::new();
        let rule = match &self.trigger {
            Trigger::Condition {
                group,
                poll_interval_ms,
                confirm,
                release,
                ..
            } => {
                if !valid_period(*poll_interval_ms) || *confirm == 0 || *release == 0 {
                    return Err("采样周期至少 10ms，确认次数必须为正数".into());
                }
                Some(group.compile(&mut detectors, exists, &mut bind)?)
            }
            Trigger::Interval { seconds, show_time }
                if *seconds == 0 || *seconds > 9_007_199_254_740 || *show_time == Some(0) =>
            {
                return Err("间隔与显示时长必须为正数，间隔换算为毫秒不得超出安全整数范围".into());
            }
            Trigger::Delay { duration_ms } if *duration_ms > 9_007_199_254_740_991 => {
                return Err("延时过长".into());
            }
            _ => None,
        };

        let mut text = self.name.unwrap_or_else(|| self.id.clone());
        if let Some(tip) = &self.tip {
            if tip.color.as_deref().is_some_and(|v| !is_valid_tip_color(v)) {
                return Err("提示颜色格式为 #RRGGBB".into());
            }
            if tip.refresh_ms.is_some_and(|ms| !valid_period(ms))
                || (tip.lifetime == Lifetime::Timed && !tip.duration_ms.is_some_and(valid_period))
            {
                return Err("刷新与定时显示至少为 10ms".into());
            }
            if matches!(self.trigger, Trigger::Interval { .. })
                && tip.lifetime != Lifetime::WhileActive
            {
                return Err("间隔任务请通过展示秒数配置提示时长".into());
            }
            match &tip.text {
                Some(TipText::Static(value)) => text = value.clone(),
                Some(TipText::Dynamic(script)) => {
                    callbacks.insert(Hook::TipText, bind(script.clone())?);
                }
                None => {}
            }
            if let Some(visible) = &tip.visible {
                callbacks.insert(Hook::Visible, bind(visible.clone())?);
            }
            if text.trim().is_empty() {
                return Err("提示文本不能为空".into());
            }
        }
        for (hook, script) in [
            (Hook::OnStart, self.on_start),
            (Hook::OnSelected, self.on_selected),
            (Hook::OnCompleted, self.on_completed),
            (Hook::OnFailed, self.on_failed),
            (Hook::OnStop, self.on_stop),
        ] {
            if let Some(script) = script {
                callbacks.insert(hook, bind(script)?);
            }
        }
        let enabled = self.reaction.is_some();
        let reaction = self.reaction.unwrap_or_default();
        let steps = Step::compile(reaction.steps, exists, &mut bind)?;
        if enabled && steps.is_empty() {
            return Err("请添加执行步骤或关闭策略执行".into());
        }
        if reaction.on == RunOn::Active && !reaction.repeat_ms.is_some_and(valid_period) {
            return Err("持续执行需要至少 10ms 的重复周期".into());
        }
        if matches!(reaction.on, RunOn::Leave | RunOn::Active) && rule.is_none() {
            return Err("持续与离开事件仅适用于条件触发".into());
        }
        let (key, global) = match &self.trigger {
            Trigger::Hotkey { key } => {
                if reaction.key.is_some() || reaction.on != RunOn::Manual {
                    return Err("全局热键任务应使用手动执行".into());
                }
                (Some(key), true)
            }
            _ => {
                if reaction.key.is_some() && (reaction.on != RunOn::Manual || self.tip.is_none()) {
                    return Err("提示快捷键要求已开启提示并使用手动执行".into());
                }
                if enabled && self.tip.is_none() && reaction.on == RunOn::Manual {
                    return Err("静默任务请使用自动执行或全局热键".into());
                }
                (reaction.key.as_ref(), false)
            }
        };
        let shortcut = key
            .map(|key| parse_hotkey(key))
            .transpose()?
            .map(|hotkey| TipReaction {
                hotkey,
                global,
                id: self.id.clone(),
            });
        let tip = Tip {
            text: text.clone(),
            color: self.tip.as_ref().and_then(|p| p.color.clone()),
            icon: self.tip.as_ref().and_then(|p| p.icon.clone()),
            reaction: shortcut,
        };
        let job = match &self.trigger {
            Trigger::Interval { seconds, show_time } => Job::Interval {
                tip,
                interval: *seconds,
                show_time: *show_time,
            },
            _ => Job::Condition { tip },
        };
        Ok((
            Strategy {
                id: self.id,
                priority: self.priority.unwrap_or_else(|| self.trigger.priority()),
                trigger: self.trigger,
                presentation: self.tip,
                on: reaction.on,
                repeat_ms: reaction.repeat_ms,
                callbacks,
                detectors,
                rule,
                steps,
                text,
            },
            job,
        ))
    }
}
