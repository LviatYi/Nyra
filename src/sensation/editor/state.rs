use crate::{
    perception::types::{
        CaptureTarget, ImageCondition, ImageConditionKind, ImagePosition, ImageSearch,
        PositionUnit, Region,
    },
    reaction::sdk_types::{
        ClickRepeatOption, DelayCondition, DelayConditionKind, ScreenPoint, UiCondition,
    },
    strategy::*,
};
use bevy::prelude::Resource;
use std::{collections::BTreeMap, fs, io::Write, path::Path};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Image,
    Script,
    Click,
    Drag,
    Delay,
    Log,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Image => "等待图像",
            Self::Script => "脚本",
            Self::Click => "点击",
            Self::Drag => "拖拽",
            Self::Delay => "延迟",
            Self::Log => "日志",
        }
    }

    fn action(self) -> StepAction {
        let origin = ScreenPoint { x: 0, y: 0 };
        match self {
            Self::Click => StepAction::Click {
                position: origin,
                repeat: None,
            },
            Self::Drag => StepAction::Drag {
                from: origin,
                to: ScreenPoint { x: 200, y: 200 },
                duration_ms: 300,
            },
            Self::Delay => StepAction::Delay { duration_ms: 500 },
            Self::Log => StepAction::Log {
                message: "执行完成".into(),
            },
            Self::Image => StepAction::Wait {
                condition: empty_image(),
            },
            Self::Script => StepAction::Script {
                module: String::new(),
                export: None,
            },
        }
    }
}

fn empty_image() -> UiCondition {
    UiCondition::Image(ImageCondition {
        kind: ImageConditionKind::Image,
        target: CaptureTarget::default(),
        template: String::new(),
        anchor: Default::default(),
        search: None,
        threshold: None,
        timeout_ms: None,
        poll_interval_ms: None,
        scale_invariant: false,
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Manual,
    Hotkey,
    Interval,
    Delay,
    Image,
}

impl Mode {
    pub fn current(strategy: &Declaration) -> Self {
        match strategy.trigger {
            None => Self::Manual,
            Some(Trigger::Schedule(Schedule::Hotkey { .. })) => Self::Hotkey,
            Some(Trigger::Schedule(Schedule::Interval { .. })) => Self::Interval,
            Some(Trigger::Condition(UiCondition::Delay(_))) => Self::Delay,
            Some(Trigger::Condition(UiCondition::Image(_))) => Self::Image,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Manual => "常规",
            Self::Hotkey => "全局热键",
            Self::Interval => "周期",
            Self::Delay => "延时",
            Self::Image => "图像",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Name,
    Id,
    Key,
    Text,
    Seconds,
    ShowTime,
    Duration,
    X,
    Y,
    EndX,
    EndY,
    Count,
    Gap,
    Message,
    Module,
    Export,
    Template,
    Threshold,
    Timeout,
    Poll,
    Window,
    Width,
    Height,
    Tolerance,
}

#[derive(bevy::prelude::Message, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    New,
    Open,
    Reload,
    Save,
    Apply,
    Hide,
    Append,
    Select(usize),
    Settings,
    Trigger(Mode),
    Step(usize),
    Add(Kind),
    Copy,
    Delete,
    Move(usize, usize),
    Capture,
    ChooseImage,
    Search,
    Target,
    ChooseScript,
    NewScript,
    OpenScript,
}

#[derive(Resource)]
pub struct Editor {
    pub doc: Document,
    pub current: usize,
    pub selected: Option<usize>,
    pub pending: BTreeMap<String, Vec<u8>>,
    pub dirty: bool,
    pub redraw: bool,
    pub status: String,
    pub error: bool,
    pub scroll: [f32; 3],
}

fn fresh_strategy(index: usize) -> Declaration {
    Declaration {
        id: format!("strategy-{index}"),
        name: Some(format!("新策略 {index}")),
        ..Default::default()
    }
}

fn step_id(strategy: &Declaration) -> String {
    let mut index = strategy.steps.len() + 1;
    while strategy
        .steps
        .iter()
        .any(|s| s.id == format!("step-{index}"))
    {
        index += 1;
    }
    format!("step-{index}")
}

pub fn image_of(strategy: &Declaration, step: Option<usize>) -> Option<&ImageCondition> {
    match step {
        Some(index) => match &strategy.steps[index].action {
            StepAction::Wait {
                condition: UiCondition::Image(image),
            } => Some(image),
            _ => None,
        },
        None => match &strategy.trigger {
            Some(Trigger::Condition(UiCondition::Image(image))) => Some(image),
            _ => None,
        },
    }
}

fn image_mut(strategy: &mut Declaration, step: Option<usize>) -> Option<&mut ImageCondition> {
    match step {
        Some(index) => match &mut strategy.steps[index].action {
            StepAction::Wait {
                condition: UiCondition::Image(image),
            } => Some(image),
            _ => None,
        },
        None => match &mut strategy.trigger {
            Some(Trigger::Condition(UiCondition::Image(image))) => Some(image),
            _ => None,
        },
    }
}

fn optional(s: &str) -> Option<String> {
    (!s.is_empty()).then(|| s.to_owned())
}

fn number<T: std::str::FromStr>(s: &str) -> Result<T, String> {
    s.trim()
        .parse()
        .map_err(|_| format!("请输入有效数字 · {s}"))
}

pub fn set_field(
    strategy: &mut Declaration,
    index: Option<usize>,
    field: Field,
    value: &str,
) -> Result<(), String> {
    use Field::*;
    if let Some(image) = image_mut(strategy, index) {
        match field {
            Template => image.template = value.into(),
            Threshold => {
                let threshold = number::<f64>(value)?;
                if !(0.0..=1.0).contains(&threshold) {
                    return Err("匹配阈值应在 0 至 1 之间".into());
                }
                image.threshold = Some(threshold);
            }
            Timeout => image.timeout_ms = Some(number(value)?),
            Poll => image.poll_interval_ms = Some(number(value)?),
            Window => {
                image.target = CaptureTarget::Window {
                    title: value.into(),
                }
            }
            X | Y | Width | Height | Tolerance => match &mut image.search {
                Some(ImageSearch::Position { position }) => match field {
                    Tolerance => position.tolerance = number(value)?,
                    X | Y => {
                        let v = number::<f64>(value)?;
                        if !v.is_finite() {
                            return Err("请输入有效坐标".into());
                        }
                        if field == X {
                            position.x = v;
                        } else {
                            position.y = v;
                        }
                    }
                    _ => {}
                },
                Some(ImageSearch::Region { region }) => match field {
                    X => region.x = number(value)?,
                    Y => region.y = number(value)?,
                    Width => region.width = number(value)?,
                    Height => region.height = number(value)?,
                    _ => {}
                },
                None => {}
            },
            _ => {}
        }
    }
    if let Some(i) = index {
        match (&mut strategy.steps[i].action, field) {
            (StepAction::Log { message }, Message) => *message = value.into(),
            (StepAction::Script { module, .. }, Module) => *module = value.into(),
            (StepAction::Script { export, .. }, Export) => *export = optional(value),
            (StepAction::Click { position: p, .. } | StepAction::Drag { from: p, .. }, X) => {
                p.x = number(value)?
            }
            (StepAction::Click { position: p, .. } | StepAction::Drag { from: p, .. }, Y) => {
                p.y = number(value)?
            }
            (StepAction::Click { repeat, .. }, Count) => {
                repeat.get_or_insert_with(ClickRepeatOption::default).count = number(value)?
            }
            (StepAction::Click { repeat, .. }, Gap) => {
                repeat
                    .get_or_insert_with(ClickRepeatOption::default)
                    .interval_ms = number(value)?
            }
            (StepAction::Drag { to, .. }, EndX) => to.x = number(value)?,
            (StepAction::Drag { to, .. }, EndY) => to.y = number(value)?,
            (
                StepAction::Delay { duration_ms } | StepAction::Drag { duration_ms, .. },
                Duration,
            ) => *duration_ms = number(value)?,
            (
                StepAction::Wait {
                    condition: UiCondition::Delay(delay),
                },
                Duration,
            ) => delay.duration_ms = number(value)?,
            _ => {}
        }
    } else {
        match (field, &mut strategy.trigger) {
            (Name, _) => strategy.name = optional(value),
            (Id, _) => strategy.id = value.to_owned(),
            (Text, _) => strategy.tip.text = optional(value).map(TipText::Static),
            (Key, Some(Trigger::Schedule(Schedule::Hotkey { key }))) => *key = value.into(),
            (Key, _) => strategy.hotkey = optional(value),
            (Seconds, Some(Trigger::Schedule(Schedule::Interval { seconds, .. }))) => {
                *seconds = number(value)?
            }
            (ShowTime, Some(Trigger::Schedule(Schedule::Interval { show_time, .. }))) => {
                *show_time = optional(value).map(|s| number(&s)).transpose()?;
            }
            (Duration, Some(Trigger::Condition(UiCondition::Delay(delay)))) => {
                delay.duration_ms = number(value)?
            }
            _ => {}
        }
    }
    Ok(())
}

impl Editor {
    pub fn load(path: &Path, index: usize) -> Result<Self, String> {
        let dirty = !path.try_exists().map_err(|e| e.to_string())?;
        let mut doc = if dirty {
            Document::new(path.to_owned(), fresh_strategy(1))
        } else {
            Document::open(path)?
        };
        if doc.collection.strategies.is_empty() {
            doc.collection.strategies.push(fresh_strategy(1));
        }
        let mut state = Self {
            current: index.min(doc.collection.strategies.len() - 1),
            selected: None,
            doc,
            pending: BTreeMap::new(),
            dirty,
            redraw: true,
            status: String::new(),
            error: false,
            scroll: [0.; 3],
        };
        state.feedback("就绪");
        Ok(state)
    }

    pub fn strategy(&self) -> &Declaration {
        &self.doc.collection.strategies[self.current]
    }

    pub fn strategy_mut(&mut self) -> &mut Declaration {
        &mut self.doc.collection.strategies[self.current]
    }

    pub fn image(&self) -> Option<&ImageCondition> {
        image_of(self.strategy(), self.selected)
    }

    pub fn reference(&self, path: &Path) -> String {
        path.strip_prefix(self.doc.base())
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/")
    }

    pub fn validate(&self) -> Result<(), String> {
        Project::compile(self.doc.collection.clone(), false, &|path| {
            self.pending.contains_key(path) || self.doc.base().join(path).is_file()
        })
        .map(|_| ())
    }

    pub fn feedback(&mut self, success: &str) {
        match self.validate() {
            Ok(_) => {
                self.error = false;
                self.status = success.into();
            }
            Err(e) => self.fail(e),
        }
    }

    pub fn fail(&mut self, message: String) {
        self.error = true;
        self.status = message;
    }

    fn stage(&mut self, folder: &str, extension: &str, bytes: Vec<u8>) -> String {
        let mut index = 1;
        loop {
            let name = format!("{folder}/nyra-{index:03}.{extension}");
            if !self.pending.contains_key(&name) && !self.doc.base().join(&name).exists() {
                self.pending.insert(name.clone(), bytes);
                return name;
            }
            index += 1;
        }
    }

    pub fn capture(&mut self, bytes: Vec<u8>, region: Region) {
        let path = self.stage("assets", "png", bytes);
        let step = self.selected;
        let image = image_mut(self.strategy_mut(), step).unwrap();
        image.template = path;
        image.target = CaptureTarget::default();
        image.anchor = Default::default();
        image.search = Some(ImageSearch::Position {
            position: ImagePosition {
                x: region.x as f64,
                y: region.y as f64,
                unit: PositionUnit::Pixels,
                tolerance: 16,
            },
        });
        self.dirty = true;
        self.feedback("已截取模板 · 保存时写入 assets");
    }

    pub fn change(&mut self, command: Command) {
        let index = self.selected;
        let mut script = None;
        if command == Command::NewScript {
            let source = b"export default function execute() {\n    return true;\n}\n";
            script = Some(self.stage("scripts", "ts", source.to_vec()));
        }
        let s = self.strategy_mut();
        match command {
            Command::Select(i) => {
                self.current = i;
                self.selected = None;
                self.scroll[1] = 0.;
            }
            Command::Append => {
                let list = &mut self.doc.collection.strategies;
                let mut i = list.len() + 1;
                while list.iter().any(|s| s.id == format!("strategy-{i}")) {
                    i += 1;
                }
                self.current = list.len();
                list.push(fresh_strategy(i));
                self.selected = None;
                self.scroll[0] = f32::MAX;
                self.scroll[1] = 0.;
            }
            Command::Settings => self.selected = None,
            Command::Step(i) => self.selected = Some(i),
            Command::Trigger(mode) => {
                if Mode::current(s) == mode {
                    return;
                }
                if let Some(Trigger::Schedule(Schedule::Hotkey { key })) = &s.trigger {
                    s.hotkey = Some(key.clone());
                }
                s.trigger = match mode {
                    Mode::Manual => None,
                    Mode::Hotkey => Some(Trigger::Schedule(Schedule::Hotkey {
                        key: s.hotkey.take().unwrap_or_else(|| "Ctrl+Alt+R".into()),
                    })),
                    Mode::Delay => Some(Trigger::Condition(UiCondition::Delay(DelayCondition {
                        kind: DelayConditionKind::Delay,
                        duration_ms: 1000,
                    }))),
                    Mode::Interval => Some(Trigger::Schedule(Schedule::Interval {
                        seconds: 10,
                        show_time: None,
                    })),
                    Mode::Image => Some(Trigger::Condition(empty_image())),
                };
            }
            Command::Add(kind) => {
                let id = step_id(s);
                s.steps.push(Step {
                    id,
                    action: kind.action(),
                });
                self.selected = Some(s.steps.len() - 1);
                self.scroll[1] = f32::MAX;
            }
            Command::Copy => {
                let i = index.unwrap();
                let mut step = s.steps[i].clone();
                step.id = step_id(s);
                s.steps.insert(i + 1, step);
                self.selected = Some(i + 1);
            }
            Command::Delete => {
                let i = index.unwrap();
                s.steps.remove(i);
                self.selected = (!s.steps.is_empty()).then(|| i.min(s.steps.len() - 1));
            }
            Command::Move(from, to) => {
                let step = s.steps.remove(from);
                s.steps.insert(to, step);
                self.selected = Some(to);
            }
            Command::NewScript => {
                s.steps[index.unwrap()].action = StepAction::Script {
                    module: script.unwrap(),
                    export: None,
                };
            }
            Command::Search => {
                let image = image_mut(s, index).unwrap();
                image.search = match &image.search {
                    None => Some(ImageSearch::Position {
                        position: ImagePosition {
                            x: 0.,
                            y: 0.,
                            unit: PositionUnit::Pixels,
                            tolerance: 16,
                        },
                    }),
                    Some(ImageSearch::Position { .. }) => Some(ImageSearch::Region {
                        region: Region {
                            x: 0,
                            y: 0,
                            width: 400,
                            height: 300,
                        },
                    }),
                    Some(ImageSearch::Region { .. }) => None,
                };
            }
            Command::Target => {
                let image = image_mut(s, index).unwrap();
                image.target = match image.target {
                    CaptureTarget::Window { .. } => CaptureTarget::default(),
                    _ => CaptureTarget::Window {
                        title: String::new(),
                    },
                };
            }
            _ => return,
        }
        if !matches!(
            command,
            Command::Step(_) | Command::Select(_) | Command::Settings
        ) {
            self.dirty = true;
        }
        if !matches!(command, Command::Target | Command::Search) {
            self.scroll[2] = 0.;
        }
    }

    pub fn save(&mut self) -> Result<(), String> {
        self.validate()?;
        let mut refs = Vec::new();
        for strategy in &self.doc.collection.strategies {
            if let Some(image) = image_of(strategy, None) {
                refs.push(image.template.clone());
            }
            for (i, step) in strategy.steps.iter().enumerate() {
                if let Some(image) = image_of(strategy, Some(i)) {
                    refs.push(image.template.clone());
                } else if let StepAction::Script { module, .. } = &step.action {
                    refs.push(module.clone());
                }
            }
        }
        let mut created = Vec::new();
        let result = (|| {
            for (name, bytes) in &self.pending {
                if !refs.contains(name) {
                    continue;
                }
                let path = self.doc.base().join(name);
                fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
                let mut file = fs::File::create_new(&path).map_err(|e| format!("{name}: {e}"))?;
                created.push(path);
                file.write_all(bytes)
                    .and_then(|_| file.sync_all())
                    .map_err(|e| e.to_string())?;
            }
            self.doc.save()
        })();
        if result.is_err() {
            for path in created {
                let _ = fs::remove_file(path);
            }
        } else {
            self.pending.clear();
            self.dirty = false;
        }
        result
    }
}
