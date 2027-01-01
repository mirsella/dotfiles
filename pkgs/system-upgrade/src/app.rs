//! Runs the plan and reacts to what happens.

use std::{
    io::{self, Write, stdout},
    mem,
    process::ExitStatus,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, RecvTimeoutError, Sender},
    },
    time::{Duration, Instant},
};

use alacritty_terminal::grid::Scroll;
use anyhow::{Context, Result};
use ratatui::{
    DefaultTerminal, Frame,
    crossterm::{
        event::{
            Event as Input, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
            MouseEventKind,
        },
        execute,
        terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate},
    },
    layout::{Position, Rect},
};
use rustix::process::Signal;

use crate::{
    pane::Pane,
    plan::{Job, Plan, State},
    record::Record,
    steps::{INSTALLING, exit_code},
    ui::{self, Target, Targets},
};

#[cfg(test)]
mod tests;

/// Output can arrive much faster than anyone can read it.
const FRAME: Duration = Duration::from_millis(33);
/// A held Ctrl+C repeats, after a delay and then quickly. Neither must count as
/// another press.
const NEXT_PRESS: Duration = Duration::from_millis(700);
const KEY_REPEAT: Duration = Duration::from_millis(100);
/// Paru exits by itself soon after pacman, unless it has more packages to build.
const PARU_EXIT: Duration = Duration::from_millis(500);
const DOUBLE_CLICK: Duration = Duration::from_millis(400);

pub enum Event {
    Input(Input),
    Output,
    Ended(usize, io::Result<ExitStatus>),
    /// Ctrl+C, and when. Handling one takes a while on a busy machine, so the
    /// next can be much older than it seems.
    Interrupt(Instant),
    /// Someone asked this program to stop, or its terminal is gone.
    Terminate,
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Finished,
    Cancelled,
    Forced,
    /// The terminal is gone, or someone asked this program to end.
    Terminated,
}

pub struct App {
    pub plan: Plan,
    pub panes: Vec<Option<Pane>>,
    pub focus: usize,
    /// The focused pane covers the grid.
    pub zoomed: bool,
    /// Keys go to the focused tool.
    pub typing: bool,
    pub cancelled: Option<Instant>,
    /// Steps that a cancel leaves alone until pacman is done, and when it was
    /// last seen at work.
    pub finishing: Vec<(usize, Instant)>,
    /// The step whose pacman was stopped halfway.
    pub broke_install: Option<usize>,
    pub record: Record,
    /// The last Ctrl+C, whether it counted or not.
    pressed: Option<Instant>,
    /// The tool that got the keyboard by asking for a password.
    asked: Option<usize>,
    outcome: Option<Outcome>,
    started: Instant,
    area: Rect,
    targets: Targets,
    clicked: Option<(Instant, usize)>,
    events: Sender<Event>,
    output: Arc<AtomicBool>,
}

impl App {
    pub fn new(plan: Plan, events: Sender<Event>, record: Record) -> Self {
        Self {
            panes: plan.jobs.iter().map(|_| None).collect(),
            plan,
            focus: 0,
            zoomed: false,
            typing: false,
            cancelled: None,
            finishing: Vec::new(),
            broke_install: None,
            record,
            pressed: None,
            asked: None,
            outcome: None,
            started: Instant::now(),
            area: Rect::default(),
            targets: Targets::new(),
            clicked: None,
            events,
            output: Arc::default(),
        }
    }

    pub fn run(&mut self, terminal: &mut DefaultTerminal, events: &Receiver<Event>) -> Outcome {
        self.area = terminal
            .size()
            .map(|size| Rect::from((Position::ORIGIN, size)))
            .unwrap_or_default();
        self.start_ready();
        self.leave_settled();
        let mut drawn: Option<Instant> = None;
        let mut changed = true;
        loop {
            if let Some(outcome) = self.outcome.take() {
                return outcome;
            }
            let wait = match changed {
                true => FRAME,
                false if self.plan.settled() => Duration::from_secs(1),
                false => ui::SPINNER_FRAME,
            };
            let wait = drawn.map_or(Duration::ZERO, |drawn| {
                (drawn + wait).saturating_duration_since(Instant::now())
            });
            match events.recv_timeout(wait) {
                Ok(event) => changed |= self.handle(event),
                Err(RecvTimeoutError::Timeout) => {
                    self.check_secrets();
                    self.stop_finished();
                    let frame = self.draw(terminal);
                    if frame.is_err() {
                        return Outcome::Terminated;
                    }
                    drawn = Some(Instant::now());
                    changed = false;
                }
                Err(RecvTimeoutError::Disconnected) => return Outcome::Terminated,
            }
        }
    }

    fn draw(&mut self, terminal: &mut DefaultTerminal) -> io::Result<()> {
        execute!(stdout(), BeginSynchronizedUpdate)?;
        terminal.draw(|frame| self.render(frame))?;
        execute!(stdout(), EndSynchronizedUpdate)
    }

    pub fn render(&mut self, frame: &mut Frame) {
        self.area = frame.area();
        self.resize_panes();
        self.targets = ui::draw(frame, self);
    }

    /// Return whether the screen needs an update.
    pub fn handle(&mut self, event: Event) -> bool {
        match event {
            Event::Output => self.output.store(false, Ordering::Relaxed),
            Event::Ended(job, status) => self.ended(job, status),
            Event::Interrupt(pressed) => self.cancel(pressed),
            Event::Terminate => self.outcome = Some(Outcome::Terminated),
            Event::Input(Input::Key(key)) if key.kind != KeyEventKind::Release => self.key(key),
            Event::Input(Input::Mouse(mouse)) => return self.mouse(mouse),
            Event::Input(Input::Paste(text)) if self.typing => self.write(text.as_bytes()),
            Event::Input(Input::Resize(..)) => {}
            Event::Input(_) => return false,
        }
        true
    }

    pub fn elapsed(&self) -> Duration {
        let ended = self
            .plan
            .jobs
            .iter()
            .filter_map(|job| job.ended)
            .max()
            .filter(|_| self.plan.settled());
        ended.unwrap_or_else(Instant::now) - self.started
    }

    /// Whether one step covers the grid, which only has room for running ones.
    pub fn covering(&self) -> bool {
        self.zoomed || self.plan.jobs[self.focus].state != State::Running
    }

    /// The focused step if it failed, or else all failed ones.
    pub fn retryable(&self) -> Vec<usize> {
        if self.cancelled.is_some() {
            Vec::new()
        } else if self.covering() && self.plan.jobs[self.focus].unfinished() {
            vec![self.focus]
        } else {
            self.plan
                .having(|job| matches!(job.state, State::Failed(_)))
                .collect()
        }
    }

    fn start_ready(&mut self) {
        loop {
            let started = self.plan.start_ready();
            let running = self.plan.running();
            let grid = ui::grid(self.area, running.len());
            for &job in &started {
                let pane = running
                    .iter()
                    .position(|&other| other == job)
                    .map(|index| grid.panes[index]);
                match self.spawn(job, ui::content(pane.unwrap_or_default())) {
                    Ok(pane) => self.panes[job] = Some(pane),
                    Err(error) => self.plan.end(job, State::Failed(format!("{error:#}"))),
                }
            }
            if started.iter().all(|&job| self.panes[job].is_some()) {
                break;
            }
        }
    }

    fn spawn(&self, job: usize, area: Rect) -> Result<Pane> {
        let step = self.plan.jobs[job].step;
        let (events, output) = (self.events.clone(), self.output.clone());
        let changed = move || {
            // One event covers everything until it is handled.
            if !output.swap(true, Ordering::Relaxed) {
                let _ = events.send(Event::Output);
            }
        };
        let events = self.events.clone();
        let ended = move |status| drop(events.send(Event::Ended(job, status)));
        let watched = INSTALLING
            .into_iter()
            .chain(step.reject.map(|(text, _)| text));
        Pane::spawn(step.command()?, area.as_size(), watched, changed, ended)
            .context("could not start")
    }

    fn ended(&mut self, job: usize, status: io::Result<ExitStatus>) {
        let pane = self.panes[job].as_ref();
        let left_alone = self.finishing.iter().any(|&(other, _)| other == job);
        self.finishing.retain(|&(other, _)| other != job);
        let state = match status {
            // Pacman exits with 0 even then.
            _ if self.broke_install == Some(job) => State::Cancelled,
            Ok(status) if status.success() => {
                let reject = self.plan.jobs[job]
                    .step
                    .reject
                    .filter(|(text, _)| pane.is_some_and(|pane| pane.printed(text)));
                reject.map_or(State::Done, |(_, reason)| State::Failed(reason.into()))
            }
            _ if self.cancelled.is_some() && !left_alone => State::Cancelled,
            Ok(status) => State::Failed(format!("exit code {}", exit_code(status))),
            Err(error) => State::Failed(error.to_string()),
        };
        self.plan.end(job, state);
        self.save(job);
        if job == self.focus {
            self.typing = false;
        }
        if self.asked == Some(job) {
            self.asked = None;
        }
        if self.cancelled.is_none() {
            self.start_ready();
        }
        // Others can end while a finished step's log is being read.
        if job == self.focus {
            self.leave_settled();
        }
        if !self.plan.settled() {
            return;
        }
        if self.cancelled.is_some() {
            self.outcome = Some(Outcome::Cancelled);
        } else if let Some(&failed) = self.retryable().first() {
            self.focus = failed;
            bell();
        } else {
            self.outcome = Some(Outcome::Finished);
        }
    }

    /// Keep what a step printed.
    fn save(&mut self, job: usize) {
        if let Some(pane) = &self.panes[job] {
            let result = ui::result(&self.plan.jobs[job]).to_string();
            let log = pane.log(false);
            self.record.add(&format!("── {}\n{log}", result.trim_end()));
        }
    }

    fn cancel(&mut self, pressed: Instant) {
        let last = self.pressed.replace(pressed);
        let repeated = last.is_some_and(|last| pressed - last < KEY_REPEAT);
        match self.cancelled {
            Some(since) if repeated || pressed - since < NEXT_PRESS => {}
            Some(_) if self.finishing.is_empty() => self.outcome = Some(Outcome::Forced),
            Some(_) => {
                self.cancelled = Some(pressed);
                for (job, _) in mem::take(&mut self.finishing) {
                    if self.installing(job) {
                        self.broke_install = Some(job);
                    }
                    self.interrupt(job);
                }
            }
            None if self.plan.settled() => self.outcome = Some(Outcome::Finished),
            None => {
                self.stop(pressed);
                if self.plan.settled() {
                    self.outcome = Some(Outcome::Cancelled);
                }
            }
        }
    }

    /// Interrupt all steps, except where pacman is changing the system. Stopped
    /// halfway, it skips hooks that the next boot can depend on.
    fn stop(&mut self, now: Instant) {
        self.cancelled = Some(now);
        self.typing = false;
        self.plan.cancel_waiting();
        for job in self.plan.running() {
            if self.installing(job) {
                self.finishing.push((job, Instant::now()));
            } else {
                self.interrupt(job);
            }
        }
    }

    fn interrupt(&self, job: usize) {
        self.panes[job].iter().for_each(Pane::interrupt);
    }

    fn installing(&self, job: usize) -> bool {
        self.panes[job].as_ref().is_some_and(|pane| {
            INSTALLING.iter().any(|text| pane.printed(text)) && pane.runs("pacman")
        })
    }

    /// Interrupt the steps that were left alone for pacman once it is done.
    fn stop_finished(&mut self) {
        let mut finishing = mem::take(&mut self.finishing);
        finishing.retain_mut(|(job, seen)| {
            if self.installing(*job) {
                *seen = Instant::now();
            }
            let wait = seen.elapsed() < PARU_EXIT;
            if !wait {
                self.interrupt(*job);
            }
            wait
        });
        self.finishing = finishing;
    }

    /// End without a terminal, but not before pacman is done.
    pub fn terminate(&mut self, events: &Receiver<Event>) {
        if self.cancelled.is_none() {
            self.stop(Instant::now());
        }
        if !self.finishing.is_empty() {
            let text = "Waiting for pacman to finish installing. Ctrl+C stops it too.";
            let _ = writeln!(stdout(), "{text}");
        }
        while !self.finishing.is_empty() {
            if let Ok(event @ (Event::Ended(..) | Event::Interrupt(_))) =
                events.recv_timeout(ui::SPINNER_FRAME)
            {
                self.handle(event);
            }
            self.stop_finished();
        }
        self.force(events);
    }

    /// Hang up on what still runs, and kill what doesn't listen.
    pub fn force(&mut self, events: &Receiver<Event>) {
        let signal = |app: &Self, signal| {
            for job in app.plan.running() {
                app.panes[job].iter().for_each(|pane| pane.signal(signal));
            }
        };
        let running = self.plan.running();
        let installing = running.into_iter().find(|&job| self.installing(job));
        self.broke_install = self.broke_install.or(installing);
        signal(self, Signal::HUP);
        self.cancelled = Some(Instant::now());
        self.plan.cancel_waiting();
        let deadline = Instant::now() + Duration::from_millis(500);
        while !self.plan.settled()
            && let Ok(event) =
                events.recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            if let Event::Ended(..) = event {
                self.handle(event);
            }
        }
        signal(self, Signal::KILL);
        for job in self.plan.running() {
            self.plan.end(job, State::Cancelled);
            self.save(job);
        }
    }

    fn write(&self, bytes: &[u8]) {
        if let Some(pane) = &self.panes[self.focus] {
            pane.scroll(Scroll::Bottom);
            pane.write(bytes);
        }
    }

    /// Give the keyboard to a tool that asks for a password.
    fn check_secrets(&mut self) {
        let asks = |job: &usize| self.panes[*job].as_ref().is_some_and(Pane::asks_for_secret);
        let asking = self
            .plan
            .running()
            .into_iter()
            .filter(asks)
            .collect::<Vec<_>>();
        if let Some(asked) = self.asked {
            if asking.contains(&asked) {
                return;
            }
            self.asked = None;
            self.typing = false;
        }
        if let Some(&job) = asking
            .first()
            .filter(|_| !self.typing && self.cancelled.is_none())
        {
            self.zoomed &= self.focus == job;
            self.focus = job;
            self.typing = true;
            self.asked = Some(job);
            bell();
        }
    }

    fn key(&mut self, key: KeyEvent) {
        if self.typing {
            return match key.code {
                KeyCode::Esc => self.typing = false,
                _ => self.write(&encode(key)),
            };
        }
        let page = i32::from(self.area.height / 2).max(1);
        match key.code {
            KeyCode::Tab => self.focus_next(1, |job| job.state == State::Running),
            KeyCode::BackTab => self.focus_next(-1, |job| job.state == State::Running),
            KeyCode::Right | KeyCode::Char('l') => self.focus_next(1, |_| true),
            KeyCode::Left | KeyCode::Char('h') => self.focus_next(-1, |_| true),
            KeyCode::Up | KeyCode::Char('k') => self.scroll(Scroll::Delta(1)),
            KeyCode::Down | KeyCode::Char('j') => self.scroll(Scroll::Delta(-1)),
            KeyCode::PageUp => self.scroll(Scroll::Delta(page)),
            KeyCode::PageDown | KeyCode::Char(' ') => self.scroll(Scroll::Delta(-page)),
            KeyCode::Home | KeyCode::Char('g') => self.scroll(Scroll::Top),
            KeyCode::End | KeyCode::Char('G') => self.scroll(Scroll::Bottom),
            KeyCode::Enter | KeyCode::Char('z') => self.zoom(),
            KeyCode::Esc => self.uncover(),
            KeyCode::Char('i') if self.cancelled.is_none() => {
                self.typing = self.plan.jobs[self.focus].state == State::Running;
            }
            KeyCode::Char('r') => self.retry(),
            KeyCode::Char('q') if self.plan.settled() => self.outcome = Some(Outcome::Finished),
            _ => {}
        }
    }

    fn mouse(&mut self, mouse: MouseEvent) -> bool {
        let at = Position::new(mouse.column, mouse.row);
        let Some(&Target { job, pane, .. }) =
            self.targets.iter().find(|target| target.area.contains(at))
        else {
            return false;
        };
        let scroll = |lines| {
            self.panes[job]
                .iter()
                .for_each(|pane| pane.scroll(Scroll::Delta(lines)));
        };
        match mouse.kind {
            MouseEventKind::ScrollUp => scroll(3),
            MouseEventKind::ScrollDown => scroll(-3),
            MouseEventKind::Down(MouseButton::Left) => {
                let double =
                    |(at, clicked): (Instant, usize)| clicked == job && at.elapsed() < DOUBLE_CLICK;
                if self.clicked.take().is_some_and(double) && pane {
                    self.zoom();
                } else {
                    self.clicked = Some((Instant::now(), job));
                }
                if self.focus != job {
                    self.focus_on(job);
                }
            }
            _ => return false,
        }
        true
    }

    fn scroll(&self, scroll: Scroll) {
        self.panes[self.focus]
            .iter()
            .for_each(|pane| pane.scroll(scroll));
    }

    fn zoom(&mut self) {
        if self.covering() {
            self.uncover();
        } else {
            self.zoomed = true;
        }
    }

    fn uncover(&mut self) {
        self.zoomed = false;
        if self.plan.jobs[self.focus].state != State::Running {
            self.focus_running();
        }
    }

    fn focus_on(&mut self, job: usize) {
        self.focus = job;
        self.typing = false;
        self.zoomed &= self.plan.jobs[job].state == State::Running;
    }

    /// Go back to the grid from a step that ended, unless it was zoomed.
    fn leave_settled(&mut self) {
        if !self.zoomed && self.plan.jobs[self.focus].settled() {
            self.focus_running();
        }
    }

    /// Move to the longest-running step, if any is left.
    fn focus_running(&mut self) {
        if let Some(&job) = self.plan.running().first() {
            self.focus_on(job);
        }
    }

    fn focus_next(&mut self, direction: isize, matches: impl Fn(&Job) -> bool) {
        let jobs = self.plan.jobs.len() as isize;
        let mut others = (1..=jobs)
            .map(|distance| (self.focus as isize + direction * distance).rem_euclid(jobs) as usize);
        if let Some(job) = others.find(|&job| matches(&self.plan.jobs[job])) {
            self.focus_on(job);
        }
    }

    fn retry(&mut self) {
        for job in self.retryable() {
            self.plan.retry(job);
        }
        for job in self
            .plan
            .having(|job| job.state == State::Waiting)
            .collect::<Vec<_>>()
        {
            self.panes[job] = None;
        }
        self.start_ready();
        self.leave_settled();
    }

    fn resize_panes(&self) {
        let running = self.plan.running();
        let grid = ui::grid(self.area, running.len());
        for (&job, &area) in running.iter().zip(&grid.panes) {
            if !(self.covering() && job == self.focus) {
                self.resize(job, area);
            }
        }
        if self.covering() {
            self.resize(self.focus, ui::grid(self.area, 1).panes[0]);
        }
    }

    fn resize(&self, job: usize, area: Rect) {
        self.panes[job]
            .iter()
            .for_each(|pane| pane.resize(ui::content(area).as_size()));
    }
}

/// Ask for attention, which most terminals pass on to the desktop.
fn bell() {
    let _ = stdout().write_all(b"\x07").and_then(|()| stdout().flush());
}

/// What a terminal sends for a key.
fn encode(key: KeyEvent) -> Vec<u8> {
    match key.code {
        KeyCode::Char(char) if key.modifiers.contains(KeyModifiers::CONTROL) && char.is_ascii() => {
            vec![char.to_ascii_uppercase() as u8 & 0x1f]
        }
        KeyCode::Char(char) => char.to_string().into_bytes(),
        KeyCode::Enter => b"\r".into(),
        KeyCode::Tab => b"\t".into(),
        KeyCode::Backspace => b"\x7f".into(),
        KeyCode::Delete => b"\x1b[3~".into(),
        KeyCode::Up => b"\x1b[A".into(),
        KeyCode::Down => b"\x1b[B".into(),
        KeyCode::Right => b"\x1b[C".into(),
        KeyCode::Left => b"\x1b[D".into(),
        KeyCode::Home => b"\x1b[H".into(),
        KeyCode::End => b"\x1b[F".into(),
        _ => Vec::new(),
    }
}
