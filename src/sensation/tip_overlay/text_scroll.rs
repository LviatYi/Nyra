use crate::settings_default_values::{
    TIP_TEXT_SCROLL_ACCELERATION, TIP_TEXT_SCROLL_END_WAIT_DURATION,
    TIP_TEXT_SCROLL_RETURN_DECELERATION, TIP_TEXT_SCROLL_RETURN_SPEED, TIP_TEXT_SCROLL_SPEED,
    TIP_TEXT_SCROLL_START_WAIT_DURATION,
};
use bevy::prelude::*;

#[derive(Component, Default, Clone)]
pub(super) struct TextScroll {
    elapsed: f32,
    distance: f32,
}

impl TextScroll {
    /// The caller sizes the outer node. Only the text moves inside its clip.
    pub(super) fn scene(content: impl Scene) -> impl Scene {
        bsn! {
            Node {
                align_items: AlignItems::Center,
                justify_content: JustifyContent::FlexStart,
                overflow: Overflow::clip(),
            }
            Pickable::IGNORE
            Children [
                @{content}
                TextLayout::no_wrap()
                Node {
                    flex_shrink: 0.0,
                }
                TextScroll
                Pickable::IGNORE
            ]
        }
    }
}

/// A leg with optional acceleration and fixed braking, cruising when distance permits.
struct ScrollLeg {
    distance: f32,
    speed: f32,
    acceleration_time: f32,
    deceleration_time: f32,
}

impl ScrollLeg {
    fn new(distance: f32, speed: f32, acceleration: f32) -> Self {
        // Reserve half the distance for braking when the target speed is unreachable.
        let speed = speed.min((distance * acceleration).sqrt());
        Self {
            distance,
            speed,
            acceleration_time: speed / acceleration,
            deceleration_time: speed / acceleration,
        }
    }

    fn returning(distance: f32, speed: f32, deceleration: f32) -> Self {
        // Start at the highest speed that can stop within the available distance.
        let speed = speed.min((2.0 * distance * deceleration).sqrt());
        Self {
            distance,
            speed,
            acceleration_time: 0.0,
            deceleration_time: speed / deceleration,
        }
    }

    fn duration(&self) -> f32 {
        self.distance / self.speed + 0.5 * (self.acceleration_time + self.deceleration_time)
    }

    fn offset(&self, elapsed: f32) -> f32 {
        let elapsed = elapsed.clamp(0.0, self.duration());
        if elapsed < self.acceleration_time {
            0.5 * self.speed / self.acceleration_time * elapsed * elapsed
        } else if elapsed < self.duration() - self.deceleration_time {
            self.speed * (elapsed - 0.5 * self.acceleration_time)
        } else {
            let remaining = self.duration() - elapsed;
            self.distance - 0.5 * self.speed / self.deceleration_time * remaining * remaining
        }
    }
}

pub(super) fn animate_text_scroll(
    time: Res<Time<Real>>,
    viewports: Query<&ComputedNode>,
    mut texts: Query<(
        &ChildOf,
        Ref<Text>,
        &ComputedNode,
        &mut UiTransform,
        &mut TextScroll,
    )>,
) {
    for (parent, text, node, mut transform, mut scroll) in &mut texts {
        let Ok(viewport) = viewports.get(parent.parent()) else {
            continue;
        };
        // UI layout measures changed text in PostUpdate. Use it next frame.
        if text.is_changed() {
            *scroll = TextScroll::default();
            transform.translation.x = px(0);
            continue;
        }
        let text_width = node.size().x * node.inverse_scale_factor();
        let viewport_width = viewport.size().x * viewport.inverse_scale_factor();
        let distance = (text_width - viewport_width).max(0.0);
        if distance != scroll.distance {
            scroll.distance = distance;
            scroll.elapsed = 0.0;
        }
        if distance > 0.0 {
            transform.translation.x = px(-scroll_offset(&mut scroll, time.delta_secs()));
        } else {
            transform.translation.x = px(0);
        }
    }
}

fn scroll_offset(scroll: &mut TextScroll, delta: f32) -> f32 {
    let distance = scroll.distance;
    let forward = ScrollLeg::new(
        distance,
        TIP_TEXT_SCROLL_SPEED,
        TIP_TEXT_SCROLL_ACCELERATION,
    );
    let backward = ScrollLeg::returning(
        distance,
        TIP_TEXT_SCROLL_RETURN_SPEED,
        TIP_TEXT_SCROLL_RETURN_DECELERATION,
    );
    let start_wait = TIP_TEXT_SCROLL_START_WAIT_DURATION.as_secs_f32();
    let forward_end = start_wait + forward.duration();
    let return_start = forward_end + TIP_TEXT_SCROLL_END_WAIT_DURATION.as_secs_f32();
    let cycle = return_start + backward.duration();
    scroll.elapsed = (scroll.elapsed + delta).rem_euclid(cycle);

    let offset = if scroll.elapsed < start_wait {
        0.0
    } else if scroll.elapsed < forward_end {
        // Read towards the right: accelerate, cruise, then decelerate.
        forward.offset(scroll.elapsed - start_wait)
    } else if scroll.elapsed < return_start {
        distance
    } else {
        // Return immediately at peak speed, then brake to a stop at the beginning.
        distance - backward.offset(scroll.elapsed - return_start)
    };
    offset.clamp(0.0, distance)
}
