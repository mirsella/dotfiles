//! Which steps can run when.

use std::time::{Duration, Instant};

use crate::steps::Step;

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Waiting,
    Running,
    Done,
    Failed(String),
    Skipped(String),
    Cancelled,
}

pub struct Job {
    pub step: &'static Step,
    pub state: State,
    pub started: Option<Instant>,
    pub ended: Option<Instant>,
}

impl Job {
    fn new(step: &'static Step) -> Self {
        Self {
            step,
            state: State::Waiting,
            started: None,
            ended: None,
        }
    }

    pub fn settled(&self) -> bool {
        !matches!(self.state, State::Waiting | State::Running)
    }

    pub fn unfinished(&self) -> bool {
        self.settled() && self.state != State::Done
    }

    pub fn elapsed(&self) -> Option<Duration> {
        Some(self.ended.unwrap_or_else(Instant::now) - self.started?)
    }
}

pub struct Plan {
    pub jobs: Vec<Job>,
}

impl Plan {
    pub fn new(steps: impl IntoIterator<Item = &'static Step>) -> Self {
        Self {
            jobs: steps.into_iter().map(Job::new).collect(),
        }
    }

    /// The running jobs, oldest first.
    pub fn running(&self) -> Vec<usize> {
        let mut running: Vec<_> = self.having(|job| job.state == State::Running).collect();
        running.sort_by_key(|&job| self.jobs[job].started);
        running
    }

    pub fn having(&self, matches: impl Fn(&Job) -> bool) -> impl Iterator<Item = usize> {
        (0..self.jobs.len()).filter(move |&job| matches(&self.jobs[job]))
    }

    pub fn settled(&self) -> bool {
        self.jobs.iter().all(Job::settled)
    }

    pub fn done(&self) -> bool {
        self.jobs.iter().all(|job| job.state == State::Done)
    }

    /// What a waiting job waits for: the steps before it, and on a retry, the
    /// running ones it could break because they normally follow it.
    pub fn blockers(&self, waiting: usize) -> Vec<usize> {
        let after = self.jobs[waiting].step.after;
        (0..self.jobs.len())
            .filter(|&other| {
                let job = &self.jobs[other];
                (after.contains(&job.step.name) && !job.settled())
                    || (job.state == State::Running && self.follows(other, waiting))
            })
            .collect()
    }

    fn follows(&self, later: usize, earlier: usize) -> bool {
        let before = self.jobs[later]
            .step
            .after
            .iter()
            .filter_map(|name| self.find(name));
        before
            .into_iter()
            .any(|job| job == earlier || self.follows(job, earlier))
    }

    fn find(&self, name: &str) -> Option<usize> {
        self.jobs.iter().position(|job| job.step.name == name)
    }

    /// Mark every job that can run now as running, and return them.
    pub fn start_ready(&mut self) -> Vec<usize> {
        let mut started = Vec::new();
        while let Some(next) = (0..self.jobs.len())
            .find(|&job| self.jobs[job].state == State::Waiting && self.blockers(job).is_empty())
        {
            let required = self.jobs[next]
                .step
                .requires
                .and_then(|name| self.find(name));
            match required.filter(|&job| self.jobs[job].state != State::Done) {
                Some(required) => {
                    let reason = format!("{} did not succeed", self.jobs[required].step.name);
                    self.end(next, State::Skipped(reason));
                }
                None => {
                    self.jobs[next].state = State::Running;
                    self.jobs[next].started = Some(Instant::now());
                    started.push(next);
                }
            }
        }
        started
    }

    pub fn end(&mut self, job: usize, state: State) {
        self.jobs[job].state = state;
        self.jobs[job].ended = Some(Instant::now());
    }

    pub fn cancel_waiting(&mut self) {
        for job in &mut self.jobs {
            if job.state == State::Waiting {
                job.state = State::Cancelled;
            }
        }
    }

    /// Queue an unfinished job again, with the ones skipped because of it or
    /// the one it was skipped for.
    pub fn retry(&mut self, retried: usize) {
        if !self.jobs[retried].unfinished() {
            return;
        }
        let step = self.jobs[retried].step;
        self.jobs[retried] = Job::new(step);
        if let Some(required) = step.requires.and_then(|name| self.find(name)) {
            self.retry(required);
        }
        for other in 0..self.jobs.len() {
            if self.jobs[other].step.requires == Some(step.name)
                && matches!(self.jobs[other].state, State::Skipped(_))
            {
                self.retry(other);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::steps::STEPS;

    fn plan() -> Plan {
        Plan::new(STEPS)
    }

    fn start(plan: &mut Plan) -> Vec<&'static str> {
        plan.start_ready()
            .into_iter()
            .map(|job| plan.jobs[job].step.name)
            .collect()
    }

    fn end(plan: &mut Plan, names: &[&str], state: State) {
        for name in names {
            let job = plan.find(name).unwrap();
            plan.end(job, state.clone());
        }
    }

    fn failed() -> State {
        State::Failed("exit code 1".into())
    }

    #[test]
    fn steps_start_as_soon_as_the_ones_before_them_end() {
        let mut plan = plan();
        assert_eq!(start(&mut plan), ["pacman", "uv", "gh"]);
        end(&mut plan, &["uv", "gh"], State::Done);
        assert!(start(&mut plan).is_empty());
        end(&mut plan, &["pacman"], State::Done);
        assert_eq!(start(&mut plan), ["aur", "pnpm", "bun", "pipx"]);
        end(&mut plan, &["pnpm"], State::Done);
        assert!(start(&mut plan).is_empty());
        end(&mut plan, &["bun"], failed());
        assert_eq!(start(&mut plan), ["npm"]);
        end(&mut plan, &["aur"], failed());
        assert_eq!(start(&mut plan), ["rustup"]);
        end(&mut plan, &["rustup"], State::Done);
        assert_eq!(start(&mut plan), ["cargo", "nu-plugins"]);
        end(
            &mut plan,
            &["cargo", "nu-plugins", "npm", "pipx"],
            State::Done,
        );
        assert!(plan.settled());
    }

    #[test]
    fn a_failed_pacman_skips_what_must_match_it() {
        let mut plan = plan();
        start(&mut plan);
        end(&mut plan, &["pacman"], failed());
        assert_eq!(start(&mut plan), ["rustup", "pnpm", "bun", "pipx"]);
        end(&mut plan, &["rustup"], State::Done);
        assert_eq!(start(&mut plan), ["cargo"]);
        for skipped in ["aur", "nu-plugins"] {
            let job = plan.find(skipped).unwrap();
            assert!(matches!(plan.jobs[job].state, State::Skipped(_)));
        }
    }

    #[test]
    fn retrying_pacman_waits_for_the_tools_it_could_break() {
        for retried in ["pacman", "aur"] {
            let mut plan = plan();
            start(&mut plan);
            end(&mut plan, &["pacman"], failed());
            start(&mut plan);
            let job = plan.find(retried).unwrap();
            plan.retry(job);
            assert!(
                start(&mut plan).is_empty(),
                "rustup, pnpm, bun and pipx are running"
            );
            end(&mut plan, &["pnpm", "bun", "pipx"], State::Done);
            assert!(
                start(&mut plan).is_empty(),
                "npm must wait for pacman again"
            );
            end(&mut plan, &["rustup"], State::Done);
            assert_eq!(start(&mut plan), ["pacman"]);
            end(&mut plan, &["pacman"], State::Done);
            assert_eq!(start(&mut plan), ["aur", "npm"]);
        }
    }

    #[test]
    fn a_step_runs_without_the_ones_left_out() {
        let mut plan = Plan::new(
            STEPS
                .iter()
                .filter(|step| ["aur", "npm"].contains(&step.name)),
        );
        assert_eq!(start(&mut plan), ["aur", "npm"]);
    }
}
