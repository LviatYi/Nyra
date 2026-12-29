mod controller;
mod job;
mod json_config_loader;
mod perception;
mod reaction;
mod sensation;
mod settings_default_values;

use std::{
    env,
    path::{Path, PathBuf},
    process::ExitCode,
};

use crate::controller::ControllerPlugin;
use crate::job::{Job, JobConfig, Jobs, is_valid_tip_color};
use crate::reaction::{GlobalHotkeys, ReactionPlugin, ReactionRunner, RunState};
use crate::sensation::SensoryPlugin;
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
            "Usage:\n  nyra.exe [project.ts | project.mts] [--run-strategy id | --run-script script.ts] [--watch-seconds N]\n  nyra.exe --perception-record template.png [--window-title title-or-app.exe | --process-name app.exe | --screen]\n  nyra.exe --perception-text [--window-title title-or-app.exe | --screen]\n\nLoads nyra.ts from the working directory by default. Only open trusted projects. --watch-seconds prints changes without an overlay, optionally after running a strategy. Script and template paths are relative to the project directory. Window selectors match executable filenames first, then window titles; --process-name is an alias for --window-title. Perception recording selects a region on the primary monitor, saves a PNG and prints condition parameters to paste into a script; --screen records absolute screen coordinates. --perception-text previews local OCR and prints a TypeScript observation without saving an image."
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
    let mut script = None;
    let mut strategy = None;
    let mut watch = None;
    while let Some(arg) = args.next() {
        if arg == "--watch-seconds" && watch.is_none() {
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
    let entry = std::path::absolute(project_path.unwrap_or_else(|| PathBuf::from("nyra.ts")))
        .map_err(|error| error.to_string())?;
    for path in std::iter::once(&entry).chain(script.iter()) {
        if !matches!(
            path.extension().and_then(|ext| ext.to_str()),
            Some("ts" | "mts")
        ) {
            return Err(format!("Expected a .ts or .mts file: {}", path.display()));
        }
    }
    let base_dir = entry.parent().ok_or("Expected a project file")?;
    let impressions = perception::ImpressionStore::open(base_dir.join(".nyra-impressions.json"));
    let standalone = script.is_some();
    if standalone && watch.is_some() {
        return Err("--watch-seconds requires a strategy project".into());
    }
    let interactive = !standalone && (strategy.is_none() || watch.is_some());
    let (mut runner, jobs) = ReactionRunner::new(&entry, script, impressions.clone(), interactive)?;
    if standalone {
        return run_once(&mut runner, "standalone");
    }
    validate_strategies(&jobs)?;
    if let Some(id) = strategy {
        if !jobs.jobs.iter().any(|job| {
            job.tip()
                .reaction
                .as_ref()
                .is_some_and(|reaction| reaction.id == id)
        }) {
            return Err(format!("No executable reaction for strategy '{id}'"));
        }
        run_once(&mut runner, &id)?;
        if watch.is_none() {
            return runner.shutdown();
        }
    }
    if let Some(duration) = watch {
        watch_tip_text(&mut runner, &jobs, duration)?;
        return runner.shutdown();
    }
    configure_render_environment();
    run(jobs, runner, impressions)
}

fn watch_tip_text(
    runner: &mut ReactionRunner,
    jobs: &Jobs,
    duration: std::time::Duration,
) -> Result<(), String> {
    let mut texts: Vec<_> = jobs.jobs.iter().map(|job| job.tip().text.clone()).collect();
    for (index, text) in runner.updates.lock().unwrap().tip_text.drain() {
        texts[index] = text;
    }
    for (index, text) in texts.iter().enumerate() {
        println!("[{index}] {text}");
    }
    let start = std::time::Instant::now();
    while start.elapsed() < duration {
        runner.poll();
        if let RunState::Failed(error) = runner.status().state {
            return Err(error);
        }
        for (index, text) in runner.updates.lock().unwrap().tip_text.drain() {
            if texts[index] != text {
                println!("[{index}] {text}");
                texts[index] = text;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    Ok(())
}

fn run_once(runner: &mut ReactionRunner, id: &str) -> Result<(), String> {
    let run_id = runner.start(id)?;
    println!("[Reaction {run_id}] Running {id}");
    while runner.is_busy() {
        runner.poll();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    match runner.status().state {
        RunState::Completed | RunState::Skipped => {
            if let Some((_, text)) = runner.take_tip_text() {
                println!("{text}");
            }
            let result = if runner.status().state == RunState::Skipped {
                "SKIPPED"
            } else {
                "COMPLETED"
            };
            println!("[Reaction {run_id}] {result}");
            Ok(())
        }
        RunState::ScriptFailed(error) | RunState::Failed(error) => Err(error),
        _ => Err("Reaction runner did not exit normally".into()),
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

fn validate_strategies(config: &Jobs) -> Result<(), String> {
    if config.jobs.is_empty() {
        return Err("The project must define at least one strategy".into());
    }

    for (index, job) in config.jobs.iter().enumerate() {
        let name = format!("strategies[{index}]");
        let tip = job.tip();
        if tip.text.trim().is_empty() {
            return Err(format!("{name}.tipText cannot be empty"));
        }
        match job {
            Job::Interval {
                interval,
                show_time,
                ..
            } => {
                if *interval == 0 {
                    return Err(format!("{name}.trigger.seconds must be greater than 0"));
                }
                if show_time.is_some_and(|show_time| show_time == 0) {
                    return Err(format!("{name}.trigger.showTime must be greater than 0"));
                }
            }
            Job::Initiative { .. } => {}
        }
        if let Some(color) = tip.color.as_deref()
            && !is_valid_tip_color(color)
        {
            return Err(format!("{name}.color must use format like #RRGGBB"));
        }
    }

    Ok(())
}

fn run(
    config: Jobs,
    runner: ReactionRunner,
    impressions: perception::ImpressionStore,
) -> Result<(), String> {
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
    app.insert_resource(ClearColor(Color::NONE))
        .insert_resource(JobConfig(config))
        .insert_resource(runner)
        .insert_resource(menu_actions)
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
                    primary_cursor_options: Some(CursorOptions {
                        hit_test: false,
                        ..default()
                    }),
                    primary_window: Some(Window {
                        title: String::new(),
                        resolution: WindowResolution::new(screen_width, screen_height),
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
        .add_plugins(perception::ImpressionPlugin(impressions))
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
