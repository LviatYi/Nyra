mod workflow;

use super::state::{Command as Action, Editor, Field, Kind, Mode};
use crate::{
    perception::types::{CaptureTarget, ImageCondition, ImageSearch, PositionUnit},
    reaction::sdk_types::UiCondition,
    strategy::{Schedule, StepAction, TipText, Trigger},
};
use bevy::{
    input_focus::tab_navigation::TabIndex,
    prelude::*,
    text::{EditableText, FontSource, GenericFontFamily, TextCursorStyle},
    ui_widgets::TextInput,
};
use std::path::Path;

const BG: Color = Color::srgb_u8(15, 19, 26);
const PANEL: Color = Color::srgb_u8(22, 28, 37);
const CARD: Color = Color::srgb_u8(32, 40, 52);
const LINE: Color = Color::srgb_u8(52, 64, 79);
const BRIGHT: Color = Color::srgb_u8(235, 241, 248);
const MUTED: Color = Color::srgb_u8(159, 176, 196);
const ACTIVE: Color = Color::srgb_u8(27, 63, 63);
const MINT: Color = Color::srgb_u8(98, 230, 193);
const WARN: Color = Color::srgb_u8(255, 157, 131);

#[derive(Component)]
pub struct Root;

#[derive(Component)]
pub struct Hit(pub Action, pub Color);

#[derive(Component)]
pub struct Input(pub Field, pub String);

#[derive(Component)]
pub struct Pane(pub usize);

#[derive(Component)]
pub struct Status;

#[derive(Component)]
pub struct Dirty;

fn font(size: f32) -> TextFont {
    TextFont {
        font: FontSource::Generic(GenericFontFamily::SystemUi),
        font_size: FontSize::Px(size),
        ..default()
    }
}

fn line(height: f32, gap: f32) -> Node {
    Node {
        height: px(height),
        width: percent(100),
        flex_shrink: 0.,
        align_items: AlignItems::Center,
        column_gap: px(gap),
        ..default()
    }
}

fn column(gap: f32) -> Node {
    Node {
        flex_direction: FlexDirection::Column,
        row_gap: px(gap),
        min_width: px(0),
        ..default()
    }
}

fn label(parent: &mut ChildSpawnerCommands, text: impl Into<String>, size: f32, color: Color) {
    parent.spawn((
        Text::new(text),
        font(size),
        TextColor(color),
        TextLayout::no_wrap(),
        Node {
            flex_shrink: 0.,
            ..default()
        },
        Pickable::IGNORE,
    ));
}

fn spacer(parent: &mut ChildSpawnerCommands) {
    parent.spawn(Node {
        flex_grow: 1.,
        ..default()
    });
}

fn button(parent: &mut ChildSpawnerCommands, name: &str, action: Action, primary: bool) {
    let bg = if primary { MINT } else { CARD };
    parent
        .spawn((
            Node {
                height: px(32),
                padding: UiRect::horizontal(px(12)),
                align_items: AlignItems::Center,
                justify_content: JustifyContent::Center,
                border_radius: BorderRadius::all(px(6)),
                flex_shrink: 0.,
                ..default()
            },
            BackgroundColor(bg),
            Hit(action, bg),
        ))
        .with_children(|p| {
            let color = if primary {
                BG
            } else if action == Action::Delete {
                WARN
            } else {
                BRIGHT
            };
            label(p, name, 13., color);
        });
}

fn field(parent: &mut ChildSpawnerCommands, key: Field, name: &str, value: impl ToString) {
    let value = value.to_string();
    parent.spawn(line(36., 8.)).with_children(|p| {
        p.spawn(Node {
            width: px(90),
            flex_shrink: 0.,
            ..default()
        })
        .with_children(|p| label(p, name, 13., MUTED));
        p.spawn((
            Node {
                height: px(34),
                flex_grow: 1.,
                flex_basis: px(0),
                min_width: px(0),
                padding: UiRect::axes(px(9), px(6)),
                border: UiRect::all(px(1)),
                border_radius: BorderRadius::all(px(5)),
                overflow: Overflow::clip(),
                ..default()
            },
            TextInput,
            EditableText::new(&value),
            TextCursorStyle::default(),
            TextLayout::no_wrap(),
            font(14.),
            TextColor(BRIGHT),
            BackgroundColor(BG),
            BorderColor::all(LINE),
            TabIndex(0),
            Input(key, value),
        ));
    });
}

fn rule(parent: &mut ChildSpawnerCommands) {
    parent.spawn((
        Node {
            height: px(1),
            flex_shrink: 0.,
            margin: UiRect::vertical(px(5)),
            ..default()
        },
        BackgroundColor(LINE),
    ));
}

fn short(text: &str, limit: usize) -> String {
    if text.chars().count() > limit {
        format!("{}…", text.chars().take(limit - 1).collect::<String>())
    } else {
        text.to_owned()
    }
}

fn filename(path: &str) -> &str {
    Path::new(path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("尚未选择")
}

fn summary(action: &StepAction) -> (Kind, String) {
    match action {
        StepAction::Click { position: p, .. } => (Kind::Click, format!("({}, {})", p.x, p.y)),
        StepAction::Drag {
            from,
            to,
            duration_ms,
        } => (
            Kind::Drag,
            format!(
                "({}, {}) → ({}, {})   ·   {duration_ms} ms",
                from.x, from.y, to.x, to.y
            ),
        ),
        StepAction::Delay { duration_ms } => (Kind::Delay, format!("{duration_ms} ms")),
        StepAction::Log { message } => (Kind::Log, short(message, 24)),
        StepAction::Wait {
            condition: UiCondition::Delay(delay),
        } => (Kind::Delay, format!("{} ms", delay.duration_ms)),
        StepAction::Wait {
            condition: UiCondition::Image(image),
        } => (Kind::Image, filename(&image.template).into()),
        StepAction::Set { variable, value } => (
            Kind::Set,
            format!("{variable} ← {}", workflow::describe(value)),
        ),
        StepAction::Branch { condition, .. } => (Kind::Branch, workflow::describe(condition)),
        StepAction::Script { module, export, .. } => (
            Kind::Script,
            format!(
                "{}   ·   {}",
                filename(module),
                export.as_deref().unwrap_or("default")
            ),
        ),
    }
}

fn toolbar(p: &mut ChildSpawnerCommands, state: &Editor) {
    p.spawn((
        Node {
            padding: UiRect::horizontal(px(20)),
            ..line(64., 10.)
        },
        BackgroundColor(PANEL),
    ))
    .with_children(|p| {
        p.spawn(Node {
            flex_grow: 1.,
            min_width: px(0),
            height: percent(100),
            align_items: AlignItems::Center,
            column_gap: px(10),
            overflow: Overflow::clip(),
            ..default()
        })
        .observe(super::drag_panel)
        .with_children(|p| {
            label(p, "N Y R A", 18., MINT);
            label(p, "/  策略编辑器", 15., BRIGHT);
            label(
                p,
                short(filename(&state.doc.path.to_string_lossy()), 18),
                14.,
                MUTED,
            );
        });
        p.spawn((Dirty, Text::new(""), font(12.), TextColor(WARN)));
        button(p, "新建文件", Action::New, false);
        button(p, "打开", Action::Open, false);
        button(p, "重新加载", Action::Reload, false);
        button(p, "保存", Action::Save, false);
        button(p, "保存并应用", Action::Apply, true);
        button(p, "收起  Esc", Action::Hide, false);
    });
}

fn list(p: &mut ChildSpawnerCommands, state: &Editor) {
    p.spawn((
        Node {
            width: px(200),
            padding: UiRect::all(px(16)),
            flex_shrink: 0.,
            ..column(14.)
        },
        BackgroundColor(PANEL),
    ))
    .with_children(|p| {
        label(
            p,
            format!("策略    {}", state.doc.collection.strategies.len()),
            13.,
            MUTED,
        );
        p.spawn(pane(state, 0)).with_children(|p| {
            for (i, s) in state.doc.collection.strategies.iter().enumerate() {
                let selected = state.current == i;
                let color = if selected { ACTIVE } else { PANEL };
                p.spawn((
                    Node {
                        padding: UiRect::all(px(10)),
                        flex_shrink: 0.,
                        overflow: Overflow::clip(),
                        border_radius: BorderRadius::all(px(6)),
                        ..column(5.)
                    },
                    BackgroundColor(color),
                    Hit(Action::Select(i), color),
                ))
                .with_children(|p| {
                    label(
                        p,
                        short(s.name.as_deref().unwrap_or(&s.id), 10),
                        15.,
                        if selected { MINT } else { BRIGHT },
                    );
                    label(p, format!("{} 个流程", s.flows.len() + 1), 12., MUTED);
                });
            }
            workflow::navigation(p, state);
        });
        button(p, "＋  添加策略", Action::Append, false);
    });
}

fn pane(state: &Editor, i: usize) -> impl Bundle {
    (
        Node {
            flex_grow: 1.,
            flex_basis: px(0),
            min_height: px(0),
            overflow: Overflow::scroll_y(),
            ..column(9.)
        },
        Pane(i),
        ScrollPosition(Vec2::new(0., state.scroll[i].min(1_000_000.))),
    )
}

fn main_settings(p: &mut ChildSpawnerCommands, state: &Editor) {
    let s = state.strategy();
    let bg = if state.selected.is_none() {
        ACTIVE
    } else {
        PANEL
    };
    p.spawn((
        Node {
            padding: UiRect::axes(px(16), px(12)),
            flex_shrink: 0.,
            border_radius: BorderRadius::all(px(9)),
            overflow: Overflow::clip(),
            ..column(6.)
        },
        Hit(Action::Settings, bg),
        BackgroundColor(bg),
    ))
    .with_children(|p| {
        p.spawn(line(24., 8.)).with_children(|p| {
            label(
                p,
                short(s.name.as_deref().unwrap_or(&s.id), 15),
                18.,
                BRIGHT,
            );
            spacer(p);
            label(p, "策略设置  ›", 13., MINT);
        });
        let key = match &s.trigger {
            Some(Trigger::Schedule(Schedule::Hotkey { key })) => key.as_str(),
            _ => s.hotkey.as_deref().unwrap_or("无快捷键"),
        };
        label(
            p,
            format!("{}    /    {key}", Mode::current(s).title()),
            13.,
            MUTED,
        );
    });
}

fn sequence(p: &mut ChildSpawnerCommands, state: &Editor) {
    p.spawn(Node {
        padding: UiRect::all(px(22)),
        flex_grow: 1.,
        flex_basis: px(0),
        ..column(14.)
    })
    .with_children(|p| {
        if workflow::center(p, state) {
            return;
        }
        if state.nav.page == super::workflow::Page::Main && state.nav.branches.is_empty() {
            main_settings(p, state);
        }
        p.spawn(line(24., 8.)).with_children(|p| {
            label(p, "执行步骤", 16., BRIGHT);
            spacer(p);
            label(p, "拖动卡片排序", 12., MUTED);
        });
        p.spawn(pane(state, 1)).with_children(|p| {
            if state.steps().is_empty() {
                label(p, "从下方选择第一步", 14., MUTED);
            }
            for (i, step) in state.steps().iter().enumerate() {
                let selected = state.selected == Some(i);
                let (kind, detail) = summary(&step.action);
                let bg = if selected { ACTIVE } else { PANEL };
                p.spawn((
                    Node {
                        padding: UiRect::horizontal(px(14)),
                        border: UiRect::all(px(1)),
                        border_radius: BorderRadius::all(px(8)),
                        overflow: Overflow::clip(),
                        ..line(68., 14.)
                    },
                    Hit(Action::Step(i), bg),
                    BackgroundColor(bg),
                    BorderColor::all(if selected { MINT } else { LINE }),
                ))
                .with_children(|p| {
                    label(p, "≡", 19., MUTED);
                    label(p, format!("{:02}", i + 1), 18., MINT);
                    p.spawn(Node {
                        flex_grow: 1.,
                        overflow: Overflow::clip(),
                        ..column(4.)
                    })
                    .with_children(|p| {
                        label(p, kind.label(), 15., BRIGHT);
                        label(p, detail, 13., MUTED);
                    });
                });
            }
        });
        rule(p);
        label(p, "添加步骤", 13., MUTED);
        p.spawn(Node {
            flex_wrap: FlexWrap::Wrap,
            column_gap: px(7),
            row_gap: px(7),
            flex_shrink: 0.,
            ..default()
        })
        .with_children(|p| {
            for k in [
                Kind::Branch,
                Kind::Set,
                Kind::Image,
                Kind::Script,
                Kind::Delay,
                Kind::Log,
                Kind::Click,
                Kind::Drag,
            ] {
                button(p, k.label(), Action::Add(k), false);
            }
        });
    });
}

fn image_fields(
    p: &mut ChildSpawnerCommands,
    image: &ImageCondition,
    preview: Option<Handle<Image>>,
) {
    p.spawn((
        Node {
            height: px(112),
            justify_content: JustifyContent::Center,
            align_items: AlignItems::Center,
            flex_shrink: 0.,
            border_radius: BorderRadius::all(px(6)),
            ..default()
        },
        BackgroundColor(BG),
    ))
    .with_children(|p| {
        if let Some(texture) = preview {
            p.spawn((
                ImageNode::new(texture),
                Node {
                    max_width: percent(95),
                    max_height: px(105),
                    ..default()
                },
            ));
        } else {
            label(p, "截取屏幕区域或选择 PNG 模板", 13., MUTED);
        }
    });
    p.spawn(line(34., 8.)).with_children(|p| {
        button(
            p,
            if image.template.is_empty() {
                "截取屏幕"
            } else {
                "重新截图"
            },
            Action::Capture,
            true,
        );
        button(p, "选择图片", Action::ChooseImage, false);
    });
    field(p, Field::Template, "模板路径", &image.template);
    field(
        p,
        Field::Threshold,
        "匹配阈值",
        image
            .threshold
            .unwrap_or(if image.scale_invariant { 0.995 } else { 0.95 }),
    );
    field(p, Field::Timeout, "超时 ms", image.timeout_ms());
    field(p, Field::Poll, "轮询 ms", image.poll_interval_ms());
    let target = match image.target {
        CaptureTarget::Window { .. } => "窗口",
        CaptureTarget::FullScreen { .. } => "屏幕",
        CaptureTarget::Screen { .. } => "显示器",
    };
    let range = match image.search {
        None => "全图",
        Some(ImageSearch::Position { .. }) => "定位",
        Some(ImageSearch::Region { .. }) => "区域",
    };
    p.spawn(line(36., 8.)).with_children(|p| {
        button(p, &format!("目标 · {target} ↻"), Action::Target, false);
        button(p, &format!("范围 · {range} ↻"), Action::Search, false);
    });
    if let CaptureTarget::Window { title } = &image.target {
        field(p, Field::Window, "标题或进程", title);
    }
    match &image.search {
        Some(ImageSearch::Position { position }) => {
            label(
                p,
                match position.unit {
                    PositionUnit::Pixels => "像素坐标",
                    PositionUnit::Ratio => "比例坐标",
                },
                12.,
                MUTED,
            );
            field(p, Field::X, "X", position.x);
            field(p, Field::Y, "Y", position.y);
            field(p, Field::Tolerance, "容差 px", position.tolerance);
        }
        Some(ImageSearch::Region { region }) => {
            field(p, Field::X, "左", region.x);
            field(p, Field::Y, "上", region.y);
            field(p, Field::Width, "宽", region.width);
            field(p, Field::Height, "高", region.height);
        }
        None => {}
    }
}

fn settings(p: &mut ChildSpawnerCommands, state: &Editor) {
    let s = state.strategy();
    field(p, Field::Name, "名称", s.name.as_deref().unwrap_or(""));
    field(p, Field::Id, "策略 ID", &s.id);
    match &s.tip.text {
        Some(TipText::Dynamic(script)) => label(
            p,
            format!("动态提示 · {}", filename(&script.module)),
            13.,
            MINT,
        ),
        text => field(
            p,
            Field::Text,
            "提示文本",
            match text {
                Some(TipText::Static(t)) => t,
                _ => "",
            },
        ),
    }
    rule(p);
    label(p, "触发方式", 13., MUTED);
    let active = Mode::current(s);
    p.spawn(Node {
        flex_wrap: FlexWrap::Wrap,
        flex_shrink: 0.,
        column_gap: px(6),
        row_gap: px(6),
        ..default()
    })
    .with_children(|p| {
        for mode in [
            Mode::Manual,
            Mode::Hotkey,
            Mode::Interval,
            Mode::Delay,
            Mode::Image,
        ] {
            button(p, mode.title(), Action::Trigger(mode), active == mode);
        }
    });
    if let Some(Trigger::Schedule(Schedule::Hotkey { key })) = &s.trigger {
        field(p, Field::Key, "全局快捷键", key);
    } else {
        field(
            p,
            Field::Key,
            "提示快捷键",
            s.hotkey.as_deref().unwrap_or(""),
        );
    }
    match &s.trigger {
        Some(Trigger::Schedule(Schedule::Interval { seconds, show_time })) => {
            field(p, Field::Seconds, "间隔 秒", seconds);
            field(
                p,
                Field::ShowTime,
                "展示 秒",
                show_time.map(|v| v.to_string()).unwrap_or_default(),
            );
        }
        Some(Trigger::Condition(UiCondition::Delay(delay))) => {
            field(p, Field::Duration, "延时 ms", delay.duration_ms)
        }
        _ => {}
    }
}

fn inspector(p: &mut ChildSpawnerCommands, state: &Editor, preview: Option<Handle<Image>>) {
    p.spawn((
        Node {
            width: px(348),
            padding: UiRect::all(px(18)),
            flex_shrink: 0.,
            ..column(14.)
        },
        BackgroundColor(PANEL),
    ))
    .with_children(|p| {
        let step = state.selected.map(|i| &state.steps()[i]);
        if let Some(step) = step {
            label(
                p,
                format!(
                    "{}   /   {}",
                    summary(&step.action).0.label(),
                    short(&step.id, 14)
                ),
                16.,
                BRIGHT,
            );
        } else {
            label(p, "属性", 16., BRIGHT);
        }
        rule(p);
        p.spawn(pane(state, 2)).with_children(|p| {
            match step.map(|step| &step.action) {
                None => workflow::properties(p, state),
                Some(StepAction::Set { variable, value }) => {
                    workflow::assign(p, state, variable, value)
                }
                Some(StepAction::Branch {
                    condition,
                    then,
                    otherwise,
                }) => workflow::branch(p, state, condition, then.len(), otherwise.len()),
                Some(StepAction::Script {
                    module,
                    export,
                    inputs,
                    outputs,
                }) => {
                    field(p, Field::Module, "脚本路径", module);
                    field(
                        p,
                        Field::Export,
                        "导出函数",
                        export.as_deref().unwrap_or(""),
                    );
                    label(p, "导出函数留空时使用默认导出", 12., MUTED);
                    p.spawn(line(36., 8.)).with_children(|p| {
                        button(p, "新建脚本", Action::NewScript, true);
                        button(p, "选择脚本", Action::ChooseScript, false);
                        button(p, "编辑", Action::OpenScript, false);
                    });
                    if state.pending.contains_key(module) {
                        label(p, "默认返回 true，保存后可编辑", 13., MINT);
                    }
                    workflow::ports(p, state, inputs, outputs);
                }
                Some(StepAction::Log { message }) => field(p, Field::Message, "日志文本", message),
                Some(StepAction::Delay { duration_ms }) => {
                    field(p, Field::Duration, "时长 ms", duration_ms)
                }
                Some(StepAction::Wait {
                    condition: UiCondition::Delay(delay),
                }) => field(p, Field::Duration, "时长 ms", delay.duration_ms),
                Some(StepAction::Click { position, repeat }) => {
                    field(p, Field::X, "X", position.x);
                    field(p, Field::Y, "Y", position.y);
                    let repeat = repeat.clone().unwrap_or_default();
                    field(p, Field::Count, "点击次数", repeat.count);
                    field(p, Field::Gap, "间隔 ms", repeat.interval_ms);
                }
                Some(StepAction::Drag {
                    from,
                    to,
                    duration_ms,
                }) => {
                    field(p, Field::X, "起点 X", from.x);
                    field(p, Field::Y, "起点 Y", from.y);
                    field(p, Field::EndX, "终点 X", to.x);
                    field(p, Field::EndY, "终点 Y", to.y);
                    field(p, Field::Duration, "时长 ms", duration_ms);
                }
                Some(StepAction::Wait { .. }) => {}
            }
            if let Some(image) = state.image() {
                image_fields(p, image, preview);
            }
        });
        if step.is_some() {
            rule(p);
            p.spawn(line(36., 8.)).with_children(|p| {
                if !matches!(step.map(|s| &s.action), Some(StepAction::Branch { .. })) {
                    button(p, "复制步骤", Action::Copy, false);
                }
                spacer(p);
                button(p, "删除步骤", Action::Delete, false);
            });
        }
    });
}

pub fn draw(
    commands: &mut Commands,
    parent: Entity,
    state: &Editor,
    preview: Option<Handle<Image>>,
) {
    commands
        .spawn((
            Root,
            ChildOf(parent),
            Node {
                width: percent(100),
                height: percent(100),
                ..column(1.)
            },
            BackgroundColor(LINE),
        ))
        .with_children(|p| {
            toolbar(p, state);
            p.spawn((
                Node {
                    flex_grow: 1.,
                    flex_basis: px(0),
                    min_height: px(0),
                    ..default()
                },
                BackgroundColor(BG),
            ))
            .with_children(|p| {
                list(p, state);
                sequence(p, state);
                inspector(p, state, preview);
            });
            p.spawn((
                Node {
                    padding: UiRect::horizontal(px(18)),
                    overflow: Overflow::clip(),
                    ..line(40., 16.)
                },
                BackgroundColor(PANEL),
            ))
            .with_children(|p| {
                label(p, short(&state.doc.path.to_string_lossy(), 45), 12., MUTED);
                spacer(p);
                p.spawn((
                    Status,
                    Text::new(""),
                    font(13.),
                    TextLayout::no_wrap(),
                    TextColor(MINT),
                ));
            });
        });
}

pub fn feedback(
    state: Res<Editor>,
    fields: Query<(&Input, &EditableText)>,
    mut status: Query<(&mut Text, &mut TextColor), With<Status>>,
    mut dirty: Query<&mut Text, (With<Dirty>, Without<Status>)>,
) {
    let changed = fields
        .iter()
        .any(|(field, text)| field.1 != text.value().to_string());
    for mut text in &mut dirty {
        let value = if state.dirty || changed {
            "● 未保存"
        } else {
            ""
        };
        if text.0 != value {
            text.0 = value.to_owned();
        }
    }
    for (mut text, mut color) in &mut status {
        let value = short(&state.status, 70);
        if text.0 != value {
            text.0 = value;
        }
        let tint = if state.error { WARN } else { MINT };
        if color.0 != tint {
            color.0 = tint;
        }
    }
}
