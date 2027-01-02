pub(crate) mod events;
mod job_manager;

pub(crate) use job_manager::{ActiveJobState, JobManager};

use crate::reaction::{ReactionRunner, advance, poll_action};
use bevy::prelude::*;

#[derive(SystemSet, Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct JobProcessing;

pub struct ControllerPlugin;

impl Plugin for ControllerPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<ActiveJobState>()
            .init_resource::<JobManager>()
            .add_systems(
                Update,
                (
                    (
                        events::update_triggers.run_if(crate::sensation::tip_overlay::showing_tip),
                        poll_action,
                    ),
                    advance,
                    job_manager::process_jobs.run_if(crate::sensation::tip_overlay::showing_tip),
                )
                    .chain()
                    .in_set(JobProcessing)
                    .run_if(resource_exists::<ReactionRunner>),
            );
    }
}
