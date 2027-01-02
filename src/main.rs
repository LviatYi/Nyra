mod controller;
mod job;
mod json_config_loader;
mod perception;
mod reaction;
mod sensation;
mod settings_default_values;
mod strategy;

use std::{
    env,
    path::{Path, PathBuf},
    process::ExitCode,
};

use crate::controller::ControllerPlugin;
use crate::job::{JobConfig, Jobs};
use crate::reaction::{
    DebugOptions, GlobalHotkeys, Loaded, ReactionPlugin, ReactionRunner, RunState,
};
use crate::sensation::{SensoryPlugin, editor};
use bevy::{
    prelude::*,
    render::{
        RenderPlugin,
        settings::{Backends, WgpuSettings},
    },
    window::{
        CompositeAlphaMode, CursorOptions, WindowLevel, WindowMode, WindowPosition,
        WindowResolution,
    },
};

fn main() -> ExitCode {
    if env::args_os()
        .skip(1)
        .any(|arg| arg == "--help" || arg == "-h")
    {
        println!(
            "Usage:\n  nyra.exe --edit [strategy.json | directory]\n  nyra.exe [strategy.json | directory] [--run-strategy id | --run-script script.ts] [--watch-seconds N] [--trace] [--inspect | --inspect-brk]\n  nyra.exe --perception-record template.png [--window-title title-or-app.exe | --process-name app.exe | --screen]\n  nyra.exe --perception-text [--window-title title-or-app.exe | --screen]\n\nLoads strategy.json from the working directory by default. Only open trusted projects. --trace logs strategy scheduling. --inspect and --inspect-brk simulate native steps and SDK actions, enabling local Bun debugging for TS modules without persisting storage. --watch-seconds prints changes without an overlay, optionally after running a strategy. Script and template paths are relative to the project directory. Window selectors match executable filenames first, then window titles; --process-name is an alias for --window-title. Perception recording selects a region on the primary monitor, saves a PNG and prints condition parameters as JSON; --screen records absolute screen coordinates. --perception-text previews local OCR and prints a JSON observation without saving an image."
        );
        return ExitCode::SUCCESS;
    }
    match launch() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Nyra failed: {error}");
            ExitCode::FAILURE
        }
    }
}

fn launch() -> Result<(), String> {
    configure_dpi_awareness()?;

    let raw_args = env::args_os().skip(1).collect::<Vec<_>>();
    if let Some(command @ ("--perception-record" | "--perception-text")) =
        raw_args.first().and_then(|arg| arg.to_str())
    {
        let (template, options) = if command == "--perception-record" {
            let path = raw_args.get(1).ok_or("Missing template path")?;
            (Some(Path::new(path)), &raw_args[2..])
        } else {
            (None, &raw_args[1..])
        };
        let target = match options {
            [] => perception::RecordTarget::AutoWindow,
            [flag] if flag == "--screen" => perception::RecordTarget::Screen,
            [flag, title] if flag == "--window-title" || flag == "--process-name" => {
                perception::RecordTarget::Window(
                    title
                        .to_str()
                        .ok_or("Window selector must be valid UTF-8")?,
                )
            }
            _ => {
                return Err(format!(
                    "Invalid {command} arguments; use --help to see usage"
                ));
            }
        };
        configure_render_environment();
        return perception::record_condition(template, target);
    }

    let mut args = raw_args.into_iter();
    let mut project_path = None;
    let mut edit = false;
    let mut selected = 0;
    let mut script = None;
    let mut strategy = None;
    let mut watch = None;
    let mut debug = DebugOptions::default();
    while let Some(arg) = args.next() {
        if arg == "--edit" {
            edit = true;
        } else if let Some(index) = arg.to_str().and_then(|s| s.strip_prefix("--select=")) {
            selected = index
                .parse::<usize>()
                .map_err(|_| "Invalid strategy selection")?;
        } else if arg == "--trace" {
            debug.trace = true;
        } else if (arg == "--inspect" || arg == "--inspect-brk") && debug.inspector.is_none() {
            debug.inspector = Some(if arg == "--inspect-brk" {
                "--inspect-brk"
            } else {
                "--inspect"
            });
            debug.trace = true;
        } else if arg == "--watch-seconds" && watch.is_none() {
            let seconds = args
                .next()
                .and_then(|value| value.to_str()?.parse::<u64>().ok())
                .filter(|value| *value > 0)
                .ok_or("--watch-seconds requires a positive integer")?;
            watch = Some(std::time::Duration::from_secs(seconds));
        } else if arg == "--run-strategy" && script.is_none() && strategy.is_none() {
            strategy = Some(
                args.next()
                    .and_then(|id| id.into_string().ok())
                    .ok_or("--run-strategy requires a strategy id")?,
            );
        } else if arg == "--run-script" && script.is_none() && strategy.is_none() {
            script = Some(PathBuf::from(
                args.next().ok_or("--run-script missing script path")?,
            ));
        } else if arg.to_string_lossy().starts_with('-') || project_path.is_some() {
            return Err(format!(
                "Unknown argument: {}；use --help to see usage",
                arg.to_string_lossy()
            ));
        } else {
            project_path = Some(PathBuf::from(arg));
        }
    }
    let mut entry =
        std::path::absolute(project_path.unwrap_or_else(|| PathBuf::from("strategy.json")))
            .map_err(|error| error.to_string())?;
    if entry.is_dir() {
        entry.push("strategy.json");
    }
    if entry.extension().and_then(|ext| ext.to_str()) != Some("json") {
        return Err(format!(
            "Expected a strategy JSON file: {}",
            entry.display()
        ));
    }
    if edit && (script.is_some() || strategy.is_some() || watch.is_some()) {
        return Err("Editor mode requires a strategy file without run or watch options".into());
    }
    let base_dir = entry.parent().ok_or("Expected a project file")?;
    let impressions = perception::ImpressionStore::open(base_dir);
    if edit {
        let editor = editor::Editor::load(&entry, selected)?;
        return run(None, impressions, editor::Entry(entry, debug), Some(editor));
    }
    let standalone = script.is_some();
    if standalone && watch.is_some() {
        return Err("--watch-seconds requires a strategy project".into());
    }
    let interactive = !standalone && (strategy.is_none() || watch.is_some());
    let loaded = Loaded::open(&entry, script, impressions.clone(), interactive, debug)?;
    if standalone || strategy.is_some() || watch.is_some() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .init_resource::<sensation::tip_overlay::OverlayPresentation>()
            .insert_resource(impressions)
            .add_systems(Update, perception::save_impressions)
            .add_plugins(ControllerPlugin);
        loaded.install(app.world_mut());
        if standalone {
            run_once(&mut app, "standalone")?;
        } else if let Some(id) = strategy {
            run_once(&mut app, &id)?;
        }
        if let Some(duration) = watch {
            watch_tip_text(&mut app, duration)?;
        }
        return app.world_mut().resource_mut::<ReactionRunner>().shutdown();
    }
    run(Some(loaded), impressions, editor::Entry(entry, debug), None)
}

fn watch_tip_text(app: &mut App, duration: std::time::Duration) -> Result<(), String> {
    let mut shown = None;
    let start = std::time::Instant::now();
    while start.elapsed() < duration {
        app.update();
        let world = app.world();
        if let RunState::Failed(error) = world.resource::<ReactionRunner>().status() {
            return Err(error.clone());
        }
        let config = world.resource::<JobConfig>();
        let current = world
            .resource::<controller::ActiveJobState>()
            .current_index()
            .map(|i| (i, config.0.jobs[i].tip().text.clone()));
        if shown != current {
            if let Some((index, text)) = &current {
                println!("[{index}] {text}");
            }
            shown = current;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    Ok(())
}

fn run_once(app: &mut App, id: &str) -> Result<(), String> {
    let run_id = app.world_mut().resource_mut::<ReactionRunner>().start(id)?;
    println!("[Reaction {run_id}] Running {id}");
    loop {
        app.update();
        let runner = app.world().resource::<ReactionRunner>();
        match runner.status() {
            RunState::Completed | RunState::Skipped => {
                if let Some(text) = runner.tip_text() {
                    println!("{text}");
                }
                let result = if runner.status() == &RunState::Skipped {
                    "SKIPPED"
                } else {
                    "COMPLETED"
                };
                println!("[Reaction {run_id}] {result}");
                return Ok(());
            }
            RunState::ScriptFailed(error) | RunState::Failed(error) => return Err(error.clone()),
            RunState::Running => std::thread::sleep(std::time::Duration::from_millis(10)),
            RunState::Idle => return Err("Reaction runner did not start".into()),
        }
    }
}

#[cfg(target_os = "windows")]
fn configure_dpi_awareness() -> Result<(), String> {
    use windows_sys::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, DPI_AWARENESS_PER_MONITOR_AWARE,
        GetAwarenessFromDpiAwarenessContext, GetThreadDpiAwarenessContext,
        SetProcessDpiAwarenessContext,
    };

    unsafe {
        if SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) != 0 {
            return Ok(());
        }

        let error = std::io::Error::last_os_error();
        let awareness = GetAwarenessFromDpiAwarenessContext(GetThreadDpiAwarenessContext());
        if awareness == DPI_AWARENESS_PER_MONITOR_AWARE {
            Ok(())
        } else {
            Err(format!(
                "Unable to enable physical screen coordinates with Per-Monitor V2 DPI awareness: {error}"
            ))
        }
    }
}

#[cfg(not(target_os = "windows"))]
fn configure_dpi_awareness() -> Result<(), String> {
    Ok(())
}

fn configure_render_environment() {
    #[cfg(target_os = "windows")]
    {
        // Bevy 0.19 does not expose wgpu's DX12 presentation-system setting.
        // The default HWND swap chain only supports opaque composition, so a
        // transparent window using premultiplied alpha needs DirectComposition's
        // Visual presentation path instead. wgpu reads this variable while its
        // instance is created, which is why this function must run before Bevy.
        //
        // Rust 2024 marks process-environment mutation as unsafe for platforms
        // where concurrent access can cause undefined behavior. This block is
        // compiled only on Windows, where `set_var` is documented as always safe.
        unsafe {
            env::set_var("WGPU_DX12_PRESENTATION_SYSTEM", "visual");
        }
    }
}

fn run(
    loaded: Option<Loaded>,
    impressions: perception::ImpressionStore,
    entry: editor::Entry,
    editor: Option<editor::Editor>,
) -> Result<(), String> {
    configure_render_environment();
    let menu_actions = sensation::tip_overlay::MenuActions::default();
    let (screen_width, screen_height) = primary_screen_size();
    let mut assets = AssetPlugin::default();
    let asset_dir = env::current_dir()
        .map_err(|error| error.to_string())?
        .join("assets");
    if asset_dir.join("sensation/sensation_config.json").is_file() {
        assets.file_path = asset_dir.to_string_lossy().into_owned();
    }
    let mut app = App::new();
    if let Some(loaded) = loaded {
        loaded.install(app.world_mut());
    } else {
        app.insert_resource(JobConfig(Jobs { jobs: Vec::new() }));
    }
    if let Some(editor) = editor {
        app.insert_resource(editor)
            .insert_resource(sensation::tip_overlay::OverlayPresentation::Editor);
    }
    app.insert_resource(ClearColor(Color::NONE))
        .insert_resource(menu_actions)
        .insert_resource(entry)
        .add_plugins(
            DefaultPlugins
                .set(assets)
                .set(RenderPlugin {
                    render_creation: WgpuSettings {
                        backends: Some(Backends::DX12),
                        ..default()
                    }
                    .into(),
                    ..default()
                })
                .set(WindowPlugin {
                    close_when_requested: false,
                    primary_cursor_options: Some(CursorOptions {
                        hit_test: false,
                        ..default()
                    }),
                    primary_window: Some(Window {
                        title: String::new(),
                        resolution: WindowResolution::new(screen_width, screen_height)
                            .with_scale_factor_override(1.0),
                        mode: WindowMode::Windowed,
                        position: WindowPosition::At(IVec2::ZERO),
                        decorations: false,
                        transparent: true,
                        composite_alpha_mode: CompositeAlphaMode::PreMultiplied,
                        resizable: false,
                        window_level: WindowLevel::AlwaysOnTop,
                        skip_taskbar: true,
                        visible: false,
                        ..default()
                    }),
                    ..default()
                }),
        )
        .insert_resource(impressions)
        .add_systems(Update, perception::save_impressions)
        .add_plugins(ControllerPlugin)
        .add_plugins(SensoryPlugin)
        .add_plugins(ReactionPlugin);
    let hotkeys = GlobalHotkeys::new().map_err(|error| error.to_string())?;
    app.insert_non_send(hotkeys).run();
    Ok(())
}

fn primary_screen_size() -> (u32, u32) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};

    let width = unsafe { GetSystemMetrics(SM_CXSCREEN) } as u32;
    let height = unsafe { GetSystemMetrics(SM_CYSCREEN) } as u32;
    (width, height)
}
