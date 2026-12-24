//! The play queue: what plays now, what plays next, shuffle, repeat, stations and autoplay.
//!
//! [`Queue`] is the list and its rules. [`Player`] drives it: with the engine as the output it opens, plays and preloads the
//! tracks itself; with the client as the output it only keeps the list and the client plays. Everything that touches Apple or
//! the sound card is behind [`Backend`].

use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// "Previous" goes back only within this much of the start; later it restarts the track.
const RESTART_MS: i64 = 3000;
/// How long before the end the next track is loaded behind the one playing.
const LEAD_MS: i64 = 22_000;
/// A station or autoplay asks for more songs when this few are left.
const LOW: usize = 3;
/// Tracks in a row that may fail to load before the queue stops.
const MAX_FAILURES: u32 = 3;
/// The most entries the queue holds; played ones are dropped first.
pub const MAX_ENTRIES: usize = 3000;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Repeat {
    #[default]
    Off,
    One,
    All,
}

impl Repeat {
    pub fn parse(s: &str) -> Option<Repeat> {
        match s {
            "off" => Some(Repeat::Off),
            "one" => Some(Repeat::One),
            "all" => Some(Repeat::All),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Repeat::Off => "off",
            Repeat::One => "one",
            Repeat::All => "all",
        }
    }
}

struct Entry {
    /// Stable for as long as the entry is queued.
    uid: u64,
    /// The position in the list as it was given, which turning shuffle off goes back to.
    seq: u64,
    item: Value,
}

/// The id to open for a queued item: a library song plays by its catalog id.
pub fn asset_id(item: &Value) -> &str {
    ["assetId", "catalogId", "id"]
        .iter()
        .find_map(|k| item[*k].as_str().filter(|s| !s.is_empty()))
        .unwrap_or("")
}

fn is_song(item: &Value) -> bool {
    item["kind"].as_str().is_none_or(|k| k.contains("song"))
}

/// The entries in the order they play, and where in them playback is.
#[derive(Default)]
pub struct Queue {
    entries: Vec<Entry>,
    cursor: usize,
    next_uid: u64,
    pub shuffle: bool,
    pub repeat: Repeat,
}

fn shuffle_slice(v: &mut [Entry], rand: &mut dyn FnMut() -> u64) {
    for i in (1..v.len()).rev() {
        v.swap(i, (rand() % (i as u64 + 1)) as usize);
    }
}

impl Queue {
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn index(&self) -> usize {
        self.cursor
    }

    pub fn current(&self) -> Option<&Value> {
        self.entries.get(self.cursor).map(|e| &e.item)
    }

    fn current_uid(&self) -> Option<u64> {
        self.entries.get(self.cursor).map(|e| e.uid)
    }

    pub fn items(&self) -> Vec<Value> {
        self.entries.iter().map(|e| e.item.clone()).collect()
    }

    fn entry(&mut self, seq: u64, item: Value) -> Entry {
        self.next_uid += 1;
        Entry {
            uid: self.next_uid,
            seq,
            item,
        }
    }

    /// Replaces the list and starts at `start`. Under shuffle the chosen item plays first.
    pub fn set(&mut self, items: Vec<Value>, start: usize, rand: &mut dyn FnMut() -> u64) {
        self.entries.clear();
        self.cursor = 0;
        for (n, item) in items.into_iter().take(MAX_ENTRIES).enumerate() {
            let e = self.entry(n as u64, item);
            self.entries.push(e);
        }
        let start = start.min(self.entries.len().saturating_sub(1));
        if self.shuffle && !self.entries.is_empty() {
            self.entries.swap(0, start);
            shuffle_slice(&mut self.entries[1..], rand);
        } else {
            self.cursor = start;
        }
    }

    /// Adds items behind the current one (`next`) or at the end.
    pub fn add(&mut self, items: Vec<Value>, next: bool) {
        let room = MAX_ENTRIES.saturating_sub(self.entries.len());
        let items: Vec<Value> = items.into_iter().take(room).collect();
        if items.is_empty() {
            return;
        }
        let at = if next && !self.entries.is_empty() {
            self.cursor + 1
        } else {
            self.entries.len()
        };
        let first_seq = if next && !self.entries.is_empty() {
            let after = self.entries[self.cursor].seq;
            for e in self.entries.iter_mut().filter(|e| e.seq > after) {
                e.seq += items.len() as u64;
            }
            after + 1
        } else {
            self.entries.iter().map(|e| e.seq + 1).max().unwrap_or(0)
        };
        for (n, item) in items.into_iter().enumerate() {
            let e = self.entry(first_seq + n as u64, item);
            self.entries.insert(at + n, e);
        }
    }

    /// Takes out the entry at `index`. When it is the current one, the one after it becomes current.
    pub fn remove(&mut self, index: usize) -> bool {
        if index >= self.entries.len() {
            return false;
        }
        self.entries.remove(index);
        if index < self.cursor {
            self.cursor -= 1;
        }
        self.cursor = self.cursor.min(self.entries.len().saturating_sub(1));
        true
    }

    pub fn move_entry(&mut self, from: usize, to: usize) -> bool {
        if from >= self.entries.len() || to >= self.entries.len() {
            return false;
        }
        let current = self.current_uid();
        let e = self.entries.remove(from);
        self.entries.insert(to, e);
        self.cursor = self.entries.iter().position(|e| Some(e.uid) == current).unwrap_or(0);
        if !self.shuffle {
            for (n, e) in self.entries.iter_mut().enumerate() {
                e.seq = n as u64;
            }
        }
        true
    }

    pub fn jump(&mut self, index: usize) -> bool {
        if index >= self.entries.len() {
            return false;
        }
        self.cursor = index;
        true
    }

    pub fn set_shuffle(&mut self, on: bool, rand: &mut dyn FnMut() -> u64) {
        if on == self.shuffle {
            return;
        }
        self.shuffle = on;
        if self.entries.is_empty() {
            return;
        }
        if on {
            // What was played stays; only what is still to come is mixed.
            shuffle_slice(&mut self.entries[self.cursor + 1..], rand);
        } else {
            let current = self.current_uid();
            self.entries.sort_by_key(|e| e.seq);
            self.cursor = self.entries.iter().position(|e| Some(e.uid) == current).unwrap_or(0);
        }
    }

    /// The entry that follows by itself, when that is already decided (a new shuffle round is not).
    fn upcoming(&self) -> Option<usize> {
        match self.repeat {
            _ if self.entries.is_empty() => None,
            Repeat::One => Some(self.cursor),
            _ if self.cursor + 1 < self.entries.len() => Some(self.cursor + 1),
            Repeat::All if !self.shuffle => Some(0),
            _ => None,
        }
    }

    /// Goes on. `ended` is a track that played out (repeat-one plays it again); a skip always moves. False at the end.
    pub fn advance(&mut self, ended: bool, rand: &mut dyn FnMut() -> u64) -> bool {
        if self.entries.is_empty() {
            return false;
        }
        if ended && self.repeat == Repeat::One {
            return true;
        }
        if self.cursor + 1 < self.entries.len() {
            self.cursor += 1;
        } else if self.repeat != Repeat::Off {
            if self.shuffle {
                shuffle_slice(&mut self.entries, rand);
            }
            self.cursor = 0;
        } else {
            return false;
        }
        true
    }

    /// "Previous": true when it moved to another entry, false when the current one is to restart.
    pub fn back(&mut self, pos_ms: i64) -> bool {
        if pos_ms > RESTART_MS || self.entries.len() < 2 {
            return false;
        }
        if self.cursor > 0 {
            self.cursor -= 1;
        } else if self.repeat == Repeat::All {
            self.cursor = self.entries.len() - 1;
        } else {
            return false;
        }
        true
    }

    /// Drops played entries so that at most `keep` of them stay.
    fn trim_played(&mut self, keep: usize) {
        let drop = self.cursor.saturating_sub(keep);
        self.entries.drain(..drop);
        self.cursor -= drop;
    }
}

/// What the player reports.
pub struct Status {
    pub session: String,
    pub pos_ms: i64,
    pub length_ms: i64,
    pub ended: bool,
    pub failed: bool,
}

/// The engine as the queue sees it.
pub trait Backend: Send + Sync {
    /// Opens a playback session for a track.
    fn open(&self, asset_id: &str) -> Result<String, String>;
    /// Plays a session now, or (`queue_next`, with a crossfade length) holds it behind the one playing.
    fn load(&self, session: &str, queue_next: Option<u32>) -> Result<(), String>;
    fn release(&self, session: &str);
    fn stop(&self);
    fn seek(&self, session: &str, pos_ms: i64);
    fn status(&self) -> Option<Status>;
    /// The next songs of a station.
    fn station(&self, id: &str) -> Result<Vec<Value>, String>;
    fn changed(&self, state: &Value);
    fn random(&self) -> u64;
}

#[derive(Default)]
struct State {
    queue: Queue,
    /// The engine plays; otherwise the client does.
    engine: bool,
    autoplay: bool,
    station: Option<String>,
    crossfade_ms: u32,
    /// The session on the player.
    session: Option<String>,
    /// The session held behind it, and the entry it was opened for.
    held: Option<(String, u64)>,
    /// The entry that was refused as a held track: not asked for again.
    refused: Option<u64>,
    failures: u32,
    error: Option<String>,
    /// When a station last gave nothing, so it is not asked on every tick.
    dry: Option<Instant>,
}

/// The queue with whatever plays it. Every change goes through `ops`, so a skip and the end of a track cannot cross.
pub struct Player<B: Backend> {
    pub backend: B,
    state: Mutex<State>,
    ops: Mutex<()>,
}

/// What to set the queue to.
pub struct Load {
    pub items: Vec<Value>,
    pub start: usize,
    pub station: Option<String>,
    pub engine: bool,
}

/// Changes to the playback modes; `None` leaves one as it is.
#[derive(Default)]
pub struct Modes {
    pub shuffle: Option<bool>,
    pub repeat: Option<Repeat>,
    pub autoplay: Option<bool>,
    pub crossfade_ms: Option<u32>,
}

/// Two tracks that follow each other on one album play gapless, whatever the crossfade setting.
fn same_album_run(a: &Value, b: &Value) -> bool {
    let track = |v: &Value| Some((v["track"][0].as_i64()?, v["track"][1].as_i64()?));
    a["album"].is_string()
        && a["album"] == b["album"]
        && matches!((track(a), track(b)), (Some((d, t)), Some((e, u))) if d == e && u == t + 1)
}

impl<B: Backend> Player<B> {
    pub fn new(backend: B) -> Player<B> {
        Player {
            backend,
            state: Mutex::default(),
            ops: Mutex::default(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn serial(&self) -> MutexGuard<'_, ()> {
        self.ops.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn view(s: &State, items: bool) -> Value {
        let mut v = json!({
            "length": s.queue.len(), "index": s.queue.index(), "current": s.queue.current(),
            "assetId": s.queue.current().map(asset_id),
            "shuffle": s.queue.shuffle, "repeat": s.queue.repeat.name(), "autoplay": s.autoplay,
            "crossfadeMs": s.crossfade_ms, "station": s.station,
            "output": if s.engine { "engine" } else { "client" },
            "sessionId": s.session, "error": s.error,
        });
        if items {
            v["items"] = json!(s.queue.items());
        }
        v
    }

    /// The queue's state without its entries.
    pub fn summary(&self) -> Value {
        Self::view(&self.lock(), false)
    }

    /// The whole queue.
    pub fn snapshot(&self) -> Value {
        Self::view(&self.lock(), true)
    }

    fn announce(&self) -> Value {
        let s = self.lock();
        let small = Self::view(&s, false);
        let full = Self::view(&s, true);
        drop(s);
        self.backend.changed(&small);
        full
    }

    /// Releases the sessions the queue opened and, when it was the one playing, stops the player.
    fn drop_sessions(&self) {
        let (session, held) = {
            let mut s = self.lock();
            (s.session.take(), s.held.take())
        };
        let playing = self.backend.status().map(|st| st.session);
        if playing.is_some() && (playing == session || playing == held.as_ref().map(|h| h.0.clone())) {
            self.backend.stop();
        }
        for id in session.into_iter().chain(held.map(|h| h.0)) {
            self.backend.release(&id);
        }
    }

    /// Plays the current entry on the engine, moving past entries that cannot be played.
    fn play_current(&self) {
        loop {
            let (engine, item, old, held) = {
                let mut s = self.lock();
                s.refused = None;
                (s.engine, s.queue.current().cloned(), s.session.take(), s.held.take())
            };
            if let Some(id) = held.map(|h| h.0) {
                self.backend.release(&id);
            }
            let Some(item) = item.filter(|_| engine) else {
                if let Some(id) = old {
                    self.backend.stop();
                    self.backend.release(&id);
                }
                return;
            };
            // The engine's player cannot show a video.
            let result = if is_song(&item) {
                self.backend.open(asset_id(&item)).and_then(|id| {
                    self.backend
                        .load(&id, None)
                        .map(|()| id.clone())
                        .inspect_err(|_| self.backend.release(&id))
                })
            } else {
                Err("the engine plays songs only; use the client output for videos".to_owned())
            };
            if let Some(id) = &old {
                if result.is_err() {
                    self.backend.stop();
                }
                self.backend.release(id);
            }
            let rand = &mut || self.backend.random();
            let mut s = self.lock();
            match result {
                Ok(id) => {
                    s.session = Some(id);
                    s.failures = 0;
                    s.error = None;
                    return;
                }
                Err(e) => {
                    s.error = Some(e);
                    s.failures += 1;
                    if s.failures >= MAX_FAILURES || !s.queue.advance(false, rand) {
                        s.failures = 0;
                        return;
                    }
                }
            }
        }
    }

    /// Asks a station (or, with autoplay, the station of the last song) for more when the queue runs low.
    fn refill(&self) {
        let station = {
            let mut s = self.lock();
            let low = s.queue.len().saturating_sub(s.queue.index() + 1) < LOW;
            if !low || s.dry.is_some_and(|t| t.elapsed() < Duration::from_secs(30)) {
                return;
            }
            if s.station.is_none() && s.autoplay && s.queue.repeat == Repeat::Off {
                s.station = s
                    .queue
                    .entries
                    .last()
                    .filter(|e| is_song(&e.item))
                    .map(|e| asset_id(&e.item))
                    .filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
                    .map(|id| format!("ra.{id}"));
            }
            match &s.station {
                Some(id) => id.clone(),
                None => return,
            }
        };
        let got = self.backend.station(&station);
        let mut s = self.lock();
        let recent: Vec<String> = s
            .queue
            .entries
            .iter()
            .rev()
            .take(20)
            .map(|e| asset_id(&e.item).to_owned())
            .collect();
        let new: Vec<Value> = match got {
            Ok(items) => items
                .into_iter()
                .filter(|i| !recent.iter().any(|r| r == asset_id(i)))
                .collect(),
            Err(e) => {
                s.error = Some(e);
                Vec::new()
            }
        };
        if new.is_empty() {
            s.dry = Some(Instant::now());
            return;
        }
        s.dry = None;
        s.queue.trim_played(100);
        s.queue.add(new, false);
    }

    /// Replaces the queue and starts it.
    pub fn set(&self, load: Load, modes: Modes) -> Value {
        let _op = self.serial();
        self.drop_sessions();
        {
            let mut s = self.lock();
            Self::apply(&mut s, modes, &mut || self.backend.random());
            s.engine = load.engine;
            s.station = load.station;
            s.error = None;
            s.dry = None;
            s.failures = 0;
            s.queue.set(load.items, load.start, &mut || self.backend.random());
        }
        self.refill();
        self.play_current();
        self.announce()
    }

    pub fn add(&self, items: Vec<Value>, next: bool) -> Value {
        let _op = self.serial();
        let was_empty = self.lock().queue.is_empty();
        self.lock().queue.add(items, next);
        if was_empty {
            self.play_current();
        }
        self.announce()
    }

    pub fn remove(&self, index: usize) -> Option<Value> {
        let _op = self.serial();
        let current = {
            let mut s = self.lock();
            let current = index == s.queue.index();
            if !s.queue.remove(index) {
                return None;
            }
            current
        };
        if current {
            self.play_current();
        }
        Some(self.announce())
    }

    pub fn move_entry(&self, from: usize, to: usize) -> Option<Value> {
        let _op = self.serial();
        if !self.lock().queue.move_entry(from, to) {
            return None;
        }
        Some(self.announce())
    }

    /// `ended`: the client's track played out. Without it this is the skip button.
    pub fn next(&self, ended: bool) -> Value {
        let _op = self.serial();
        self.refill();
        let moved = self.lock().queue.advance(ended, &mut || self.backend.random());
        if moved {
            self.play_current();
            self.refill();
        }
        let mut v = self.announce();
        v["atEnd"] = json!(!moved);
        v
    }

    /// `pos_ms`: where the client is in the track; with the engine playing, its own position is used.
    pub fn previous(&self, pos_ms: Option<i64>) -> Value {
        let _op = self.serial();
        let status = self.backend.status();
        let (session, engine) = {
            let s = self.lock();
            (s.session.clone(), s.engine)
        };
        let own = status.filter(|st| Some(&st.session) == session.as_ref());
        let pos = if engine {
            own.as_ref().map_or(0, |st| st.pos_ms)
        } else {
            pos_ms.unwrap_or(0)
        };
        let moved = self.lock().queue.back(pos);
        if moved || (engine && own.is_none()) {
            self.play_current();
        } else if let (true, Some(id)) = (engine, &session) {
            self.backend.seek(id, 0);
        }
        let mut v = self.announce();
        v["restart"] = json!(!moved);
        v
    }

    pub fn jump(&self, index: usize) -> Option<Value> {
        let _op = self.serial();
        if !self.lock().queue.jump(index) {
            return None;
        }
        self.play_current();
        self.refill();
        Some(self.announce())
    }

    fn apply(s: &mut State, m: Modes, rand: &mut dyn FnMut() -> u64) {
        if let Some(on) = m.shuffle {
            s.queue.set_shuffle(on, rand);
        }
        if let Some(r) = m.repeat {
            s.queue.repeat = r;
        }
        if let Some(a) = m.autoplay {
            // A station that only autoplay started ends with it.
            if !a && s.autoplay {
                s.station = None;
            }
            s.autoplay = a;
        }
        if let Some(ms) = m.crossfade_ms {
            s.crossfade_ms = ms.min(12_000);
        }
    }

    pub fn modes(&self, modes: Modes) -> Value {
        let _op = self.serial();
        Self::apply(&mut self.lock(), modes, &mut || self.backend.random());
        self.refill();
        self.announce()
    }

    pub fn clear(&self) -> Value {
        let _op = self.serial();
        self.drop_sessions();
        {
            let mut s = self.lock();
            s.queue.set(Vec::new(), 0, &mut || 0);
            s.station = None;
            s.error = None;
        }
        self.announce()
    }

    /// Looks at the engine's player: takes note of a gapless hand-over, goes on at the end, loads the next track ahead.
    pub fn tick(&self) {
        let _op = self.serial();
        let Some(status) = self.backend.status() else { return };
        let (session, held) = {
            let s = self.lock();
            if !s.engine {
                return;
            }
            (s.session.clone(), s.held.clone())
        };
        // The player moved on to the track held behind the last one.
        if let Some((id, uid)) = &held
            && *id == status.session
        {
            let expected = {
                let mut s = self.lock();
                let next = s.queue.upcoming();
                let ok = next.is_some_and(|n| s.queue.entries[n].uid == *uid);
                if let (true, Some(n)) = (ok, next) {
                    s.queue.cursor = n;
                    s.held = None;
                    s.refused = None;
                    s.session = Some(id.clone());
                }
                ok
            };
            if expected {
                if let Some(old) = session.filter(|old| old != id) {
                    self.backend.release(&old);
                }
                self.refill();
            } else {
                // The queue changed after the track was handed over: play what is due now.
                let moved = self.lock().queue.advance(true, &mut || self.backend.random());
                if moved {
                    self.play_current();
                } else {
                    self.drop_sessions();
                }
            }
            self.announce();
            return;
        }
        // Something else has the player: leave it alone.
        if session.as_deref() != Some(status.session.as_str()) {
            return;
        }
        if status.failed || (status.ended && held.is_none()) {
            self.refill();
            let moved = self.lock().queue.advance(!status.failed, &mut || self.backend.random());
            if moved {
                self.play_current();
            } else if let Some(id) = self.lock().session.take() {
                self.backend.release(&id);
            }
            self.announce();
            return;
        }
        if held.is_some() || status.length_ms <= 0 || status.pos_ms < 1500 {
            return;
        }
        self.preload(&status);
    }

    fn preload(&self, status: &Status) {
        let (item, uid, fade) = {
            let s = self.lock();
            let lead = LEAD_MS.max(i64::from(s.crossfade_ms) + 12_000);
            let Some(n) = s.queue.upcoming().filter(|_| status.length_ms - status.pos_ms <= lead) else {
                return;
            };
            let e = &s.queue.entries[n];
            if s.queue.repeat == Repeat::One || !is_song(&e.item) || s.refused == Some(e.uid) {
                return;
            }
            let gapless = s.queue.current().is_some_and(|c| same_album_run(c, &e.item));
            (e.item.clone(), e.uid, if gapless { 0 } else { s.crossfade_ms })
        };
        let opened = self.backend.open(asset_id(&item)).and_then(|id| {
            self.backend
                .load(&id, Some(fade))
                .map(|()| id.clone())
                .inspect_err(|_| self.backend.release(&id))
        });
        let mut s = self.lock();
        match opened {
            Ok(id) => s.held = Some((id, uid)),
            // It plays the ordinary way at the end.
            Err(_) => s.refused = Some(uid),
        }
    }
}

#[cfg(test)]
#[path = "queue_tests.rs"]
mod tests;
