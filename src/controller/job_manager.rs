use crate::{
    job::{Job, JobConfig},
    strategy::{Strategy, TipLifetime, Trigger},
};
use bevy::prelude::*;
use std::time::{Duration, Instant};

const CONDITION_ROTATION: Duration = Duration::from_secs(5);

pub(crate) struct ActiveJob {
    pub(crate) current_index: usize,
    pub(crate) started_at: Duration,
    ends_at: Option<Duration>,
}

impl ActiveJob {
    pub(crate) fn countdown_at(&self, now: Duration) -> Option<(Duration, Duration)> {
        let ends_at = self.ends_at?;
        Some((
            ends_at.saturating_sub(now),
            ends_at.saturating_sub(self.started_at),
        ))
    }
}

/// Read-only scheduling result consumed by presentation systems.
#[derive(Resource, Default)]
pub(crate) struct ActiveJobState {
    pub(crate) active_job: Option<ActiveJob>,
}

impl ActiveJobState {
    pub(crate) fn current_index(&self) -> Option<usize> {
        self.active_job.as_ref().map(|job| job.current_index)
    }
}

/// A replacement is committed only when the scheduling result changes.
enum JobUpdate {
    Unchanged,
    Replace(Option<ActiveJob>),
}

#[derive(Default)]
struct JobRuntimeState {
    priority: i32,
    hidden: bool,
    eligible: bool,
    interval: bool,
    expires: Option<Instant>,
    finished_at: Option<Duration>,
    remaining: Option<Duration>,
    last_turn: Option<Duration>,
}

#[derive(Resource, Default)]
pub(crate) struct JobManager {
    jobs: Vec<JobRuntimeState>,
}

impl JobManager {
    pub(crate) fn register(&mut self, priority: i32, interval: bool, hidden: bool) {
        self.jobs.push(JobRuntimeState {
            priority,
            interval,
            eligible: interval && !hidden,
            hidden,
            ..Default::default()
        });
    }

    pub(crate) fn eligible(&self, i: usize) -> bool {
        self.jobs[i].eligible
    }

    pub(crate) fn set_hidden(&mut self, i: usize, hidden: bool) {
        self.jobs[i].hidden = hidden;
    }

    pub(crate) fn show(&mut self, i: usize, task: &Strategy) {
        let Some(tip) = &task.presentation else {
            return;
        };
        let slot = &mut self.jobs[i];
        slot.eligible = true;
        let timeout = match tip.lifetime {
            TipLifetime::Timed => tip.duration_ms,
            TipLifetime::WhileActive if matches!(task.trigger, Trigger::Hotkey { .. }) => {
                Some(5000)
            }
            _ => None,
        };
        slot.expires = timeout.map(|ms| Instant::now() + Duration::from_millis(ms));
    }

    pub(crate) fn dismiss(&mut self, i: usize) {
        let slot = &mut self.jobs[i];
        if !slot.interval {
            slot.eligible = false;
            slot.expires = None;
        }
    }

    pub(super) fn expire(&mut self, now: Instant) {
        for slot in &mut self.jobs {
            if slot.expires.is_some_and(|time| time <= now) {
                slot.eligible = false;
                slot.expires = None;
            }
        }
    }

    fn rank(&self, i: usize) -> i32 {
        self.jobs[i].priority
    }

    fn eval_update_at(
        &mut self,
        config: &JobConfig,
        state: &ActiveJobState,
        now: Duration,
    ) -> JobUpdate {
        let jobs = &config.0.jobs;
        if self.jobs.len() < jobs.len() {
            self.jobs.resize_with(jobs.len(), JobRuntimeState::default);
        }
        let active = state
            .active_job
            .as_ref()
            .filter(|a| a.current_index < jobs.len());
        let current = active.map(|a| a.current_index);
        let mut holding = false;
        let mut fallback = None;
        if let Some(a) = active {
            let i = a.current_index;
            let slot = &mut self.jobs[i];
            match &jobs[i] {
                Job::Condition { .. } => {
                    holding = slot.eligible
                        && !slot.hidden
                        && now < a.started_at.saturating_add(CONDITION_ROTATION);
                }
                Job::Interval { .. } => {
                    if slot.hidden {
                        slot.remaining = None;
                    } else if a.ends_at.is_some_and(|end| end > now) {
                        holding = true;
                    } else {
                        slot.finished_at = Some(now);
                        fallback = Some(i);
                    }
                }
            }
        }

        let mut best = None;
        for (i, job) in jobs.iter().enumerate() {
            let rank = self.rank(i);
            let slot = &mut self.jobs[i];
            let hidden = slot.hidden;
            let ready = match job {
                Job::Condition { .. } => {
                    if !slot.eligible || hidden {
                        slot.last_turn = None;
                        continue;
                    }
                    slot.last_turn.unwrap_or_default()
                }
                Job::Interval { interval, .. } => {
                    let deadline = slot
                        .finished_at
                        .map(|t| t.saturating_add(Duration::from_secs(*interval)))
                        .unwrap_or_default();
                    if deadline > now && slot.remaining.is_none() {
                        continue;
                    }
                    if hidden {
                        slot.remaining = None;
                        continue;
                    }
                    deadline
                }
            };
            if current == Some(i) && holding {
                continue;
            }
            let order = (
                std::cmp::Reverse(rank),
                slot.remaining.is_none(),
                current == Some(i),
                ready,
                slot.last_turn,
                i,
            );
            if best.as_ref().is_none_or(|(key, _)| order < *key) {
                best = Some((order, i));
            }
        }

        if holding && let Some(a) = active {
            if best.is_none_or(|(_, i)| self.rank(i) <= self.rank(a.current_index)) {
                return JobUpdate::Unchanged;
            }
            if let Some(end) = a.ends_at {
                self.jobs[a.current_index].remaining = Some(end.saturating_sub(now));
            }
        }
        let next = best.map(|(_, i)| i).or(fallback);
        let Some(i) = next else {
            return if state.active_job.is_some() {
                JobUpdate::Replace(None)
            } else {
                JobUpdate::Unchanged
            };
        };
        if current == Some(i) && matches!(jobs[i], Job::Condition { .. }) {
            return JobUpdate::Unchanged;
        }
        let slot = &mut self.jobs[i];
        slot.last_turn = Some(now);
        let (started_at, ends_at) = match jobs[i] {
            Job::Interval { show_time, .. } => {
                let total = Duration::from_secs(
                    show_time.unwrap_or(crate::settings_default_values::DEFAULT_TIP_SHOW_TIME),
                );
                let left = slot.remaining.take().unwrap_or(total);
                (
                    now.saturating_sub(total.saturating_sub(left)),
                    Some(now.saturating_add(left)),
                )
            }
            Job::Condition { .. } => (now, None),
        };
        JobUpdate::Replace(Some(ActiveJob {
            current_index: i,
            started_at,
            ends_at,
        }))
    }
}

pub(super) fn process_jobs(
    time: Res<Time<Real>>,
    config: Res<JobConfig>,
    mut manager: ResMut<JobManager>,
    mut state: ResMut<ActiveJobState>,
) {
    let update = manager.eval_update_at(&config, &state, time.elapsed());
    if let JobUpdate::Replace(next) = update {
        state.active_job = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::job::{Job, Jobs, Tip};

    #[test]
    fn schedules_by_earliest_eligibility() {
        assert_schedule(
            &[(1, 3), (10, 3), (15, 3)],
            &[(0, 0), (3, 1), (6, 2), (9, 0), (12, 0), (15, 0), (18, 1)],
        );
    }

    #[test]
    fn does_not_advance_before_show_time_finishes() {
        let mut scheduler = TestScheduler::new(&[(1, 3), (2, 3)]);
        assert!(scheduler.update_at(0));
        assert!(!scheduler.update_at(2));
        assert_eq!(scheduler.active_index(), 0);
    }

    #[test]
    fn configuration_order_breaks_equal_interval_ties() {
        assert_schedule(&[(5, 1), (5, 1), (5, 1)], &[(0, 0), (1, 1)]);
    }

    #[test]
    fn marks_state_changed_only_when_committing_a_scheduling_update() {
        #[derive(Resource, Default)]
        struct ObservedChanges(Vec<bool>);

        fn observe(state: Res<ActiveJobState>, mut changes: ResMut<ObservedChanges>) {
            changes.0.push(state.is_changed());
        }

        // Exercise both repeating the current tip and switching to another tip.
        for job_times in [vec![(1, 3)], vec![(1, 3), (2, 3)]] {
            let scheduler = TestScheduler::new(&job_times);
            let mut world = World::new();
            world.insert_resource(scheduler.config);
            world.insert_resource(scheduler.manager);
            world.insert_resource(scheduler.state);
            world.init_resource::<Time<Real>>();
            world.init_resource::<ObservedChanges>();
            let mut schedule = Schedule::default();
            schedule.add_systems((process_jobs, observe).chain());

            for elapsed in [0, 1, 2, 1] {
                world
                    .resource_mut::<Time<Real>>()
                    .advance_by(Duration::from_secs(elapsed));
                schedule.run(&mut world);
            }

            world.resource_mut::<JobConfig>().0.jobs.clear();
            schedule.run(&mut world);
            schedule.run(&mut world);

            assert_eq!(
                world.resource::<ObservedChanges>().0,
                [true, false, true, false, true, false],
            );
            assert!(world.resource::<ActiveJobState>().active_job.is_none());
        }
    }

    fn assert_schedule(job_times: &[(u64, u64)], expected: &[(u64, usize)]) {
        let mut scheduler = TestScheduler::new(job_times);
        for &(time, current_index) in expected {
            assert!(scheduler.update_at(time));
            assert_eq!(
                scheduler.active_index(),
                current_index,
                "unexpected schedule at {time}s"
            );
        }
    }

    struct TestScheduler {
        config: JobConfig,
        manager: JobManager,
        state: ActiveJobState,
    }

    impl TestScheduler {
        fn new(job_times: &[(u64, u64)]) -> Self {
            let jobs = job_times
                .iter()
                .enumerate()
                .map(|(index, &(interval, show_time))| Job::Interval {
                    tip: Tip {
                        text: format!("job {index}"),
                        color: None,
                        icon: None,
                        reaction: None,
                    },
                    interval,
                    show_time: Some(show_time),
                })
                .collect();
            Self {
                config: JobConfig(Jobs { jobs }),
                manager: JobManager::default(),
                state: ActiveJobState::default(),
            }
        }

        fn update_at(&mut self, seconds: u64) -> bool {
            match self.manager.eval_update_at(
                &self.config,
                &self.state,
                Duration::from_secs(seconds),
            ) {
                JobUpdate::Unchanged => false,
                JobUpdate::Replace(next) => {
                    self.state.active_job = next;
                    true
                }
            }
        }

        fn active_index(&self) -> usize {
            self.state.active_job.as_ref().unwrap().current_index
        }
    }
}
