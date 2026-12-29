use bevy::prelude::Resource;
use global_hotkey::hotkey::HotKey;

/// Seconds.
pub type JobTick = u64;

#[derive(Debug)]
pub struct Tip {
    pub text: String,
    pub color: Option<String>,
    pub icon: Option<String>,
    pub reaction: Option<TipReaction>,
}

#[derive(Debug)]
pub enum Job {
    Interval {
        tip: Tip,
        interval: JobTick,
        show_time: Option<JobTick>,
    },
    Initiative {
        tip: Tip,
        condition: crate::reaction::sdk_types::UiCondition,
    },
}

impl Job {
    pub fn tip_mut(&mut self) -> &mut Tip {
        match self {
            Self::Interval { tip, .. } | Self::Initiative { tip, .. } => tip,
        }
    }

    pub fn tip(&self) -> &Tip {
        match self {
            Self::Interval { tip, .. } => tip,
            Self::Initiative { tip, .. } => tip,
        }
    }
}

#[derive(Debug)]
pub struct TipReaction {
    pub global: bool,
    pub hotkey: HotKey,
    pub id: String,
}

pub(crate) fn parse_hotkey(value: &str) -> Result<HotKey, String> {
    let normalized = value
        .split('+')
        .map(str::trim)
        .map(|token| {
            if token.eq_ignore_ascii_case("win") {
                "Super"
            } else {
                token
            }
        })
        .collect::<Vec<_>>()
        .join("+");
    normalized.parse::<HotKey>().map_err(|e| e.to_string())
}

pub fn is_valid_tip_color(color: &str) -> bool {
    color.len() == 7
        && color.starts_with('#')
        && color[1..].bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[derive(Debug)]
pub struct Jobs {
    pub jobs: Vec<Job>,
}

#[derive(Resource)]
pub struct JobConfig(pub Jobs);

impl JobConfig {
    pub fn is_empty(&self) -> bool {
        self.0.jobs.is_empty()
    }

    /// Returns the configured color or the palette color assigned to this job position.
    pub fn resolved_color_at(&self, job_index: usize) -> &str {
        self.0.jobs[job_index]
            .tip()
            .color
            .as_deref()
            .unwrap_or_else(|| {
                let colors = crate::settings_default_values::DEFAULT_TIP_COLORS;
                colors[job_index % colors.len()]
            })
    }
}
