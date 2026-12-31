//! The load menu's **Simulator ›**: a machine's simulators, to open one in
//! the pane. The pane's own machine's: the hub's, or, split from a workspace
//! on another machine, that machine's, which the row then names
//! (`sim-relay`).
//!
//! The simulators Shelbi runs come first, the ones already running before any
//! still starting, then the devices the tools have, then the models a device
//! could be made of. Picking a running one shows it; picking a device starts a
//! simulator of it first (`shelbi sim start`), which can make a copy when the
//! device is in use. With no simulator tools the row is dimmed and says why.
//!
//! [`SimMenuFacts`] is read off the UI thread, from the store and from what
//! `shelbi-sim devices` lists (`shelbi_orchestrator::simulators`), each time a
//! split asks for its menu: simulators come and go between two splits.

use shelbi_state::simulators::{is_made_name, SimInventory, SimPlatform, SimState, Simulator, SupportLevel};

use super::SimPane;
use crate::overlay::palette_menu::{Menu, MenuAction, MenuRow};

/// The row's label, and its submenu's title.
pub const SIMULATOR: &str = "Simulator";

/// What picking a Simulator › row does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SimChoice {
    /// Show one of Shelbi's simulators. Its pane's folder is the pane's own.
    Open { id: String, device: String, os: String, machine: Option<String> },
    /// Start a simulator of this device, then show it. `start` is what
    /// `shelbi sim start` takes: `iPhone 17 (iOS 26.3)`.
    Start { start: String, device: String, os: String, machine: Option<String> },
}

impl SimChoice {
    /// The device's name, for what the pane says while it starts.
    pub fn device(&self) -> &str {
        match self {
            SimChoice::Open { device, .. } | SimChoice::Start { device, .. } => device,
        }
    }

    /// The project's machine it is on, when it isn't the hub.
    pub fn machine(&self) -> Option<&str> {
        match self {
            SimChoice::Open { machine, .. } | SimChoice::Start { machine, .. } => machine.as_deref(),
        }
    }

    /// The pane that shows the simulator `id` this choice opened or started,
    /// split from `dir`.
    pub fn pane(&self, id: &str, dir: std::path::PathBuf) -> SimPane {
        let (device, os) = match self {
            SimChoice::Open { device, os, .. } | SimChoice::Start { device, os, .. } => (device, os),
        };
        let machine = self.machine().map(str::to_string);
        SimPane { id: id.to_string(), machine, device: device.clone(), os: os.clone(), dir }
    }
}

/// What Simulator › offers here.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SimMenuFacts {
    /// Shelbi's simulators on this machine, running first.
    pub simulators: Vec<SimRow>,
    /// The devices and models one could be started of.
    pub devices: Vec<DeviceRow>,
    /// Why there are no simulators here: the whole row is dimmed with it.
    pub unavailable: Option<String>,
    /// Shown on the row when simulators show only as screenshots here.
    pub note: Option<String>,
    /// The project's machine these are on, when it isn't the hub: the row
    /// names it, and a pick goes there.
    pub machine: Option<String>,
    /// In a remote project's window, the host these are on when they are the
    /// project's hub's: only for the row to name. A pick names no machine, as
    /// the hub is none of the project's others.
    pub host: Option<String>,
}

/// One of Shelbi's simulators.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimRow {
    pub id: String,
    pub device: String,
    pub os: String,
    pub running: bool,
    /// Who started it: `alpha (developer, fix-login)`, `split pane`.
    pub owner: String,
}

/// A device, or a model a device would be made of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceRow {
    pub name: String,
    pub os: String,
    /// Someone has it on (booted outside Shelbi, or another Shelbi's): a start
    /// makes a copy of it rather than use it.
    pub in_use: bool,
    /// No device of it yet: a start makes one.
    pub new: bool,
    /// Its owner's, which Shelbi never starts itself (Android's): a start
    /// makes a copy whether or not it is on.
    pub copied: bool,
}

impl SimMenuFacts {
    /// No simulators here, and why.
    pub fn unavailable(why: impl Into<String>) -> Self {
        SimMenuFacts { unavailable: Some(why.into()), ..Default::default() }
    }

    /// The facts from the store's simulators on this machine (`machine`, by
    /// its name in the project) and what the tools list (`Err`: why they
    /// couldn't be asked).
    pub fn new(simulators: &[Simulator], inventory: Result<&SimInventory, String>) -> Self {
        Self::new_in(None, simulators, inventory)
    }

    /// [`SimMenuFacts::new`] for a pane of `project` (`None`: any), offering
    /// only its simulators to open: another machine's relay shows a project
    /// only its own. Another project's still hold their devices, which aren't
    /// offered as free.
    pub fn new_in(project: Option<&str>, simulators: &[Simulator], inventory: Result<&SimInventory, String>) -> Self {
        let inventory = match inventory {
            Ok(inventory) => inventory,
            Err(why) => return Self::unavailable(why),
        };
        let mut rows: Vec<SimRow> = simulators
            .iter()
            .filter(|s| !s.stopping && s.holds_device())
            .filter(|s| project.is_none_or(|p| s.project == p))
            .map(|s| SimRow {
                id: s.id.clone(),
                device: s.device.name.clone(),
                os: s.device.os.clone(),
                running: s.state == SimState::Running,
                owner: s.owner(),
            })
            .collect();
        // Running before starting; then by id, oldest first.
        rows.sort_by_key(|r| (!r.running, r.id.trim_start_matches('s').parse::<u64>().unwrap_or(u64::MAX)));

        let held = |udid: &str| simulators.iter().any(|s| s.holds_device() && s.device.udid == udid);
        let mut devices: Vec<DeviceRow> = Vec::new();
        for d in &inventory.devices {
            if is_made_name(&d.device.name) || held(&d.device.udid) {
                continue;
            }
            let row = DeviceRow {
                name: d.device.name.clone(),
                os: d.device.os.clone(),
                in_use: d.in_use,
                new: false,
                copied: d.copy_only,
            };
            match devices.iter_mut().find(|r| r.name == row.name && r.os == row.os) {
                // Two of one name: a start takes whichever is free.
                Some(seen) => seen.in_use &= row.in_use,
                None => devices.push(row),
            }
        }
        for m in &inventory.models {
            if !devices.iter().any(|r| r.name == m.name && r.os == m.os) {
                devices.push(DeviceRow { name: m.name.clone(), os: m.os.clone(), in_use: false, new: true, copied: false });
            }
        }

        let support = inventory.support.iter();
        let usable = |level: SupportLevel| level != SupportLevel::None;
        let limited = support.clone().find(|s| s.level == SupportLevel::Screenshots);
        let live = support.clone().any(|s| s.level == SupportLevel::Live);
        let note = limited.map(|s| match live {
            true => format!("{} shows screenshots only", s.platform.label()),
            false => "screenshots only".to_string(),
        });
        let mut unavailable = None;
        if rows.is_empty() && devices.is_empty() {
            let why: Vec<&str> = support.clone().filter(|s| !usable(s.level)).filter_map(|s| s.why.as_deref()).collect();
            unavailable = Some(if why.is_empty() { "No simulators are installed on this machine.".to_string() } else { why.join(" ") });
        } else if !inventory.support.is_empty() && !inventory.support.iter().any(|s| usable(s.level)) {
            let why: Vec<&str> = inventory.support.iter().filter_map(|s| s.why.as_deref()).collect();
            unavailable = Some(why.join(" "));
        }
        SimMenuFacts { simulators: rows, devices, unavailable, note, machine: None, host: None }
    }

    /// These facts are of the project's machine `machine`.
    pub fn on(self, machine: Option<String>) -> Self {
        SimMenuFacts { machine, ..self }
    }

    /// These facts are of `host`, a remote window's.
    pub fn on_host(self, host: impl Into<String>) -> Self {
        SimMenuFacts { host: Some(host.into()), ..self }
    }

    /// The Simulator › row of the load menu.
    pub fn row(&self) -> MenuRow {
        let on = self.machine.as_deref().or(self.host.as_deref()).map(|m| format!("on {m}"));
        let context = on.clone();
        let detail = |text: &str| match &on {
            Some(on) if text.is_empty() => on.clone(),
            Some(on) => format!("{on} · {text}"),
            None => text.to_string(),
        };
        if let Some(why) = &self.unavailable {
            let menu = Menu { title: SIMULATOR.to_string(), context, rows: Vec::new(), on_cancel: None };
            return MenuRow::submenu(SIMULATOR, menu).with_detail(detail("not available")).disabled(why.clone());
        }
        let machine = self.machine.clone();
        let open = |r: &SimRow| {
            let state = if r.running { "running" } else { "starting" };
            let choice =
                SimChoice::Open { id: r.id.clone(), device: r.device.clone(), os: r.os.clone(), machine: machine.clone() };
            MenuRow::action(&r.device, MenuAction::OpenSimulator(choice))
                .with_detail(format!("{} · {} · {state} · {}", r.os, r.id, r.owner))
        };
        let start = |d: &DeviceRow| {
            let detail = match d {
                DeviceRow { new: true, .. } => format!("{} · makes a new one", d.os),
                DeviceRow { in_use: true, .. } => format!("{} · in use, starts a copy", d.os),
                DeviceRow { copied: true, .. } => format!("{} · starts a copy", d.os),
                _ => d.os.clone(),
            };
            let choice = SimChoice::Start {
                start: format!("{} ({})", d.name, d.os),
                device: d.name.clone(),
                os: d.os.clone(),
                machine: machine.clone(),
            };
            MenuRow::action(&d.name, MenuAction::OpenSimulator(choice)).with_detail(detail)
        };
        let rows = self.simulators.iter().map(open).chain(self.devices.iter().map(start)).collect();
        let menu = Menu { title: SIMULATOR.to_string(), context, rows, on_cancel: None };
        let row = MenuRow::submenu(SIMULATOR, menu);
        match (&self.note, &on) {
            (Some(note), _) => row.with_detail(detail(note)),
            (None, Some(_)) => row.with_detail(detail("")),
            (None, None) => row,
        }
    }
}

/// Simulators…' title.
pub const LIST_TITLE: &str = "Simulators";
/// Its rows' choices.
pub const OPEN_IN_PANE: &str = "Open in Pane";
pub const STOP: &str = "Stop";

/// A simulator pane's Text Size…: every size its platform has, smallest first.
pub fn text_size_menu(id: &str, device: &str, platform: SimPlatform) -> Menu {
    use shelbi_proto::sim::SimTextSize;
    let (sizes, label): (&[SimTextSize], fn(SimTextSize) -> &'static str) = match platform {
        SimPlatform::Ios => (&SimTextSize::ALL, SimTextSize::label),
        SimPlatform::Android => (&SimTextSize::ANDROID, SimTextSize::android_label),
    };
    let rows = sizes
        .iter()
        .map(|size| MenuRow::action(label(*size), MenuAction::SimTextSize { id: id.to_string(), size: *size }))
        .collect();
    Menu { title: crate::sim_pane::TEXT_SIZE.to_string(), context: Some(device.to_string()), rows, on_cancel: None }
}

/// Simulators…: each of Shelbi's simulators on this machine (`here`), and
/// those the hub heard of on the projects' other machines (`far`, by machine
/// name), with its state and who started it, opening on Open in Pane (with
/// `can_show`, a client that draws them) and Stop. A pane opens one on another
/// machine through its own project, `project`, whose relay there shows it no
/// other's: another project's there only stops. In a remote project's window
/// `here` is its host, `host`, and holds that project's alone.
pub fn list_menu(
    project: &str,
    host: Option<&str>,
    here: &[Simulator],
    far: &[(String, Simulator)],
    can_show: bool,
) -> Menu {
    let key = |(machine, s): &(Option<&str>, &Simulator)| {
        (machine.is_some(), machine.map(str::to_string), s.id.trim_start_matches('s').parse::<u64>().unwrap_or(u64::MAX))
    };
    let mut sims: Vec<(Option<&str>, &Simulator)> =
        here.iter().map(|s| (None, s)).chain(far.iter().map(|(m, s)| (Some(m.as_str()), s))).collect();
    sims.sort_by_key(key);
    let rows: Vec<MenuRow> = sims
        .into_iter()
        .map(|(machine, s)| {
            let state = match (&s.state, s.stopping) {
                (_, true) => "stopping".to_string(),
                (SimState::Starting, _) => "starting".to_string(),
                (SimState::Running, _) => "running".to_string(),
                (SimState::Failed { reason }, _) => format!("failed: {reason}"),
            };
            let sim = crate::sim_remote::SimOn::new(&s.project, machine.map(str::to_string)).sim(&s.id);
            let mut choices = Vec::new();
            let opens = machine.is_none() || s.project == project;
            if can_show && opens && s.holds_device() && !s.stopping {
                let choice = SimChoice::Open {
                    id: s.id.clone(),
                    device: s.device.name.clone(),
                    os: s.device.os.clone(),
                    machine: machine.map(str::to_string),
                };
                choices.push(MenuRow::action(OPEN_IN_PANE, MenuAction::OpenSimulator(choice)));
            }
            let name = sim.name();
            let stop = MenuRow::action(STOP, MenuAction::StopSimulator(sim));
            choices.push(if s.stopping { stop.disabled(format!("{name} is stopping already.")) } else { stop });
            let menu = Menu { title: s.device.name.clone(), context: Some(name.clone()), rows: choices, on_cancel: None };
            let on = machine.map(|m| format!(" · on {m}")).unwrap_or_default();
            MenuRow::submenu(&s.device.name, menu)
                .with_detail(format!("{} · {} · {state} · {} · {}{on}", s.device.os, s.id, s.project, s.owner()))
        })
        .collect();
    let rows = if rows.is_empty() {
        let how = if can_show { "Split a pane and pick Simulator ›, or run `shelbi sim start`." } else { "Run `shelbi sim start` to start one." };
        vec![MenuRow::submenu("No simulators are running", Menu { title: String::new(), context: None, rows: Vec::new(), on_cancel: None })
            .disabled(match host {
                Some(host) => format!("Shelbi runs no simulators for this project on {host}. {how}"),
                None => format!("Shelbi runs no simulators on this machine. {how}"),
            })]
    } else {
        rows
    };
    let here = host.unwrap_or("this machine");
    let context = if far.is_empty() { here.to_string() } else { format!("{here} and others") };
    Menu { title: LIST_TITLE.to_string(), context: Some(context), rows, on_cancel: None }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overlay::palette_menu::MenuTarget;
    use chrono::Utc;
    use shelbi_state::awareness::JobPlace;
    use shelbi_state::simulators::{ListedDevice, SimDevice, SimModel, SimPlatform, SimSupport};

    fn device(name: &str, os: &str, udid: &str, in_use: bool) -> ListedDevice {
        let device = SimDevice { udid: udid.into(), name: name.into(), model: name.into(), runtime: os.into(), os: os.into() };
        ListedDevice { platform: SimPlatform::Ios, device, in_use, copy_only: false }
    }

    fn sim(id: &str, udid: &str, state: SimState) -> Simulator {
        let now = Utc::now();
        Simulator {
            id: id.into(),
            project: "demo".into(),
            machine: "hub".into(),
            platform: SimPlatform::Ios,
            device: device("iPhone 17", "iOS 26.3", udid, true).device,
            made: None,
            boot: None,
            state,
            stopping: false,
            started_by: None,
            started_in: Some(JobPlace::Pane("k3v7q2xa".into())),
            in_review: false,
            started_at: now,
            launched_at: now,
            relaunches: 0,
        }
    }

    fn live() -> SimSupport {
        SimSupport { platform: SimPlatform::Ios, level: SupportLevel::Live, why: None, tools: None, wants_companion: false, wants_tools: false }
    }

    fn labels(row: &MenuRow) -> Vec<(String, Option<String>)> {
        let MenuTarget::Submenu(menu) = &row.target else { panic!("a submenu") };
        menu.rows.iter().map(|r| (r.label.clone(), r.detail.clone())).collect()
    }

    #[test]
    fn running_simulators_come_first_then_devices_then_models() {
        let inventory = SimInventory {
            devices: vec![
                device("iPhone 17", "iOS 26.3", "A", true),
                device("iPhone 17 Pro", "iOS 26.3", "B", true),
                device("iPhone 17 (Shelbi s1 abcdef)", "iOS 26.3", "C", true),
                device("iPad Air", "iOS 26.3", "D", false),
            ],
            models: vec![SimModel {
                platform: SimPlatform::Ios,
                name: "iPhone Air".into(),
                model: "air".into(),
                runtime: "r".into(),
                os: "iOS 26.3".into(),
            }],
            support: vec![live()],
        };
        let sims = [sim("s4", "Z", SimState::Starting), sim("s2", "A", SimState::Running), {
            let mut gone = sim("s3", "Y", SimState::Running);
            gone.stopping = true;
            gone
        }];
        let facts = SimMenuFacts::new(&sims, Ok(&inventory));
        let row = facts.row();
        assert_eq!(row.disabled, None);
        assert_eq!(
            labels(&row),
            [
                ("iPhone 17".into(), Some("iOS 26.3 · s2 · running · split pane".into())),
                ("iPhone 17".into(), Some("iOS 26.3 · s4 · starting · split pane".into())),
                ("iPhone 17 Pro".into(), Some("iOS 26.3 · in use, starts a copy".into())),
                ("iPad Air".into(), Some("iOS 26.3".into())),
                ("iPhone Air".into(), Some("iOS 26.3 · makes a new one".into())),
            ]
        );
        let MenuTarget::Submenu(menu) = &row.target else { unreachable!() };
        assert_eq!(
            menu.rows[3].target,
            MenuTarget::Action(MenuAction::OpenSimulator(SimChoice::Start {
                start: "iPad Air (iOS 26.3)".into(),
                device: "iPad Air".into(),
                os: "iOS 26.3".into(),
                machine: None,
            }))
        );
        let choice = SimChoice::Open { id: "s2".into(), device: "iPhone 17".into(), os: "iOS 26.3".into(), machine: None };
        assert_eq!(menu.rows[0].target, MenuTarget::Action(MenuAction::OpenSimulator(choice.clone())));
        assert_eq!(choice.pane("s2", "/src".into()).start_again(), "iPhone 17 (iOS 26.3)");
    }

    #[test]
    fn simulators_lists_each_with_its_state_to_open_or_stop() {
        use crate::sim_remote::SimOn;
        let mut failed = sim("s5", "F", SimState::Failed { reason: "no runtime".into() });
        failed.project = "web".into();
        let sims = [sim("s2", "A", SimState::Running), failed];
        let far = [("mac2".to_string(), sim("s2", "B", SimState::Running))];
        let menu = list_menu("demo", None, &sims, &far, true);
        let rows: Vec<_> = menu.rows.iter().map(|r| (r.label.as_str(), r.detail.clone().unwrap())).collect();
        assert_eq!(
            rows,
            [
                ("iPhone 17", "iOS 26.3 · s2 · running · demo · split pane".to_string()),
                ("iPhone 17", "iOS 26.3 · s5 · failed: no runtime · web · split pane".to_string()),
                ("iPhone 17", "iOS 26.3 · s2 · running · demo · split pane · on mac2".to_string()),
            ]
        );
        let choices = |row: &MenuRow| match &row.target {
            MenuTarget::Submenu(m) => m.rows.iter().map(|r| r.target.clone()).collect::<Vec<_>>(),
            _ => panic!(),
        };
        let open = SimChoice::Open { id: "s2".into(), device: "iPhone 17".into(), os: "iOS 26.3".into(), machine: None };
        let here = SimOn::new("demo", None);
        assert_eq!(
            choices(&menu.rows[0]),
            [
                MenuTarget::Action(MenuAction::OpenSimulator(open)),
                MenuTarget::Action(MenuAction::StopSimulator(here.sim("s2")))
            ]
        );
        let web = SimOn::new("web", None);
        assert_eq!(choices(&menu.rows[1]), [MenuTarget::Action(MenuAction::StopSimulator(web.sim("s5")))], "nothing to show");
        let there = SimOn::new("demo", Some("mac2".into()));
        let MenuTarget::Submenu(far_menu) = &menu.rows[2].target else { panic!() };
        assert_eq!(far_menu.context.as_deref(), Some("s2 on mac2"));
        assert_eq!(far_menu.rows[1].target, MenuTarget::Action(MenuAction::StopSimulator(there.sim("s2"))));
        // The TUI only stops them.
        assert_eq!(choices(&list_menu("demo", None, &sims, &[], false).rows[0]), [MenuTarget::Action(MenuAction::StopSimulator(here.sim("s2")))]);
        let none = list_menu("demo", None, &[], &[], false);
        assert!(none.rows[0].disabled.as_deref().unwrap().contains("shelbi sim start"));
    }

    #[test]
    fn another_machines_menu_names_it_and_its_panes_are_there() {
        let inventory = SimInventory { devices: vec![device("iPhone 17", "iOS 26.3", "A", false)], ..Default::default() };
        let facts = SimMenuFacts::new(&[sim("s2", "Z", SimState::Running)], Ok(&inventory)).on(Some("mac2".into()));
        let row = facts.row();
        assert_eq!(row.detail.as_deref(), Some("on mac2"));
        let MenuTarget::Submenu(menu) = &row.target else { unreachable!() };
        assert_eq!(menu.context.as_deref(), Some("on mac2"));
        let MenuTarget::Action(MenuAction::OpenSimulator(open)) = &menu.rows[0].target else { panic!() };
        let pane = open.pane("s2", "/src".into());
        assert_eq!((pane.machine.as_deref(), pane.key()), (Some("mac2"), "mac2:s2".to_string()));
        let MenuTarget::Action(MenuAction::OpenSimulator(start)) = &menu.rows[1].target else { panic!() };
        assert_eq!(start.machine(), Some("mac2"));
        let dimmed = SimMenuFacts::unavailable("Xcode isn't installed.").on(Some("mac2".into())).row();
        assert_eq!(dimmed.detail.as_deref(), Some("on mac2 · not available"));
    }

    /// The host is no machine of the project's: a pick that named it would be
    /// sent on to a machine the project doesn't have.
    #[test]
    fn a_remote_windows_host_is_named_but_never_picked_as_a_machine() {
        let inventory = SimInventory {
            devices: vec![device("iPhone 17", "iOS 26.3", "A", true), device("iPhone Air", "iOS 26.3", "B", false)],
            support: vec![live()],
            ..Default::default()
        };
        let facts = SimMenuFacts::new_in(Some("demo"), &[sim("s2", "A", SimState::Running)], Ok(&inventory)).on_host("devbox");
        let row = facts.row();
        assert_eq!(row.detail.as_deref(), Some("on devbox"));
        let MenuTarget::Submenu(menu) = &row.target else { unreachable!() };
        assert_eq!(menu.rows.len(), 2);
        for row in &menu.rows {
            let MenuTarget::Action(MenuAction::OpenSimulator(choice)) = &row.target else { panic!() };
            assert_eq!(choice.machine(), None, "{}", row.label);
            assert_eq!(choice.pane("s2", "/src".into()).key(), "s2", "its pill's key");
        }
        // One of the project's other machines goes by its own name.
        let there = facts.on(Some("mac2".into())).row();
        assert_eq!(there.detail.as_deref(), Some("on mac2"));

        // Simulators… names the host too.
        let menu = list_menu("demo", Some("devbox"), &[sim("s2", "A", SimState::Running)], &[], true);
        assert_eq!(menu.context.as_deref(), Some("devbox"));
        let none = list_menu("demo", Some("devbox"), &[], &[], true);
        assert!(none.rows[0].disabled.as_deref().unwrap().contains("for this project on devbox"));
    }

    #[test]
    fn another_projects_simulators_on_another_machine_arent_offered_to_open() {
        // mac2 runs web's s3 on device A, and demo's s2 on B.
        let inventory = SimInventory {
            devices: vec![device("iPhone 17", "iOS 26.3", "A", true), device("iPhone 17 Pro", "iOS 26.3", "B", true)],
            support: vec![live()],
            ..Default::default()
        };
        let mut web = sim("s3", "A", SimState::Running);
        web.project = "web".into();
        let mut pro = sim("s2", "B", SimState::Running);
        pro.device.name = "iPhone 17 Pro".into();
        let facts = SimMenuFacts::new_in(Some("demo"), &[web.clone(), pro.clone()], Ok(&inventory)).on(Some("mac2".into()));
        let ids: Vec<&str> = facts.simulators.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["s2"], "web's s3 would be refused by mac2's relay");
        assert!(facts.devices.is_empty(), "web's s3 still holds its device: {:?}", facts.devices);

        // Simulators… shows web's there too, to stop, not to open.
        let far = [("mac2".to_string(), web), ("mac2".to_string(), pro)];
        let menu = list_menu("demo", None, &[], &far, true);
        let choices = |row: &MenuRow| match &row.target {
            MenuTarget::Submenu(m) => m.rows.iter().map(|r| r.label.clone()).collect::<Vec<_>>(),
            _ => panic!(),
        };
        assert_eq!(choices(&menu.rows[0]), [OPEN_IN_PANE, STOP], "demo's s2");
        assert_eq!(choices(&menu.rows[1]), [STOP], "web's s3");
        // On this machine a pane opens any project's.
        let mut here = sim("s5", "C", SimState::Running);
        here.project = "web".into();
        assert_eq!(choices(&list_menu("demo", None, &[here], &[], true).rows[0]), [OPEN_IN_PANE, STOP]);
    }

    #[test]
    fn text_size_lists_every_size_for_its_simulator() {
        let menu = text_size_menu("s2", "iPhone 17", SimPlatform::Ios);
        assert_eq!(menu.rows.len(), shelbi_proto::sim::SimTextSize::ALL.len());
        assert_eq!(
            menu.rows[0].target,
            MenuTarget::Action(MenuAction::SimTextSize { id: "s2".into(), size: shelbi_proto::sim::SimTextSize::ALL[0] })
        );
        // Android's own, each once.
        let menu = text_size_menu("s3", "Medium Phone", SimPlatform::Android);
        let labels: Vec<&str> = menu.rows.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(labels, ["85%", "100% (Default)", "115%", "130%", "150%", "180%", "200%"]);
    }

    #[test]
    fn android_devices_are_offered_beside_ios_as_copies() {
        let android = |level, why: Option<&str>| SimSupport {
            platform: SimPlatform::Android,
            level,
            why: why.map(Into::into),
            ..live()
        };
        let theirs = |in_use| ListedDevice { copy_only: true, ..device("My Phone", "Android 17", "/avd/My.avd", in_use) };
        let mut inventory = SimInventory {
            devices: vec![device("iPhone 17", "iOS 26.3", "A", false), theirs(false)],
            models: vec![],
            support: vec![live(), android(SupportLevel::Live, None)],
        };
        let details = |inventory: &SimInventory| labels(&SimMenuFacts::new(&[], Ok(inventory)).row());
        let row = |name: &str, detail: &str| (name.to_string(), Some(detail.to_string()));
        assert_eq!(details(&inventory), [row("iPhone 17", "iOS 26.3"), row("My Phone", "Android 17 · starts a copy")]);
        inventory.devices[1] = theirs(true);
        assert_eq!(details(&inventory)[1], row("My Phone", "Android 17 · in use, starts a copy"));

        // One platform's limits aren't the other's.
        inventory.support[0].level = SupportLevel::Screenshots;
        let note = SimMenuFacts::new(&[], Ok(&inventory)).row().detail;
        assert_eq!(note.as_deref(), Some("iOS shows screenshots only"));
        inventory.support = vec![live(), android(SupportLevel::None, Some("The Android tools aren't installed."))];
        let row = SimMenuFacts::new(&[], Ok(&inventory)).row();
        assert_eq!((row.disabled, row.detail), (None, None));
    }

    #[test]
    fn with_no_tools_the_row_is_dimmed_and_says_why() {
        let none = SimSupport {
            platform: SimPlatform::Ios,
            level: SupportLevel::None,
            why: Some("Xcode isn't installed.".into()),
            tools: None,
            wants_companion: false,
            wants_tools: false,
        };
        let inventory = SimInventory { support: vec![none], ..Default::default() };
        let row = SimMenuFacts::new(&[], Ok(&inventory)).row();
        assert_eq!(row.disabled.as_deref(), Some("Xcode isn't installed."));
        assert_eq!(row.detail.as_deref(), Some("not available"));
        let row = SimMenuFacts::new(&[], Err("this Shelbi was installed without `shelbi-sim`".into())).row();
        assert!(row.disabled.unwrap().contains("shelbi-sim"));

        let shots = SimSupport { level: SupportLevel::Screenshots, why: Some("no idb".into()), ..live() };
        let inventory = SimInventory { devices: vec![device("iPhone 17", "iOS 26.3", "A", false)], support: vec![shots], ..Default::default() };
        let row = SimMenuFacts::new(&[], Ok(&inventory)).row();
        assert_eq!((row.disabled, row.detail.as_deref()), (None, Some("screenshots only")));
    }
}
