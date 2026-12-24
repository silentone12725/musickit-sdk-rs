use std::sync::atomic::{AtomicU64, Ordering};

use super::*;

#[derive(Default)]
#[allow(clippy::type_complexity)]
struct Fake {
    log: Mutex<Vec<String>>,
    status: Mutex<Option<(String, i64, i64, bool, bool)>>,
    opened: AtomicU64,
    bad: Mutex<Vec<String>>,
    refuse_hold: std::sync::atomic::AtomicBool,
    station: Mutex<Vec<Value>>,
}

impl Fake {
    fn took(&self) -> Vec<String> {
        std::mem::take(&mut *self.log.lock().unwrap())
    }

    fn note(&self, s: String) {
        self.log.lock().unwrap().push(s);
    }

    fn at(&self, session: &str, pos: i64, ended: bool) {
        *self.status.lock().unwrap() = Some((session.to_owned(), pos, 200_000, ended, false));
    }
}

impl Backend for Fake {
    fn open(&self, asset: &str) -> Result<String, String> {
        if self.bad.lock().unwrap().iter().any(|b| b == asset) {
            return Err(format!("{asset} unavailable"));
        }
        let n = self.opened.fetch_add(1, Ordering::SeqCst);
        Ok(format!("s{n}-{asset}"))
    }
    fn load(&self, session: &str, queue_next: Option<u32>) -> Result<(), String> {
        if let Some(fade) = queue_next {
            if self.refuse_hold.load(Ordering::SeqCst) {
                return Err("cannot queue".into());
            }
            self.note(format!("hold {session} {fade}"));
        } else {
            self.note(format!("play {session}"));
            self.at(session, 0, false);
        }
        Ok(())
    }
    fn release(&self, session: &str) {
        self.note(format!("release {session}"));
    }
    fn stop(&self) {
        self.note("stop".into());
        *self.status.lock().unwrap() = None;
    }
    fn seek(&self, session: &str, pos_ms: i64) {
        self.note(format!("seek {session} {pos_ms}"));
    }
    fn status(&self) -> Option<Status> {
        let s = self.status.lock().unwrap().clone()?;
        Some(Status {
            session: s.0,
            pos_ms: s.1,
            length_ms: s.2,
            ended: s.3,
            failed: s.4,
        })
    }
    fn station(&self, id: &str) -> Result<Vec<Value>, String> {
        self.note(format!("station {id}"));
        Ok(self.station.lock().unwrap().clone())
    }
    fn changed(&self, _: &Value) {}
    fn random(&self) -> u64 {
        7
    }
}

fn songs(ids: &[&str]) -> Vec<Value> {
    ids.iter().map(|i| json!({ "id": i, "kind": "songs" })).collect()
}

fn ids(q: &Queue) -> Vec<String> {
    q.items().iter().map(|i| asset_id(i).to_owned()).collect()
}

fn queue(list: &[&str], start: usize) -> Queue {
    let mut q = Queue::default();
    q.set(songs(list), start, &mut || 0);
    q
}

#[test]
fn a_library_song_plays_by_its_catalog_id() {
    assert_eq!(asset_id(&json!({"id": "i.abc", "catalogId": "12"})), "12");
    assert_eq!(asset_id(&json!({"id": "i.abc", "catalogId": ""})), "i.abc");
    assert_eq!(asset_id(&json!({})), "");
}

#[test]
fn next_stops_at_the_end_unless_repeating() {
    let mut q = queue(&["1", "2"], 0);
    let r = &mut || 0;
    assert!(q.advance(false, r));
    assert!(!q.advance(false, r));
    assert_eq!(q.index(), 1);
    q.repeat = Repeat::All;
    assert!(q.advance(true, r));
    assert_eq!(q.index(), 0);
    q.repeat = Repeat::One;
    assert!(q.advance(true, r));
    assert_eq!(q.index(), 0, "a finished track repeats");
    assert!(q.advance(false, r));
    assert_eq!(q.index(), 1, "a skip moves on");
    assert!(!Queue::default().advance(false, r));
}

#[test]
fn previous_restarts_after_three_seconds() {
    let mut q = queue(&["1", "2"], 1);
    assert!(!q.back(3001));
    assert!(q.back(3000));
    assert_eq!(q.index(), 0);
    assert!(!q.back(0), "nothing before the first");
    q.repeat = Repeat::All;
    assert!(q.back(0));
    assert_eq!(q.index(), 1);
}

#[test]
fn shuffle_keeps_the_chosen_song_first_and_every_song_once_and_turns_off_again() {
    let list = ["1", "2", "3", "4", "5"];
    let mut q = Queue {
        shuffle: true,
        ..Queue::default()
    };
    let mut n = 3;
    let r = &mut move || {
        n = n * 31 + 7;
        n
    };
    q.set(songs(&list), 2, r);
    assert_eq!((q.index(), ids(&q)[0].as_str()), (0, "3"));
    let mut all = ids(&q);
    all.sort();
    assert_eq!(all, list);
    q.advance(false, r);
    let playing = asset_id(q.current().unwrap()).to_owned();
    q.set_shuffle(false, r);
    assert_eq!(ids(&q), list);
    assert_eq!(asset_id(q.current().unwrap()), playing);
    q.set_shuffle(true, r);
    assert_eq!(asset_id(q.current().unwrap()), playing, "turning it on keeps the song");
}

#[test]
fn entries_are_added_moved_and_removed_around_the_current_one() {
    let mut q = queue(&["1", "2", "3"], 1);
    q.add(songs(&["a", "b"]), true);
    q.add(songs(&["z"]), false);
    assert_eq!(ids(&q), ["1", "2", "a", "b", "3", "z"]);
    assert!(q.remove(0));
    assert_eq!(asset_id(q.current().unwrap()), "2");
    assert!(q.move_entry(0, 4));
    assert_eq!(
        asset_id(q.current().unwrap()),
        "2",
        "the song playing moves with the cursor"
    );
    assert!(!q.remove(9) && !q.move_entry(9, 0) && !q.jump(9));
    q.set_shuffle(true, &mut || 1);
    q.set_shuffle(false, &mut || 1);
    assert_eq!(
        ids(&q),
        ["a", "b", "3", "z", "2"],
        "a move without shuffle is the new list order"
    );
    let mut q = queue(&["1"], 0);
    q.remove(0);
    assert!(q.current().is_none() && q.is_empty());
}

fn playing(list: &[&str]) -> Player<Fake> {
    let p = Player::new(Fake::default());
    p.set(
        Load {
            items: songs(list),
            start: 0,
            station: None,
            engine: true,
        },
        Modes::default(),
    );
    p
}

#[test]
fn the_engine_loads_the_next_song_near_the_end_and_adopts_it() {
    let p = playing(&["1", "2", "3"]);
    assert_eq!(p.backend.took(), ["play s0-1"]);
    p.backend.at("s0-1", 100_000, false);
    p.tick();
    assert!(p.backend.took().is_empty(), "too early");
    p.backend.at("s0-1", 185_000, false);
    p.tick();
    p.tick();
    assert_eq!(p.backend.took(), ["hold s1-2 0"], "once");
    p.backend.at("s1-2", 500, false);
    p.tick();
    assert_eq!(p.backend.took(), ["release s0-1"]);
    assert_eq!(p.snapshot()["index"], 1);
    assert_eq!(p.snapshot()["sessionId"], "s1-2");
}

#[test]
fn a_song_that_ends_with_nothing_held_is_followed_and_the_last_one_ends() {
    let p = playing(&["1", "2"]);
    p.backend.refuse_hold.store(true, Ordering::SeqCst);
    p.backend.at("s0-1", 190_000, false);
    p.tick();
    p.tick();
    assert_eq!(
        p.backend.took(),
        ["play s0-1", "release s1-2"],
        "a refused hold is not retried"
    );
    p.backend.at("s0-1", 200_000, true);
    p.tick();
    assert_eq!(p.backend.took(), ["play s2-2", "release s0-1"]);
    p.backend.at("s2-2", 200_000, true);
    p.tick();
    assert_eq!(p.backend.took(), ["release s2-2"]);
    assert!(p.snapshot()["sessionId"].is_null());
}

#[test]
fn a_queue_changed_after_the_hand_over_still_plays_what_is_due() {
    let p = playing(&["1", "2", "3"]);
    p.backend.at("s0-1", 190_000, false);
    p.tick();
    p.remove(1);
    p.backend.took();
    p.backend.at("s1-2", 100, false);
    p.tick();
    assert_eq!(p.backend.took()[..2], ["release s1-2", "play s2-3"]);
    assert_eq!(p.snapshot()["current"]["id"], "3");
}

#[test]
fn a_skip_releases_what_was_held_and_previous_restarts_or_goes_back() {
    let p = playing(&["1", "2", "3"]);
    p.backend.at("s0-1", 190_000, false);
    p.tick();
    p.backend.took();
    p.next(false);
    assert_eq!(p.backend.took(), ["release s1-2", "play s2-2", "release s0-1"]);
    p.backend.at("s2-2", 5_000, false);
    assert_eq!(p.previous(None)["restart"], true);
    assert_eq!(p.backend.took(), ["seek s2-2 0"]);
    p.backend.at("s2-2", 1_000, false);
    assert_eq!(p.previous(None)["index"], 0);
}

#[test]
fn songs_that_cannot_be_played_are_passed_over_but_not_forever() {
    let p = Player::new(Fake::default());
    *p.backend.bad.lock().unwrap() = vec!["1".into(), "2".into(), "3".into(), "4".into()];
    let v = p.set(
        Load {
            items: songs(&["1", "5"]),
            start: 0,
            station: None,
            engine: true,
        },
        Modes::default(),
    );
    assert_eq!((v["index"].as_u64(), v["error"].is_null()), (Some(1), true));
    let v = p.set(
        Load {
            items: songs(&["1", "2", "3", "4"]),
            start: 0,
            station: None,
            engine: true,
        },
        Modes::default(),
    );
    assert_eq!(v["index"], 2, "gives up after three");
    assert_eq!(v["error"], "3 unavailable");
}

#[test]
fn a_video_is_skipped_by_the_engine_and_kept_for_a_client() {
    let items = vec![
        json!({"id": "9", "kind": "music-videos"}),
        json!({"id": "1", "kind": "songs"}),
    ];
    let p = Player::new(Fake::default());
    let v = p.set(
        Load {
            items: items.clone(),
            start: 0,
            station: None,
            engine: true,
        },
        Modes::default(),
    );
    assert_eq!(v["index"], 1);
    p.backend.took();
    let v = p.set(
        Load {
            items,
            start: 0,
            station: None,
            engine: false,
        },
        Modes::default(),
    );
    assert_eq!((v["index"].as_u64(), v["assetId"].as_str()), (Some(0), Some("9")));
    assert_eq!(
        p.backend.took(),
        ["stop", "release s0-1"],
        "the client plays nothing on the engine"
    );
    assert_eq!(p.next(true)["atEnd"], false);
    assert_eq!(p.next(true)["atEnd"], true);
    p.tick();
    assert!(p.backend.took().is_empty());
}

#[test]
fn a_station_is_refilled_and_autoplay_starts_one_from_the_last_song() {
    let p = Player::new(Fake::default());
    *p.backend.station.lock().unwrap() = songs(&["10", "11", "12", "13"]);
    let load = Load {
        items: Vec::new(),
        start: 0,
        station: Some("ra.5".into()),
        engine: false,
    };
    assert_eq!(p.set(load, Modes::default())["length"], 4);
    assert_eq!(p.backend.took(), ["station ra.5"]);

    let p = Player::new(Fake::default());
    *p.backend.station.lock().unwrap() = songs(&["2", "20"]);
    p.set(
        Load {
            items: songs(&["1", "2"]),
            start: 0,
            station: None,
            engine: false,
        },
        Modes::default(),
    );
    assert!(p.backend.took().is_empty(), "no autoplay unless asked");
    let v = p.modes(Modes {
        autoplay: Some(true),
        ..Modes::default()
    });
    assert_eq!(
        (v["length"].as_u64(), v["station"].as_str()),
        (Some(3), Some("ra.2")),
        "no repeat of what is queued"
    );
    assert!(
        p.modes(Modes {
            autoplay: Some(false),
            ..Modes::default()
        })["station"]
            .is_null()
    );
}

#[test]
fn crossfade_is_left_out_between_the_tracks_of_an_album() {
    let track = |id: &str, n: i64| json!({"id": id, "kind": "songs", "album": "A", "track": [1, n]});
    let p = Player::new(Fake::default());
    let items = vec![track("1", 1), track("2", 2), track("3", 9)];
    p.set(
        Load {
            items,
            start: 0,
            station: None,
            engine: true,
        },
        Modes {
            crossfade_ms: Some(99_000),
            ..Modes::default()
        },
    );
    p.backend.at("s0-1", 190_000, false);
    p.tick();
    p.backend.at("s1-2", 190_000, false);
    p.tick();
    p.tick();
    let held: Vec<String> = p.backend.took().into_iter().filter(|l| l.starts_with("hold")).collect();
    assert_eq!(held, ["hold s1-2 0", "hold s2-3 12000"]);
}

#[test]
fn clearing_stops_only_what_the_queue_started() {
    let p = playing(&["1"]);
    p.backend.took();
    p.backend.at("someone-else", 0, false);
    p.tick();
    assert_eq!(p.clear()["length"], 0);
    assert_eq!(p.backend.took(), ["release s0-1"]);
}
