//! What the screen looks like.

use std::time::Duration;

use ratatui::{
    Frame,
    buffer::Buffer,
    layout::{Alignment, Position, Rect, Size},
    style::{Color, Style, Stylize},
    text::{Line, Span},
    widgets::{Paragraph, Widget, Wrap},
};

use crate::{
    app::App,
    plan::{Job, State},
};

/// Smaller panes show too little, so only the focused one is shown instead.
const SMALLEST_PANE: Size = Size::new(24, 4);
/// Logs rarely need more columns than this.
const WIDE_PANE: u16 = 80;
const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
pub const SPINNER_FRAME: Duration = Duration::from_millis(100);
const DIM: Style = Style::new().fg(Color::DarkGray);

/// A short screen keeps its lines for the logs.
struct Screen {
    header: Rect,
    panes: Rect,
    footer: Rect,
}

fn screen(area: Rect) -> Screen {
    let (header, footer) = match area.height {
        0..=3 => (0, 0),
        4..=6 => (1, 0),
        7..=13 => (1, 1),
        _ => (3, 1),
    };
    let row = |y, height| Rect {
        y: area.y + y,
        height,
        ..area
    };
    Screen {
        header: row(0, header),
        panes: row(header, area.height - header - footer),
        footer: row(area.height - footer, footer),
    }
}

/// Where the panes go: rows of equal height, the last one with fewer but wider
/// panes, and a column between neighbors.
pub struct Grid {
    pub panes: Vec<Rect>,
    separators: Vec<(Rect, Vec<u16>)>,
    /// The panes are on top of each other, for lack of space.
    pub stacked: bool,
}

pub fn grid(screen_area: Rect, count: usize) -> Grid {
    let area = screen(screen_area).panes;
    let count = count as u16;
    let size = |columns: u16| {
        let rows = count.div_ceil(columns);
        Size::new(
            (area.width.saturating_sub(columns - 1)) / columns,
            area.height / rows,
        )
    };
    let score = |columns: &u16| {
        let size = size(*columns);
        // Wrapped lines are hard to read, and so are panes of a few rows.
        let readable = (f32::from(size.width.min(WIDE_PANE)) / f32::from(WIDE_PANE)).powf(1.5);
        (readable * f32::from(size.height.saturating_sub(3)) * 100.) as u32
    };
    let fits = |columns: &u16| {
        let size = size(*columns);
        size.width >= SMALLEST_PANE.width && size.height >= SMALLEST_PANE.height
    };
    // Prefer fewer columns when both are as good.
    let Some(columns) = (1..=count).rev().filter(fits).max_by_key(score) else {
        return Grid {
            panes: vec![area; count.into()],
            separators: Vec::new(),
            stacked: count > 1,
        };
    };

    let rows = count.div_ceil(columns);
    let mut grid = Grid {
        panes: Vec::new(),
        separators: Vec::new(),
        stacked: false,
    };
    for (row, line) in split(area.y, area.height, rows, 0).enumerate() {
        let columns = columns.min(count - row as u16 * columns);
        let mut separators = Vec::new();
        for (column, (x, width)) in split(area.x, area.width, columns, 1).enumerate() {
            grid.panes.push(Rect {
                x,
                y: line.0,
                width,
                height: line.1,
            });
            if column > 0 {
                separators.push(x - 1);
            }
        }
        grid.separators.push((
            Rect {
                y: line.0,
                height: line.1,
                ..area
            },
            separators,
        ));
    }
    grid
}

/// Equal parts of a length, where the first ones take what is left over.
fn split(start: u16, length: u16, parts: u16, gap: u16) -> impl Iterator<Item = (u16, u16)> {
    let length = length - gap * (parts - 1);
    let (each, rest) = (length / parts, length % parts);
    (0..parts).map(move |part| {
        (
            start + part * (each + gap) + part.min(rest),
            each + u16::from(part < rest),
        )
    })
}

/// The part of a pane below its title.
pub fn content(pane: Rect) -> Rect {
    Rect {
        y: pane.y + 1.min(pane.height),
        height: pane.height.saturating_sub(1),
        ..pane
    }
}

/// A part of the screen that reacts to the mouse.
pub struct Target {
    pub area: Rect,
    pub job: usize,
    pub pane: bool,
}

pub type Targets = Vec<Target>;

pub fn draw(frame: &mut Frame, app: &App) -> Targets {
    let area = frame.area();
    let Screen {
        header,
        panes,
        footer,
    } = screen(area);
    let mut targets = Targets::new();
    let buffer = frame.buffer_mut();
    draw_header(app, header, buffer, &mut targets);

    let mut cursor = None;
    let running = app.plan.running();
    let grid = grid(area, running.len());
    if app.covering() || grid.stacked {
        let position = running
            .iter()
            .position(|&job| job == app.focus)
            .filter(|_| running.len() > 1);
        let note =
            position.map(|position| format!("{} of {} running", position + 1, running.len()));
        cursor = draw_pane(app, app.focus, panes, note, buffer);
        targets.push(Target {
            area: panes,
            job: app.focus,
            pane: true,
        });
    } else {
        for (&job, &pane) in running.iter().zip(&grid.panes) {
            let position = draw_pane(app, job, pane, None, buffer);
            if job == app.focus {
                cursor = position;
            }
            targets.push(Target {
                area: pane,
                job,
                pane: true,
            });
        }
        draw_separators(&grid, buffer);
    }
    draw_footer(app, footer, buffer);
    if let Some(cursor) = cursor.filter(|_| app.typing) {
        frame.set_cursor_position(cursor);
    }
    targets
}

fn duration(duration: Duration) -> String {
    match duration.as_secs() {
        seconds @ 0..60 => format!("{seconds}s"),
        seconds @ 60..3600 => format!("{}m {:02}s", seconds / 60, seconds % 60),
        seconds => format!("{}h {:02}m", seconds / 3600, seconds / 60 % 60),
    }
}

fn icon(job: &Job) -> Span<'static> {
    match job.state {
        State::Waiting => "·".yellow(),
        State::Running => {
            let frames = job.elapsed().unwrap_or_default().as_millis() / SPINNER_FRAME.as_millis();
            SPINNER[frames as usize % SPINNER.len()].cyan()
        }
        State::Done => "✓".green(),
        State::Failed(_) => "✗".red(),
        State::Skipped(_) | State::Cancelled => "–".yellow(),
    }
}

/// Put a line on one row, and return where it ends.
fn put(line: Line, x: u16, row: Rect, buffer: &mut Buffer) -> u16 {
    if row.is_empty() || x >= row.right() {
        return row.right();
    }
    buffer.set_line(x, row.y, &line, row.right() - x).0
}

fn draw_header(app: &App, area: Rect, buffer: &mut Buffer, targets: &mut Targets) {
    let jobs = &app.plan.jobs;
    let mut settled: Vec<_> = app.plan.having(Job::settled).collect();
    // Failures first, as the others make way when there is too little space.
    settled.sort_by_key(|&job| {
        (
            !matches!(jobs[job].state, State::Failed(_)),
            jobs[job].ended,
        )
    });
    let waiting: Vec<_> = app.plan.having(|job| job.state == State::Waiting).collect();
    let count = format!("{}/{}", settled.len(), jobs.len());
    let elapsed = duration(app.elapsed());

    let mut rows = area.rows();
    let Some(first) = rows.next() else { return };
    let (Some(second), Some(third)) = (rows.next(), rows.next()) else {
        let x = put(
            Line::from(vec![
                format!(" {count} ").bold(),
                elapsed.into(),
                "  ".into(),
            ]),
            first.x,
            first,
            buffer,
        );
        let jobs = [settled, waiting].concat();
        return draw_jobs(app, &jobs, x, first, buffer, targets);
    };

    let x = put(" System upgrade  ".bold().into(), first.x, first, buffer);
    let right = Line::from(vec![count.bold(), format!("  {elapsed} ").into()]);
    let end = first.right().saturating_sub(right.width() as u16).max(x);
    put(right, end, first, buffer);
    let length = end.saturating_sub(x + 2);
    let failed = app
        .plan
        .having(|job| job.settled() && job.state != State::Done)
        .count();
    let share = |count: usize| (usize::from(length) * count / jobs.len().max(1)) as u16;
    for column in 0..length {
        let (symbol, color) = match column {
            column if column < share(failed) => ("━", Color::Red),
            column if column < share(settled.len()) => ("━", Color::Green),
            _ => ("─", Color::DarkGray),
        };
        buffer[(x + column, first.y)]
            .set_symbol(symbol)
            .set_fg(color);
    }

    for (row, label, jobs) in [
        (second, " Finished  ", settled),
        (third, " Waiting   ", waiting),
    ] {
        if !jobs.is_empty() {
            let x = put(label.bold().into(), row.x, row, buffer);
            draw_jobs(app, &jobs, x, row, buffer, targets);
        }
    }
}

/// List jobs on one row from `x`, with as much detail as fits.
fn draw_jobs(
    app: &App,
    jobs: &[usize],
    mut x: u16,
    row: Rect,
    buffer: &mut Buffer,
    targets: &mut Targets,
) {
    let chip = |index: usize, detailed: bool| {
        let job = &app.plan.jobs[index];
        let mut name = Span::raw(job.step.name);
        if app.covering() && app.focus == index {
            name = name.reversed();
        }
        let mut chip = Line::from(vec![icon(job), " ".into(), name]);
        if let Some(elapsed) = job.elapsed().filter(|_| detailed && job.settled()) {
            chip.push_span(Span::styled(format!(" {}", duration(elapsed)), DIM));
        }
        chip.push_span("  ");
        chip
    };
    let chips = |detailed| {
        jobs.iter()
            .map(|&job| chip(job, detailed))
            .collect::<Vec<_>>()
    };
    let width = |chips: &[Line]| chips.iter().map(Line::width).sum::<usize>();
    let available = usize::from(row.right() - x);
    let mut chips = Some(chips(true))
        .filter(|chips| width(chips) <= available)
        .unwrap_or_else(|| chips(false));
    let mut hidden = 0;
    while width(&chips) + if hidden > 0 { 3 } else { 0 } > available && chips.pop().is_some() {
        hidden += 1;
    }

    for (chip, &job) in chips.into_iter().zip(jobs) {
        let width = chip.width() as u16;
        targets.push(Target {
            area: Rect { x, width, ..row },
            job,
            pane: false,
        });
        x = put(chip, x, row, buffer);
    }
    if hidden > 0 {
        put(
            Span::styled(format!("+{hidden}"), DIM).into(),
            x,
            row,
            buffer,
        );
    }
}

fn draw_pane(
    app: &App,
    index: usize,
    area: Rect,
    note: Option<String>,
    buffer: &mut Buffer,
) -> Option<Position> {
    let job = &app.plan.jobs[index];
    let pane = app.panes[index].as_ref();
    let content = content(area);
    let focused = index == app.focus;

    let rule = if focused {
        Style::new().fg(Color::Cyan)
    } else {
        DIM
    };
    for x in area.x..area.right() {
        if area.height > 0 {
            buffer[(x, area.y)].set_symbol("─").set_style(rule);
        }
    }
    let mut title = Line::from(vec![
        " ".into(),
        icon(job),
        " ".into(),
        job.step.name.bold(),
    ]);
    if let Some(elapsed) = job.elapsed() {
        title.push_span(Span::styled(format!("  {}", duration(elapsed)), DIM));
    }
    match &job.state {
        State::Failed(reason) => title.push_span(format!("  {reason}").red()),
        State::Skipped(reason) => title.push_span(format!("  skipped: {reason}").yellow()),
        State::Cancelled => title.push_span("  cancelled".yellow()),
        _ => {}
    }
    title.push_span(" ");
    let row = Rect {
        height: area.height.min(1),
        ..area
    };
    let end = put(title, area.x + 1, row, buffer);

    let mut notes = Vec::from_iter(note);
    if let Some(lines) = pane.map(|pane| pane.scrolled()).filter(|&lines| lines > 0) {
        notes.push(format!("↓ {lines} more"));
    }
    if app.typing && focused {
        notes.push("typing".into());
    }
    if !notes.is_empty() {
        let notes = Line::from(format!(" {} ", notes.join(" · ")).yellow());
        let x = area.right().saturating_sub(notes.width() as u16 + 1);
        if x > end {
            put(notes, x, row, buffer);
        }
    }

    if let Some(pane) = pane {
        return pane.draw(content, buffer);
    }
    let text = match job.state {
        State::Waiting => {
            let names = app
                .plan
                .blockers(index)
                .into_iter()
                .map(|job| app.plan.jobs[job].step.name);
            format!("Waiting for {}.", names.collect::<Vec<_>>().join(", "))
        }
        _ => "It did not run.".into(),
    };
    let height = content.height.min(1);
    let middle = Rect {
        y: content.y + content.height / 2,
        height,
        ..content
    };
    Paragraph::new(text)
        .style(DIM)
        .alignment(Alignment::Center)
        .wrap(Wrap { trim: true })
        .render(middle, buffer);
    None
}

fn draw_separators(grid: &Grid, buffer: &mut Buffer) {
    let mut above: &[u16] = &[];
    for (row, separators) in &grid.separators {
        for &x in above.iter().chain(separators) {
            let joint = match (above.contains(&x), separators.contains(&x)) {
                (true, true) => "┼",
                (true, false) => "┴",
                _ => "┬",
            };
            buffer[(x, row.y)].set_symbol(joint).set_style(DIM);
        }
        for &x in separators {
            for y in row.y + 1..row.bottom() {
                buffer[(x, y)].set_symbol("│").set_style(DIM);
            }
        }
        above = separators;
    }
}

fn draw_footer(app: &App, area: Rect, buffer: &mut Buffer) {
    let mut hints: Vec<(&str, String)> = Vec::new();
    let mut x = area.x + 1;
    let running = app.plan.running();
    let job = &app.plan.jobs[app.focus];
    if app.cancelled.is_some() {
        let (finishing, stopping): (Vec<_>, Vec<_>) = running
            .iter()
            .partition(|&&job| app.finishing.iter().any(|&(other, _)| other == job));
        let names = |jobs: Vec<usize>| {
            let names = jobs.into_iter().map(|job| app.plan.jobs[job].step.name);
            names.collect::<Vec<_>>().join(", ")
        };
        let force = if finishing.is_empty() {
            "force it"
        } else {
            let text = format!("Letting {} finish installing…   ", names(finishing));
            x = put(text.yellow().bold().into(), x, area, buffer);
            "stop it too"
        };
        if !stopping.is_empty() {
            let text = format!("Stopping {}…   ", names(stopping));
            x = put(text.red().bold().into(), x, area, buffer);
        }
        hints.push(("Ctrl+C", force.into()));
    } else if app.typing {
        x = put(
            format!("Typing into {}   ", job.step.name)
                .yellow()
                .bold()
                .into(),
            x,
            area,
            buffer,
        );
        hints.extend([
            ("Esc", "stop typing".into()),
            ("Ctrl+C", "cancel everything".into()),
        ]);
    } else {
        let quit = if running.is_empty() {
            ("q", "quit".into())
        } else {
            ("Ctrl+C", "cancel everything".into())
        };
        hints.push(quit);
        match app.retryable()[..] {
            [] => {}
            [job] => hints.push(("r", format!("retry {}", app.plan.jobs[job].step.name))),
            ref jobs => hints.push(("r", format!("retry {} steps", jobs.len()))),
        }
        if app.covering() && !running.is_empty() {
            hints.push(("Esc", "back to the grid".into()));
        } else if !running.is_empty() {
            hints.push(("Enter", "zoom".into()));
        }
        if running.len() > 1 {
            hints.push(("Tab", "next pane".into()));
        }
        hints.extend([("←→", "all steps".into()), ("↑↓", "scroll".into())]);
        if job.state == State::Running {
            hints.push(("i", "type".into()));
        }
    }
    for (key, action) in hints {
        let hint = Line::from(vec![key.cyan(), " ".into(), action.into(), "   ".into()]);
        // Show whole hints only, the most useful first.
        if x + hint.width() as u16 > area.right() + 3 {
            break;
        }
        x = put(hint, x, area, buffer);
    }
}

/// What came of a step.
pub fn result(job: &Job) -> Line<'static> {
    let elapsed = job.elapsed().map(duration).unwrap_or_default();
    let mut line = Line::from(vec![
        icon(job),
        format!(" {:<12}", job.step.name).into(),
        format!("{elapsed:<9}").into(),
    ]);
    match &job.state {
        State::Failed(reason) => line.push_span(reason.clone().red()),
        State::Skipped(reason) => line.push_span(format!("skipped: {reason}").yellow()),
        State::Cancelled => line.push_span("cancelled".yellow()),
        State::Done | State::Running | State::Waiting => {}
    }
    line
}

/// The result of each step, for the scrollback.
pub fn summary(jobs: &[Job], left_out: &[(&str, String)]) -> Vec<Line<'static>> {
    let mut lines: Vec<_> = jobs.iter().map(result).collect();
    lines.extend(
        left_out
            .iter()
            .map(|(step, tools)| Line::from(format!("– {step:<21}no {tools}")).dim()),
    );
    lines
}
