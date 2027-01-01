use std::{
    env, fs, process,
    sync::{
        atomic::AtomicUsize,
        mpsc::{Receiver, channel},
    },
    time::{Duration, Instant},
};

use ratatui::{Terminal, backend::TestBackend};

use super::*;
use crate::steps::{Run, Step};

/// Runs scripts as steps, without a real terminal around them.
struct Screen {
    app: App,
    events: Receiver<Event>,
    terminal: Terminal<TestBackend>,
}

const fn step(name: &'static str, run: &'static [&'static str]) -> Step {
    let [program, args @ ..] = run else { panic!() };
    Step {
        name,
        tools: &[],
        after: &[],
        requires: None,
        run: Run::Program(program, args),
        reject: None,
    }
}

impl Screen {
    fn new(steps: &'static [Step], width: u16, height: u16) -> Self {
        static SCREENS: AtomicUsize = AtomicUsize::new(0);
        let id = SCREENS.fetch_add(1, Ordering::Relaxed);
        let record = env::temp_dir().join(format!("system-upgrade-{}-{id}.log", process::id()));
        let (sender, events) = channel();
        let mut app = App::new(Plan::new(steps), sender, Record::open(record).unwrap());
        app.area = Rect::new(0, 0, width, height);
        app.start_ready();
        let mut screen = Self {
            app,
            events,
            terminal: Terminal::new(TestBackend::new(width, height)).unwrap(),
        };
        screen.draw();
        screen
    }

    fn draw(&mut self) {
        self.app.check_secrets();
        self.app.stop_finished();
        self.terminal.draw(|frame| self.app.render(frame)).unwrap();
    }

    fn resize(&mut self, width: u16, height: u16) {
        self.terminal.backend_mut().resize(width, height);
        self.draw();
    }

    fn until(&mut self, what: &str, reached: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !reached(self) {
            assert!(
                Instant::now() < deadline,
                "{what} never happened:\n{}",
                self.text()
            );
            if let Ok(event) = self.events.recv_timeout(Duration::from_millis(20)) {
                self.app.handle(event);
            }
            self.draw();
        }
    }

    fn until_shown(&mut self, text: &str) {
        self.until(text, |screen| screen.text().contains(text));
    }

    fn text(&self) -> String {
        self.terminal.backend().to_string()
    }

    fn press(&mut self, code: KeyCode) {
        self.app
            .handle(Event::Input(Input::Key(KeyEvent::from(code))));
        self.draw();
    }

    fn click(&mut self, job: usize, pane: bool) {
        let target = self
            .app
            .targets
            .iter()
            .find(|target| target.job == job && target.pane == pane)
            .unwrap();
        let mouse = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: target.area.x,
            row: target.area.y,
            modifiers: KeyModifiers::NONE,
        };
        self.app.handle(Event::Input(Input::Mouse(mouse)));
        self.draw();
    }

    fn log(&self, job: usize) -> String {
        self.app.panes[job].as_ref().unwrap().log(false)
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        self.app.force(&self.events);
        let _ = fs::remove_file(&self.app.record.path);
    }
}

#[test]
fn panes_fill_every_screen_without_overlapping() {
    for width in (1..=130).chain((131..=260).step_by(13)) {
        for height in 1..=60 {
            let whole = ui::grid(Rect::new(0, 0, width, height), 1).panes[0];
            for count in 1..=11 {
                let grid = ui::grid(Rect::new(0, 0, width, height), count);
                assert_eq!(grid.panes.len(), count);
                if grid.stacked {
                    assert!(grid.panes.iter().all(|&pane| pane == whole));
                    continue;
                }
                let mut covered = vec![0; usize::from(width) * usize::from(height)];
                for cell in grid.panes.iter().flat_map(|pane| pane.positions()) {
                    covered[usize::from(cell.y) * usize::from(width) + usize::from(cell.x)] += 1;
                }
                assert!(
                    covered.iter().all(|&panes| panes <= 1),
                    "{count} panes overlap at {width}x{height}"
                );
                for (y, row) in whole
                    .rows()
                    .zip(covered.chunks(width.into()).skip(whole.y.into()))
                {
                    let panes = grid
                        .panes
                        .iter()
                        .filter(|pane| pane.rows().any(|line| line.y == y.y))
                        .count();
                    let gaps = row.iter().filter(|&&panes| panes == 0).count();
                    assert_eq!(
                        gaps,
                        panes - 1,
                        "{count} panes leave a gap at {width}x{height}"
                    );
                }
            }
        }
    }
}

/// Reports the size of its terminal whenever it changes.
const SIZES: &[&str] = &[
    "sh",
    "-c",
    // Not from a WINCH trap: bash drops a signal that arrives while one runs.
    "while :; do size=$(stty size); [ \"$size\" = \"$last\" ] || echo \"$size\"; last=$size; sleep 0.02; done",
];

#[test]
fn tools_know_the_size_of_their_pane_through_resizes_and_zooms() {
    static STEPS: [Step; 6] = [
        step("a", SIZES),
        step("b", SIZES),
        step("c", SIZES),
        step("d", SIZES),
        step("e", SIZES),
        step("done", &["true"]),
    ];
    let mut screen = Screen::new(&STEPS, 200, 50);
    screen.until("the last step ends", |screen| {
        screen.app.plan.jobs[5].settled()
    });

    let check = |screen: &mut Screen| {
        let running = screen.app.plan.running();
        let area = screen.app.area;
        let grid = ui::grid(area, running.len());
        for (job, pane) in running.into_iter().zip(grid.panes) {
            let covers = screen.app.zoomed && screen.app.focus == job;
            let pane = ui::content(if covers {
                ui::grid(area, 1).panes[0]
            } else {
                pane
            });
            let size = format!("{} {}", pane.height.max(1), pane.width.max(2));
            let what = format!("step {job} seeing {size} on {}x{}", area.width, area.height);
            screen.until(&what, |screen| {
                screen
                    .log(job)
                    .split_whitespace()
                    .rev()
                    .take(2)
                    .eq(size.split(' ').rev())
            });
        }
    };
    for (width, height) in [
        (200, 50),
        (130, 32),
        (80, 24),
        (50, 18),
        (30, 12),
        (20, 6),
        (9, 3),
        (1, 1),
        (250, 60),
    ] {
        screen.resize(width, height);
        check(&mut screen);
        screen.press(KeyCode::Enter);
        assert!(screen.app.covering());
        check(&mut screen);
        screen.press(KeyCode::Tab);
        check(&mut screen);
        screen.press(KeyCode::Esc);
        assert!(!screen.app.covering());
        check(&mut screen);
    }
}

#[test]
fn every_view_draws_on_every_screen() {
    const TEXT: &[&str] = &[
        "sh",
        "-c",
        "printf 'a\\tb 日本語 e\\u0301 \\033[1;31mred\\033[m %0200d\\n' 1; sleep 60",
    ];
    static STEPS: [Step; 7] = [
        step("first", TEXT),
        step("second", TEXT),
        step("third", TEXT),
        step("fails", &["false"]),
        step("missing", &["/nonexistent/tool"]),
        Step {
            after: &["first"],
            ..step("waits", TEXT)
        },
        Step {
            requires: Some("fails"),
            after: &["fails"],
            ..step("skipped", TEXT)
        },
    ];
    let mut screen = Screen::new(&STEPS, 120, 40);
    screen.until("the failures", |screen| {
        screen.app.plan.having(Job::settled).count() == 3
    });
    for width in (1..=8).chain([23, 24, 25, 48, 49, 50, 80, 120, 300]) {
        for height in (1..=16).chain([24, 40, 90]) {
            screen.resize(width, height);
            for _ in 0..STEPS.len() {
                screen.press(KeyCode::Right);
                screen.press(KeyCode::Enter);
                screen.press(KeyCode::PageUp);
                screen.press(KeyCode::Enter);
            }
        }
    }
    screen.resize(120, 40);
    screen.press(KeyCode::Esc);
    for text in [
        "✗ fails",
        "✗ missing",
        "– skipped",
        "· waits",
        "first",
        "日",
        "red",
    ] {
        assert!(
            screen.text().contains(text),
            "no {text:?} in\n{}",
            screen.text()
        );
    }
}

#[test]
fn resizing_keeps_long_lines_whole() {
    static STEPS: [Step; 2] = [
        step("long", &["sh", "-c", "seq -s, 1 200; echo end; sleep 60"]),
        step("other", &["sleep", "60"]),
    ];
    let mut screen = Screen::new(&STEPS, 130, 30);
    screen.until_shown("end");
    for (width, height) in [(30, 12), (4, 2), (300, 60), (60, 8), (130, 30)] {
        screen.resize(width, height);
    }
    let line: Vec<_> = (1..=200).map(|number| number.to_string()).collect();
    assert_eq!(screen.log(0), format!("{}\nend", line.join(",")));
}

#[test]
fn a_growing_pane_fills_up_with_earlier_output() {
    static STEPS: [Step; 1] = [step(
        "long",
        &[
            "sh",
            "-c",
            "for i in $(seq 100); do printf '%090d\\n' $i; done; echo end; sleep 60",
        ],
    )];
    let mut screen = Screen::new(&STEPS, 130, 30);
    screen.until_shown("end");
    for (width, height) in [(40, 30), (100, 30), (40, 12), (130, 40)] {
        screen.resize(width, height);
    }
    // All rows but the title, and the one below the last line.
    let shown: Vec<_> = (66..=100)
        .map(|number| format!("{number:090}"))
        .filter(|line| screen.text().contains(line))
        .collect();
    assert_eq!(shown.len(), 33, "{}", screen.text());
}

#[test]
fn logs_are_complete_when_a_step_ends() {
    static STEPS: [Step; 2] = [
        step("flood", &["seq", "1", "30000"]),
        // Its daemon keeps the terminal open.
        step("daemon", &["sh", "-c", "setsid sleep 60 & echo started"]),
    ];
    let mut screen = Screen::new(&STEPS, 130, 30);
    screen.until("both end", |screen| screen.app.plan.settled());
    assert_eq!(screen.log(0).lines().count(), 30_000);
    assert_eq!(screen.log(1), "started");
    assert_eq!(screen.app.outcome, Some(Outcome::Finished));
}

#[test]
fn finished_steps_leave_the_grid_but_keep_their_log() {
    static STEPS: [Step; 4] = [
        step("slow", &["sh", "-c", "echo slow output; sleep 60"]),
        step("quick", &["sh", "-c", "echo quick output"]),
        step("broken", &["sh", "-c", "echo broken output; exit 3"]),
        step("later", &["sh", "-c", "read line"]),
    ];
    let mut screen = Screen::new(&STEPS, 130, 30);
    screen.until("two end", |screen| {
        screen.app.plan.having(Job::settled).count() == 2
    });
    screen.until_shown("slow output");
    assert!(!screen.text().contains("quick output") && !screen.text().contains("broken output"));
    screen.click(1, false);
    assert!(screen.text().contains("quick output"));
    screen.click(2, false);
    assert!(screen.text().contains("broken output") && screen.text().contains("exit code 3"));
    screen.app.panes[3].as_ref().unwrap().write(b"\n");
    screen.until("the third ends", |screen| {
        screen.app.plan.having(Job::settled).count() == 3
    });
    assert!(screen.text().contains("broken output"), "still being read");
    screen.press(KeyCode::Esc);
    assert!(screen.text().contains("slow output"));
    // A second click on the same pane zooms it, and another two undo that.
    for zoomed in [true, false] {
        screen.click(0, true);
        screen.click(0, true);
        assert_eq!(screen.app.zoomed, zoomed);
    }
}

#[test]
fn a_failed_step_can_be_retried() {
    const ONCE: &[&str] = &[
        "sh",
        "-c",
        "echo attempt; f=${TMPDIR:-/tmp}/system-upgrade-test-$PPID; [ -e $f ] && rm $f || { : >$f; exit 1; }",
    ];
    static STEPS: [Step; 2] = [
        step("first", ONCE),
        Step {
            after: &["first"],
            requires: Some("first"),
            ..step("second", &["true"])
        },
    ];
    let mut screen = Screen::new(&STEPS, 130, 30);
    screen.until("the failure", |screen| screen.app.plan.settled());
    assert_eq!(screen.app.outcome, None, "it must stay open to retry");
    assert!(screen.text().contains("retry first"));
    screen.press(KeyCode::Char('r'));
    screen.until("the success", |screen| screen.app.plan.settled());
    assert_eq!(screen.app.outcome, Some(Outcome::Finished));
    assert!(
        screen
            .app
            .plan
            .jobs
            .iter()
            .all(|job| job.state == State::Done)
    );
    let record = fs::read_to_string(&screen.app.record.path).unwrap();
    for text in [
        "── ✗ first",
        "exit code 1\nattempt",
        "── ✓ first",
        "── ✓ second",
    ] {
        assert!(record.contains(text), "no {text:?} in\n{record}");
    }
}

#[test]
fn ctrl_c_stops_every_process_and_starts_nothing_else() {
    static STEPS: [Step; 5] = [
        step("plain", &["sleep", "60"]),
        // Like sudo, which passes the key on instead of letting it interrupt.
        step(
            "raw",
            &[
                "sh",
                "-c",
                "stty -isig -icanon; trap '' INT; echo ready; head -c1 | od -An -c; exit 1",
            ],
        ),
        // A process group of its own, as with job control.
        step("nested", &["sh", "-mc", "sleep 60 & wait"]),
        step(
            "stubborn",
            &[
                "sh",
                "-c",
                "trap 'echo cleaning; sleep 1; echo cleaned; exit 1' INT; while :; do sleep 0.1; done",
            ],
        ),
        Step {
            after: &["plain"],
            ..step("next", &["echo", "started"])
        },
    ];
    let mut screen = Screen::new(&STEPS, 130, 30);
    screen.until_shown("ready");
    std::thread::sleep(Duration::from_millis(300));
    let sessions: Vec<_> = screen
        .app
        .panes
        .iter()
        .flatten()
        .map(Pane::processes)
        .collect();
    screen.app.handle(Event::Interrupt(Instant::now()));
    assert_eq!(screen.app.outcome, None);
    screen.until("all steps end", |screen| screen.app.outcome.is_some());
    assert_eq!(screen.app.outcome, Some(Outcome::Cancelled));
    assert!(
        screen
            .app
            .plan
            .jobs
            .iter()
            .all(|job| job.state == State::Cancelled)
    );
    assert!(screen.app.panes[4].is_none());
    assert!(screen.log(1).contains("003"), "{}", screen.log(1));
    assert!(screen.log(3).contains("cleaned"));
    assert_eq!(sessions.len(), 4);
    for pane in screen.app.panes.iter().flatten() {
        assert_eq!(pane.processes(), 0);
    }
}

#[test]
fn a_second_ctrl_c_ends_what_ignores_the_first() {
    static STEPS: [Step; 1] = [step(
        "deaf",
        &[
            "sh",
            "-c",
            "trap '' INT HUP TERM; echo ready; while :; do sleep 1; done",
        ],
    )];
    let mut screen = Screen::new(&STEPS, 130, 30);
    screen.until_shown("ready");
    let pressed = Instant::now();
    screen.app.handle(Event::Interrupt(pressed));
    screen.app.handle(Event::Interrupt(pressed + NEXT_PRESS));
    assert_eq!(screen.app.outcome, Some(Outcome::Forced));
    screen.app.force(&screen.events);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(screen.app.panes[0].as_ref().unwrap().processes(), 0);
}

/// Like paru, which goes on to build its next package after this one.
const INSTALL: &[&str] = &[
    "sh",
    "-c",
    "d=$(mktemp -d); trap 'rm -rf $d; exit 0' INT; ln -s \"$(command -v sh)\" $d/pacman
    $d/pacman -c 'trap \"echo stopped; exit 1\" INT
        echo Processing package changes...; sleep 2; echo hooks done'
    rm -r $d; echo building; sleep 60",
];

#[test]
fn ctrl_c_lets_pacman_finish_installing() {
    static STEPS: [Step; 3] = [
        step("aur", INSTALL),
        step("other", &["sleep", "60"]),
        Step {
            after: &["aur"],
            ..step("next", &["echo", "started"])
        },
    ];
    let mut screen = Screen::new(&STEPS, 130, 30);
    screen.until_shown("Processing package changes");
    screen.app.handle(Event::Interrupt(Instant::now()));
    screen.until_shown("Letting aur finish installing");
    screen.until("the other step ends", |screen| {
        screen.app.plan.jobs[1].state == State::Cancelled
    });
    assert!(!screen.log(0).contains("hooks done"));
    screen.until("the rest ends", |screen| screen.app.outcome.is_some());
    assert_eq!(screen.app.outcome, Some(Outcome::Cancelled));
    assert_eq!(
        screen.log(0),
        "Processing package changes...\nhooks done\nbuilding"
    );
    assert!(screen.app.broke_install.is_none() && screen.app.panes[2].is_none());
}

#[test]
fn only_another_press_stops_pacman_halfway() {
    static STEPS: [Step; 1] = [step("aur", INSTALL)];
    let mut screen = Screen::new(&STEPS, 130, 30);
    screen.until_shown("Processing package changes");
    let pressed = Instant::now();
    screen.app.handle(Event::Interrupt(pressed));
    // Held down, it repeats after a delay.
    let mut held = pressed + Duration::from_millis(600);
    while held < pressed + 2 * NEXT_PRESS {
        screen.app.handle(Event::Interrupt(held));
        held += Duration::from_millis(40);
    }
    assert!(!screen.app.finishing.is_empty());
    screen.app.handle(Event::Interrupt(held + KEY_REPEAT));
    screen.until("it ends", |screen| screen.app.outcome.is_some());
    assert_eq!(screen.app.outcome, Some(Outcome::Cancelled));
    assert_eq!(screen.app.broke_install, Some(0));
    assert_eq!(screen.app.plan.jobs[0].state, State::Cancelled);
    assert!(screen.log(0).contains("stopped") && !screen.log(0).contains("hooks done"));
}

#[test]
fn a_password_prompt_gets_the_keyboard() {
    static STEPS: [Step; 2] = [
        step("other", &["sleep", "60"]),
        step(
            "asks",
            &[
                "sh",
                "-c",
                "sleep 0.2; stty -echo; printf 'Password: '; read -r p; stty echo; echo; echo \"got $p\"; sleep 60",
            ],
        ),
    ];
    let mut screen = Screen::new(&STEPS, 130, 30);
    screen.until("the prompt", |screen| screen.app.typing);
    assert_eq!(screen.app.focus, 1);
    for key in "q r\r".chars() {
        screen.press(if key == '\r' {
            KeyCode::Enter
        } else {
            KeyCode::Char(key)
        });
    }
    screen.until_shown("got q r");
    screen.until("the keyboard is back", |screen| !screen.app.typing);
}

#[test]
fn output_can_reveal_a_failure_the_tool_ignored() {
    static STEPS: [Step; 1] = [Step {
        reject: Some(("git error:", "could not check")),
        ..step(
            "cargo",
            &[
                "sh",
                "-c",
                "printf 'pkg  git er'; sleep 0.1; echo 'ror: no HTTPS'",
            ],
        )
    }];
    let mut screen = Screen::new(&STEPS, 130, 30);
    screen.until("it ends", |screen| screen.app.plan.settled());
    assert_eq!(
        screen.app.plan.jobs[0].state,
        State::Failed("could not check".into())
    );
}
