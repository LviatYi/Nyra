mod float_light;
mod geometry;
mod menu;
mod motion;
mod progress_border;
mod style;
mod text_scroll;
mod view;

pub(crate) use menu::MenuActions;
pub(crate) use progress_border::BorderPlayback;

use crate::controller::JobProcessing;
use crate::sensation::tip_overlay::menu::ActionMenu;
use crate::sensation::tip_overlay::progress_border::{
    render_border, sync_border_playback, sync_countdown_text,
};
use crate::sensation::tip_overlay::text_scroll::animate_text_scroll;
use crate::sensation::tip_overlay::view::{
    NoticePlacement, setup_overlay, sync_icon_placeholder, sync_notice, sync_overlay_hit_test,
    sync_overlay_position, sync_overlay_visibility, sync_tip_subtitle,
};
use bevy::app::{App, PreUpdate, Update};
use bevy::prelude::*;

/// Selects the overlay presentation while startup is managed externally.
#[derive(Resource, Default, Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OverlayPresentation {
    #[default]
    Jobs,
    Banner,
    Editor,
}

pub(crate) fn showing_tip(mode: Res<OverlayPresentation>) -> bool {
    *mode != OverlayPresentation::Editor
}

#[derive(SystemSet, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct MenuProcessing;

pub(super) fn configure(app: &mut App) {
    app.init_resource::<OverlayPresentation>()
        .init_resource::<ActionMenu>()
        .init_resource::<BorderPlayback>()
        .init_resource::<MenuActions>()
        .add_systems(
            PreUpdate,
            setup_overlay.run_if(not(resource_exists::<NoticePlacement>)),
        )
        .add_systems(
            Update,
            (
                (
                    sync_notice.after(MenuProcessing),
                    sync_tip_subtitle,
                    sync_countdown_text,
                    sync_icon_placeholder,
                    animate_text_scroll,
                )
                    .chain()
                    .after(JobProcessing)
                    .run_if(resource_exists::<NoticePlacement>),
                (
                    sync_overlay_position,
                    menu::update_menu.in_set(MenuProcessing),
                )
                    .chain()
                    .after(JobProcessing)
                    .run_if(resource_exists::<NoticePlacement>),
                (
                    sync_border_playback,
                    render_border,
                    float_light::animate_float_light,
                )
                    .chain()
                    .after(JobProcessing)
                    .run_if(resource_exists::<NoticePlacement>),
            )
                .run_if(showing_tip)
                .before(super::editor::EditorProcessing),
        )
        .add_systems(
            Update,
            (sync_overlay_visibility, sync_overlay_hit_test)
                .chain()
                .after(super::editor::EditorProcessing)
                .run_if(resource_exists::<NoticePlacement>),
        );
}
