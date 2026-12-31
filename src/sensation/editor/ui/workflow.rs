use super::*;
use crate::{
    sensation::editor::workflow::{Edit, Page},
    strategy::{Condition, Lifetime, MatchMode, Predicate, RunOn},
};

fn control(p: &mut ChildSpawnerCommands, text: &str, edit: Edit, active: bool) {
    button(p, text, Action::Edit(edit), active);
}

fn row(p: &mut ChildSpawnerCommands, body: impl FnOnce(&mut ChildSpawnerCommands)) {
    p.spawn(Node {
        flex_wrap: FlexWrap::Wrap,
        column_gap: px(6),
        row_gap: px(6),
        flex_shrink: 0.,
        ..default()
    })
    .with_children(body);
}

fn heading(p: &mut ChildSpawnerCommands, title: &str) {
    rule(p);
    label(p, title, 13., MUTED);
}

fn mode_label(mode: MatchMode) -> &'static str {
    match mode {
        MatchMode::All => "全部成立",
        MatchMode::Any => "任一成立",
        MatchMode::None => "全部不成立",
    }
}

pub(super) fn center(p: &mut ChildSpawnerCommands, state: &Editor) -> bool {
    let task = state.strategy();
    let page = state.nav.page;
    p.spawn(line(32., 8.)).with_children(|p| {
        label(
            p,
            short(task.name.as_deref().unwrap_or(&task.id), 16),
            18.,
            BRIGHT,
        );
        spacer(p);
        label(
            p,
            format!(
                "优先级  {}",
                task.priority.unwrap_or_else(|| task.trigger.priority())
            ),
            13.,
            MINT,
        );
    });
    row(p, |p| {
        for (key, title) in [
            (Page::Trigger, "01  感知触发"),
            (
                Page::Tip,
                if task.tip.is_some() {
                    "02  策略提示"
                } else {
                    "02  提示已关"
                },
            ),
            (
                Page::Reaction,
                if task.reaction.is_some() {
                    "03  策略执行"
                } else {
                    "03  执行已关"
                },
            ),
        ] {
            control(p, title, Edit::Page(key), key == page);
        }
    });
    if page == Page::Reaction && task.reaction.is_some() {
        return false;
    }
    p.spawn(pane(state, 1)).with_children(|p| match page {
        Page::Trigger => {
            row(p, |p| {
                for mode in [Mode::Condition, Mode::Interval, Mode::Delay, Mode::Hotkey] {
                    button(
                        p,
                        mode.title(),
                        Action::Trigger(mode),
                        mode == Mode::current(task),
                    );
                }
            });
            if let Some(group) = state.nav.group(task) {
                heading(p, "每轮汇总所有条件，点击条件卡片编辑");
                row(p, |p| {
                    if !state.nav.path.is_empty() {
                        control(p, "‹ 上一级", Edit::Back, false);
                    }
                    for mode in [MatchMode::All, MatchMode::Any, MatchMode::None] {
                        control(p, mode_label(mode), Edit::Match(mode), group.mode == mode);
                    }
                });
                for (i, item) in group.conditions.iter().enumerate() {
                    let (description, action) = match item {
                        Condition::Image(image) => (
                            format!("图像  ·  {}", filename(&image.template)),
                            Edit::Select(i),
                        ),
                        Condition::Predicate(Predicate::Text { contains, .. }) => {
                            (format!("OCR 包含  ·  {contains}"), Edit::Select(i))
                        }
                        Condition::Predicate(Predicate::Script { module, .. }) => {
                            (format!("TS 判断  ·  {}", filename(module)), Edit::Select(i))
                        }
                        Condition::Group(g) => (
                            format!(
                                "{}  ·  {} 个条件  ›",
                                mode_label(g.mode),
                                g.conditions.len()
                            ),
                            Edit::Enter(i),
                        ),
                    };
                    control(
                        p,
                        &format!("{:02}   {}", i + 1, short(&description, 26)),
                        action,
                        state.nav.leaf == Some(i),
                    );
                }
                heading(p, "添加感知条件");
                row(p, |p| {
                    control(p, "＋ 图像", Edit::AddImage, false);
                    control(p, "＋ OCR", Edit::AddText, false);
                    control(p, "＋ TS", Edit::AddScript, false);
                    control(p, "＋ 条件组", Edit::AddGroup, false);
                });
                control(p, "任务属性与采样参数", Edit::Page(Page::Trigger), false);
                if !state.nav.path.is_empty() && state.nav.leaf.is_none() {
                    control(p, "删除当前组", Edit::Remove, false);
                }
            } else {
                heading(p, "任务概要");
                let summary = match &task.trigger {
                    Trigger::Interval { seconds, show_time } => format!(
                        "间隔 {seconds} 秒，展示 {} 秒",
                        show_time.unwrap_or(crate::settings_default_values::DEFAULT_TIP_SHOW_TIME)
                    ),
                    Trigger::Delay { duration_ms } => format!("启动 {duration_ms} ms 后触发一次"),
                    Trigger::Hotkey { key } => format!("按 {key} 触发"),
                    _ => String::new(),
                };
                label(p, summary, 16., BRIGHT);
            }
            label(p, "数字越大越优先，高优先级提示会打断当前展示", 13., MUTED);
            label(p, "无提示时按 Ctrl + Alt + E 返回编辑器", 13., MUTED);
        }
        Page::Tip => {
            if let Some(tip) = &task.tip {
                heading(p, "Tip Overlay");
                let content = match &tip.text {
                    Some(TipText::Static(text)) => text.as_str(),
                    Some(TipText::Dynamic(script)) => script.module.as_str(),
                    None => task.name.as_deref().unwrap_or(&task.id),
                };
                label(p, short(content, 29), 18., MINT);
                label(p, "文本中使用 ${键名} 引用同文件的共享状态", 13., MUTED);
                label(
                    p,
                    "TS 可读取 ctx.state、ctx.triggeredAt、ctx.samples",
                    13.,
                    MUTED,
                );
                if tip.lifetime == Lifetime::UntilDismissed {
                    label(p, "鼠标中键点击提示可将其关闭", 13., BRIGHT);
                }
            } else {
                label(
                    p,
                    "静默任务不参与提示排队，可在后台更新共享状态",
                    13.,
                    MUTED,
                );
            }
        }
        Page::Reaction => label(p, "执行已关闭，仅处理感知和提示", 14., MUTED),
        Page::State => {
            heading(p, "共享状态  /  进入编辑器时的运行快照");
            if state.shared.is_empty() {
                label(p, "尚无运行时数据", 14., MUTED);
            }
            for (key, value) in &state.shared {
                label(p, short(key, 30), 14., MINT);
                label(p, short(&value.to_string(), 42), 13., BRIGHT);
            }
        }
    });
    true
}

pub(super) fn script(p: &mut ChildSpawnerCommands, module: &str, export: &Option<String>) {
    field(p, Field::Module, "脚本路径", module);
    field(
        p,
        Field::Export,
        "导出函数",
        export.as_deref().unwrap_or(""),
    );
    label(p, "留空使用默认导出，新建脚本保存后可编辑", 12., MUTED);
    row(p, |p| {
        button(p, "新建脚本", Action::NewScript, true);
        button(p, "选择脚本", Action::ChooseScript, false);
        button(p, "编辑", Action::OpenScript, false);
    });
}

fn perception(p: &mut ChildSpawnerCommands, state: &Editor) {
    let task = state.strategy();
    if let Some(condition) = state.nav.condition(task) {
        control(p, "删除条件", Edit::Remove, false);
        match condition {
            Condition::Predicate(Predicate::Script { module, export }) => {
                script(p, module, export);
                label(p, "返回 true、false 或 null（未知）", 12., MUTED);
                return;
            }
            Condition::Predicate(Predicate::Text {
                region,
                target,
                contains,
            }) => {
                field(p, Field::Contains, "文本包含", contains);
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
            }
            _ => {}
        }
        button(p, "预览识别结果", Action::Preview, false);
        return;
    }
    field(
        p,
        Field::Name,
        "任务名称",
        task.name.as_deref().unwrap_or(""),
    );
    field(p, Field::Id, "任务 ID", &task.id);
    field(
        p,
        Field::Priority,
        "优先级",
        task.priority.map(|v| v.to_string()).unwrap_or_default(),
    );
    label(
        p,
        format!("留空使用默认值 {}", task.trigger.priority()),
        12.,
        MUTED,
    );
    heading(p, "触发参数");
    match &task.trigger {
        Trigger::Interval { seconds, show_time } => {
            field(p, Field::Seconds, "间隔 秒", seconds);
            field(
                p,
                Field::ShowTime,
                "展示 秒",
                show_time.map(|v| v.to_string()).unwrap_or_default(),
            );
        }
        Trigger::Condition {
            poll_interval_ms,
            confirm,
            release,
            cooldown_ms,
            ..
        } => {
            field(p, Field::Poll, "采样 ms", poll_interval_ms);
            field(p, Field::Confirm, "成立次数", confirm);
            field(p, Field::Release, "失效次数", release);
            field(p, Field::Cooldown, "冷却 ms", cooldown_ms);
        }
        Trigger::Delay { duration_ms } => field(p, Field::Duration, "延时 ms", duration_ms),
        Trigger::Hotkey { key } => field(p, Field::Key, "全局热键", key),
    }
    if state.doc.collection.tasks.len() > 1 {
        heading(p, "任务管理");
        control(p, "删除任务", Edit::RemoveTask, false);
    }
}

pub(super) fn properties(p: &mut ChildSpawnerCommands, state: &Editor) {
    let task = state.strategy();
    match state.nav.page {
        Page::Trigger => perception(p, state),
        Page::Tip => {
            control(
                p,
                if task.tip.is_some() {
                    "关闭提示"
                } else {
                    "开启提示"
                },
                Edit::ToggleTip,
                false,
            );
            let Some(tip) = &task.tip else { return };
            let dynamic = matches!(tip.text, Some(TipText::Dynamic(_)));
            control(
                p,
                if dynamic {
                    "切换为文本"
                } else {
                    "切换为 TS"
                },
                Edit::Dynamic,
                false,
            );
            match &tip.text {
                Some(TipText::Dynamic(s)) => script(p, &s.module, &s.export),
                Some(TipText::Static(text)) => field(p, Field::Text, "提示文本", text),
                None => field(p, Field::Text, "提示文本", ""),
            }
            field(
                p,
                Field::Refresh,
                "刷新 ms",
                tip.refresh_ms.map(|v| v.to_string()).unwrap_or_default(),
            );
            field(
                p,
                Field::Color,
                "#RRGGBB",
                tip.color.as_deref().unwrap_or(""),
            );
            field(
                p,
                Field::Icon,
                "图标路径",
                tip.icon.as_deref().unwrap_or(""),
            );
            if !matches!(task.trigger, Trigger::Interval { .. }) {
                heading(p, "展示生命周期");
                row(p, |p| {
                    for (lifetime, name) in [
                        (
                            Lifetime::WhileActive,
                            if matches!(task.trigger, Trigger::Hotkey { .. }) {
                                "默认 5 秒"
                            } else {
                                "激活期间"
                            },
                        ),
                        (Lifetime::Timed, "限时"),
                        (Lifetime::UntilDismissed, "手动关闭"),
                        (Lifetime::Persistent, "持续显示"),
                    ] {
                        control(p, name, Edit::Lifetime(lifetime), lifetime == tip.lifetime);
                    }
                });
                if tip.lifetime == Lifetime::Timed {
                    field(
                        p,
                        Field::DisplayMs,
                        "显示 ms",
                        tip.duration_ms.unwrap_or(5000),
                    );
                }
            }
        }
        Page::Reaction => {
            control(
                p,
                if task.reaction.is_some() {
                    "关闭执行"
                } else {
                    "开启执行"
                },
                Edit::ToggleReaction,
                false,
            );
            let Some(reaction) = &task.reaction else {
                return;
            };
            if matches!(task.trigger, Trigger::Hotkey { .. }) {
                label(p, "按任务全局热键执行", 14., BRIGHT);
                return;
            }
            heading(p, "执行时机");
            row(p, |p| {
                for (on, label) in [
                    (RunOn::Manual, "手动"),
                    (RunOn::Enter, "触发时"),
                    (RunOn::Active, "持续"),
                    (RunOn::Leave, "离开时"),
                ] {
                    if matches!(on, RunOn::Active | RunOn::Leave)
                        && !matches!(task.trigger, Trigger::Condition { .. })
                    {
                        continue;
                    }
                    control(p, label, Edit::On(on), reaction.on == on);
                }
            });
            if reaction.on == RunOn::Manual {
                if task.tip.is_some() {
                    field(
                        p,
                        Field::Key,
                        "提示快捷键",
                        reaction.key.as_deref().unwrap_or(""),
                    );
                    label(p, "留空仅可通过命令行执行", 12., MUTED);
                } else {
                    label(p, "静默任务需选择自动执行时机", 12., WARN);
                }
            } else {
                label(p, "该任务会自动执行操作", 13., WARN);
            }
            if reaction.on == RunOn::Active {
                field(
                    p,
                    Field::Repeat,
                    "重复 ms",
                    reaction.repeat_ms.unwrap_or(1000),
                );
            }
        }
        Page::State => {
            label(p, "同文件任务通过 ctx.state 共享数据", 13., BRIGHT);
            label(p, "脚本可调用 get / set / delete", 13., MUTED);
            label(p, "set 第三个参数为可选有效期（毫秒）", 13., MUTED);
        }
    }
}
