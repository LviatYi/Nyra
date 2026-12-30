use super::*;
use crate::{
    controller::events::ObservationCondition,
    perception::types::TextObservation,
    sensation::editor::workflow::{Choice, Edit, NodeKey, Page, Slot},
    strategy::{
        Event, Input as Binding, Output,
        expression::{Expr, Operator, ValueType},
    },
};
use serde_json::Value;

fn control(p: &mut ChildSpawnerCommands, name: &str, edit: Edit, active: bool) {
    button(p, name, Action::Edit(edit), active);
}

fn group(p: &mut ChildSpawnerCommands, body: impl FnOnce(&mut ChildSpawnerCommands)) {
    p.spawn(Node {
        flex_wrap: FlexWrap::Wrap,
        column_gap: px(6),
        row_gap: px(6),
        flex_shrink: 0.,
        ..default()
    })
    .with_children(body);
}

fn section(p: &mut ChildSpawnerCommands, text: &str) {
    rule(p);
    label(p, text, 13., MUTED);
}

pub(super) fn navigation(p: &mut ChildSpawnerCommands, state: &Editor) {
    let s = state.strategy();
    let page = state.nav.page;
    let item = |p: &mut ChildSpawnerCommands, name: &str, target| {
        control(p, &short(name, 10), Edit::Page(target), page == target);
    };
    section(p, "感知");
    for (i, key) in s.observations.keys().enumerate() {
        item(p, key, Page::Observation(i));
    }
    group(p, |p| {
        control(p, "＋ 图像", Edit::NewObservation(false), false);
        control(p, "＋ OCR", Edit::NewObservation(true), false);
    });
    section(p, "状态");
    for (i, v) in s.variables.iter().enumerate() {
        item(p, &v.name, Page::Variable(i));
    }
    control(p, "＋ 变量", Edit::NewVariable, false);
    section(p, "流程");
    item(p, "手动操作", Page::Main);
    for (i, f) in s.flows.iter().enumerate() {
        item(p, &f.id, Page::Flow(i));
    }
    control(p, "＋ 事件流程", Edit::NewFlow, false);
    section(p, "呈现");
    item(p, "Tip Overlay", Page::Tip);
}

fn type_label(ty: ValueType) -> &'static str {
    match ty {
        ValueType::Boolean => "布尔",
        ValueType::Number => "数值",
        ValueType::String => "文本",
        ValueType::Duration => "时长 ms",
        ValueType::Timestamp => "时间戳 ms",
    }
}

fn event_label(event: &Event) -> &str {
    match event {
        Event::Start => "策略启动",
        Event::Timer { .. } => "定时器",
        Event::Observation { name } => name.as_deref().unwrap_or("任意感知"),
    }
}

fn op_label(op: Operator) -> &'static str {
    use Operator::*;
    match op {
        And => "与 AND",
        Or => "或 OR",
        Not => "非 NOT",
        Known => "有值",
        Equal => "等于",
        Greater => "大于",
        Less => "小于",
        Contains => "文本包含",
        Add => "加",
        Subtract => "减",
        Multiply => "乘",
        Divide => "除",
        Modulo => "取余",
        Ceil => "向上取整",
        Countdown => "读秒转时长",
        Remaining => "波次剩余时间",
    }
}

fn display(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(v) => v.clone(),
        _ => value.to_string(),
    }
}

pub(super) fn describe(expr: &Expr) -> String {
    match expr {
        Expr::Literal { value } => display(value),
        Expr::Read { source } => source.clone(),
        Expr::Apply { op, args } => format!(
            "{}({})",
            op_label(*op),
            args.iter().map(describe).collect::<Vec<_>>().join(", ")
        ),
    }
}

fn expression(p: &mut ChildSpawnerCommands, state: &Editor, slot: Slot, root: &Expr) {
    fn row(
        p: &mut ChildSpawnerCommands,
        state: &Editor,
        key: NodeKey,
        expr: &Expr,
        depth: usize,
    ) -> usize {
        let name = match expr {
            Expr::Read { source } => short(source, 23),
            Expr::Literal { .. } => "常量".into(),
            Expr::Apply { op, .. } => op_label(*op).into(),
        };
        p.spawn(line(34., 5.)).with_children(|p| {
            label(
                p,
                "  ".repeat(depth.min(5)) + if depth == 0 { "◆" } else { "└" },
                13.,
                MINT,
            );
            control(
                p,
                &format!("{name}  ›"),
                Edit::Pick(key),
                state.picker == Some(key),
            );
        });
        let mut next = key.1 + 1;
        match expr {
            Expr::Literal { value } => {
                let ty = match value {
                    Value::Bool(_) => ValueType::Boolean,
                    Value::String(_) => ValueType::String,
                    _ => ValueType::Number,
                };
                field(p, Field::Literal(key, ty), type_label(ty), display(value));
            }
            Expr::Apply { args, .. } => {
                for arg in args {
                    next = row(p, state, NodeKey(key.0, next), arg, depth + 1);
                }
            }
            _ => {}
        }
        next
    }
    row(p, state, NodeKey(slot, 0), root, 0);
}

fn palette(p: &mut ChildSpawnerCommands, state: &Editor, key: NodeKey) {
    use Operator::*;
    label(p, "选择数据或运算", 17., BRIGHT);
    control(p, "返回", Edit::Pick(key), false);
    p.spawn(pane(state, 1)).with_children(|p| {
        label(p, "常量", 13., MUTED);
        group(p, |p| {
            for ty in [ValueType::Boolean, ValueType::Number, ValueType::String] {
                control(p, type_label(ty), Edit::Choose(Choice::Literal(ty)), false);
            }
        });
        section(p, "逻辑与比较");
        group(p, |p| {
            for op in [And, Or, Not, Known, Equal, Greater, Less, Contains] {
                control(p, op_label(op), Edit::Choose(Choice::Apply(op)), false);
            }
        });
        section(p, "数值与时间");
        group(p, |p| {
            for op in [
                Add, Subtract, Multiply, Divide, Modulo, Ceil, Countdown, Remaining,
            ] {
                control(p, op_label(op), Edit::Choose(Choice::Apply(op)), false);
            }
        });
        label(p, "波次剩余时间（首次复活时间戳，周期）→ 毫秒", 12., MUTED);
        label(p, "读秒转时长支持 mm:ss 或秒数，失败时无值", 12., MUTED);
        section(p, "可用数据  /  now 为当前时间戳");
        group(p, |p| {
            for (i, key) in state
                .nav
                .sources(state.strategy(), state.selected)
                .iter()
                .enumerate()
            {
                control(p, key, Edit::Choose(Choice::Source(i)), false);
            }
        });
    });
}

pub(super) fn center(p: &mut ChildSpawnerCommands, state: &Editor) -> bool {
    if let Some(key) = state.picker {
        palette(p, state, key);
        return true;
    }
    let s = state.strategy();
    if !state.nav.branches.is_empty() {
        p.spawn(line(36., 10.)).with_children(|p| {
            control(p, "‹ 上一级", Edit::Back, false);
            let yes = state.nav.branches.last().unwrap().1;
            label(
                p,
                format!(
                    "第 {} 层 · {}",
                    state.nav.branches.len(),
                    if yes { "成立" } else { "否则" }
                ),
                15.,
                MINT,
            );
        });
        return false;
    }
    match state.nav.page {
        Page::Main => return false,
        Page::Flow(i) => {
            let f = &s.flows[i];
            control(
                p,
                &format!(
                    "{}   /   {}  ›",
                    short(&f.id, 14),
                    short(event_label(&f.on), 13)
                ),
                Edit::Page(state.nav.page),
                state.selected.is_none(),
            );
            return false;
        }
        _ => {}
    }
    p.spawn(pane(state, 1))
        .with_children(|p| match state.nav.page {
            Page::Tip => {
                label(p, "Tip Overlay", 20., BRIGHT);
                if let Some(TipText::Static(template)) = &s.tip.text {
                    label(p, short(template, 30), 18., MINT);
                }
                section(p, "显示条件");
                label(
                    p,
                    s.tip
                        .when
                        .as_ref()
                        .map(describe)
                        .unwrap_or_else(|| "按策略调度显示".into()),
                    14.,
                    BRIGHT,
                );
                section(p, "文本绑定");
                for input in &s.tip.bindings {
                    label(
                        p,
                        format!("${{{}}}  ←  {}", input.name, describe(&input.value)),
                        14.,
                        MINT,
                    );
                }
                label(p, "在提示文本中引用 ${名称}，无值时显示 —", 13., MUTED);
                label(
                    p,
                    "倒计时可使用 向上取整(除(波次剩余时间, 1000))",
                    13.,
                    MUTED,
                );
            }
            Page::Observation(i) => {
                let (name, obs) = s.observations.iter().nth(i).unwrap();
                label(p, name, 20., BRIGHT);
                label(p, "持续观测 · 在事件流程中选择此感知作为入口", 13., MUTED);
                section(p, "可引用的结果");
                let field = if matches!(obs, ObservationCondition::Text(_)) {
                    "text"
                } else {
                    "matched"
                };
                for field in [field, "valid", "capturedAt", "status"] {
                    label(p, format!("obs.{name}.{field}"), 15., MINT);
                }
                label(p, "未知或错误时不会自动判定为未匹配", 13., MUTED);
            }
            Page::Variable(i) => {
                let v = &s.variables[i];
                label(p, format!("var.{}", v.name), 20., MINT);
                label(
                    p,
                    format!(
                        "{}    /    初始值 {}",
                        type_label(v.ty),
                        display(&v.initial)
                    ),
                    15.,
                    BRIGHT,
                );
                label(p, "当前策略的全部流程共享此变量", 13., MUTED);
                label(
                    p,
                    "持久化变量按策略 ID 和变量名保存，改名后重新初始化",
                    13.,
                    MUTED,
                );
            }
            _ => {}
        });
    true
}

fn inputs(p: &mut ChildSpawnerCommands, state: &Editor, values: &[Binding], tip: bool) {
    for (i, input) in values.iter().enumerate() {
        section(p, if tip { "文本绑定" } else { "脚本输入" });
        field(p, Field::InputName(i), "名称", &input.name);
        expression(
            p,
            state,
            if tip { Slot::Text(i) } else { Slot::Input(i) },
            &input.value,
        );
        control(p, "移除绑定", Edit::RemoveInput(i), false);
    }
    control(
        p,
        if tip {
            "＋ 文本绑定"
        } else {
            "＋ 输入"
        },
        Edit::AddInput,
        false,
    );
}

pub(super) fn ports(
    p: &mut ChildSpawnerCommands,
    state: &Editor,
    args: &[Binding],
    outputs: &[Output],
) {
    section(p, "ctx.inputs  /  输入");
    inputs(p, state, args, false);
    section(p, "返回具名对象  /  输出");
    for (i, out) in outputs.iter().enumerate() {
        field(p, Field::OutputName(i), "名称", &out.name);
        group(p, |p| {
            control(p, type_label(out.ty), Edit::OutputType(i), false);
            control(p, "移除", Edit::RemoveOutput(i), false);
        });
    }
    control(p, "＋ 输出", Edit::AddOutput, false);
}

pub(super) fn branch(
    p: &mut ChildSpawnerCommands,
    state: &Editor,
    condition: &Expr,
    yes: usize,
    no: usize,
) {
    section(p, "条件  /  无值时跳过两条路径");
    expression(p, state, Slot::Value, condition);
    section(p, "编辑子流程");
    group(p, |p| {
        control(p, &format!("成立 · {yes} 步  ›"), Edit::Enter(true), true);
        control(p, &format!("否则 · {no} 步  ›"), Edit::Enter(false), false);
    });
}

pub(super) fn assign(p: &mut ChildSpawnerCommands, state: &Editor, variable: &str, value: &Expr) {
    let name = if variable.is_empty() {
        "选择变量"
    } else {
        variable
    };
    control(
        p,
        &format!("写入 · {}  ↻", short(name, 16)),
        Edit::AssignTo,
        false,
    );
    section(p, "赋值来源");
    expression(p, state, Slot::Value, value);
}

pub(super) fn properties(p: &mut ChildSpawnerCommands, state: &Editor) {
    let s = state.strategy();
    if !state.nav.branches.is_empty() {
        label(p, "从下方添加分支内的步骤", 13., MUTED);
        return;
    }
    match state.nav.page {
        Page::Main => return settings(p, state),
        Page::Tip => {
            match &s.tip.text {
                Some(TipText::Dynamic(script)) => {
                    label(p, format!("TS · {}", script.module), 13., MINT)
                }
                text => {
                    let text = match text {
                        Some(TipText::Static(v)) => v.as_str(),
                        _ => "",
                    };
                    field(p, Field::Text, "提示文本", text);
                    inputs(p, state, &s.tip.bindings, true);
                }
            }
            section(p, "显示与刷新");
            control(
                p,
                if s.tip.when.is_some() {
                    "移除显示条件"
                } else {
                    "＋ 显示条件"
                },
                Edit::ToggleWhen,
                false,
            );
            if let Some(condition) = &s.tip.when {
                expression(p, state, Slot::When, condition);
            }
            field(
                p,
                Field::Refresh,
                "刷新 ms",
                s.tip
                    .refresh_ms
                    .map(|ms| ms.to_string())
                    .unwrap_or_default(),
            );
            field(
                p,
                Field::Color,
                "#RRGGBB",
                s.tip.color.as_deref().unwrap_or(""),
            );
            return;
        }
        Page::Flow(i) => {
            let flow = &s.flows[i];
            field(p, Field::ItemName, "流程名称", &flow.id);
            section(p, "触发事件");
            group(p, |p| {
                control(p, "启动", Edit::Start, matches!(flow.on, Event::Start));
                control(
                    p,
                    "定时",
                    Edit::Timer,
                    matches!(flow.on, Event::Timer { .. }),
                );
                if !s.observations.is_empty() {
                    control(
                        p,
                        "任意感知",
                        Edit::Observe(None),
                        matches!(flow.on, Event::Observation { name: None }),
                    );
                }
                for (n, key) in s.observations.keys().enumerate() {
                    control(
                        p,
                        &short(key, 15),
                        Edit::Observe(Some(n)),
                        matches!(&flow.on, Event::Observation { name: Some(k) } if k == key),
                    );
                }
            });
            match flow.on {
                Event::Timer { period_ms } => field(p, Field::Timer, "周期 ms", period_ms),
                Event::Start => label(p, "策略加载后执行一次", 13., MUTED),
                Event::Observation { .. } => label(p, "图像状态变化或 OCR 采样时运行", 13., MUTED),
            }
            label(p, "事件触发时会自动执行流程中的操作", 13., WARN);
        }
        Page::Variable(i) => {
            let v = &s.variables[i];
            field(p, Field::ItemName, "变量名称", &v.name);
            control(
                p,
                &format!("类型 · {}  ↻", type_label(v.ty)),
                Edit::VariableType,
                false,
            );
            field(p, Field::Initial, "初始值", display(&v.initial));
            if v.ty == ValueType::Boolean {
                label(p, "输入 true 或 false", 12., MUTED);
            }
            control(
                p,
                if v.persist {
                    "持久化 · 已启用"
                } else {
                    "持久化 · 已关闭"
                },
                Edit::Persistent,
                v.persist,
            );
        }
        Page::Observation(i) => {
            let (name, obs) = s.observations.iter().nth(i).unwrap();
            field(p, Field::ItemName, "感知名称", name);
            if let ObservationCondition::Text(TextObservation::Text {
                region,
                target,
                poll_interval_ms,
            }) = obs
            {
                button(p, "框选 OCR 屏幕区域", Action::Capture, true);
                let window = matches!(target, CaptureTarget::Window { .. });
                button(
                    p,
                    if window {
                        "目标 · 窗口 ↻"
                    } else {
                        "目标 · 屏幕 ↻"
                    },
                    Action::Target,
                    false,
                );
                if let CaptureTarget::Window { title } = target {
                    field(p, Field::Window, "标题或进程", title);
                }
                field(p, Field::X, "左", region.x);
                field(p, Field::Y, "上", region.y);
                field(p, Field::Width, "宽", region.width);
                field(p, Field::Height, "高", region.height);
                field(p, Field::Poll, "轮询 ms", poll_interval_ms.unwrap_or(500));
            }
            if !matches!(obs, ObservationCondition::Ui(UiCondition::Delay(_))) {
                button(p, "预览识别结果", Action::Preview, false);
            }
        }
    }
    control(p, "删除此项", Edit::Remove, false);
}
