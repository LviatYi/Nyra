use super::state::{Editor, Field, empty_image, number};
use crate::{
    perception::types::{CaptureTarget, ImageCondition, Region},
    reaction::sdk_types::UiCondition,
    strategy::*,
};

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    #[default]
    Trigger,
    Tip,
    Reaction,
    State,
}

#[derive(Clone, Default)]
pub struct Navigation {
    pub page: Page,
    pub path: Vec<usize>,
    pub leaf: Option<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Edit {
    Page(Page),
    AddImage,
    AddText,
    AddScript,
    AddGroup,
    Select(usize),
    Enter(usize),
    Back,
    Match(MatchMode),
    Remove,
    RemoveTask,
    ToggleTip,
    Dynamic,
    Lifetime(Lifetime),
    ToggleReaction,
    On(RunOn),
}

impl Navigation {
    pub fn group<'a>(&self, task: &'a Task) -> Option<&'a Group> {
        let Trigger::Condition { group, .. } = &task.trigger else {
            return None;
        };
        let mut group = group;
        for &i in &self.path {
            let Condition::Group(inner) = group.conditions.get(i)? else {
                return None;
            };
            group = inner;
        }
        Some(group)
    }

    fn group_mut<'a>(&self, task: &'a mut Task) -> Option<&'a mut Group> {
        let Trigger::Condition { group, .. } = &mut task.trigger else {
            return None;
        };
        let mut group = group;
        for &i in &self.path {
            let Condition::Group(inner) = group.conditions.get_mut(i)? else {
                return None;
            };
            group = inner;
        }
        Some(group)
    }

    pub fn condition<'a>(&self, task: &'a Task) -> Option<&'a Condition> {
        self.group(task)?.conditions.get(self.leaf?)
    }

    pub fn condition_mut<'a>(&self, task: &'a mut Task) -> Option<&'a mut Condition> {
        self.group_mut(task)?.conditions.get_mut(self.leaf?)
    }

    pub fn image<'a>(&self, task: &'a Task, index: Option<usize>) -> Option<&'a ImageCondition> {
        if let Some(Condition::Image(image)) = self.condition(task) {
            return Some(image);
        }
        match &task.reaction.as_ref()?.steps.get(index?)?.action {
            StepAction::Wait {
                condition: UiCondition::Image(image),
            } => Some(image),
            _ => None,
        }
    }

    pub fn image_mut<'a>(
        &self,
        task: &'a mut Task,
        index: Option<usize>,
    ) -> Option<&'a mut ImageCondition> {
        if let Some(i) = index {
            return match &mut task.reaction.as_mut()?.steps.get_mut(i)?.action {
                StepAction::Wait {
                    condition: UiCondition::Image(image),
                } => Some(image),
                _ => None,
            };
        }
        match self.condition_mut(task)? {
            Condition::Image(image) => Some(image),
            _ => None,
        }
    }

    pub fn steps_mut<'a>(&self, task: &'a mut Task) -> &'a mut Vec<Step> {
        &mut task.reaction.get_or_insert_with(Reaction::default).steps
    }

    pub fn apply_field(&self, task: &mut Task, field: Field, value: &str) -> Result<(), String> {
        let optional = || (!value.is_empty()).then(|| value.to_owned());
        let ms = || {
            (!value.is_empty())
                .then(|| number::<u64>(value))
                .transpose()
        };
        match field {
            Field::Priority => {
                task.priority = (!value.is_empty()).then(|| number(value)).transpose()?
            }
            Field::Name => task.name = optional(),
            Field::Id => task.id = value.into(),
            Field::Key => {
                if let Trigger::Hotkey { key } = &mut task.trigger {
                    *key = value.into();
                } else if let Some(reaction) = &mut task.reaction {
                    reaction.key = optional();
                }
            }
            Field::Repeat => {
                if let Some(r) = &mut task.reaction {
                    r.repeat_ms = ms()?;
                }
            }
            _ => {}
        }
        if let Some(tip) = &mut task.tip {
            match field {
                Field::Text => tip.text = optional().map(TipText::Static),
                Field::Refresh => tip.refresh_ms = ms()?,
                Field::DisplayMs => tip.duration_ms = ms()?,
                Field::Color => tip.color = optional(),
                Field::Icon => tip.icon = optional(),
                Field::Module | Field::Export if self.page == Page::Tip => {
                    if let Some(TipText::Dynamic(script)) = &mut tip.text {
                        if field == Field::Module {
                            script.module = value.into();
                        } else {
                            script.export = optional();
                        }
                    }
                }
                _ => {}
            }
        }
        if self.page != Page::Trigger {
            return Ok(());
        }
        match (&mut task.trigger, field) {
            (Trigger::Interval { seconds, .. }, Field::Seconds) => *seconds = number(value)?,
            (Trigger::Interval { show_time, .. }, Field::ShowTime) => *show_time = ms()?,
            (Trigger::Delay { duration_ms }, Field::Duration) => *duration_ms = number(value)?,
            (
                Trigger::Condition {
                    poll_interval_ms, ..
                },
                Field::Poll,
            ) => *poll_interval_ms = number(value)?,
            (Trigger::Condition { confirm, .. }, Field::Confirm) => *confirm = number(value)?,
            (Trigger::Condition { release, .. }, Field::Release) => *release = number(value)?,
            (Trigger::Condition { cooldown_ms, .. }, Field::Cooldown) => {
                *cooldown_ms = number(value)?
            }
            _ => {}
        }
        if let Some(Condition::Predicate(predicate)) = self.condition_mut(task) {
            match predicate {
                Predicate::Text {
                    target,
                    region,
                    contains,
                } => match field {
                    Field::Contains => *contains = value.into(),
                    Field::X => region.x = number(value)?,
                    Field::Y => region.y = number(value)?,
                    Field::Width => region.width = number(value)?,
                    Field::Height => region.height = number(value)?,
                    Field::Window => {
                        *target = CaptureTarget::Window {
                            title: value.into(),
                        }
                    }
                    _ => {}
                },
                Predicate::Script { module, export } => match field {
                    Field::Module => *module = value.into(),
                    Field::Export => *export = optional(),
                    _ => {}
                },
            }
        }
        Ok(())
    }
}

pub fn references(group: &Group, refs: &mut Vec<String>) {
    for condition in &group.conditions {
        match condition {
            Condition::Image(image) => refs.push(image.template.clone()),
            Condition::Predicate(Predicate::Script { module, .. }) => refs.push(module.clone()),
            Condition::Group(group) => references(group, refs),
            _ => {}
        }
    }
}

impl Editor {
    pub fn steps(&self) -> &[Step] {
        self.strategy().reaction.as_ref().map_or(&[], |r| &r.steps)
    }

    pub fn script(&self) -> Option<&str> {
        if let Some(i) = self.selected {
            if let StepAction::Script { module, .. } = &self.steps()[i].action {
                return Some(module);
            }
        } else if let Some(Condition::Predicate(Predicate::Script { module, .. })) =
            self.nav.condition(self.strategy())
        {
            return Some(module);
        } else if self.nav.page == Page::Tip
            && let Some(TipText::Dynamic(script)) = &self.strategy().tip.as_ref()?.text
        {
            return Some(&script.module);
        }
        None
    }

    pub fn edit(&mut self, edit: Edit) {
        let nav = self.nav.clone();
        self.selected = None;
        self.nav.leaf = None;
        self.scroll[2] = 0.;
        let task = self.strategy_mut();
        match edit {
            Edit::Page(page) => {
                self.nav = Navigation {
                    page,
                    ..Default::default()
                };
                self.scroll[1] = 0.;
            }
            Edit::Enter(i) => self.nav.path.push(i),
            Edit::Back => {
                self.nav.path.pop();
            }
            Edit::Select(i) => self.nav.leaf = Some(i),
            Edit::AddGroup | Edit::AddImage | Edit::AddScript | Edit::AddText => {
                let Some(group) = nav.group_mut(task) else {
                    return;
                };
                let i = group.conditions.len();
                group.conditions.push(match edit {
                    Edit::AddImage => {
                        let UiCondition::Image(image) = empty_image() else {
                            unreachable!()
                        };
                        Condition::Image(image)
                    }
                    Edit::AddText => Condition::Predicate(Predicate::Text {
                        region: Region {
                            x: 0,
                            y: 0,
                            width: 200,
                            height: 50,
                        },
                        target: Default::default(),
                        contains: String::new(),
                    }),
                    Edit::AddScript => Condition::Predicate(Predicate::Script {
                        module: String::new(),
                        export: None,
                    }),
                    _ => Condition::Group(Group {
                        mode: MatchMode::All,
                        conditions: vec![],
                    }),
                });
                if edit == Edit::AddGroup {
                    self.nav.path.push(i);
                } else {
                    self.nav.leaf = Some(i);
                }
            }
            Edit::Match(mode) => {
                if let Some(group) = nav.group_mut(task) {
                    group.mode = mode;
                }
            }
            Edit::Remove => {
                if let Some(i) = nav.leaf {
                    nav.group_mut(task).unwrap().conditions.remove(i);
                } else if let Some(i) = self.nav.path.pop() {
                    let parent = self.nav.clone();
                    parent
                        .group_mut(self.strategy_mut())
                        .unwrap()
                        .conditions
                        .remove(i);
                }
            }
            Edit::RemoveTask => {
                if self.doc.collection.tasks.len() > 1 {
                    self.doc.collection.tasks.remove(self.current);
                    self.current = self.current.min(self.doc.collection.tasks.len() - 1);
                    self.nav = Navigation::default();
                }
            }
            Edit::ToggleTip => {
                task.tip = task.tip.is_none().then(Presentation::default);
                if task.tip.is_none()
                    && let Some(r) = &mut task.reaction
                {
                    r.key = None;
                }
            }
            Edit::Dynamic => {
                let tip = task.tip.as_mut().unwrap();
                tip.text = match tip.text.take() {
                    Some(TipText::Dynamic(_)) => None,
                    _ => Some(TipText::Dynamic(Script {
                        module: String::new(),
                        export: None,
                    })),
                };
            }
            Edit::Lifetime(lifetime) => {
                let tip = task.tip.as_mut().unwrap();
                tip.lifetime = lifetime;
                tip.duration_ms =
                    (lifetime == Lifetime::Timed).then(|| tip.duration_ms.unwrap_or(5000));
            }
            Edit::ToggleReaction => task.reaction = task.reaction.is_none().then(Reaction::default),
            Edit::On(on) => {
                let r = task.reaction.as_mut().unwrap();
                r.on = on;
                if on != RunOn::Manual {
                    r.key = None;
                }
                r.repeat_ms = (on == RunOn::Active).then(|| r.repeat_ms.unwrap_or(1000));
            }
        }
        if !matches!(
            edit,
            Edit::Page(_) | Edit::Enter(_) | Edit::Back | Edit::Select(_)
        ) {
            self.dirty = true;
        }
    }

    pub fn preview(&self, store: &crate::perception::ImpressionStore) -> Result<String, String> {
        if let Some(image) = self.image() {
            let matcher = crate::perception::ImageCondition::prepare_template(
                image.clone(),
                self.doc.base(),
                store.clone(),
                self.pending.get(&image.template).map(Vec::as_slice),
            )?;
            return Ok(match matcher.matches()? {
                Some(true) => "图像匹配成功",
                Some(false) => "未匹配到图像",
                None => "捕获目标不可用",
            }
            .into());
        }
        if let Some(Condition::Predicate(Predicate::Text {
            target,
            region,
            contains,
        })) = self.nav.condition(self.strategy())
        {
            let reader = crate::perception::TextReader::prepare(target, *region)?;
            return Ok(match reader.read()? {
                Some(text) => format!(
                    "OCR · {} · {}",
                    if !contains.is_empty() && text.contains(contains) {
                        "匹配"
                    } else {
                        "未匹配"
                    },
                    text.replace(['\n', '\r'], " ")
                ),
                None => "捕获目标不可用".into(),
            });
        }
        Err("请选择图像或文字条件".into())
    }
}
