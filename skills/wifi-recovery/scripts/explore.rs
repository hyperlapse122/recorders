//! Explores every state that the real `Switcher` can reach. `check.py` compiles this file into a
//! scratch copy of recorders-desktop as a child module of `hotspot::switcher`, so it sees the private items.
//!
//! One step is one public operation of one process, or one event outside the program. Inside an
//! operation, every call of the system and every cancellation check asks the oracle what happens, and the
//! exploration repeats the operation until it has tried every answer.

use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap, HashSet},
    rc::Rc,
    sync::Mutex,
};

use super::*;

const SSID: &str = "Recorder";
const PASSWORD: &str = "test-only-password";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Net {
    Off,
    Home,
    Cafe,
    Recorder,
}

/// What a `Switcher` keeps between two operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Kept {
    /// It is on the recorder's network and has the lock.
    Joined,
    /// Its way back failed.
    Owing,
    Nothing,
}

impl Kept {
    fn of(hold: &Hold) -> Self {
        match hold {
            Hold::Joined(_) => Self::Joined,
            Hold::Owing => Self::Owing,
            Hold::Nothing => Self::Nothing,
        }
    }
}

impl Net {
    fn named(name: &[u8]) -> Self {
        [Self::Home, Self::Cafe, Self::Recorder]
            .into_iter()
            .find(|net| format!("{net:?}").as_bytes() == name)
            .expect("a network of this file")
    }
}

/// What survives between two operations.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct State {
    net: Net,
    /// The network that the user had or chose last. `Net::Off` when there was none.
    wanted: Net,
    /// The user chose a network after the record in the journal was made.
    moved: bool,
    /// The network in the journal's record. `None` without a journal.
    journal: Option<Net>,
    /// The two processes. The one with more to do comes first.
    kept: [Kept; 2],
}

/// Replays one list of answers and extends it with first choices.
#[derive(Default)]
struct Oracle {
    answers: Vec<(usize, usize)>,
    at: usize,
    story: Vec<String>,
}

impl Oracle {
    fn choose(&mut self, options: &[&str]) -> usize {
        if self.at == self.answers.len() {
            self.answers.push((0, options.len()));
        }
        let (answer, count) = self.answers[self.at];
        assert_eq!(count, options.len(), "the operation is not deterministic");
        self.at += 1;
        if !options[answer].is_empty() {
            self.story.push(options[answer].to_owned());
        }
        answer
    }

    fn next(&mut self) -> bool {
        self.at = 0;
        self.story.clear();
        while let Some((answer, count)) = self.answers.pop() {
            if answer + 1 < count {
                self.answers.push((answer + 1, count));
                return true;
            }
        }
        false
    }
}

struct World {
    state: State,
    oracle: Oracle,
    directory: PathBuf,
    /// The running process was killed. What it does from here on has no effect.
    dead: Option<Option<Net>>,
    /// The user switched networks during this operation.
    switched: bool,
    /// The record in the journal is from a transfer of the running process, not from an earlier one.
    transferring: bool,
    /// The network that the program saw when it looked, after it last tried to leave the recorder.
    looked: Option<Net>,
    broken: Vec<&'static str>,
}

impl State {
    fn joined(&self) -> bool {
        self.kept.contains(&Kept::Joined)
    }
}

impl World {
    fn journal(&self) -> Option<Net> {
        let bytes = fs::read(self.directory.join(RECORD)).ok()?;
        let record: Recovery = serde_json::from_slice(&bytes).expect("a whole record");
        Some(record.previous.as_deref().map_or(Net::Off, Net::named))
    }

    fn die(&mut self) -> PlatformError {
        self.dead = Some(self.journal());
        dead()
    }

    /// Events that can come before any call of the system. True when the process is dead.
    fn interrupted(&mut self) -> bool {
        if self.dead.is_some() {
            return true;
        }
        let events = [
            "",
            "the process is killed",
            "the user switches the computer to Cafe",
        ];
        // One switch by the user within one operation is enough, and it keeps the runs few.
        let possible = if self.switched { 2 } else { 3 };
        match self.oracle.choose(&events[..possible]) {
            1 => {
                self.die();
            }
            2 => {
                self.switched = true;
                self.state.net = Net::Cafe;
                self.state.wanted = Net::Cafe;
                self.state.moved = true;
            }
            _ => (),
        }
        self.dead.is_some()
    }
}

type Shared = Rc<RefCell<World>>;

/// The operating system. Each method allows what the Linux, macOS, and Windows code allows.
struct Os(Shared);

/// What a process sees after it was killed. Nothing reads it.
fn dead() -> PlatformError {
    failed("dead")
}

impl Os {
    /// Another process tries to recover while this one is inside a call of the system.
    fn contend(&self) {
        let directory = self.0.borrow().directory.clone();
        let mut other = Switcher::new(Some(directory), Bystander);
        if other.recover() != Err(busy()) {
            self.0.borrow_mut().broken.push("OneSwitcher");
        }
    }

    fn finish(&self) -> Result<(), PlatformError> {
        let mut world = self.0.borrow_mut();
        match world
            .oracle
            .choose(&["", "the process is killed right after"])
        {
            1 => Err(world.die()),
            _ => Ok(()),
        }
    }
}

impl System for Os {
    fn adapters(&mut self) -> Result<Vec<Adapter>, PlatformError> {
        let mut world = self.0.borrow_mut();
        if world.interrupted() {
            return Err(dead());
        }
        let hidden = world.oracle.choose(&["", "the current network is hidden"]) == 1;
        // The new record will name the network that the computer has now. If the user's choice was
        // already taken away, UserChoiceKept has reported it.
        if world.state.moved {
            world.state.moved = false;
            world.state.wanted = world.state.net;
        }
        Ok(vec![Adapter {
            id: "wlan0".into(),
            prior: match world.state.net {
                _ if hidden => Prior::Unknown,
                Net::Off => Prior::Disconnected,
                net => Prior::Connected(format!("{net:?}").into_bytes()),
            },
        }])
    }

    fn join(
        &mut self,
        _: &Recovery,
        _: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), PlatformError> {
        self.contend();
        {
            let mut world = self.0.borrow_mut();
            if world.interrupted() {
                return Err(dead());
            }
            world.transferring = true;
            if !world.directory.join(RECORD).exists() {
                world.broken.push("RecordBeforeSwitch");
            }
            let outcomes = [
                "the computer joins the recorder",
                "joining the recorder fails and leaves the computer offline",
                "joining the recorder reports an error although the computer is on it",
                "the recorder is not found",
            ];
            let outcome = world.oracle.choose(&outcomes);
            world.state.net = [Net::Recorder, Net::Off, Net::Recorder, world.state.net][outcome];
            if outcome > 0 {
                return Err(failed("network"));
            }
        }
        self.finish()?;
        check(cancelled)
    }

    fn release(&mut self, _: &Recovery) -> Result<(), PlatformError> {
        self.contend();
        {
            let mut world = self.0.borrow_mut();
            if world.interrupted() {
                return Err(dead());
            }
            world.looked = None;
            if world.oracle.choose(&["", "leaving the recorder fails"]) == 1 {
                return Err(failed("refused"));
            }
            if world.state.net == Net::Recorder {
                world
                    .oracle
                    .story
                    .push("the computer leaves the recorder".into());
                world.state.net = Net::Off;
            }
        }
        self.finish()
    }

    fn elsewhere(&mut self, _: &Recovery) -> Result<bool, PlatformError> {
        self.contend();
        let mut world = self.0.borrow_mut();
        if world.interrupted() {
            return Err(dead());
        }
        if world.oracle.choose(&["", "the current network is hidden"]) == 1 {
            return Err(failed("refused"));
        }
        world.looked = Some(world.state.net);
        Ok(!matches!(world.state.net, Net::Off | Net::Recorder))
    }

    fn rejoin(&mut self, _: &Recovery, previous: &[u8]) -> Result<(), PlatformError> {
        self.contend();
        {
            let mut world = self.0.borrow_mut();
            if world.interrupted() {
                return Err(dead());
            }
            let previous = Net::named(previous);
            let now = world.state.net;
            if now == previous {
                return Ok(());
            }
            // No system can connect only if nothing changed since the look, so a switch in that
            // instant is not counted.
            let seen = world.looked.is_none_or(|net| net == now);
            if world.state.moved && now == world.state.wanted && seen {
                let rule = if world.transferring {
                    "UserChoiceKeptAfterTransfer"
                } else {
                    "UserChoiceKeptAtRecovery"
                };
                world.broken.push(rule);
            }
            let outcomes = [
                format!("the computer leaves {now:?} for {previous:?}"),
                format!("{previous:?} is out of range and the computer ends up offline"),
                format!("{previous:?} is out of range and nothing changes"),
            ];
            let outcome = world
                .oracle
                .choose(&outcomes.each_ref().map(String::as_str));
            world.state.net = [previous, Net::Off, now][outcome];
            if outcome > 0 {
                return Err(failed("network"));
            }
        }
        self.finish()
    }
}

/// A second process that must not get past the lock.
struct Bystander;

impl System for Bystander {
    fn adapters(&mut self) -> Result<Vec<Adapter>, PlatformError> {
        Err(dead())
    }
    fn join(&mut self, _: &Recovery, _: &str, _: &dyn Fn() -> bool) -> Result<(), PlatformError> {
        Err(dead())
    }
    fn release(&mut self, _: &Recovery) -> Result<(), PlatformError> {
        Err(dead())
    }
    fn elsewhere(&mut self, _: &Recovery) -> Result<bool, PlatformError> {
        Err(dead())
    }
    fn rejoin(&mut self, _: &Recovery, _: &[u8]) -> Result<(), PlatformError> {
        Err(dead())
    }
}

#[derive(Clone, Copy, Debug)]
enum Step {
    Join(usize),
    Leave(usize),
    Recover(usize),
    Exit(usize),
    Kill(usize),
    UserPicks(Net),
    SystemReconnects,
}

impl Step {
    fn story(self) -> String {
        match self {
            Self::Join(p) => format!("process {p} starts a transfer (join)"),
            Self::Leave(p) => format!("process {p} ends the transfer (leave)"),
            Self::Recover(p) => format!("process {p} runs recovery, as at startup (recover)"),
            Self::Exit(p) => format!("process {p} exits normally (drop)"),
            Self::Kill(p) => format!("process {p} is killed"),
            Self::UserPicks(net) => format!("the user switches the computer to {net:?}"),
            Self::SystemReconnects => "the system reconnects to the user's network".into(),
        }
    }
}

struct Bench {
    directory: tempfile::TempDir,
}

impl Bench {
    /// Runs the real operation from `state` with the answers in `oracle`.
    fn run(&self, state: &State, step: Step, oracle: Oracle) -> World {
        let directory = self.directory.path().to_owned();
        let journal = directory.join(RECORD);
        let _ = fs::remove_file(&journal);
        if let Some(previous) = state.journal {
            // Some systems scan each new file when it is first read, so link to an old one.
            let written = directory.join(format!("{previous:?}"));
            if !written.exists() {
                let record = Recovery {
                    adapter: "wlan0".into(),
                    ssid: SSID.into(),
                    previous: (previous != Net::Off).then(|| format!("{previous:?}").into_bytes()),
                    profile: Uuid::nil(),
                    preexisting_profile: false,
                };
                fs::write(&written, serde_json::to_vec(&record).unwrap()).unwrap();
            }
            fs::hard_link(written, &journal).unwrap();
        }
        let shared = Rc::new(RefCell::new(World {
            state: state.clone(),
            oracle,
            directory: directory.clone(),
            dead: None,
            switched: false,
            transferring: state.kept[0] != Kept::Nothing,
            looked: None,
            broken: Vec::new(),
        }));
        let fresh = || Switcher::new(Some(directory.clone()), Os(shared.clone()));
        let mut processes = [fresh(), fresh()];
        for (process, kept) in processes.iter_mut().zip(state.kept) {
            process.hold = match kept {
                Kept::Joined => Hold::Joined(process.lock().unwrap()),
                Kept::Owing => Hold::Owing,
                Kept::Nothing => Hold::Nothing,
            };
        }

        let cancelled = || {
            let mut world = shared.borrow_mut();
            world.dead.is_none() && world.oracle.choose(&["", "the user cancels"]) == 1
        };
        let mut actor = None;
        match step {
            Step::Join(p) => {
                actor = Some(p);
                let _ = processes[p].join(SSID.into(), PASSWORD, &cancelled);
            }
            Step::Leave(p) => {
                actor = Some(p);
                let _ = processes[p].leave();
            }
            Step::Recover(p) => {
                actor = Some(p);
                let _ = processes[p].recover();
            }
            Step::Exit(p) => {
                actor = Some(p);
                drop(std::mem::replace(&mut processes[p], fresh()));
            }
            Step::Kill(p) => {
                actor = Some(p);
                let mut world = shared.borrow_mut();
                world.die();
                // NetworkManager drops the activation with its client. The other systems keep it.
                if state.kept[p] == Kept::Joined
                    && world.state.net == Net::Recorder
                    && world
                        .oracle
                        .choose(&["", "the system drops the recorder's network"])
                        == 1
                {
                    world.state.net = Net::Off;
                }
            }
            Step::UserPicks(net) => {
                let mut world = shared.borrow_mut();
                world.state.net = net;
                world.state.wanted = net;
                world.state.moved = state.journal.is_some() || state.joined();
            }
            Step::SystemReconnects => {
                let mut world = shared.borrow_mut();
                world.state.net = world.state.wanted;
            }
        }

        let killed = shared.borrow().dead;
        let mut kept = processes.each_ref().map(|process| Kept::of(&process.hold));
        if let (Some(_), Some(actor)) = (killed, actor) {
            kept[actor] = Kept::Nothing;
        }
        kept.sort_unstable();
        let after = killed.unwrap_or_else(|| shared.borrow().journal());
        // Nothing that a destructor does from here on belongs to the step.
        shared.borrow_mut().dead.get_or_insert(None);
        drop(processes);

        let mut world = Rc::try_unwrap(shared).ok().unwrap().into_inner();
        world.state.journal = after;
        world.state.kept = kept;
        world.check();
        world
    }
}

impl World {
    fn check(&mut self) {
        let state = &mut self.state;
        if state.net == Net::Recorder && state.journal.is_none() {
            self.broken.push("RecordBeforeSwitch");
        }
        if state.journal.is_none() && !state.joined() {
            if !state.moved && state.net != state.wanted {
                self.broken.push("NetworkRestored");
            }
            // The program is done here, so what the computer has now is where the next run starts.
            state.wanted = state.net;
            state.moved = false;
        }
        self.broken.sort_unstable();
        self.broken.dedup();
    }
}

/// How a state was reached: the number of events, the state before it, and what happened.
#[derive(Clone)]
struct Trail {
    events: usize,
    last: Option<(State, Vec<String>)>,
}

fn path(from: &HashMap<State, Trail>, mut trail: Trail) -> Vec<String> {
    let mut steps = Vec::new();
    while let Some((before, story)) = trail.last {
        if from[&before].last.is_none() {
            steps.push(story.join("; "));
            steps.push(format!("start: the computer is on {:?}", before.net));
            break;
        }
        steps.push(story.join("; "));
        trail = from[&before].clone();
    }
    steps.reverse();
    steps
}

struct Outcome {
    state: State,
    broken: Vec<&'static str>,
    trail: Trail,
}

/// Runs every step from `state` with every answer.
fn outcomes(bench: &Bench, state: &State, events: usize) -> Vec<Outcome> {
    let mut outcomes = Vec::new();
    let mut steps = vec![Step::UserPicks(Net::Home), Step::UserPicks(Net::Cafe)];
    if state.net == Net::Off && state.wanted != Net::Off {
        steps.push(Step::SystemReconnects);
    }
    // Two processes that keep the same are alike.
    for p in 0..=usize::from(state.kept[0] != state.kept[1]) {
        steps.extend([
            Step::Join(p),
            Step::Leave(p),
            Step::Recover(p),
            Step::Exit(p),
            Step::Kill(p),
        ]);
    }
    for step in steps {
        let mut oracle = Oracle::default();
        loop {
            let world = bench.run(state, step, oracle);
            let mut story = vec![step.story()];
            story.extend(world.oracle.story.iter().cloned());
            outcomes.push(Outcome {
                state: world.state,
                broken: world.broken,
                trail: Trail {
                    // A switch by the user between two operations is easier to follow.
                    events: events + story.len() + usize::from(world.switched),
                    last: Some((state.clone(), story)),
                },
            });
            oracle = world.oracle;
            if !oracle.next() {
                break;
            }
        }
    }
    outcomes
}

#[test]
fn explore() {
    let begun = Instant::now();
    let mut from: HashMap<State, Trail> = HashMap::new();
    // The state with the fewest events comes first, so each reported path is a shortest one.
    let mut queue = BTreeMap::from([(0, Vec::new())]);
    for net in [Net::Home, Net::Off] {
        let state = State {
            net,
            wanted: net,
            moved: false,
            journal: None,
            kept: [Kept::Nothing; 2],
        };
        let trail = Trail {
            events: 0,
            last: None,
        };
        from.insert(state.clone(), trail);
        queue.get_mut(&0).unwrap().push(state);
    }
    let mut runs = 0;
    let mut done = HashSet::new();
    let mut found: BTreeMap<&str, Trail> = BTreeMap::new();
    while let Some((events, states)) = queue.pop_first() {
        // A state in here twice, or with a shorter way that was found later, needs no second look.
        let mut states: Vec<State> = states;
        states.retain(|state| from[state].events == events && done.insert(state.clone()));
        let next = Mutex::new(states.iter());
        let results = Mutex::new(Vec::new());
        std::thread::scope(|scope| {
            for _ in 0..std::thread::available_parallelism().map_or(1, usize::from) {
                scope.spawn(|| {
                    let bench = Bench {
                        directory: tempfile::tempdir().unwrap(),
                    };
                    loop {
                        let Some(state) = next.lock().unwrap().next() else {
                            break;
                        };
                        let outcomes = outcomes(&bench, state, events);
                        results.lock().unwrap().push(outcomes);
                    }
                });
            }
        });
        for outcome in results.into_inner().unwrap().into_iter().flatten() {
            runs += 1;
            let Outcome {
                state,
                broken,
                trail,
            } = outcome;
            for rule in broken {
                if found.get(rule).is_none_or(|old| trail.events < old.events) {
                    found.insert(rule, trail.clone());
                }
            }
            if from.get(&state).is_none_or(|old| trail.events < old.events) {
                queue.entry(trail.events).or_default().push(state.clone());
                from.insert(state, trail);
            }
        }
    }
    let seconds = begun.elapsed().as_secs();
    println!(
        "EXPLORED {} states, {runs} runs of the real code, {seconds} s",
        from.len()
    );
    for (rule, trail) in found {
        println!("BROKEN {rule}");
        for (number, step) in path(&from, trail).iter().enumerate() {
            println!("  {number}. {step}");
        }
    }
    println!("DONE");
}
