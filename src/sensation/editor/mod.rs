mod capture;
mod platform;
mod state;
mod ui;
mod workflow;

use self::{
    platform::{FileKind, hwnd, pick},
    state::{Command as Action, Field, set_field},
};
use crate::{
    controller::{ActiveJobState, JobManager, JobProcessing},
    job::{JobConfig, Jobs},
    perception::ImpressionStore,
    reaction::{DebugOptions, GlobalHotkeys, ReactionRunner},
    sensation::tip_overlay::{BorderPlayback, OverlayPresentation},
};
use bevy::{
    app::AppExit,
    ecs::system::NonSendMarker,
    input::mouse::{MouseScrollUnit, MouseWheel},
    input_focus::InputFocus,
    prelude::*,
    text::EditableText,
    ui::CalculatedClip,
    window::{PrimaryWindow, RawHandleWrapper, WindowCloseRequested},
};
pub(crate) use state::Editor;
use std::{
    path::PathBuf,
    thread::{self, JoinHandle},
};
use windows_sys::Win32::Foundation::HWND;

#[derive(Resource)]
pub struct Entry(pub PathBuf, pub DebugOptions);

#[derive(Message, Clone, Copy)]
pub enum Request {
    New,
    Current,
    Resume,
    Open,
}

#[derive(SystemSet, Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct EditorProcessing;

#[derive(Component)]
struct Workspace;

#[derive(Resource, Default)]
pub(crate) struct Panel {
    bounds: Rect,
    position: Option<Vec2>,
    capturing: bool,
}

impl Panel {
    pub fn contains(&self, point: Vec2) -> bool {
        self.capturing || self.bounds.contains(point)
    }
}

fn drag_panel(event: On<PointerDrag>, mut panel: ResMut<Panel>) {
    if event.button == PointerButton::Primary {
        panel.position = Some(panel.bounds.min + event.delta);
    }
}

fn setup(mut commands: Commands) {
    commands.spawn((
        Workspace,
        GlobalZIndex(100),
        Node {
            display: Display::None,
            position_type: PositionType::Absolute,
            overflow: Overflow::clip(),
            border: UiRect::all(px(1)),
            border_radius: BorderRadius::all(px(12)),
            ..default()
        },
        BackgroundColor(Color::srgb_u8(15, 19, 26)),
        BorderColor::all(Color::srgb_u8(60, 87, 94)),
    ));
}

fn layout(
    window: Single<&Window, With<PrimaryWindow>>,
    mut node: Single<&mut Node, With<Workspace>>,
    mut panel: ResMut<Panel>,
    mode: Res<OverlayPresentation>,
    selection: Option<Res<capture::Selection>>,
) {
    panel.capturing = selection.is_some();
    if *mode != OverlayPresentation::Editor || panel.capturing {
        node.display = Display::None;
        return;
    }
    let canvas = window.resolution.size();
    let size = canvas.min(Vec2::new(1180., 780.));
    let free = canvas - size;
    let position = panel.position.unwrap_or(free * 0.5).clamp(Vec2::ZERO, free);
    panel.bounds = Rect::from_corners(position, position + size);
    node.display = Display::Flex;
    node.left = px(position.x);
    node.top = px(position.y);
    node.width = px(size.x);
    node.height = px(size.y);
}

fn editing(mode: Res<OverlayPresentation>) -> bool {
    *mode == OverlayPresentation::Editor
}

pub(crate) fn configure(app: &mut App) {
    app.init_resource::<Panel>()
        .add_message::<Request>()
        .add_message::<Action>()
        .add_systems(Startup, setup)
        .add_systems(
            Update,
            (
                close_app,
                enter.run_if(crate::sensation::tip_overlay::showing_tip),
                (interact, process, render)
                    .chain()
                    .run_if(editing)
                    .run_if(not(resource_exists::<capture::Selection>))
                    .run_if(not(resource_exists::<Reload>)),
                capture::select.run_if(resource_exists::<capture::Selection>),
                finish_reload.run_if(resource_exists::<Reload>),
                ui::feedback.run_if(editing),
                layout,
            )
                .chain()
                .after(JobProcessing)
                .in_set(EditorProcessing),
        );
}

fn modified(editor: Option<&Editor>, inputs: &Query<(&ui::Input, &EditableText)>) -> bool {
    editor.is_some_and(|e| e.dirty)
        || inputs
            .iter()
            .any(|(field, text)| field.1 != text.value().to_string())
}

fn close_app(
    _main_thread: NonSendMarker,
    mut close: MessageReader<WindowCloseRequested>,
    mut exit: MessageWriter<AppExit>,
    selection: Option<Res<capture::Selection>>,
    editor: Option<Res<Editor>>,
    inputs: Query<(&ui::Input, &EditableText)>,
    window: Single<&RawHandleWrapper, With<PrimaryWindow>>,
) {
    if close.read().last().is_some()
        && selection.is_none()
        && (!modified(editor.as_deref(), &inputs)
            || platform::confirm(hwnd(&window), "放弃未保存的修改并退出 Nyra？"))
    {
        exit.write(AppExit::Success);
    }
}

fn enter(
    _main_thread: NonSendMarker,
    mut commands: Commands,
    mut requests: MessageReader<Request>,
    state: Res<ActiveJobState>,
    entry: Res<Entry>,
    runner: Option<Res<ReactionRunner>>,
    editor: Option<Res<Editor>>,
    inputs: Query<(&ui::Input, &EditableText)>,
    window: Single<&RawHandleWrapper, With<PrimaryWindow>>,
    mut hotkeys: NonSendMut<GlobalHotkeys>,
    mut mode: ResMut<OverlayPresentation>,
) {
    let Some(request) = requests.read().last() else {
        return;
    };
    let owner = hwnd(&window);
    if let Err(error) = hotkeys.set_active(&[]) {
        platform::error(owner, &error.to_string());
        return;
    }
    if runner.as_ref().is_some_and(|r| r.is_busy()) {
        platform::error(owner, "正在执行步骤，请等待本轮结束后再编辑");
        return;
    }
    let resume = matches!(request, Request::Resume) && editor.is_some();
    let draft = if resume {
        None
    } else {
        let base = entry.0.parent().unwrap();
        let (path, index) = match request {
            Request::Current | Request::Resume => {
                (entry.0.clone(), state.current_index().unwrap_or(0))
            }
            Request::New | Request::Open => {
                let kind = if matches!(request, Request::New) {
                    FileKind::New
                } else {
                    FileKind::Open
                };
                match pick(owner, base, kind) {
                    Ok(Some(path)) => (path, 0),
                    Ok(None) => return,
                    Err(error) => return platform::error(owner, &error),
                }
            }
        };
        if modified(editor.as_deref(), &inputs)
            && !platform::confirm(owner, "放弃已收起的未保存草稿，打开其他策略？")
        {
            return;
        }
        match Editor::load(&path, index) {
            Ok(editor) => Some(editor),
            Err(error) => return platform::error(owner, &error),
        }
    };
    if let Some(runner) = runner.as_deref() {
        let mut updates = runner.updates.lock().unwrap();
        if updates.executing {
            drop(updates);
            return platform::error(owner, "任务正在执行，请稍后重试");
        }
        updates.paused = true;
    }
    if let Some(editor) = draft {
        commands.insert_resource(editor);
    }
    if let Some(runner) = runner.as_deref() {
        let snapshot = runner.updates.lock().unwrap().state.clone();
        commands.queue(move |world: &mut World| {
            let path = world.resource::<Entry>().0.clone();
            let mut editor = world.resource_mut::<Editor>();
            if editor.doc.path == path {
                editor.shared = snapshot;
                if editor.nav.page == workflow::Page::State {
                    editor.redraw = true;
                }
            }
        });
    }
    *mode = OverlayPresentation::Editor;
}

fn hide(mode: &mut OverlayPresentation, runner: Option<&ReactionRunner>, focus: &mut InputFocus) {
    focus.clear();
    if let Some(runner) = runner {
        runner.updates.lock().unwrap().paused = false;
        *mode = OverlayPresentation::Jobs;
    } else {
        *mode = OverlayPresentation::Banner;
    }
}

#[derive(Resource)]
struct Reload {
    path: PathBuf,
    task: JoinHandle<Result<(ReactionRunner, Jobs, ImpressionStore), String>>,
}

fn start_reload(world: &mut World) {
    let path = world.resource::<Editor>().doc.path.clone();
    let entry = world.resource::<Entry>();
    let debug = entry.1;
    let base = path.parent().unwrap().to_owned();
    let switching_directory = entry.0.parent() != Some(base.as_path());
    let current = world.resource::<ImpressionStore>().clone();
    let previous = world.remove_resource::<ReactionRunner>();
    let target = path.clone();
    let task = thread::spawn(move || {
        if let Some(mut runner) = previous {
            runner.shutdown()?;
        }
        let store = if switching_directory {
            current.flush();
            ImpressionStore::open(&base)
        } else {
            current
        };
        let (runner, jobs) = ReactionRunner::new(&target, None, store.clone(), true, debug)?;
        Ok((runner, jobs, store))
    });
    world.insert_resource(Reload { path, task });
}

fn finish_reload(world: &mut World) {
    if !world.resource::<Reload>().task.is_finished() {
        return;
    }
    let reload = world.remove_resource::<Reload>().unwrap();
    world.insert_resource(JobManager::default());
    world.insert_resource(ActiveJobState::default());
    world.insert_resource(BorderPlayback::default());
    match reload
        .task
        .join()
        .unwrap_or_else(|_| Err("策略加载线程异常结束".into()))
    {
        Ok((runner, jobs, store)) => {
            world.resource_mut::<Entry>().0 = reload.path;
            world.insert_resource(store);
            world.insert_resource(JobConfig(jobs));
            world.insert_resource(runner);
            world.resource_mut::<InputFocus>().clear();
            world.resource_mut::<Editor>().feedback("已应用");
            world.insert_resource(OverlayPresentation::Jobs);
        }
        Err(error) => {
            world.insert_resource(JobConfig(Jobs { jobs: Vec::new() }));
            world
                .resource_mut::<Editor>()
                .fail(format!("策略已停止，应用失败 · {error}"));
        }
    }
}

fn render(
    mut commands: Commands,
    mut editor: ResMut<Editor>,
    mut images: ResMut<Assets<Image>>,
    roots: Query<Entity, With<ui::Root>>,
    workspace: Single<Entity, With<Workspace>>,
) {
    if !editor.redraw {
        return;
    }
    for root in &roots {
        commands.entity(root).despawn();
    }
    let preview = capture::preview(&editor, &mut images);
    ui::draw(&mut commands, *workspace, &editor, preview);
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
        if keys.just_pressed(KeyCode::Escape) {
            actions.write(Action::Hide);
            return;
        }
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
                    if i + 1 == state.steps().len() && offset >= 0. {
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
    impressions: &ImpressionStore,
) -> Result<(), String> {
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
            let mut reloaded = Editor::load(&editor.doc.path, editor.current)?;
            reloaded.shared = std::mem::take(&mut editor.shared);
            *editor = reloaded;
            editor.feedback("已从磁盘重新加载");
        }
        Action::Save | Action::Apply => {
            editor.save()?;
            editor.feedback("已保存");
        }
        Action::ChooseImage | Action::ChooseScript => {
            let (kind, field) = if action == Action::ChooseImage {
                (FileKind::Image, Field::Template)
            } else {
                (FileKind::Script, Field::Module)
            };
            if let Some(path) = pick(owner, editor.doc.base(), kind)? {
                let reference = editor.reference(&path);
                set_field(
                    &mut editor.nav.clone(),
                    editor.strategy_mut(),
                    index,
                    field,
                    &reference,
                )?;
                editor.dirty = true;
                editor.feedback("已选择资源");
            }
        }
        Action::Preview => {
            let store = impressions.for_directory(editor.doc.base());
            let result = platform::without_window(owner, || editor.preview(&store))?;
            editor.status = result;
            editor.error = false;
        }
        Action::OpenScript => {
            if let Some(module) = editor.script() {
                platform::edit_script(owner, &editor.doc.base().join(module))?;
            }
        }
        other => {
            editor.change(other);
            editor.feedback("就绪");
        }
    }
    Ok(())
}

fn process(
    _main_thread: NonSendMarker,
    mut commands: Commands,
    mut state: ResMut<Editor>,
    impressions: Res<ImpressionStore>,
    runner: Option<Res<ReactionRunner>>,
    mut mode: ResMut<OverlayPresentation>,
    mut focus: ResMut<InputFocus>,
    window: Single<&RawHandleWrapper, With<PrimaryWindow>>,
    inputs: Query<(&ui::Input, &EditableText)>,
    roots: Query<Entity, With<ui::Root>>,
    mut actions: MessageReader<Action>,
    mut images: ResMut<Assets<Image>>,
) {
    let Some(action) = actions.read().last().copied() else {
        return;
    };
    if action == Action::Hide {
        hide(&mut mode, runner.as_deref(), &mut focus);
        return;
    }
    let owner = hwnd(&window);
    let changes = inputs
        .iter()
        .filter_map(|(field, text)| {
            let value = text.value().to_string();
            (field.1 != value).then_some((field.0, value))
        })
        .collect::<Vec<_>>();
    let discard = matches!(action, Action::New | Action::Open | Action::Reload);
    if discard
        && (state.dirty || !changes.is_empty())
        && !platform::confirm(owner, "放弃未保存的修改？")
    {
        return;
    }
    let remove = matches!(
        action,
        Action::Edit(workflow::Edit::Remove | workflow::Edit::RemoveTask)
    );
    let replace = match action {
        Action::Trigger(mode) => {
            mode != state::Mode::current(state.strategy())
                && matches!(
                    state.strategy().trigger,
                    crate::strategy::Trigger::Condition { .. }
                )
        }
        Action::Edit(workflow::Edit::ToggleReaction) => state.strategy().reaction.is_some(),
        Action::Edit(workflow::Edit::ToggleTip) => state.strategy().tip.is_some(),
        Action::Edit(workflow::Edit::Dynamic) => state
            .strategy()
            .tip
            .as_ref()
            .is_some_and(|tip| tip.text.is_some()),
        _ => false,
    };
    if (remove || replace) && !platform::confirm(owner, "此操作会移除当前配置项及其内容，继续吗？")
    {
        return;
    }
    if !discard && !changes.is_empty() && !remove && action != Action::Delete {
        let mut draft = state.strategy().clone();
        let mut nav = state.nav.clone();
        for (field, value) in changes {
            if let Err(e) = set_field(&mut nav, &mut draft, state.selected, field, &value) {
                state.fail(e);
                return;
            }
        }
        state.nav = nav;
        *state.strategy_mut() = draft;
        state.redraw = true;
        state.dirty = true;
    }
    if action == Action::Capture {
        focus.clear();
        match capture::begin(&mut commands, &window, &mut images) {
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
    match execute(&mut state, action, owner, &impressions) {
        Ok(()) if action == Action::Apply => {
            focus.clear();
            state.status = "正在应用策略…".into();
            state.redraw = true;
            commands.queue(start_reload);
        }
        Ok(()) => state.redraw = true,
        Err(e) => state.fail(e),
    }
}
