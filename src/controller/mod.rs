pub(crate) mod events;
mod job_manager;

pub(crate) use job_manager::{ActiveJobState, JobManager};

use bevy::prelude::*;
use job_manager::{apply_updates, process_jobs};

#[derive(SystemSet, Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct JobProcessing;

pub struct ControllerPlugin;

impl Plugin for ControllerPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<ActiveJobState>()
            .init_resource::<JobManager>()
            .add_systems(
                Update,
                (apply_updates, process_jobs)
                    .chain()
                    .in_set(JobProcessing)
                    .run_if(resource_exists::<crate::reaction::ReactionRunner>)
                    .run_if(crate::sensation::tip_overlay::showing_tip),
            );
    }
}
