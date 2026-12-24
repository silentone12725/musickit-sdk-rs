//! OS integration and live progress: follows the queue and the player, publishes `player.progress`, keeps the desktop's
//! media controls up to date, shows notifications and scrobbles.

use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::queue::Queue;
use crate::app::{Handler, Request, Response};
use crate::engine::Engine;
use crate::nowplaying::{Event, Now, Tracker};
use crate::router::Mux;
use crate::scrobble::{LastFm, Track, lb_check, lb_submit};

const TICK: Duration = Duration::from_millis(500);

#[derive(Serialize, Deserialize, Clone)]
#[serde(default, rename_all = "camelCase")]
struct Settings {
    media_keys: bool,
    notifications: bool,
    listenbrainz_token: String,
    listenbrainz_user: String,
    lastfm_session: String,
    lastfm_user: String,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            media_keys: true,
            notifications: false,
            listenbrainz_token: String::new(),
            listenbrainz_user: String::new(),
            lastfm_session: String::new(),
            lastfm_user: String::new(),
        }
    }
}

fn settings_file() -> Option<PathBuf> {
    (!cfg!(test)).then(|| musickit_appdir::config().join("integrations.json"))
}

impl Settings {
    fn load() -> Settings {
        settings_file()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    /// Owner-only: it holds the scrobbling tokens.
    fn save(&self) {
        let Some(path) = settings_file() else { return };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        if let Ok(mut f) = o.open(path) {
            let _ = f.write_all(&serde_json::to_vec(self).unwrap_or_default());
        }
    }
}

/// What a client that plays for itself last reported, and when.
#[derive(Clone, Copy)]
struct Reported {
    pos_ms: i64,
    playing: bool,
    at: Instant,
}

struct Hub {
    queue: Queue,
    settings: Mutex<Settings>,
    reported: Mutex<Option<Reported>>,
}

/// The playing entry as the outside services want it.
fn track_of(item: &Value, length_ms: i64) -> Track {
    Track {
        name: item["name"].as_str().unwrap_or("").to_owned(),
        artist: item["subtitle"].as_str().unwrap_or("").to_owned(),
        album: item["album"].as_str().unwrap_or("").to_owned(),
        duration_s: if length_ms > 0 {
            length_ms
        } else {
            item["durationMs"].as_i64().unwrap_or(0)
        } / 1000,
    }
}

fn art_url(item: &Value) -> Option<String> {
    let url = item["artwork"]["url"].as_str()?;
    Some(url.replace("{w}", "512").replace("{h}", "512").replace("{f}", "jpg"))
}

/// The queue and the player, read together.
struct Look {
    now: Option<Now>,
    item: Value,
    state: Value,
    session: Option<String>,
    engine: bool,
    length_ms: i64,
    volume: f64,
}

impl Hub {
    fn lock(&self) -> MutexGuard<'_, Settings> {
        self.settings.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn reported(&self) -> MutexGuard<'_, Option<Reported>> {
        self.reported.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn look(&self, e: &Engine) -> Look {
        let state = self.queue.summary();
        let item = state["current"].clone();
        let engine = state["output"] == "engine";
        let session = state["sessionId"].as_str().map(str::to_owned);
        let player = e
            .direct
            .time()
            .filter(|t| engine && t["sessionId"].as_str() == session.as_deref());
        let (pos_ms, playing, length_ms) = match (&player, *self.reported()) {
            (Some(t), _) => (
                t["posMs"].as_i64().unwrap_or(0),
                t["state"] == "playing",
                t["lengthMs"].as_i64().unwrap_or(0),
            ),
            (None, Some(r)) if !engine => {
                let run = if r.playing {
                    r.at.elapsed().as_millis() as i64
                } else {
                    0
                };
                (r.pos_ms + run, r.playing, item["durationMs"].as_i64().unwrap_or(0))
            }
            _ => (0, false, item["durationMs"].as_i64().unwrap_or(0)),
        };
        let volume = player
            .as_ref()
            .and_then(|t| t["volume"].as_f64())
            .map_or(1.0, |v| v / 100.0);
        let id = crate::queue::asset_id(&item).to_owned();
        let now = (!id.is_empty()).then(|| Now {
            id,
            track: track_of(&item, length_ms),
            playing,
            pos_ms,
        });
        Look {
            now,
            item,
            state,
            session,
            engine,
            length_ms,
            volume,
        }
    }

    /// What the desktop's media controls asked for. A client that plays for itself is told; the engine does it here.
    #[cfg(target_os = "linux")]
    fn command(&self, e: &Arc<Engine>, look: &Look, cmd: &crate::desktop::mpris::Cmd) {
        use crate::desktop::mpris::Cmd;
        use crate::queue::{Modes, Repeat};
        let playing = look.now.as_ref().is_some_and(|n| n.playing);
        let pos = look.now.as_ref().map_or(0, |n| n.pos_ms);
        let engine_seek = |to: i64| {
            if let Some(id) = &look.session {
                crate::direct::seek(e, id, to.clamp(0, look.length_ms.max(0)));
            }
        };
        let tell = |command: &str, value: Value| {
            e.events
                .emit_live("remote.command", &json!({ "command": command, "value": value }));
        };
        match cmd {
            Cmd::Next => {
                self.queue.next(false);
                if !look.engine {
                    tell("next", Value::Null);
                }
            }
            Cmd::Previous => {
                self.queue.previous(Some(pos));
                if !look.engine {
                    tell("previous", Value::Null);
                }
            }
            Cmd::SetShuffle(on) => {
                self.queue.modes(Modes {
                    shuffle: Some(*on),
                    ..Modes::default()
                });
            }
            Cmd::SetLoop(mode) => {
                let repeat = match mode.as_str() {
                    "Track" => Repeat::One,
                    "Playlist" => Repeat::All,
                    _ => Repeat::Off,
                };
                self.queue.modes(Modes {
                    repeat: Some(repeat),
                    ..Modes::default()
                });
            }
            Cmd::Raise | Cmd::Quit => tell(if *cmd == Cmd::Raise { "raise" } else { "quit" }, Value::Null),
            Cmd::Play | Cmd::Pause | Cmd::PlayPause | Cmd::Stop if look.engine => {
                let pause = matches!(cmd, Cmd::Pause | Cmd::Stop) || *cmd == Cmd::PlayPause && playing;
                if *cmd == Cmd::Stop {
                    crate::direct::stop(e);
                } else if pause {
                    crate::direct::pause(e);
                } else {
                    crate::direct::resume(e);
                }
            }
            Cmd::Play => tell("play", Value::Null),
            Cmd::Pause => tell("pause", Value::Null),
            Cmd::PlayPause => tell("playPause", Value::Null),
            Cmd::Stop => tell("stop", Value::Null),
            Cmd::SeekBy(us) if look.engine => engine_seek(pos + us / 1000),
            Cmd::SetPosition(_, us) if look.engine => engine_seek(us / 1000),
            Cmd::SeekBy(us) => tell("seek", json!((pos + us / 1000).max(0))),
            Cmd::SetPosition(_, us) => tell("seek", json!(us / 1000)),
            Cmd::SetVolume(v) if look.engine => {
                crate::direct::volume(e, (v * 100.0).round() as i32);
            }
            Cmd::SetVolume(v) => tell("volume", json!(v)),
        }
    }

    #[cfg(target_os = "linux")]
    fn snapshot(look: &Look) -> crate::desktop::mpris::Snapshot {
        use crate::desktop::mpris::{Snapshot, track_path};
        let Some(n) = &look.now else { return Snapshot::default() };
        let index = look.state["index"].as_u64().unwrap_or(0);
        let repeating = look.state["repeat"] == "all";
        Snapshot {
            status: if n.playing { "Playing" } else { "Paused" },
            track_id: track_path(&n.id),
            title: n.track.name.clone(),
            artist: n.track.artist.clone(),
            album: n.track.album.clone(),
            art_url: art_url(&look.item),
            url: look.item["url"].as_str().map(str::to_owned),
            length_us: look.length_ms * 1000,
            pos_us: n.pos_ms * 1000,
            can_go_next: repeating || index + 1 < look.state["length"].as_u64().unwrap_or(0),
            can_go_previous: true,
            can_play: true,
            can_seek: look.length_ms > 0,
            volume: look.volume,
            shuffle: look.state["shuffle"] == true,
            loop_status: match look.state["repeat"].as_str() {
                Some("one") => "Track",
                Some("all") => "Playlist",
                _ => "None",
            },
        }
    }

    fn scrobble(&self, event: Event, lastfm: Option<&LastFm>) {
        let s = self.lock().clone();
        let lastfm = lastfm.cloned().filter(|_| !s.lastfm_session.is_empty());
        if lastfm.is_none() && s.listenbrainz_token.is_empty() {
            return;
        }
        std::thread::spawn(move || {
            let (track, at) = match event {
                Event::Started(t) => (t, None),
                Event::Scrobble(t, at) => (t, Some(at)),
            };
            if let Some(f) = lastfm {
                match at {
                    Some(at) => f.scrobble(&s.lastfm_session, &track, at),
                    None => f.now_playing(&s.lastfm_session, &track),
                }
            }
            if !s.listenbrainz_token.is_empty() {
                lb_submit(&s.listenbrainz_token, &track, at);
            }
        });
    }

    fn view(&self) -> Value {
        let s = self.lock();
        let user = |token: &str, name: &str| (!token.is_empty()).then(|| name.to_owned());
        json!({
            "mediaKeys": s.media_keys,
            "notifications": s.notifications,
            "available": cfg!(target_os = "linux"),
            "listenbrainz": { "user": user(&s.listenbrainz_token, &s.listenbrainz_user) },
            "lastfm": {
                "configured": LastFm::from_env().is_some(),
                "user": user(&s.lastfm_session, &s.lastfm_user),
            },
        })
    }
}

/// The thread that follows the player. It ends with the engine.
fn follow(w: Weak<Engine>, h: Weak<Hub>) {
    let spawned = std::thread::Builder::new().name("nowplaying".into()).spawn(move || {
        let lastfm = LastFm::from_env();
        let mut tracker = Tracker::default();
        let mut progress = Value::Null;
        #[cfg(target_os = "linux")]
        let mut mpris = None;
        #[cfg(target_os = "linux")]
        let (mut tried, mut notice) = (false, 0);
        loop {
            std::thread::sleep(TICK);
            let (Some(e), Some(h)) = (w.upgrade(), h.upgrade()) else {
                break;
            };
            if e.shutdown_ctx.err().is_some() {
                break;
            }
            let look = h.look(&e);
            let now = look.now.as_ref();
            let next = now.map_or(Value::Null, |n| {
                json!({
                    "assetId": n.id, "posMs": n.pos_ms, "lengthMs": look.length_ms, "playing": n.playing,
                    "sessionId": look.session, "index": look.state["index"],
                })
            });
            if look.engine && next != progress {
                e.events.emit_live("player.progress", &next);
                progress = next;
            }
            let unix = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs() as i64);
            for event in tracker.observe(now, Instant::now(), unix) {
                #[cfg(target_os = "linux")]
                if let Event::Started(t) = &event
                    && h.lock().notifications
                {
                    notice = crate::desktop::notify(notice, &t.name, &t.artist);
                }
                h.scrobble(event, lastfm.as_ref());
            }
            #[cfg(target_os = "linux")]
            {
                // Claimed once something plays, so an idle engine does not show up in the media controls.
                if !tried && now.is_some() && h.lock().media_keys {
                    tried = true;
                    mpris = crate::desktop::mpris::Mpris::start();
                }
                if let Some((player, commands)) = &mpris {
                    let on = h.lock().media_keys;
                    while let Ok(cmd) = commands.try_recv() {
                        if on {
                            h.command(&e, &look, &cmd);
                        }
                    }
                    player.publish(if on { Hub::snapshot(&look) } else { Default::default() });
                }
            }
        }
    });
    if let Err(err) = spawned {
        eprintln!("[desktop] integrations are off: {err}");
    }
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Req {
    media_keys: Option<bool>,
    notifications: Option<bool>,
    token: String,
    pos_ms: i64,
    playing: bool,
}

fn route(h: &Hub, r: &Request, name: &str) -> Response {
    let req: Req = if r.body.is_empty() {
        Req::default()
    } else {
        match (r.body.len() <= 4 << 10)
            .then(|| crate::jsonin::from_slice(&r.body).ok())
            .flatten()
        {
            Some(v) => v,
            None => return Response::error(400, "invalid request body"),
        }
    };
    let save = |change: &dyn Fn(&mut Settings)| {
        let mut s = h.lock();
        change(&mut s);
        s.save();
    };
    let lastfm =
        || LastFm::from_env().ok_or_else(|| Response::error(503, "set MUSICKIT_LASTFM_KEY and MUSICKIT_LASTFM_SECRET"));
    match name {
        "progress" => {
            *h.reported() = Some(Reported {
                pos_ms: req.pos_ms.max(0),
                playing: req.playing,
                at: Instant::now(),
            });
            return Response::new(204);
        }
        "put" => save(&|s| {
            s.media_keys = req.media_keys.unwrap_or(s.media_keys);
            s.notifications = req.notifications.unwrap_or(s.notifications);
        }),
        "lb-put" => match lb_check(req.token.trim()) {
            Ok(user) => save(&|s| {
                s.listenbrainz_token = req.token.trim().to_owned();
                s.listenbrainz_user.clone_from(&user);
            }),
            Err(m) => return Response::error(400, &m),
        },
        "lb-delete" => save(&|s| {
            s.listenbrainz_token.clear();
            s.listenbrainz_user.clear();
        }),
        "lastfm-start" => {
            return match lastfm().map(|f| f.begin()) {
                Ok(Ok((token, url))) => Response::json(200, &json!({ "token": token, "url": url })),
                Ok(Err(m)) => Response::error(502, &m),
                Err(resp) => resp,
            };
        }
        "lastfm-complete" => match lastfm().map(|f| f.finish(&req.token)) {
            Ok(Ok((session, user))) => save(&|s| {
                s.lastfm_session.clone_from(&session);
                s.lastfm_user.clone_from(&user);
            }),
            Ok(Err(m)) => return Response::error(409, &m),
            Err(resp) => return resp,
        },
        "lastfm-delete" => save(&|s| {
            s.lastfm_session.clear();
            s.lastfm_user.clear();
        }),
        _ => {}
    }
    Response::json(200, &h.view())
}

pub(crate) fn register(e: &Arc<Engine>, mux: &mut Mux<Handler>, queue: Queue) {
    let hub = Arc::new(Hub {
        queue,
        settings: Mutex::new(Settings::load()),
        reported: Mutex::new(None),
    });
    let routes = [
        ("POST /api/v1/queue/progress", "progress"),
        ("GET /api/v1/integrations", "get"),
        ("PUT /api/v1/integrations", "put"),
        ("PUT /api/v1/integrations/listenbrainz", "lb-put"),
        ("DELETE /api/v1/integrations/listenbrainz", "lb-delete"),
        ("POST /api/v1/integrations/lastfm/start", "lastfm-start"),
        ("POST /api/v1/integrations/lastfm/complete", "lastfm-complete"),
        ("DELETE /api/v1/integrations/lastfm", "lastfm-delete"),
    ];
    for (pattern, name) in routes {
        let h = hub.clone();
        let handler: Handler = Arc::new(move |r: Request| route(&h, &r, name));
        mux.handle(pattern, handler);
    }
    // Nothing is published to the desktop from a test.
    if !cfg!(test) {
        follow(Arc::downgrade(e), Arc::downgrade(&hub));
    }
}
