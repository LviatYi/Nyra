mod capture;
mod platform;
mod state;
mod ui;

use self::{
    platform::{FileKind, hwnd, pick},
    state::{Command as Action, Editor, Field, set_field},
};
use crate::{
    controller::ActiveJobState,
    reaction::{DebugOptions, ReactionRunner},
    strategy::StepAction,
};
use bevy::{
    app::AppExit,
    ecs::system::NonSendMarker,
    input::mouse::{MouseScrollUnit, MouseWheel},
    prelude::*,
    render::{
        RenderPlugin,
        settings::{Backends, WgpuSettings},
    },
    text::EditableText,
    ui::CalculatedClip,
    window::{
        PrimaryWindow, RawHandleWrapper, WindowCloseRequested, WindowResizeConstraints,
        WindowResolution,
    },
};
use std::{
    path::{Path, PathBuf},
    process::Command,
};
use windows_sys::Win32::Foundation::HWND;

#[derive(Resource)]
pub struct Entry(pub PathBuf, pub DebugOptions);

#[derive(Message, Clone, Copy)]
pub enum Request {
    New,
    Current,
    Open,
}

fn launch(path: &Path, index: Option<usize>, debug: DebugOptions) -> Result<(), String> {
    let mut command = Command::new(std::env::current_exe().map_err(|e| e.to_string())?);
    if let Some(i) = index {
        command.arg("--edit").arg(format!("--select={i}"));
    } else {
        command.arg("--apply");
    }
    if let Some(inspector) = debug.inspector {
        command.arg(inspector);
    } else if debug.trace {
        command.arg("--trace");
    }
    command
        .arg(path)
        .spawn()
        .map_err(|e| format!("启动 Nyra 失败 · {e}"))?;
    Ok(())
}

pub fn enter(
    _main_thread: NonSendMarker,
    mut requests: MessageReader<Request>,
    state: Res<ActiveJobState>,
    entry: Res<Entry>,
    runner: Res<ReactionRunner>,
    window: Single<&RawHandleWrapper, With<PrimaryWindow>>,
    mut exit: MessageWriter<AppExit>,
) {
    let Some(request) = requests.read().last() else {
        return;
    };
    let owner = hwnd(&window);
    if runner.is_busy() {
        platform::error(owner, "正在执行步骤，请等待本轮结束后再编辑");
        return;
    }
    let result = (|| {
        let base = entry.0.parent().unwrap();
        let (path, index) = match request {
            Request::Current => (entry.0.clone(), state.current_index().unwrap_or(0)),
            Request::New | Request::Open => {
                let kind = if matches!(request, Request::New) {
                    FileKind::New
                } else {
                    FileKind::Open
                };
                let Some(path) = pick(owner, base, kind)? else {
                    return Ok(());
                };
                (path, 0)
            }
        };
        Editor::load(&path, index)?;
        launch(&path, Some(index), entry.1)?;
        exit.write(AppExit::Success);
        Ok::<_, String>(())
    })();
    if let Err(e) = result {
        platform::error(owner, &e);
    }
}

pub fn run(
    path: &Path,
    index: usize,
    debug: DebugOptions,
    failure: Option<String>,
) -> Result<(), String> {
    let mut state = Editor::load(path, index)?;
    if let Some(error) = failure {
        platform::error(std::ptr::null_mut(), &error);
        state.fail(error);
    }
    App::new()
        .insert_resource(state)
        .insert_resource(Entry(path.to_owned(), debug))
        .insert_resource(ClearColor(Color::srgb_u8(15, 19, 26)))
        .add_plugins(
            DefaultPlugins
                .set(RenderPlugin {
                    render_creation: WgpuSettings {
                        backends: Some(Backends::DX12),
                        ..default()
                    }
                    .into(),
                    ..default()
                })
                .set(WindowPlugin {
                    primary_window: Some(Window {
                        title: "Nyra  /  策略编辑器".into(),
                        resolution: WindowResolution::new(1180, 780),
                        resize_constraints: WindowResizeConstraints {
                            min_width: 960.,
                            min_height: 560.,
                            ..default()
                        },
                        ..default()
                    }),
                    close_when_requested: false,
                    ..default()
                }),
        )
        .add_systems(Startup, |mut commands: Commands| {
            commands.spawn(Camera2d);
        })
        .add_systems(
            Update,
            (
                capture::select.run_if(resource_exists::<capture::Selection>),
                (interact, process, render, ui::feedback)
                    .chain()
                    .run_if(not(resource_exists::<capture::Selection>)),
            ),
        )
        .add_message::<Action>()
        .run();
    Ok(())
}

fn render(
    mut commands: Commands,
    mut editor: ResMut<Editor>,
    mut images: ResMut<Assets<Image>>,
    roots: Query<Entity, With<ui::Root>>,
) {
    if !editor.redraw {
        return;
    }
    for root in &roots {
        commands.entity(root).despawn();
    }
    let preview = capture::preview(&editor, &mut images);
    ui::draw(&mut commands, &editor, preview);
    editor.redraw = false;
}

#[derive(Default)]
struct Gesture {
    pressed: Option<(Action, Vec2)>,
    dragging: bool,
}

fn interact(
    window: Single<&Window, With<PrimaryWindow>>,
    mut state: ResMut<Editor>,
    mut hits: Query<(
        &ui::Hit,
        &ComputedNode,
        &UiGlobalTransform,
        Option<&CalculatedClip>,
        &mut BackgroundColor,
        Option<&mut BorderColor>,
    )>,
    mut panes: Query<(
        &ui::Pane,
        &ComputedNode,
        &UiGlobalTransform,
        &mut ScrollPosition,
    )>,
    mut wheel: MessageReader<MouseWheel>,
    keys: Res<ButtonInput<KeyCode>>,
    mouse: Res<ButtonInput<MouseButton>>,
    mut gesture: Local<Gesture>,
    mut actions: MessageWriter<Action>,
) {
    if (keys.pressed(KeyCode::ControlLeft) || keys.pressed(KeyCode::ControlRight))
        && keys.just_pressed(KeyCode::KeyS)
    {
        actions.write(Action::Save);
    }
    if !window.focused || keys.just_pressed(KeyCode::Escape) {
        *gesture = Gesture::default();
    }
    let pos = window
        .physical_cursor_position()
        .unwrap_or(Vec2::splat(-1.));
    let wheel_y = wheel
        .read()
        .map(|v| {
            v.y * match v.unit {
                MouseScrollUnit::Line => 42.,
                MouseScrollUnit::Pixel => 1.,
            }
        })
        .sum::<f32>();
    let mut over_list = false;
    for (pane, node, transform, mut scroll) in &mut panes {
        let max = ((node.content_size().y - node.size().y) * node.inverse_scale_factor()).max(0.);
        let mut delta = 0.;
        if node.contains_point(*transform, pos) {
            delta = -wheel_y;
            if pane.0 == 1 {
                over_list = true;
                let offset = pos.y - transform.translation.y;
                if gesture.dragging && offset.abs() > node.size().y / 2. - 25. {
                    delta += offset.signum() * 6.;
                }
            }
        }
        let y = (scroll.y + delta).clamp(0., max);
        if y != scroll.y {
            scroll.y = y;
        }
        state.scroll[pane.0] = y;
    }
    let mut hover = None;
    let mut insertion = 0;
    if let Some((Action::Step(_), start)) = gesture.pressed
        && mouse.pressed(MouseButton::Left)
        && pos.distance(start) > 6.
    {
        gesture.dragging = true;
    }
    for (hit, node, transform, clip, mut bg, border) in &mut hits {
        let hovered =
            node.contains_point(*transform, pos) && clip.is_none_or(|c| c.contains_point(pos));
        if hovered {
            hover = Some(hit.0);
        }
        let mut color = if hovered { hit.1.lighter(0.06) } else { hit.1 };
        if let Action::Step(i) = hit.0 {
            if transform.translation.y < pos.y {
                insertion += 1;
            }
            if let Some(mut border) = border {
                let accent = Color::srgb_u8(98, 230, 193);
                *border = BorderColor::all(if state.selected == Some(i) {
                    accent
                } else {
                    Color::srgb_u8(52, 64, 79)
                });
                if gesture.dragging && over_list {
                    let offset = pos.y - transform.translation.y;
                    if offset < 0.
                        && (i == 0 || offset >= -node.size().y - 9. / node.inverse_scale_factor())
                    {
                        border.top = accent;
                    }
                    if i + 1 == state.strategy().steps.len() && offset >= 0. {
                        border.bottom = accent;
                    }
                    if gesture.pressed.is_some_and(|(pressed, _)| pressed == hit.0) {
                        color = Color::srgb_u8(40, 85, 80);
                    }
                }
            }
        }
        if bg.0 != color {
            bg.0 = color;
        }
    }
    if mouse.just_pressed(MouseButton::Left) {
        gesture.pressed = hover.map(|action| (action, pos));
    }
    if mouse.just_released(MouseButton::Left) {
        if let Some((action, _)) = gesture.pressed {
            if gesture.dragging
                && over_list
                && let Action::Step(from) = action
            {
                let to = if insertion > from {
                    insertion - 1
                } else {
                    insertion
                };
                actions.write(if to == from {
                    action
                } else {
                    Action::Move(from, to)
                });
            } else if !gesture.dragging && hover == Some(action) {
                actions.write(action);
            }
        }
        *gesture = Gesture::default();
    }
}

fn execute(
    editor: &mut Editor,
    action: Action,
    owner: HWND,
    debug: DebugOptions,
) -> Result<bool, String> {
    let index = editor.selected;
    match action {
        Action::New | Action::Open => {
            let kind = if action == Action::New {
                FileKind::New
            } else {
                FileKind::Open
            };
            if let Some(path) = pick(owner, editor.doc.base(), kind)? {
                *editor = Editor::load(&path, 0)?;
            }
        }
        Action::Reload => {
            if !editor.doc.path.is_file() {
                return Err("请先保存新文件".into());
            }
            *editor = Editor::load(&editor.doc.path, editor.current)?;
            editor.feedback("已从磁盘重新加载");
        }
        Action::Save | Action::Apply => {
            editor.save()?;
            editor.feedback("已保存");
            if action == Action::Apply {
                launch(&editor.doc.path, None, debug)?;
                return Ok(true);
            }
        }
        Action::ChooseImage | Action::ChooseScript => {
            let (kind, field) = if action == Action::ChooseImage {
                (FileKind::Image, Field::Template)
            } else {
                (FileKind::Script, Field::Module)
            };
            if let Some(path) = pick(owner, editor.doc.base(), kind)? {
                let reference = editor.reference(&path);
                set_field(editor.strategy_mut(), index, field, &reference)?;
                editor.dirty = true;
                editor.feedback("已选择资源");
            }
        }
        Action::OpenScript => {
            if let StepAction::Script { module, .. } =
                &editor.strategy().steps[index.unwrap()].action
            {
                platform::edit_script(owner, &editor.doc.base().join(module))?;
            }
        }
        other => {
            editor.change(other);
            editor.feedback("就绪");
        }
    }
    Ok(false)
}

fn process(
    _main_thread: NonSendMarker,
    mut commands: Commands,
    mut state: ResMut<Editor>,
    entry: Res<Entry>,
    mut window: Single<(&mut Window, &RawHandleWrapper), With<PrimaryWindow>>,
    inputs: Query<(&ui::Input, &EditableText)>,
    roots: Query<Entity, With<ui::Root>>,
    mut actions: MessageReader<Action>,
    mut close: MessageReader<WindowCloseRequested>,
    mut exit: MessageWriter<AppExit>,
    mut images: ResMut<Assets<Image>>,
) {
    let closing = close.read().next().is_some();
    let action = actions.read().last().copied();
    if !closing && action.is_none() {
        return;
    }
    let owner = hwnd(window.1);
    let changes = inputs
        .iter()
        .filter_map(|(field, text)| {
            let value = text.value().to_string();
            (field.1 != value).then_some((field.0, value))
        })
        .collect::<Vec<_>>();
    let discard = closing || matches!(action, Some(Action::New | Action::Open | Action::Reload));
    if discard
        && (state.dirty || !changes.is_empty())
        && !platform::confirm(owner, "放弃未保存的修改？")
    {
        return;
    }
    if closing {
        exit.write(AppExit::Success);
        return;
    }
    let action = action.unwrap();
    if !discard && !changes.is_empty() && action != Action::Delete {
        let mut draft = state.strategy().clone();
        for (field, value) in changes {
            if let Err(e) = set_field(&mut draft, state.selected, field, &value) {
                state.fail(e);
                return;
            }
        }
        *state.strategy_mut() = draft;
        state.dirty = true;
    }
    if action == Action::Capture {
        let (window, handle) = &mut *window;
        match capture::begin(&mut commands, window, handle, &mut images) {
            Ok(()) => {
                for root in &roots {
                    commands.entity(root).despawn();
                }
                state.redraw = false;
            }
            Err(e) => state.fail(e),
        }
        return;
    }
    match execute(&mut state, action, owner, entry.1) {
        Ok(true) => {
            exit.write(AppExit::Success);
        }
        Ok(false) => state.redraw = true,
        Err(e) => state.fail(e),
    }
}
