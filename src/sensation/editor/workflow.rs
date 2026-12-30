use super::state::{Editor, Field, empty_image, number};
use crate::{
    controller::events::ObservationCondition,
    perception::types::{CaptureTarget, Region, TextObservation},
    reaction::sdk_types::UiCondition,
    strategy::{
        expression::{self, Expr, Operator, ValueType},
        *,
    },
};
use serde_json::Value;
use std::collections::BTreeSet;

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    #[default]
    Main,
    Flow(usize),
    Observation(usize),
    Variable(usize),
    Tip,
}

#[derive(Clone, Default)]
pub struct Navigation {
    pub page: Page,
    pub branches: Vec<(usize, bool)>,
}

fn child(step: &Step, yes: bool) -> &Vec<Step> {
    let StepAction::Branch {
        then, otherwise, ..
    } = &step.action
    else {
        unreachable!()
    };
    if yes { then } else { otherwise }
}

impl Navigation {
    fn root<'a>(&self, s: &'a Declaration) -> &'a Vec<Step> {
        if let Page::Flow(i) = self.page {
            &s.flows[i].steps
        } else {
            &s.steps
        }
    }

    pub fn steps<'a>(&self, s: &'a Declaration) -> &'a Vec<Step> {
        let mut steps = self.root(s);
        for &(i, yes) in &self.branches {
            steps = child(&steps[i], yes);
        }
        steps
    }

    pub fn steps_mut<'a>(&self, s: &'a mut Declaration) -> &'a mut Vec<Step> {
        let mut steps = if let Page::Flow(i) = self.page {
            &mut s.flows[i].steps
        } else {
            &mut s.steps
        };
        for &(i, yes) in &self.branches {
            let StepAction::Branch {
                then, otherwise, ..
            } = &mut steps[i].action
            else {
                unreachable!()
            };
            steps = if yes { then } else { otherwise };
        }
        steps
    }

    pub fn sources(&self, s: &Declaration, selected: Option<usize>) -> Vec<String> {
        let mut types = expression::sources(s);
        let mut steps = self.root(s);
        for (index, yes) in self
            .branches
            .iter()
            .copied()
            .chain(selected.map(|i| (i, true)))
        {
            for step in &steps[..index] {
                if let StepAction::Script { outputs, .. } = &step.action {
                    for out in outputs {
                        types.insert(format!("out.{}.{}", step.id, out.name), out.ty);
                    }
                }
            }
            if matches!(steps[index].action, StepAction::Branch { .. }) {
                steps = child(&steps[index], yes);
            }
        }
        types.into_keys().collect()
    }

    pub fn image<'a>(
        &self,
        s: &'a Declaration,
        selected: Option<usize>,
    ) -> Option<&'a crate::perception::types::ImageCondition> {
        if let Page::Observation(i) = self.page {
            return match s.observations.values().nth(i)? {
                ObservationCondition::Ui(UiCondition::Image(image)) => Some(image),
                _ => None,
            };
        }
        if let Some(i) = selected {
            if let StepAction::Wait {
                condition: UiCondition::Image(image),
            } = &self.steps(s)[i].action
            {
                return Some(image);
            }
        } else if self.page == Page::Main
            && self.branches.is_empty()
            && let Some(Trigger::Condition(UiCondition::Image(image))) = &s.trigger
        {
            return Some(image);
        }
        None
    }

    pub fn image_mut<'a>(
        &self,
        s: &'a mut Declaration,
        selected: Option<usize>,
    ) -> Option<&'a mut crate::perception::types::ImageCondition> {
        if let Page::Observation(i) = self.page {
            return match s.observations.values_mut().nth(i)? {
                ObservationCondition::Ui(UiCondition::Image(image)) => Some(image),
                _ => None,
            };
        }
        if let Some(i) = selected {
            if let StepAction::Wait {
                condition: UiCondition::Image(image),
            } = &mut self.steps_mut(s)[i].action
            {
                return Some(image);
            }
        } else if self.page == Page::Main
            && self.branches.is_empty()
            && let Some(Trigger::Condition(UiCondition::Image(image))) = &mut s.trigger
        {
            return Some(image);
        }
        None
    }

    pub fn text_mut<'a>(&self, s: &'a mut Declaration) -> Option<&'a mut TextObservation> {
        if let Page::Observation(i) = self.page
            && let ObservationCondition::Text(text) = s.observations.values_mut().nth(i)?
        {
            return Some(text);
        }
        None
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    Value,
    When,
    Text(usize),
    Input(usize),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct NodeKey(pub Slot, pub usize);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    Literal(ValueType),
    Source(usize),
    Apply(Operator),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Edit {
    Page(Page),
    Enter(bool),
    Back,
    NewFlow,
    NewVariable,
    NewObservation(bool),
    Remove,
    Start,
    Timer,
    Observe(Option<usize>),
    VariableType,
    Persistent,
    AssignTo,
    ToggleWhen,
    AddInput,
    AddOutput,
    RemoveInput(usize),
    RemoveOutput(usize),
    OutputType(usize),
    Pick(NodeKey),
    Choose(Choice),
}

pub fn literal(value: impl Into<Value>) -> Expr {
    Expr::Literal {
        value: value.into(),
    }
}

fn node_at<'a>(node: &'a mut Expr, index: &mut usize) -> Option<&'a mut Expr> {
    if *index == 0 {
        return Some(node);
    }
    *index -= 1;
    if let Expr::Apply { args, .. } = node {
        for arg in args {
            if let Some(found) = node_at(arg, index) {
                return Some(found);
            }
        }
    }
    None
}

fn expression_mut<'a>(
    nav: &Navigation,
    s: &'a mut Declaration,
    step: Option<usize>,
    NodeKey(slot, mut n): NodeKey,
) -> &'a mut Expr {
    let root = match slot {
        Slot::When => s.tip.when.as_mut().unwrap(),
        Slot::Text(i) => &mut s.tip.bindings[i].value,
        _ => match &mut nav.steps_mut(s)[step.unwrap()].action {
            StepAction::Set { value, .. } => value,
            StepAction::Branch { condition, .. } => condition,
            StepAction::Script { inputs, .. } => {
                let Slot::Input(i) = slot else { unreachable!() };
                &mut inputs[i].value
            }
            _ => unreachable!(),
        },
    };
    node_at(root, &mut n).unwrap()
}

fn default_value(ty: ValueType) -> Value {
    match ty {
        ValueType::Boolean => false.into(),
        ValueType::String => "".into(),
        _ => 0.into(),
    }
}

fn parse(ty: ValueType, value: &str) -> Result<Value, String> {
    match ty {
        ValueType::Boolean => Ok(number::<bool>(value)?.into()),
        ValueType::String => Ok(value.into()),
        ValueType::Timestamp | ValueType::Duration => Ok(number::<u64>(value)?.into()),
        ValueType::Number => serde_json::Number::from_f64(number(value)?)
            .map(Value::Number)
            .ok_or_else(|| "无效数字".to_owned()),
    }
}

fn next_type(ty: ValueType) -> ValueType {
    use ValueType::*;
    match ty {
        Boolean => Number,
        Number => String,
        String => Duration,
        Duration => Timestamp,
        Timestamp => Boolean,
    }
}

pub fn fresh(prefix: &str, names: impl Iterator<Item = String>) -> String {
    let existing: BTreeSet<_> = names.collect();
    (1..)
        .map(|n| format!("{prefix}{n}"))
        .find(|key| !existing.contains(key))
        .unwrap()
}

pub fn walk(steps: &[Step], visit: &mut impl FnMut(&Step)) {
    for step in steps {
        visit(step);
        if let StepAction::Branch {
            then, otherwise, ..
        } = &step.action
        {
            walk(then, visit);
            walk(otherwise, visit);
        }
    }
}

pub fn step_id(s: &Declaration) -> String {
    let mut ids = Vec::new();
    for steps in std::iter::once(&s.steps).chain(s.flows.iter().map(|f| &f.steps)) {
        walk(steps, &mut |step| ids.push(step.id.clone()));
    }
    fresh("step-", ids.into_iter())
}

impl Navigation {
    pub fn apply_field(
        &mut self,
        s: &mut Declaration,
        selected: Option<usize>,
        field: Field,
        value: &str,
    ) -> Result<(), String> {
        match field {
            Field::Literal(key, ty) => {
                *expression_mut(self, s, selected, key) = literal(parse(ty, value)?)
            }
            Field::Refresh => s.tip.refresh_ms = optional_ms(value)?,
            Field::Color => s.tip.color = (!value.is_empty()).then(|| value.to_owned()),
            Field::Timer => {
                if let Page::Flow(i) = self.page {
                    s.flows[i].on = Event::Timer {
                        period_ms: number(value)?,
                    };
                }
            }
            Field::InputName(i) => match self.page {
                Page::Tip => {
                    let old = std::mem::replace(&mut s.tip.bindings[i].name, value.into());
                    if let Some(TipText::Static(text)) = &mut s.tip.text {
                        *text = text.replace(&format!("${{{old}}}"), &format!("${{{value}}}"));
                    }
                }
                _ => {
                    if let StepAction::Script { inputs, .. } =
                        &mut self.steps_mut(s)[selected.unwrap()].action
                    {
                        inputs[i].name = value.into();
                    }
                }
            },
            Field::OutputName(i) => {
                if let StepAction::Script { outputs, .. } =
                    &mut self.steps_mut(s)[selected.unwrap()].action
                {
                    outputs[i].name = value.into();
                }
            }
            Field::ItemName => match self.page {
                Page::Observation(i) => {
                    if s.observations.contains_key(value)
                        || value.trim().is_empty()
                        || value == "trigger"
                    {
                        return Err("感知名称为空、重复或被占用".into());
                    }
                    let key = s.observations.keys().nth(i).unwrap().clone();
                    let item = s.observations.remove(&key).unwrap();
                    s.observations.insert(value.into(), item);
                    self.page =
                        Page::Observation(s.observations.keys().position(|n| n == value).unwrap());
                    rename(s, &key, value, true);
                }
                Page::Variable(i) => {
                    if value.trim().is_empty() || s.variables.iter().any(|v| v.name == value) {
                        return Err("变量名为空或重复".into());
                    }
                    let key = std::mem::replace(&mut s.variables[i].name, value.into());
                    rename(s, &key, value, false);
                }
                Page::Flow(i) => s.flows[i].id = value.into(),
                _ => {}
            },
            Field::Initial => {
                if let Page::Variable(i) = self.page {
                    let v = &mut s.variables[i];
                    v.initial = if value.is_empty() && v.ty != ValueType::String {
                        Value::Null
                    } else {
                        parse(v.ty, value)?
                    };
                }
            }
            _ => {
                if let Some(TextObservation::Text {
                    region,
                    target,
                    poll_interval_ms,
                }) = self.text_mut(s)
                {
                    match field {
                        Field::Window => {
                            *target = CaptureTarget::Window {
                                title: value.into(),
                            }
                        }
                        Field::X => region.x = number(value)?,
                        Field::Y => region.y = number(value)?,
                        Field::Width => region.width = number(value)?,
                        Field::Height => region.height = number(value)?,
                        Field::Poll => *poll_interval_ms = optional_ms(value)?,
                        _ => {}
                    }
                }
            }
        }
        Ok(())
    }
}

fn optional_ms(v: &str) -> Result<Option<u64>, String> {
    (!v.is_empty()).then(|| number(v)).transpose()
}

fn rename(s: &mut Declaration, old: &str, new: &str, observation: bool) {
    fn rewrite(expr: &mut Expr, from: &str, to: &str) {
        match expr {
            Expr::Read { source }
                if source == from || (from.ends_with('.') && source.starts_with(from)) =>
            {
                source.replace_range(..from.len(), to);
            }
            Expr::Apply { args, .. } => {
                for arg in args {
                    rewrite(arg, from, to);
                }
            }
            _ => {}
        }
    }
    fn update(steps: &mut [Step], from: &str, to: &str) {
        for step in steps {
            match &mut step.action {
                StepAction::Set { variable, value } => {
                    if format!("var.{variable}") == from {
                        *variable = to[4..].to_owned();
                    }
                    rewrite(value, from, to);
                }
                StepAction::Branch {
                    condition,
                    then,
                    otherwise,
                } => {
                    rewrite(condition, from, to);
                    update(then, from, to);
                    update(otherwise, from, to);
                }
                StepAction::Script { inputs, .. } => {
                    for input in inputs {
                        rewrite(&mut input.value, from, to);
                    }
                }
                _ => {}
            }
        }
    }
    let prefix = |key: &str| {
        if observation {
            format!("obs.{key}.")
        } else {
            format!("var.{key}")
        }
    };
    let (from, to) = (prefix(old), prefix(new));
    if let Some(when) = &mut s.tip.when {
        rewrite(when, &from, &to);
    }
    for input in &mut s.tip.bindings {
        rewrite(&mut input.value, &from, &to);
    }
    update(&mut s.steps, &from, &to);
    for flow in &mut s.flows {
        if let Event::Observation { name: Some(name) } = &mut flow.on
            && observation
            && name == old
        {
            *name = new.into();
        }
        update(&mut flow.steps, &from, &to);
    }
}

fn toggle_target(target: &mut CaptureTarget) {
    *target = match target {
        CaptureTarget::Window { .. } => CaptureTarget::default(),
        _ => CaptureTarget::Window {
            title: String::new(),
        },
    };
}

impl Editor {
    pub fn steps(&self) -> &[Step] {
        self.nav.steps(self.strategy())
    }

    fn page(&mut self, page: Page) {
        self.nav = Navigation {
            page,
            branches: vec![],
        };
        self.selected = None;
        self.scroll[1] = 0.;
        self.scroll[2] = 0.;
    }

    pub fn edit(&mut self, action: Edit) {
        let nav = self.nav.clone();
        let selected = self.selected;
        let picker = self.picker.take();
        let s = self.strategy_mut();
        match action {
            Edit::Page(page) => self.page(page),
            Edit::Enter(yes) => {
                self.nav.branches.push((selected.unwrap(), yes));
                self.selected = None;
                self.scroll[1..].fill(0.);
            }
            Edit::Back => {
                self.selected = self.nav.branches.pop().map(|p| p.0);
                self.scroll[1..].fill(0.);
            }
            Edit::Pick(key) => {
                self.scroll[1] = 0.;
                if picker != Some(key) {
                    self.picker = Some(key);
                }
            }
            Edit::Choose(choice) => {
                let Some(key) = picker else { return };
                let names = nav.sources(s, selected);
                let expr = expression_mut(&nav, s, selected, key);
                *expr = match choice {
                    Choice::Literal(ty) => literal(default_value(ty)),
                    Choice::Source(i) => {
                        let Some(source) = names.get(i) else { return };
                        Expr::Read {
                            source: source.clone(),
                        }
                    }
                    Choice::Apply(op) => {
                        let mut args = match expr {
                            Expr::Apply { args, .. } => std::mem::take(args),
                            _ => vec![expr.clone()],
                        };
                        args.resize(op.arity(), literal(0));
                        Expr::Apply { op, args }
                    }
                };
            }
            Edit::NewFlow => {
                let id = fresh("flow", s.flows.iter().map(|f| f.id.clone()));
                let index = s.flows.len();
                let on = if s.observations.is_empty() {
                    Event::Start
                } else {
                    Event::Observation { name: None }
                };
                s.flows.push(Flow {
                    id,
                    on,
                    steps: vec![],
                });
                self.page(Page::Flow(index));
            }
            Edit::NewVariable => {
                let name = fresh("value", s.variables.iter().map(|v| v.name.clone()));
                let index = s.variables.len();
                s.variables.push(Variable {
                    name,
                    ty: ValueType::Boolean,
                    initial: false.into(),
                    persist: false,
                });
                self.page(Page::Variable(index));
            }
            Edit::NewObservation(text) => {
                let name = fresh(
                    if text { "text" } else { "image" },
                    s.observations.keys().cloned(),
                );
                let obs = if text {
                    ObservationCondition::Text(TextObservation::Text {
                        target: Default::default(),
                        poll_interval_ms: Some(500),
                        region: Region {
                            x: 0,
                            y: 0,
                            width: 200,
                            height: 50,
                        },
                    })
                } else {
                    ObservationCondition::Ui(empty_image())
                };
                s.observations.insert(name.clone(), obs);
                let index = s.observations.keys().position(|k| k == &name).unwrap();
                self.page(Page::Observation(index));
            }
            Edit::Remove => {
                match nav.page {
                    Page::Observation(i) => {
                        let key = s.observations.keys().nth(i).unwrap().clone();
                        s.observations.remove(&key);
                    }
                    Page::Variable(i) => {
                        s.variables.remove(i);
                    }
                    Page::Flow(i) => {
                        s.flows.remove(i);
                    }
                    _ => return,
                }
                self.page(Page::Main);
            }
            Edit::Start | Edit::Timer | Edit::Observe(_) => {
                if let Page::Flow(i) = nav.page {
                    s.flows[i].on = match action {
                        Edit::Start => Event::Start,
                        Edit::Timer => Event::Timer {
                            period_ms: match s.flows[i].on {
                                Event::Timer { period_ms } => period_ms,
                                _ => 1000,
                            },
                        },
                        Edit::Observe(n) => Event::Observation {
                            name: n.and_then(|pos| s.observations.keys().nth(pos).cloned()),
                        },
                        _ => unreachable!(),
                    };
                }
            }
            Edit::VariableType | Edit::Persistent => {
                if let Page::Variable(i) = nav.page {
                    let v = &mut s.variables[i];
                    if action == Edit::Persistent {
                        v.persist = !v.persist;
                    } else {
                        v.ty = next_type(v.ty);
                        v.initial = default_value(v.ty);
                    }
                }
            }
            Edit::AssignTo => {
                let names = s
                    .variables
                    .iter()
                    .map(|v| v.name.clone())
                    .collect::<Vec<_>>();
                if let StepAction::Set { variable, .. } =
                    &mut nav.steps_mut(s)[selected.unwrap()].action
                    && !names.is_empty()
                {
                    let n = names
                        .iter()
                        .position(|key| key == variable)
                        .map_or(0, |i| (i + 1) % names.len());
                    *variable = names[n].clone();
                }
            }
            Edit::ToggleWhen => {
                s.tip.when = s.tip.when.is_none().then(|| literal(true));
            }
            Edit::AddInput | Edit::RemoveInput(_) => {
                let inputs = if nav.page == Page::Tip {
                    &mut s.tip.bindings
                } else if let StepAction::Script { inputs, .. } =
                    &mut nav.steps_mut(s)[selected.unwrap()].action
                {
                    inputs
                } else {
                    return;
                };
                if let Edit::RemoveInput(i) = action {
                    let input = inputs.remove(i);
                    if nav.page == Page::Tip
                        && let Some(TipText::Static(text)) = &mut s.tip.text
                    {
                        *text = text.replace(&format!("${{{}}}", input.name), "");
                    }
                } else {
                    let name = fresh("arg", inputs.iter().map(|v| v.name.clone()));
                    inputs.push(Input {
                        name: name.clone(),
                        value: literal(0),
                    });
                    if nav.page == Page::Tip
                        && let TipText::Static(text) = s
                            .tip
                            .text
                            .get_or_insert_with(|| TipText::Static(String::new()))
                    {
                        let placeholder = format!("${{{name}}}");
                        if !text.contains(&placeholder) {
                            text.push_str(&placeholder);
                        }
                    }
                }
            }
            Edit::AddOutput | Edit::RemoveOutput(_) | Edit::OutputType(_) => {
                let StepAction::Script { outputs, .. } =
                    &mut nav.steps_mut(s)[selected.unwrap()].action
                else {
                    return;
                };
                match action {
                    Edit::AddOutput => {
                        let name = fresh("result", outputs.iter().map(|v| v.name.clone()));
                        outputs.push(Output {
                            name,
                            ty: ValueType::Number,
                        });
                    }
                    Edit::RemoveOutput(i) => {
                        outputs.remove(i);
                    }
                    Edit::OutputType(i) => outputs[i].ty = next_type(outputs[i].ty),
                    _ => {}
                }
            }
        }
        if matches!(action, Edit::Choose(_)) {
            self.scroll[1] = 0.;
        }
        if !matches!(
            action,
            Edit::Page(_) | Edit::Enter(_) | Edit::Back | Edit::Pick(_)
        ) {
            self.dirty = true;
        }
    }

    pub fn toggle_ocr_target(&mut self) -> bool {
        let nav = self.nav.clone();
        if let Some(TextObservation::Text { target, .. }) = nav.text_mut(self.strategy_mut()) {
            toggle_target(target);
            self.dirty = true;
            true
        } else {
            false
        }
    }
}

impl Editor {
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
        if let Page::Observation(i) = self.nav.page
            && let Some(ObservationCondition::Text(TextObservation::Text {
                target, region, ..
            })) = self.strategy().observations.values().nth(i)
        {
            let reader = crate::perception::TextReader::prepare(target, *region)?;
            return Ok(match reader.read()? {
                Some(text) if text.is_empty() => "区域内未读到文字".into(),
                Some(text) => format!("OCR · {}", text.replace(['\n', '\r'], " ")),
                None => "捕获目标不可用".into(),
            });
        }
        Err("请选择图像或文字感知".into())
    }
}
