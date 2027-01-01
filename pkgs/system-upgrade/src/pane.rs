//! A tool running in a terminal of its own.

use std::{
    collections::{HashMap, HashSet},
    fs, io, iter,
    os::{fd::OwnedFd, unix::process::CommandExt},
    process::{Command, ExitStatus},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use alacritty_terminal::{
    event::{Event, EventListener},
    grid::{Dimensions, Scroll},
    index::{Column, Line},
    sync::FairMutex,
    term::{
        Config, Osc52, Term,
        cell::{Cell, Flags},
    },
    vte::ansi::{Color as AnsiColor, Processor},
};
use memchr::memmem;
use ratatui::{
    backend::IntoCrossterm,
    buffer::Buffer,
    layout::{Position, Rect, Size},
    style::{Color, Modifier, Style},
};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    process::{Pid, Signal, ioctl_tiocsctty, kill_process_group, setsid},
    pty::{OpenptFlags, grantpt, ioctl_tiocgptpeer, openpt, unlockpt},
    termios::{
        InputModes, LocalModes, OptionalActions, Termios, Winsize, tcgetattr, tcsetattr,
        tcsetwinsize,
    },
};

const HISTORY: usize = 50_000;

pub struct Pane {
    term: Arc<FairMutex<Term<Replies>>>,
    terminal: Arc<OwnedFd>,
    /// The tool leads a session, which all its processes belong to.
    session: Pid,
    watched: Arc<[Watched]>,
}

/// Text to look out for in what a tool prints.
struct Watched {
    text: &'static str,
    printed: AtomicBool,
}

/// Sends a tool the answers to what it asks its terminal.
struct Replies(Arc<OwnedFd>);

impl EventListener for Replies {
    fn send_event(&self, event: Event) {
        if let Event::PtyWrite(reply) = event {
            write(&self.0, reply.as_bytes());
        }
    }
}

/// Drop input that a tool isn't reading instead of blocking on it.
fn write(terminal: &OwnedFd, bytes: &[u8]) {
    let mut ready = [PollFd::new(terminal, PollFlags::OUT)];
    if poll(&mut ready, Some(&Timespec::default())).is_ok_and(|ready| ready > 0) {
        let _ = rustix::io::write(terminal, bytes);
    }
}

/// The size of a terminal, which can't be as small as what is left for a pane.
struct Cells(Size);

impl Cells {
    fn new(size: Size) -> Self {
        Self(Size::new(size.width.max(2), size.height.max(1)))
    }

    fn winsize(&self) -> Winsize {
        Winsize {
            ws_row: self.0.height,
            ws_col: self.0.width,
            ws_xpixel: 0,
            ws_ypixel: 0,
        }
    }
}

impl Dimensions for Cells {
    fn total_lines(&self) -> usize {
        self.screen_lines()
    }

    fn screen_lines(&self) -> usize {
        self.0.height.into()
    }

    fn columns(&self) -> usize {
        self.0.width.into()
    }
}

impl Pane {
    /// `changed` is called for new output, and `ended` once the tool has exited
    /// and its output is complete. `watched` is text to look out for.
    pub fn spawn(
        mut command: Command,
        size: Size,
        watched: impl IntoIterator<Item = &'static str>,
        changed: impl Fn() + Send + 'static,
        ended: impl FnOnce(io::Result<ExitStatus>) + Send + 'static,
    ) -> io::Result<Self> {
        let flags = OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC;
        let terminal = openpt(flags)?;
        grantpt(&terminal)?;
        unlockpt(&terminal)?;
        let cells = Cells::new(size);
        tcsetwinsize(&terminal, cells.winsize())?;
        let mut modes = tcgetattr(&terminal)?;
        modes.input_modes |= InputModes::IUTF8;
        tcsetattr(&terminal, OptionalActions::Now, &modes)?;

        let inside = ioctl_tiocgptpeer(&terminal, flags)?;
        command.env("TERM", "xterm-256color");
        command
            .stdin(inside.try_clone()?)
            .stdout(inside.try_clone()?)
            .stderr(inside);
        // SAFETY: only async-signal-safe system calls between fork and exec.
        unsafe {
            command.pre_exec(|| {
                setsid()?;
                Ok(ioctl_tiocsctty(rustix::stdio::stdin())?)
            });
        }
        let mut child = command.spawn()?;
        // It holds the other end, which would hide that the tool closed its own.
        drop(command);

        let terminal = Arc::new(terminal);
        let config = Config {
            scrolling_history: HISTORY,
            osc52: Osc52::Disabled,
            ..Config::default()
        };
        let pane = Self {
            term: Arc::new(FairMutex::new(Term::new(
                config,
                &cells,
                Replies(terminal.clone()),
            ))),
            session: Pid::from_child(&child),
            watched: watched
                .into_iter()
                .map(|text| Watched {
                    text,
                    printed: AtomicBool::new(false),
                })
                .collect(),
            terminal,
        };

        let (reading, complete) = mpsc::channel::<()>();
        let (term, terminal, watched) = (
            pane.term.clone(),
            pane.terminal.clone(),
            pane.watched.clone(),
        );
        thread::spawn(move || {
            read(&terminal, &term, &watched, &changed);
            drop(reading);
        });
        thread::spawn(move || {
            let status = child.wait();
            // A daemon it started can hold its terminal open for good.
            let _ = complete.recv_timeout(Duration::from_millis(250));
            ended(status);
        });
        Ok(pane)
    }

    pub fn resize(&self, size: Size) {
        let mut term = self.term.lock();
        let cells = Cells::new(size);
        if (term.columns(), term.screen_lines()) != (cells.columns(), cells.screen_lines()) {
            let _ = tcsetwinsize(&*self.terminal, cells.winsize());
            term.resize(cells);
            // Lines that no longer wrap leave space at the bottom. Dropping it
            // and growing again fills the pane from the history instead.
            let grid = term.grid();
            let used = grid.cursor.point.line.0 + 1;
            let blank = |row| (&grid[Line(row)]).into_iter().all(|cell| cell.c == ' ');
            if grid.history_size() > 0 && (used..grid.screen_lines() as i32).all(blank) {
                term.resize(Cells::new(Size::new(size.width, used as u16)));
                term.resize(Cells::new(size));
            }
        }
    }

    /// Whether the tool has printed a watched text.
    pub fn printed(&self, text: &str) -> bool {
        self.watched
            .iter()
            .any(|watched| watched.text == text && watched.printed.load(Ordering::Relaxed))
    }

    pub fn scroll(&self, scroll: Scroll) {
        self.term.lock().scroll_display(scroll);
    }

    /// How many lines are below the visible ones.
    pub fn scrolled(&self) -> usize {
        self.term.lock().grid().display_offset()
    }

    pub fn write(&self, bytes: &[u8]) {
        write(&self.terminal, bytes);
    }

    fn modes(&self) -> Option<Termios> {
        tcgetattr(&*self.terminal).ok()
    }

    /// Whether the tool reads a line without showing it, as for a password.
    pub fn asks_for_secret(&self) -> bool {
        self.modes().is_some_and(|modes| {
            modes.local_modes.contains(LocalModes::ICANON)
                && !modes.local_modes.contains(LocalModes::ECHO)
        })
    }

    /// What Ctrl+C does in a terminal, for every process in this one.
    pub fn interrupt(&self) {
        // sudo runs pacman in a terminal of its own and passes on what is typed,
        // and as root it takes no signal from us. paru needs the signal: it would
        // carry on after an interrupted pacman, as that still exits 0.
        if self
            .modes()
            .is_some_and(|modes| !modes.local_modes.contains(LocalModes::ISIG))
        {
            self.write(b"\x03");
        }
        self.signal(Signal::INT);
    }

    pub fn signal(&self, signal: Signal) {
        for group in process_groups(self.session) {
            let _ = kill_process_group(group, signal);
        }
    }

    /// Whether a program of this name runs somewhere below the tool. Under sudo
    /// it is in another session.
    pub fn runs(&self, name: &str) -> bool {
        let processes: Vec<_> = processes().collect();
        let parents: HashMap<_, _> = processes
            .iter()
            .map(|process| (process.id, process.parent))
            .collect();
        let tool = self.session.as_raw_pid();
        processes
            .iter()
            .filter(|process| process.name == name)
            .any(|process| {
                iter::successors(Some(process.id), |id| parents.get(id).copied())
                    .any(|id| id == tool)
            })
    }

    #[cfg(test)]
    pub fn processes(&self) -> usize {
        process_groups(self.session).len()
    }

    /// Draw the visible lines, and return where the cursor is.
    pub fn draw(&self, area: Rect, buffer: &mut Buffer) -> Option<Position> {
        let term = self.term.lock();
        let grid = term.grid();
        let top = Line(-(grid.display_offset() as i32));
        for row in 0..area.height.min(grid.screen_lines() as u16) {
            let line = &grid[top + i32::from(row)];
            for column in 0..area.width.min(grid.columns() as u16) {
                let cell = &line[Column(column.into())];
                let drawn = &mut buffer[(area.x + column, area.y + row)];
                match symbol(cell) {
                    // Most cells, so spare them a string.
                    Some(_) if cell.zerowidth().is_none() && !cell.c.is_control() => {
                        drawn.set_char(cell.c)
                    }
                    Some(symbol) => drawn.set_symbol(&symbol),
                    None => continue,
                };
                drawn.set_style(style(cell));
            }
        }
        let cursor = grid.cursor.point;
        let row = usize::try_from(cursor.line.0).ok()? + grid.display_offset();
        let position = Position::new(
            area.x + cursor.column.0 as u16,
            area.y + u16::try_from(row).ok()?,
        );
        area.contains(position).then_some(position)
    }

    /// The whole log, with wrapped lines joined again.
    pub fn log(&self, colors: bool) -> String {
        let term = self.term.lock();
        let grid = term.grid();
        let mut log = String::new();
        let styled = |text: &str, style| styled(text, if colors { style } else { Style::new() });
        for row in grid.topmost_line().0..=grid.bottommost_line().0 {
            let cells = &grid[Line(row)];
            let wrapped = cells[grid.last_column()].flags.contains(Flags::WRAPLINE);
            let blank = |cell: &Cell| cell.c == ' ' && style(cell) == Style::new();
            let last =
                (0..grid.columns()).rfind(|&column| wrapped || !blank(&cells[Column(column)]));
            let (mut text, mut current) = (String::new(), Style::new());
            for column in 0..last.map_or(0, |last| last + 1) {
                let cell = &cells[Column(column)];
                if style(cell) != current {
                    log.push_str(&styled(&text, current));
                    (text, current) = (String::new(), style(cell));
                }
                text.extend(symbol(cell));
            }
            log.push_str(&styled(&text, current));
            if !wrapped {
                log.push('\n');
            }
        }
        log.truncate(log.trim_end().len());
        log
    }
}

pub fn styled(text: &str, style: Style) -> String {
    if text.is_empty() || style == Style::new() {
        text.into()
    } else {
        style.into_crossterm().apply(text).to_string()
    }
}

fn read(
    terminal: &OwnedFd,
    term: &FairMutex<Term<Replies>>,
    watched: &[Watched],
    changed: &impl Fn(),
) {
    let mut parser: Processor = Processor::new();
    let mut buffer = [0; 1 << 16];
    let mut tail = Vec::new();
    let longest = watched.iter().map(|watched| watched.text.len()).max();
    loop {
        // A tool can hold back its drawing for a moment, but not forever.
        if let Some(deadline) = parser.sync_timeout().sync_timeout() {
            let left = deadline.saturating_duration_since(Instant::now());
            let left = Timespec {
                tv_sec: left.as_secs() as i64,
                tv_nsec: left.subsec_nanos().into(),
            };
            if poll(&mut [PollFd::new(terminal, PollFlags::IN)], Some(&left)) == Ok(0) {
                parser.stop_sync(&mut *term.lock());
                changed();
                continue;
            }
        }
        let output = match rustix::io::read(terminal, &mut buffer) {
            Ok(0) => return,
            Ok(length) => &buffer[..length],
            Err(rustix::io::Errno::INTR) => continue,
            // EIO once every process has closed the other end.
            Err(_) => return,
        };
        // Before it shows, so that a key pressed on seeing a text knows of it.
        if let Some(longest) = longest {
            tail.extend_from_slice(output);
            for Watched { text, printed } in watched {
                if memmem::find(&tail, text.as_bytes()).is_some() {
                    printed.store(true, Ordering::Relaxed);
                }
            }
            // The end can be the start of a text that is still being printed.
            tail.drain(..tail.len().saturating_sub(longest - 1));
        }
        parser.advance(&mut *term.lock(), output);
        changed();
    }
}

struct Process {
    id: i32,
    name: String,
    parent: i32,
    group: i32,
    session: i32,
}

fn processes() -> impl Iterator<Item = Process> {
    let parse = |stat: String| {
        // id (name) state parent group session ..., where a name can hold anything.
        let (start, fields) = stat.rsplit_once(')')?;
        let (id, name) = start.split_once(" (")?;
        let mut fields = fields.split_whitespace().skip(1).map(str::parse);
        let mut next = || fields.next()?.ok();
        Some(Process {
            id: id.parse().ok()?,
            name: name.into(),
            parent: next()?,
            group: next()?,
            session: next()?,
        })
    };
    let entries = fs::read_dir("/proc").into_iter().flatten().flatten();
    entries.filter_map(move |entry| parse(fs::read_to_string(entry.path().join("stat")).ok()?))
}

/// Job control and nested tools can split a session into many groups.
fn process_groups(session: Pid) -> HashSet<Pid> {
    processes()
        .filter(|process| process.session == session.as_raw_pid())
        .filter_map(|process| Pid::from_raw(process.group))
        .collect()
}

/// What a cell shows, or nothing for the second half of a wide character.
fn symbol(cell: &Cell) -> Option<String> {
    if cell
        .flags
        .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
    {
        return None;
    }
    // A tab is kept in its first cell, followed by blank ones.
    if cell.c.is_control() || cell.flags.contains(Flags::HIDDEN) {
        return Some(" ".into());
    }
    let mut symbol = String::from(cell.c);
    symbol.extend(cell.zerowidth().unwrap_or_default());
    Some(symbol)
}

fn style(cell: &Cell) -> Style {
    let mut style = Style::new();
    for (flag, modifier) in [
        (Flags::BOLD, Modifier::BOLD),
        (Flags::DIM, Modifier::DIM),
        (Flags::ITALIC, Modifier::ITALIC),
        (Flags::ALL_UNDERLINES, Modifier::UNDERLINED),
        (Flags::INVERSE, Modifier::REVERSED),
        (Flags::STRIKEOUT, Modifier::CROSSED_OUT),
    ] {
        if cell.flags.intersects(flag) {
            style = style.add_modifier(modifier);
        }
    }
    if let Some(color) = color(cell.fg) {
        style = style.fg(color);
    }
    if let Some(color) = color(cell.bg) {
        style = style.bg(color);
    }
    style
}

/// Palette colors stay as they are, for the theme of the real terminal.
fn color(color: AnsiColor) -> Option<Color> {
    match color {
        AnsiColor::Named(name) => u8::try_from(name as usize).ok().map(Color::Indexed),
        AnsiColor::Indexed(index) => Some(Color::Indexed(index)),
        AnsiColor::Spec(rgb) => Some(Color::Rgb(rgb.r, rgb.g, rgb.b)),
    }
}
