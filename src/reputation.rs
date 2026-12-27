// Copyright (c) 2026 LeProta. All rights reserved. This file is not open source: see LICENSE.

//! Client memory kept between sessions (`play\mods\street_services_clients.ini`), one record per protagonist and
//! district.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::config::read_text;
use crate::log_line;

const FILE_NAME: &str = "street_services_clients.ini";
const STANDING_MIN: i32 = -100;
const STANDING_MAX: i32 = 100;
/// Refused from the first one down, until he is back at the second.
const BANNED_AT: i32 = -30;
const FORGIVEN_AT: i32 = -15;
/// Play time after which a bad standing heals by one point.
const FORGIVE_SECS: f32 = 60.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ClientRank {
    Blacklisted,
    Stranger,
    Known,
    Regular,
    Favorite,
}

impl ClientRank {
    pub const fn price_factor(self) -> f32 {
        match self {
            Self::Blacklisted | Self::Stranger => 1.0,
            Self::Known => 0.95,
            Self::Regular => 0.90,
            Self::Favorite => 0.80,
        }
    }

    /// Lasting health recharge bonus (`1.0` = the game's own rate).
    pub const fn recharge_base(self) -> f32 {
        match self {
            Self::Blacklisted | Self::Stranger => 1.0,
            Self::Known => 1.05,
            Self::Regular => 1.10,
            Self::Favorite => 1.20,
        }
    }

    pub fn is_regular(self) -> bool {
        self >= Self::Regular
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientEvent {
    Paid(i64),
    CalmGoodbye,
    /// He scared, endangered or hit her (weapon, reckless driving, left her in the car).
    Mistreated,
    /// He took the money back from her body.
    Robbed,
    Killed,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClientRecord {
    pub services: u32,
    pub spent: i64,
    pub standing: i32,
    /// Not served, until `FORGIVEN_AT`.
    pub banned: bool,
}

impl ClientRecord {
    pub fn rank(&self) -> ClientRank {
        match (self.standing, self.services) {
            (s, _) if self.banned || s <= BANNED_AT => ClientRank::Blacklisted,
            (s, n) if s >= 40 && n >= 15 => ClientRank::Favorite,
            (s, n) if s >= 15 && n >= 5 => ClientRank::Regular,
            (s, n) if s >= 3 && n >= 1 => ClientRank::Known,
            _ => ClientRank::Stranger,
        }
    }

    pub fn apply(&mut self, ev: ClientEvent) {
        let delta = match ev {
            ClientEvent::Paid(amount) => {
                self.services = self.services.saturating_add(1);
                self.spent = self.spent.saturating_add(amount.max(0));
                2
            }
            ClientEvent::CalmGoodbye => 2,
            ClientEvent::Mistreated => -8,
            ClientEvent::Robbed | ClientEvent::Killed => -30,
        };
        self.standing = (self.standing + delta).clamp(STANDING_MIN, STANDING_MAX);
        if ev == ClientEvent::Killed {
            // However good a client he was.
            self.standing = self.standing.min(BANNED_AT);
        }
        self.settle();
    }

    fn settle(&mut self) {
        self.banned = self.standing <= BANNED_AT || (self.banned && self.standing < FORGIVEN_AT);
    }
}

/// What one protagonist left behind him.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Client {
    /// Where he is not known on his own account yet: the single record of the former versions, never written by an event.
    elsewhere: ClientRecord,
    /// By name of district, from his first event there on.
    districts: BTreeMap<String, ClientRecord>,
}

impl Client {
    fn at(&self, zone: &str) -> ClientRecord {
        self.districts.get(zone).copied().unwrap_or(self.elsewhere)
    }

    fn apply(&mut self, zone: &str, ev: ClientEvent) {
        self.districts.entry(zone.to_string()).or_insert(self.elsewhere).apply(ev);
    }

    fn best_rank(&self) -> ClientRank {
        self.districts.values().map(ClientRecord::rank).fold(self.elsewhere.rank(), ClientRank::max)
    }

    /// Every bad standing heals by one point. `false`: there was none.
    fn forgive(&mut self) -> bool {
        let mut healed = false;
        for r in self.districts.values_mut().chain([&mut self.elsewhere]).filter(|r| r.standing < 0) {
            r.standing += 1;
            r.settle();
            healed = true;
        }
        healed
    }
}

#[cfg(not(test))]
struct SaveWorker {
    tx: Option<std::sync::mpsc::Sender<String>>,
    join: Option<std::thread::JoinHandle<()>>,
}

#[cfg(not(test))]
impl SaveWorker {
    fn new(path: PathBuf) -> Option<Self> {
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        let join = std::thread::Builder::new()
            .name("street_services_rep_save".into())
            .spawn(move || {
                while let Ok(mut text) = rx.recv() {
                    // Coalesce burst updates so only the latest snapshot hits disk.
                    while let Ok(newer) = rx.try_recv() {
                        text = newer;
                    }
                    write_snapshot(&path, &text);
                }
            })
            .ok()?;
        Some(Self { tx: Some(tx), join: Some(join) })
    }

    fn send(&self, text: String) -> Result<(), String> {
        match &self.tx {
            Some(tx) => tx.send(text).map_err(|e| e.0),
            None => Err(text),
        }
    }
}

#[cfg(not(test))]
impl Drop for SaveWorker {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

fn write_snapshot(path: &Path, text: &str) {
    let tmp = path.with_extension("ini.tmp");
    // On the disk before it takes the place of the old one: a power cut leaves one or the other, never an empty file.
    let done = std::fs::File::create(&tmp)
        .and_then(|mut f| f.write_all(text.as_bytes()).and_then(|()| f.sync_all()))
        .and_then(|()| std::fs::rename(&tmp, path));
    match done {
        Ok(()) => _ = std::fs::copy(path, path.with_extension("ini.bak")),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            log_line(format_args!("client memory not saved: {e}"));
        }
    }
}

pub struct Reputation {
    path: PathBuf,
    /// `[jason, lucia]`.
    records: [Client; 2],
    /// Per protagonist, like the records.
    forgive_clock: [f32; 2],
    /// The file exists but could not be read yet (locked): never saved over. Holds the events to
    /// replay on it once it is read.
    unread: Option<Vec<(usize, String, ClientEvent)>>,
    #[cfg(not(test))]
    writer: Option<SaveWorker>,
}

/// `[jason]`, `[lucia]`, or `[jason:<district>]`: whose record, and where.
fn section(line: &str) -> Option<(usize, Option<&str>)> {
    let head = line.strip_prefix('[')?.strip_suffix(']')?;
    let (who, zone) = head.split_once(':').map_or((head, None), |(who, zone)| (who, Some(zone)));
    let i = ["jason", "lucia"].iter().position(|n| *n == who)?;
    Some((i, zone))
}

fn parse(text: &str) -> [Client; 2] {
    let mut out = <[Client; 2]>::default();
    let mut cur: Option<&mut ClientRecord> = None;
    for line in text.lines().map(str::trim) {
        if let Some((i, zone)) = section(line) {
            cur = Some(match zone {
                None => &mut out[i].elsewhere,
                Some(z) => out[i].districts.entry(z.to_string()).or_default(),
            });
            continue;
        }
        let (Some(r), Some((k, v))) = (&mut cur, line.split_once('=')) else { continue };
        let Ok(n) = v.trim().parse::<i64>() else { continue };
        match k.trim() {
            "services" => r.services = n.clamp(0, u32::MAX as i64) as u32,
            "spent" => r.spent = n.max(0),
            "standing" => r.standing = n.clamp(STANDING_MIN as i64, STANDING_MAX as i64) as i32,
            "banned" => r.banned = n != 0,
            _ => {}
        }
    }
    for c in &mut out {
        c.districts.values_mut().chain([&mut c.elsewhere]).for_each(ClientRecord::settle);
    }
    out
}

/// Neither an empty file nor a damaged one: one of the two clients is in there.
fn is_memory(text: &str) -> bool {
    text.lines().any(|l| matches!(l.trim(), "[jason]" | "[lucia]"))
}

/// What the last good save held, when the file at `path` is damaged; that one is kept aside.
fn last_good(path: &Path) -> std::io::Result<[Client; 2]> {
    let saved = match read_text(&path.with_extension("ini.bak")) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        saved => saved.ok().filter(|t| is_memory(t)),
    };
    let _ = std::fs::copy(path, path.with_extension("ini.bad"));
    log_line(format_args!(
        "client memory damaged, kept as .ini.bad: {}",
        if saved.is_some() { "last save used" } else { "no save, starting again" }
    ));
    Ok(saved.map(|t| parse(&t)).unwrap_or_default())
}

fn render(records: &[Client; 2]) -> String {
    let one = |name: &str, r: &ClientRecord| {
        // Absent from the files of the former versions, which ignore it.
        let banned = if r.banned { "banned = 1\n" } else { "" };
        format!("[{name}]\nservices = {}\nspent = {}\nstanding = {}\n{banned}", r.services, r.spent, r.standing)
    };
    let mut out = format!("{}\n{}", one("jason", &records[0].elsewhere), one("lucia", &records[1].elsewhere));
    for (name, client) in ["jason", "lucia"].iter().zip(records) {
        for (zone, r) in &client.districts {
            out += &format!("\n{}", one(&format!("{name}:{zone}"), r));
        }
    }
    out
}

impl Reputation {
    /// Read at launch; a missing file is created there and then.
    pub fn load(mods_dir: &Path) -> Self {
        let path = mods_dir.join(FILE_NAME);
        #[cfg(not(test))]
        let writer = SaveWorker::new(path.clone());
        let mut rep = Self {
            path,
            records: Default::default(),
            forgive_clock: [0.0; 2],
            unread: Some(Vec::new()),
            #[cfg(not(test))]
            writer,
        };
        if rep.read_if_needed() && !rep.path.exists() {
            rep.save();
        }
        rep
    }

    /// Reads the file if that never worked. `false`: it is there but still unreadable.
    fn read_if_needed(&mut self) -> bool {
        let Some(events) = &self.unread else { return true };
        match read_text(&self.path).and_then(|t| if is_memory(&t) { Ok(parse(&t)) } else { last_good(&self.path) }) {
            Ok(records) => self.records = records,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => self.records = Default::default(),
            Err(e) => {
                log_line(format_args!("client memory not read, kept as it is on disk: {e}"));
                return false;
            }
        }
        let dirty = !events.is_empty();
        for (i, zone, ev) in events {
            self.records[*i].apply(zone, *ev);
        }
        self.unread = None;
        if dirty {
            self.save();
        }
        true
    }

    pub fn rank(&self, is_lucia: bool, zone: &str) -> ClientRank {
        self.records[usize::from(is_lucia)].at(zone).rank()
    }

    /// Of all the districts.
    pub fn best_rank(&self, is_lucia: bool) -> ClientRank {
        self.records[usize::from(is_lucia)].best_rank()
    }

    /// Records the event and saves at once (a handful of writes per encounter, never per frame).
    pub fn record(&mut self, is_lucia: bool, zone: &str, ev: ClientEvent) {
        let i = usize::from(is_lucia);
        self.read_if_needed();
        self.records[i].apply(zone, ev);
        if let Some(events) = &mut self.unread {
            events.push((i, zone.to_string(), ev));
        }
        let r = self.records[i].at(zone);
        log_line(format_args!("client memory: {ev:?} in {zone} -> {r:?} ({:?})", r.rank()));
        self.save();
    }

    pub fn tick(&mut self, is_lucia: bool, dt: f32) {
        let i = usize::from(is_lucia);
        self.forgive_clock[i] += dt.max(0.0);
        if self.forgive_clock[i] >= FORGIVE_SECS {
            self.forgive_clock[i] = 0.0;
            if !self.read_if_needed() {
                return;
            }
            if self.records[i].forgive() {
                self.save();
            }
        }
    }

    fn save(&self) {
        if self.unread.is_some() {
            return;
        }
        let text = render(&self.records);
        #[cfg(not(test))]
        if let Some(w) = &self.writer
            && w.send(text.clone()).is_ok()
        {
            return;
        }
        write_snapshot(&self.path, &text);
    }
}

