use super::workflow::{Edit, Navigation, Page, references};
use crate::{
    perception::types::{
        CaptureTarget, ImageCondition, ImageConditionKind, ImagePosition, ImageSearch,
        PositionUnit, Region,
    },
    reaction::sdk_types::{ClickRepeatOption, ScreenPoint, UiCondition},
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

pub(super) fn empty_image() -> UiCondition {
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
    Interval,
    Condition,
    Delay,
    Hotkey,
}

impl Mode {
    pub fn current(task: &Task) -> Self {
        match task.trigger {
            Trigger::Interval { .. } => Self::Interval,
            Trigger::Condition { .. } => Self::Condition,
            Trigger::Delay { .. } => Self::Delay,
            Trigger::Hotkey { .. } => Self::Hotkey,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Interval => "时间间隔",
            Self::Condition => "条件",
            Self::Delay => "延时",
            Self::Hotkey => "全局热键",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Priority,
    Refresh,
    DisplayMs,
    Color,
    Icon,
    Contains,
    Confirm,
    Release,
    Cooldown,
    Repeat,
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
    Edit(Edit),
    Preview,
    New,
    Open,
    Reload,
    Save,
    Apply,
    Hide,
    Append,
    Select(usize),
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
    pub nav: Navigation,
    pub shared: BTreeMap<String, serde_json::Value>,
    pub current: usize,
    pub selected: Option<usize>,
    pub pending: BTreeMap<String, Vec<u8>>,
    pub dirty: bool,
    pub redraw: bool,
    pub status: String,
    pub error: bool,
    pub scroll: [f32; 3],
}

fn fresh_task(index: usize) -> Task {
    let mut task = Task::new(format!("task-{index}"));
    task.name = Some(format!("新任务 {index}"));
    task
}

fn step_id(task: &Task) -> String {
    let mut n = 1;
    while task
        .reaction
        .as_ref()
        .is_some_and(|r| r.steps.iter().any(|s| s.id == format!("step-{n}")))
    {
        n += 1;
    }
    format!("step-{n}")
}

fn optional(s: &str) -> Option<String> {
    (!s.is_empty()).then(|| s.to_owned())
}

pub(super) fn number<T: std::str::FromStr>(s: &str) -> Result<T, String> {
    s.trim()
        .parse()
        .map_err(|_| format!("请输入有效数字 · {s}"))
}

pub fn set_field(
    nav: &mut Navigation,
    strategy: &mut Task,
    index: Option<usize>,
    field: Field,
    value: &str,
) -> Result<(), String> {
    use Field::*;
    nav.apply_field(strategy, field, value)?;
    if let Some(image) = nav.image_mut(strategy, index) {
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
        match (&mut nav.steps_mut(strategy)[i].action, field) {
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
    }
    Ok(())
}

impl Editor {
    pub fn load(path: &Path, index: usize) -> Result<Self, String> {
        let dirty = !path.try_exists().map_err(|e| e.to_string())?;
        let mut doc = if dirty {
            Document::new(path.to_owned(), fresh_task(1))
        } else {
            Document::open(path)?
        };
        if doc.collection.tasks.is_empty() {
            doc.collection.tasks.push(fresh_task(1));
        }
        let mut state = Self {
            current: index.min(doc.collection.tasks.len() - 1),
            selected: None,
            nav: Navigation::default(),
            shared: BTreeMap::new(),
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

    pub fn strategy(&self) -> &Task {
        &self.doc.collection.tasks[self.current]
    }

    pub fn strategy_mut(&mut self) -> &mut Task {
        &mut self.doc.collection.tasks[self.current]
    }

    pub fn image(&self) -> Option<&ImageCondition> {
        self.nav.image(self.strategy(), self.selected)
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
        let nav = self.nav.clone();
        if let Some(Condition::Predicate(Predicate::Text {
            region: area,
            target,
            ..
        })) = nav.condition_mut(self.strategy_mut())
        {
            *area = region;
            *target = CaptureTarget::default();
            self.dirty = true;
            self.feedback("已选择 OCR 屏幕区域");
            return;
        }
        let path = self.stage("assets", "png", bytes);
        let step = self.selected;
        let image = nav.image_mut(self.strategy_mut(), step).unwrap();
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
        if let Command::Edit(action) = command {
            self.edit(action);
            return;
        }
        if matches!(
            command,
            Command::Append | Command::Select(_) | Command::Trigger(_)
        ) {
            self.nav = Navigation::default();
            self.selected = None;
        }
        let nav = self.nav.clone();
        let index = self.selected;
        if command == Command::NewScript {
            let source = match nav.page {
                Page::Tip => "export default function tipText() {\n    return \"Nyra\";\n}\n",
                Page::Trigger => "export default function detect() {\n    return false;\n}\n",
                _ => "export default function execute() {\n    return true;\n}\n",
            };
            let path = self.stage("scripts", "ts", source.as_bytes().to_vec());
            let mut nav = nav;
            let s = self.strategy_mut();
            set_field(&mut nav, s, index, Field::Module, &path).unwrap();
            set_field(&mut nav, s, index, Field::Export, "").unwrap();
            self.dirty = true;
            return;
        }
        let s = self.strategy_mut();
        match command {
            Command::Select(i) => {
                self.current = i;
                self.selected = None;
                self.scroll[1] = 0.;
            }
            Command::Append => {
                let list = &mut self.doc.collection.tasks;
                let mut i = list.len() + 1;
                while list.iter().any(|s| s.id == format!("task-{i}")) {
                    i += 1;
                }
                self.current = list.len();
                list.push(fresh_task(i));
                self.selected = None;
                self.scroll[0] = f32::MAX;
                self.scroll[1] = 0.;
            }
            Command::Step(i) => self.selected = Some(i),
            Command::Trigger(mode) => {
                if Mode::current(s) == mode {
                    return;
                }
                s.trigger = match mode {
                    Mode::Hotkey => Trigger::Hotkey {
                        key: "Ctrl+Alt+R".into(),
                    },
                    Mode::Delay => Trigger::Delay { duration_ms: 1000 },
                    Mode::Interval => Trigger::Interval {
                        seconds: 60,
                        show_time: Some(5),
                    },
                    Mode::Condition => Trigger::Condition {
                        group: Group {
                            mode: MatchMode::Any,
                            conditions: vec![],
                        },
                        poll_interval_ms: 300,
                        confirm: 1,
                        release: 1,
                        cooldown_ms: 0,
                    },
                };
                if let Some(r) = &mut s.reaction {
                    if mode == Mode::Hotkey || matches!(r.on, RunOn::Active | RunOn::Leave) {
                        r.on = RunOn::Manual;
                        r.repeat_ms = None;
                    }
                    if mode == Mode::Hotkey {
                        r.key = None;
                    }
                }
                if mode == Mode::Interval
                    && let Some(tip) = &mut s.tip
                {
                    tip.duration_ms = None;
                    tip.lifetime = Lifetime::WhileActive;
                }
            }
            Command::Add(kind) => {
                let id = step_id(s);
                let action = kind.action();
                let steps = nav.steps_mut(s);
                steps.push(Step { id, action });
                self.selected = Some(steps.len() - 1);
                self.scroll[1] = f32::MAX;
            }
            Command::Copy => {
                let i = index.unwrap();
                let mut step = nav.steps_mut(s)[i].clone();
                step.id = step_id(s);
                nav.steps_mut(s).insert(i + 1, step);
                self.selected = Some(i + 1);
            }
            Command::Delete => {
                let i = index.unwrap();
                let steps = nav.steps_mut(s);
                steps.remove(i);
                self.selected = (!steps.is_empty()).then(|| i.min(steps.len() - 1));
            }
            Command::Move(from, to) => {
                let steps = nav.steps_mut(s);
                let step = steps.remove(from);
                steps.insert(to, step);
                self.selected = Some(to);
            }
            Command::Search => {
                let image = nav.image_mut(s, index).unwrap();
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
                let target = if let Some(Condition::Predicate(Predicate::Text { target, .. })) =
                    nav.condition_mut(s)
                {
                    target
                } else {
                    &mut nav.image_mut(s, index).unwrap().target
                };
                *target = match target {
                    CaptureTarget::Window { .. } => CaptureTarget::default(),
                    _ => CaptureTarget::Window {
                        title: String::new(),
                    },
                };
            }
            _ => return,
        }
        if !matches!(command, Command::Step(_) | Command::Select(_)) {
            self.dirty = true;
        }
        if !matches!(command, Command::Target | Command::Search) {
            self.scroll[2] = 0.;
        }
    }

    pub fn save(&mut self) -> Result<(), String> {
        self.validate()?;
        let mut refs = Vec::new();
        for task in &self.doc.collection.tasks {
            if let Trigger::Condition { group, .. } = &task.trigger {
                references(group, &mut refs);
            }
            if let Some(TipText::Dynamic(script)) =
                task.tip.as_ref().and_then(|tip| tip.text.as_ref())
            {
                refs.push(script.module.clone());
            }
            if let Some(reaction) = &task.reaction {
                for step in &reaction.steps {
                    match &step.action {
                        StepAction::Wait {
                            condition: UiCondition::Image(image),
                        } => refs.push(image.template.clone()),
                        StepAction::Script { module, .. } => refs.push(module.clone()),
                        _ => {}
                    }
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
