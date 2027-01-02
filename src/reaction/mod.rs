mod action;
mod global_hotkey;
mod process_job;
mod runner;
pub(crate) mod sdk_types;
mod storage;

pub(crate) use global_hotkey::GlobalHotkeys;
pub(crate) use runner::{DebugOptions, Loaded, ReactionRunner, advance, poll_action};
use sdk_types::{ActionStep, AfterAction, InputAction, ScreenPoint, UiCondition};

use crate::{
    controller::{ActiveJobState, JobProcessing},
    job::JobConfig,
    sensation::tip_overlay::MenuProcessing,
};
use action::execute_action;
use bevy::{app::AppExit, prelude::*};
use serde::Deserialize;
use std::{
    io::Write,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const PROTOCOL_VERSION: u32 = 11;
const MAX_LINE_BYTES: usize = 16 * 1024;
const MAX_OUTPUT_BYTES: usize = 1024 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(10);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunState {
    Idle,
    Running,
    Completed,
    Skipped,
    ScriptFailed(String),
    Failed(String),
}

pub struct ReactionPlugin;

impl Plugin for ReactionPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(PreUpdate, poll_hotkeys).add_systems(
            Update,
            update_runner
                .after(JobProcessing)
                .after(MenuProcessing)
                .after(crate::sensation::editor::EditorProcessing)
                .run_if(resource_exists::<ReactionRunner>)
                .run_if(crate::sensation::tip_overlay::showing_tip),
        );
    }
}

fn poll_hotkeys(mut hotkeys: NonSendMut<GlobalHotkeys>) {
    hotkeys.poll();
}

fn update_runner(
    mut runner: ResMut<ReactionRunner>,
    mut hotkeys: NonSendMut<GlobalHotkeys>,
    jobs: Res<JobConfig>,
    active_job: Res<ActiveJobState>,
    mut previous: Local<Option<usize>>,
    mut exit: MessageReader<AppExit>,
) -> Result<(), BevyError> {
    if exit.read().next().is_some() {
        runner.cancel();
        hotkeys.set_active(&[])?;
        return Ok(());
    }

    let current = active_job.current_index();
    let unchanged = *previous == current;
    *previous = current;
    let reactions = jobs.0.jobs.iter().enumerate().filter_map(|(index, job)| {
        job.tip()
            .reaction
            .as_ref()
            .filter(|reaction| reaction.global || (unchanged && current == Some(index)))
    });
    for reaction in reactions {
        if !hotkeys.just_pressed(reaction.hotkey) {
            continue;
        }
        let hotkey = reaction.hotkey;
        match runner.start(&reaction.id) {
            Ok(run_id) => println!(
                "[Reaction {run_id}] Hotkey {hotkey} triggered: {}",
                reaction.id
            ),
            Err(error) => {
                eprintln!("[Reaction] Hotkey {hotkey} failed to trigger: {error}")
            }
        }
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SdkInstruction {
    line: u32,
    method: String,
    args: serde_json::Value,
}

#[derive(Clone)]
struct SdkExecution {
    cancelled: Arc<AtomicBool>,
    started_at: Instant,
    timeout: Duration,
    base_dir: PathBuf,
    impressions: crate::perception::ImpressionStore,
}

impl SdkExecution {
    fn check(&self) -> Result<(), String> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err("Execution cancelled".into());
        }
        if self.started_at.elapsed() >= self.timeout {
            return Err(format!(
                "Script execution timed out ({} ms)",
                self.timeout.as_millis()
            ));
        }
        Ok(())
    }

    // The controller polls an action once per update. Yielding parks it until the next frame.
    async fn delay(&self, duration: Duration) -> Result<(), String> {
        let started = Instant::now();
        while started.elapsed() < duration {
            self.check()?;
            bevy::tasks::futures_lite::future::yield_now().await;
        }
        self.check()
    }
}

macro_rules! validate_sdk_arguments {
    ($method:expr, $args:expr;) => {
        serde_json::from_value::<[serde_json::Value; 0]>($args.clone())
            .map(|_| ())
            .map_err(|error| format!("SDK {} arguments are invalid: {error}", $method))
    };
    ($method:expr, $args:expr; $($argument_type:ty),+ $(,)?) => {
        serde_json::from_value::<($($argument_type,)+)>($args.clone())
            .map(|_| ())
            .map_err(|error| format!("SDK {} arguments are invalid: {error}", $method))
    };
}

macro_rules! decode_sdk_arguments {
    ($method:expr, $args:expr;) => {
        let _: [serde_json::Value; 0] = serde_json::from_value($args).map_err(|error| {
            format!("SDK {} arguments are invalid: {error}", $method)
        })?;
    };
    ($method:expr, $args:expr; $($argument:ident: $argument_type:ty),+ $(,)?) => {
        let ($($argument,)+): ($($argument_type,)+) =
            serde_json::from_value($args).map_err(|error| {
                format!("SDK {} arguments are invalid: {error}", $method)
            })?;
    };
}

macro_rules! define_sdk {
    (
        context $context:ident {
            properties {
                $(
                    $(#[doc = $property_doc:literal])*
                    readonly $property:ident: $property_type:ty;
                )*
            }
            methods {
                $(
                    $(#[doc = $method_doc:literal])*
                    $method:literal(
                        $execution:ident, $run_id:ident, $line:ident;
                        $($argument:ident: $argument_type:ty),* $(,)?
                    ) $body:block
                )*
            }
        }
    ) => {
        fn validate_sdk_instruction(instruction: &SdkInstruction) -> Result<(), String> {
            match instruction.method.as_str() {
                $(
                    $method => validate_sdk_arguments!(instruction.method, instruction.args;
                        $($argument_type),*),
                )*
                method => Err(format!("Unknown SDK method: {method}")),
            }
        }

        async fn dispatch_sdk_instruction(
            execution: &SdkExecution,
            run_id: &str,
            instruction: SdkInstruction,
        ) -> Result<(), String> {
            execution.check()?;
            match instruction.method.as_str() {
                $(
                    $method => {
                        decode_sdk_arguments!(instruction.method, instruction.args;
                            $($argument: $argument_type),*);
                        let $execution = execution;
                        let $run_id = run_id;
                        let $line = instruction.line;
                        $body
                    }
                )*
                method => Err(format!("Unknown SDK method: {method}")),
            }
        }
    };
}

include!("sdk.rs");

fn click_screen(execution: &SdkExecution, point: &ScreenPoint) -> Result<(), String> {
    execution.check()?;
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::UI::{
            Input::KeyboardAndMouse::{
                INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEINPUT,
                SendInput,
            },
            WindowsAndMessaging::SetCursorPos,
        };

        if SetCursorPos(point.x, point.y) == 0 {
            return Err(format!(
                "Failed to move the cursor to ({}, {}): {}",
                point.x,
                point.y,
                std::io::Error::last_os_error()
            ));
        }

        let mouse_input = |flags| INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dwFlags: flags,
                    ..Default::default()
                },
            },
        };
        let inputs = [
            mouse_input(MOUSEEVENTF_LEFTDOWN),
            mouse_input(MOUSEEVENTF_LEFTUP),
        ];
        let inserted = SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            std::mem::size_of::<INPUT>() as i32,
        );
        if inserted != inputs.len() as u32 {
            let error = std::io::Error::last_os_error();
            if inserted == 1 {
                let release = mouse_input(MOUSEEVENTF_LEFTUP);
                let _ = SendInput(1, &release, std::mem::size_of::<INPUT>() as i32);
            }
            return Err(format!(
                "Failed to click at ({}, {}): SendInput inserted {inserted} of {} events ({})",
                point.x,
                point.y,
                inputs.len(),
                error
            ));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = point;
        Err("Reaction click currently requires Windows".into())
    }
}

async fn log_in_reaction(run_id: &str, source: &str, message: &str) -> Result<(), String> {
    let line = format!("[Reaction {run_id}] [{source}] {message}");
    bevy::tasks::IoTaskPool::get()
        .spawn(async move {
            writeln!(std::io::stdout().lock(), "{line}")
                .map_err(|e| format!("Failed to write to host log: {e}"))
        })
        .await
}
