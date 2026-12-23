//! Renders the screens on the desktop. The real controller and the real interface run with a small service,
//! and each scene of a scene file gives one PNG file.
// The preview has no TV, so some functions of the screen have no caller here.
#![allow(dead_code)]

slint::include_modules!();

#[path = "../../crates/tizenforge-ssh-ui/src/day.rs"]
mod day;
#[path = "../../crates/tizenforge-ssh-ui/src/link.rs"]
mod link;
#[path = "../../crates/tizenforge-ssh-ui/src/screen.rs"]
mod screen;

mod controls {
    pub fn play(_: tizenforge_system::UiSound) {}
}

use screen::{Key, Screen};
use slint::{ComponentHandle, Timer, TimerMode};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tizenforge_ssh_core::files;
use tizenforge_ssh_core::request::{self, Action, Request};
use tizenforge_ssh_core::status::{self, Key as Entry, Status};

struct Scene {
    name: String,
    settings: Vec<String>,
    keys: Vec<String>,
}

/// Obeys the requests of the screen as the real service does.
struct FakeService {
    folder: PathBuf,
    status: Status,
    /// The state of a new pairing in the form of the status file.
    pairing: String,
    silent: bool,
}

impl FakeService {
    fn start(scene: &Scene, folder: PathBuf) -> FakeService {
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let mut service = FakeService { folder, status: Status::default(), pairing: String::new(), silent: false };
        let day = 24 * 3600;
        let mut add = |key: &str, name: &str, connected, last| {
            service.status.keys.push(Entry { fingerprint: format!("SHA256:{key}"), connected, last, name: name.into() });
        };
        for line in &scene.settings {
            match line.split_once(' ').unwrap_or((line, "")) {
                ("NAMES", _) => {
                    add("a", "laptop", true, day::now());
                    add("b", "workstation", false, day::now() - day);
                    add("c", "build-server", false, 0);
                }
                ("MANY", _) => {
                    add("long", "a device with a name that is too long for one line of the list", false, 0);
                    (0..9).for_each(|i| add(&format!("m{i}"), &format!("device {i}"), i == 6, day::now() - i * 40 * day));
                }
                ("on", value) => service.status.on = value == "1",
                ("login", "") => service.status.login = "-p 2222 owner@192.0.2.20".into(),
                ("login", value) => service.status.login = value.into(),
                ("error", value) => service.status.error = value.into(),
                ("pairing", value) => service.pairing = value.into(),
                ("root", _) => service.status.login = "root@192.0.2.20".into(),
                ("silent", _) => service.silent = true,
                _ => panic!("the setting {line} is unknown"),
            }
        }
        service.write();
        service
    }

    fn write(&self) {
        files::replace(&self.folder, status::FILE, &self.status.text(), false).unwrap();
    }

    fn step(&mut self) {
        let text = files::read(&self.folder.join(request::FILE)).unwrap_or_default();
        let Some(request) = Request::parse(&text).filter(|request| request.id != self.status.done && !self.silent) else { return };
        self.status.done = request.id;
        match request.action {
            Action::On => self.status.on = true,
            Action::Off => self.status.on = false,
            Action::Disconnect(id) => self.status.keys.iter_mut().filter(|key| key.fingerprint == id).for_each(|key| key.connected = false),
            Action::Remove(id) => self.status.keys.retain(|key| key.fingerprint != id),
            Action::Pair(session) => self.status.pairing = Status::parse(&format!("pairing {session} {}", self.pairing)).pairing,
            Action::StopPairing => self.status.pairing = None,
            Action::Check => {}
        }
        self.write();
    }
}

struct Shown {
    ui: AppWindow,
    screen: Screen,
    service: FakeService,
}

impl Shown {
    fn start(scene: &Scene, out: &Path) -> Shown {
        let folder = out.join(".data").join(&scene.name);
        let service = FakeService::start(scene, folder.clone());
        let ui = AppWindow::new().unwrap();
        ui.set_with_root(scene.settings.iter().any(|line| line == "root"));
        let screen = Screen::new(ui.clone_strong(), folder);
        ui.show().unwrap();
        Shown { ui, screen, service }
    }
}

struct Run {
    scenes: Vec<Scene>,
    out: PathBuf,
    scene: usize,
    step: usize,
    shown: Option<Shown>,
    wait: Instant,
}

impl Run {
    /// Does one step when the time of the step before it has passed.
    fn tick(&mut self) {
        if let Some(shown) = &mut self.shown {
            shown.service.step();
            shown.screen.tick();
        }
        if Instant::now() < self.wait {
            return;
        }
        let pause = |ms| Instant::now() + Duration::from_millis(ms);
        let Some(scene) = self.scenes.get(self.scene) else {
            slint::quit_event_loop().unwrap();
            return;
        };
        let Some(shown) = &mut self.shown else {
            self.shown = Some(Shown::start(scene, &self.out));
            self.step = 0;
            self.wait = pause(400);
            return;
        };
        let step = self.step;
        self.step += 1;
        if let Some(name) = scene.keys.get(step) {
            self.wait = pause(120);
            let key = match name.as_str() {
                "up" => Key::Up,
                "down" => Key::Down,
                "left" => Key::Left,
                "right" => Key::Right,
                "ok" => Key::Ok,
                "back" => Key::Back,
                "wait" => {
                    self.wait = pause(5200);
                    return;
                }
                _ => panic!("the key {name} is unknown"),
            };
            shown.screen.key(key, false);
        } else if step == scene.keys.len() {
            // Wait for the animations.
            self.wait = pause(500);
        } else {
            let file = self.out.join(format!("{}.png", scene.name));
            let picture = shown.ui.window().take_snapshot().unwrap();
            image::save_buffer(&file, picture.as_bytes(), picture.width(), picture.height(), image::ColorType::Rgba8).unwrap();
            println!("{}", file.display());
            shown.ui.hide().unwrap();
            self.shown = None;
            self.scene += 1;
        }
    }
}

fn main() {
    let arguments: Vec<String> = std::env::args().collect();
    let [_, scenes, out, only @ ..] = &arguments[..] else {
        eprintln!("use: ssh-preview <scene file> <out folder> [scene name...]");
        std::process::exit(2);
    };
    let words = |text: &str, split: fn(char) -> bool| -> Vec<String> {
        text.split(split).map(|word| word.trim().to_string()).filter(|word| !word.is_empty()).collect()
    };
    let scenes: Vec<Scene> = std::fs::read_to_string(scenes)
        .unwrap()
        .lines()
        .filter(|line| !line.starts_with('#') && !line.trim().is_empty())
        .map(|line| {
            let parts: Vec<&str> = line.split('|').map(str::trim).collect();
            let [name, settings, keys] = parts[..] else { panic!("the scene line needs three parts: {line}") };
            Scene { name: name.into(), settings: words(settings, |c| c == ';'), keys: words(keys, char::is_whitespace) }
        })
        .filter(|scene| only.is_empty() || only.contains(&scene.name))
        .collect();
    std::fs::create_dir_all(out).unwrap();
    let run = RefCell::new(Run { scenes, out: PathBuf::from(out), scene: 0, step: 0, shown: None, wait: Instant::now() });
    let timer = Timer::default();
    timer.start(TimerMode::Repeated, Duration::from_millis(20), move || run.borrow_mut().tick());
    slint::run_event_loop_until_quit().unwrap();
}
