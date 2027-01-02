//! Upgrades everything in parallel, each step in a pane of its own.

mod app;
mod pane;
mod plan;
mod record;
mod steps;
mod system;
mod ui;

use std::{
    env,
    fs::{File, TryLockError},
    io::{self, BufWriter, IsTerminal, Write, stdin, stdout},
    mem::ManuallyDrop,
    path::PathBuf,
    process::ExitCode,
    sync::mpsc::{Sender, channel},
    thread,
    time::Instant,
};

use anyhow::{Context, Result, bail};
use clap::{Parser, builder::PossibleValuesParser};
use ratatui::{
    crossterm::{
        cursor::Show,
        event::{
            self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste,
            EnableMouseCapture, Event as Input, KeyCode, KeyEvent, KeyEventKind, KeyModifiers,
        },
        execute,
    },
    style::Stylize,
    text::Line,
};
use rustix::stdio::dup2_stdin;
use signal_hook::{
    consts::{SIGHUP, SIGINT, SIGTERM},
    iterator::Signals,
};

use crate::{
    app::{App, Event, Outcome},
    plan::{Plan, State},
    record::Record,
    steps::{Run, STEPS, xdg},
};

/// Upgrade system packages, then everything installed globally outside them
///
/// Steps run side by side as soon as the ones they depend on have ended. A
/// failed step doesn't stop the others. Ctrl+C cancels all of them, but lets
/// pacman finish what it is installing unless it is pressed again.
///
/// The logs of the last 30 days are in ~/.local/state/system-upgrade.
#[derive(Parser)]
struct Args {
    /// Run only these steps
    #[arg(value_parser = PossibleValuesParser::new(STEPS.iter().map(|step| step.name)))]
    steps: Vec<String>,
    /// Do the work of a step inside its pane
    #[arg(long, hide = true)]
    inside: Option<String>,
}

fn main() -> Result<ExitCode> {
    let args = Args::parse();
    if let Some(name) = args.inside {
        let step = STEPS.iter().find(|step| step.name == name);
        let Some(Run::Inside(run)) = step.map(|step| &step.run) else {
            bail!("{name} has nothing to run inside its pane")
        };
        return run().map(|()| ExitCode::SUCCESS);
    }

    let chosen = STEPS
        .iter()
        .filter(|step| args.steps.is_empty() || args.steps.iter().any(|name| name == step.name));
    let (mut steps, mut left_out) = (Vec::new(), Vec::new());
    for step in chosen {
        match &step.missing_tools()[..] {
            [] => steps.push(step),
            missing => left_out.push((step.name, missing.join(", "))),
        }
    }
    if steps.is_empty() {
        print(&ui::summary(&[], &left_out))?;
        return Ok(ExitCode::SUCCESS);
    }
    if !stdin().is_terminal() || !stdout().is_terminal() {
        bail!("this needs a terminal to show its panes");
    }
    let _lock = lock()?;
    let logs = xdg("XDG_STATE_HOME", ".local/state")?.join("system-upgrade");
    let record =
        Record::create(&logs).with_context(|| format!("keep a log in {}", logs.display()))?;
    let pacman_log = system::pacman_log_end();

    let (sender, events) = channel();
    watch_signals(sender.clone())?;
    let mut app = App::new(Plan::new(steps), sender.clone(), record);
    let outcome = {
        // Dropping it panics once the terminal is gone: it can't show the cursor,
        // nor print that to stderr.
        let mut terminal = ManuallyDrop::new(ratatui::try_init()?);
        let _restore = Restore;
        execute!(stdout(), EnableMouseCapture, EnableBracketedPaste)?;
        watch_input(sender);
        let outcome = app.run(&mut terminal, &events);
        if outcome == Outcome::Forced {
            app.force(&events);
        }
        outcome
    };
    if outcome == Outcome::Terminated {
        // Reading a closed terminal returns at once, which would keep `watch_input`
        // spinning until pacman is done. Nothing is ever written to this pipe.
        let silence = io::pipe().and_then(|(reader, writer)| {
            dup2_stdin(&reader)?;
            Ok(writer)
        });
        app.terminate(&events);
        drop(silence);
    }
    let closing = closing(&app, &outcome, &left_out, pacman_log);
    let text: Vec<_> = closing.iter().map(Line::to_string).collect();
    app.record.add(&text.join("\n"));
    // Its terminal may be gone by now.
    let _ = report(&app, &outcome, &closing);
    Ok(match outcome {
        _ if app.plan.done() => ExitCode::SUCCESS,
        Outcome::Finished => ExitCode::FAILURE,
        Outcome::Cancelled | Outcome::Forced | Outcome::Terminated => ExitCode::from(130),
    })
}

struct Restore;

impl Drop for Restore {
    fn drop(&mut self) {
        let _ = execute!(stdout(), DisableBracketedPaste, DisableMouseCapture);
        let _ = ratatui::try_restore();
        let _ = execute!(stdout(), Show);
    }
}

/// Two upgrades at once would fight over the same packages.
fn lock() -> Result<File> {
    let directory = env::var_os("XDG_RUNTIME_DIR").map_or_else(env::temp_dir, PathBuf::from);
    let path = directory.join("system-upgrade.lock");
    let file = File::create(&path).with_context(|| format!("create {}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => bail!("already running in another terminal"),
        Err(TryLockError::Error(error)) => Err(error).context("lock the upgrade"),
    }
}

fn watch_signals(events: Sender<Event>) -> Result<()> {
    let mut signals = Signals::new([SIGHUP, SIGINT, SIGTERM])?;
    thread::spawn(move || {
        for signal in signals.forever() {
            let _ = events.send(if signal == SIGINT {
                Event::Interrupt(Instant::now())
            } else {
                Event::Terminate
            });
        }
    });
    Ok(())
}

fn is_ctrl_c(key: KeyEvent) -> bool {
    key.code == KeyCode::Char('c')
        && key.modifiers.contains(KeyModifiers::CONTROL)
        && key.kind != KeyEventKind::Release
}

fn watch_input(events: Sender<Event>) {
    thread::spawn(move || {
        while let Ok(input) = event::read() {
            let event = match input {
                Input::Key(key) if is_ctrl_c(key) => Event::Interrupt(Instant::now()),
                input => Event::Input(input),
            };
            if events.send(event).is_err() {
                return;
            }
        }
        let _ = events.send(Event::Terminate);
    });
}

/// Leave the logs in the scrollback, and end with what needs attention.
fn report(app: &App, outcome: &Outcome, closing: &[Line]) -> io::Result<()> {
    if *outcome == Outcome::Finished {
        let mut out = BufWriter::new(stdout().lock());
        let (done, failed): (Vec<_>, Vec<_>) = app
            .plan
            .jobs
            .iter()
            .zip(&app.panes)
            .partition(|(job, _)| job.state == State::Done);
        for (job, pane) in done.into_iter().chain(failed) {
            if let Some(pane) = pane {
                writeln!(
                    out,
                    "\x1b[36m── {}\x1b[m\n{}",
                    job.step.name,
                    pane.log(true)
                )?;
            }
        }
        writeln!(out)?;
        out.flush()?;
    }
    print(closing)?;
    print(&[match &app.record.error {
        None => format!("Log: {}", app.record.path.display()).dim().into(),
        Some(error) => format!("Could not save the whole log: {error}")
            .red()
            .into(),
    }])
}

/// What came of each step, and what is left to do.
fn closing(
    app: &App,
    outcome: &Outcome,
    left_out: &[(&str, String)],
    pacman_log: u64,
) -> Vec<Line<'static>> {
    let jobs = &app.plan.jobs;
    let mut lines = ui::summary(jobs, left_out);
    lines.push(Line::default());
    lines.push(match outcome {
        _ if app.plan.done() => "Everything is up to date.".green().into(),
        Outcome::Finished => "Some steps failed.".red().into(),
        Outcome::Cancelled => "Cancelled.".red().into(),
        Outcome::Forced => "Cancelled by force.".red().into(),
        Outcome::Terminated => "Stopped by a signal or a closed terminal.".red().into(),
    });
    if app.broke_install.is_some() {
        lines.extend(repair(*outcome != Outcome::Cancelled, pacman_log));
    } else if jobs
        .iter()
        .any(|job| job.step.tools.contains(&"paru") && job.started.is_some())
    {
        lines.extend(aftermath());
    }
    lines
}

/// How to run the hooks that pacman skipped, or that were stopped with it.
/// Reinstalling a package runs all of its hooks again.
fn repair(unfinished: bool, pacman_log: u64) -> Vec<Line<'static>> {
    let mut lines = vec![
        "Pacman was stopped while installing, so it skipped hooks. Some build the boot image and kernel modules.".red().into(),
    ];
    if unfinished {
        lines.push(
            format!(
                "It may still be finishing a package. Wait for it, and add it below: {} names it.",
                system::PACMAN_LOG
            )
            .red()
            .into(),
        );
    }
    let packages = system::last_installed(pacman_log).unwrap_or_else(|error| {
        let text = format!(
            "Could not read {}, so add the packages it had installed: {error}",
            system::PACMAN_LOG
        );
        lines.push(text.red().into());
        Vec::new()
    });
    lines.extend([
        "Before rebooting, finish the upgrade and run them with:"
            .red()
            .into(),
        format!("  paru -Su {}", packages.join(" "))
            .trim_end()
            .to_owned()
            .bold()
            .into(),
    ]);
    lines
}

fn aftermath() -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    if system::needs_reboot() {
        let text = "Reboot soon: the running kernel was replaced, so it can't load more modules.";
        lines.push(text.yellow().into());
    }
    match system::unmerged_configs() {
        Ok(files) if files.is_empty() => {}
        Ok(files) => {
            lines.push(
                "Config files to merge, with `pacdiff --sudo`:"
                    .yellow()
                    .into(),
            );
            lines.extend(files.into_iter().map(|file| format!("  {file}").into()));
        }
        Err(error) => lines.push(
            format!("Could not look for config files to merge: {error:#}")
                .red()
                .into(),
        ),
    }
    lines
}

fn print(lines: &[Line]) -> io::Result<()> {
    let mut out = stdout().lock();
    for line in lines {
        for span in &line.spans {
            write!(
                out,
                "{}",
                pane::styled(&span.content, line.style.patch(span.style))
            )?;
        }
        writeln!(out)?;
    }
    Ok(())
}
