//! The play-queue routes, and the engine as the queue's [`Backend`].

use std::sync::{Arc, Weak};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::app::{Body, Handler, Request, Response};
use crate::engine::Engine;
use crate::queue::{Backend, Load, MAX_ENTRIES, Modes, Player, Repeat, Status};
use crate::router::Mux;

/// How often the engine's player is looked at.
const TICK: Duration = Duration::from_millis(400);

/// What an internal request to another route needs from the caller's.
#[derive(Clone, Default)]
struct Caller {
    headers: Vec<(String, String)>,
}

pub(crate) struct EngineBackend {
    engine: Weak<Engine>,
    /// The caller's headers (language) and the quality asked for.
    caller: std::sync::Mutex<(Caller, Value, String)>,
}

impl EngineBackend {
    fn engine(&self) -> Result<Arc<Engine>, String> {
        self.engine
            .upgrade()
            .ok_or_else(|| "the engine is shutting down".to_owned())
    }

    fn request(&self, method: &str, params: &[(&str, &str)], query: &str, body: Option<Value>) -> Request {
        let headers = self.caller.lock().unwrap_or_else(|e| e.into_inner()).0.headers.clone();
        Request {
            method: method.to_owned(),
            path: String::new(),
            raw_query: query.to_owned(),
            host: "127.0.0.1".to_owned(),
            headers,
            body: body.map(|b| b.to_string().into_bytes()).unwrap_or_default(),
            params: params.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect(),
            ctx: musickit_core::context::Context::background(),
        }
    }
}

/// A handler's JSON answer, or its error text.
fn answer(r: Response) -> Result<Value, String> {
    let body = match r.body {
        Body::Bytes(b) => b,
        _ => Vec::new(),
    };
    if r.status >= 300 {
        return Err(String::from_utf8_lossy(&body).trim().to_owned());
    }
    Ok(serde_json::from_slice(&body).unwrap_or(Value::Null))
}

impl Backend for EngineBackend {
    fn open(&self, asset_id: &str) -> Result<String, String> {
        let e = self.engine()?;
        let (caps, storefront) = {
            let c = self.caller.lock().unwrap_or_else(|e| e.into_inner());
            (c.1.clone(), c.2.clone())
        };
        let body = json!({"assetId": asset_id, "capabilities": caps, "storefront": storefront});
        let v = answer(super::playback::create(&e, &self.request("POST", &[], "", Some(body))))?;
        v["sessionId"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| "no session".to_owned())
    }

    fn load(&self, session: &str, queue_next: Option<u32>) -> Result<(), String> {
        let e = self.engine()?;
        let body = json!({
            "sessionId": session,
            "queueNext": queue_next.is_some(),
            "crossfadeMs": queue_next.unwrap_or(0),
        });
        answer(super::vlc::load(&e, &self.request("POST", &[], "", Some(body)))).map(|_| ())
    }

    fn release(&self, session: &str) {
        if let Ok(e) = self.engine() {
            super::playback::delete(&e, &self.request("DELETE", &[("id", session)], "", None));
        }
    }

    fn stop(&self) {
        if let Ok(e) = self.engine() {
            crate::direct::stop(&e);
        }
    }

    fn seek(&self, session: &str, pos_ms: i64) {
        if let Ok(e) = self.engine() {
            crate::direct::seek(&e, session, pos_ms);
        }
    }

    fn status(&self) -> Option<Status> {
        let v = self.engine.upgrade()?.direct.time()?;
        Some(Status {
            session: v["sessionId"].as_str()?.to_owned(),
            pos_ms: v["posMs"].as_i64().unwrap_or(0),
            length_ms: v["lengthMs"].as_i64().unwrap_or(0),
            ended: v["eof"].as_bool().unwrap_or(false),
            failed: v["state"] == "error",
        })
    }

    fn station(&self, id: &str) -> Result<Vec<Value>, String> {
        let e = self.engine()?;
        let v = answer(super::account::station_next(
            &e,
            &self.request("POST", &[("id", id)], "", None),
        ))?;
        Ok(v["items"].as_array().cloned().unwrap_or_default())
    }

    fn changed(&self, state: &Value) {
        if let Ok(e) = self.engine() {
            e.events.emit("queue.changed", state);
        }
    }

    fn random(&self) -> u64 {
        getrandom::u64().unwrap_or(0)
    }
}

pub(crate) type Queue = Arc<Player<EngineBackend>>;

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct SourceRef {
    kind: String,
    id: String,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Req {
    items: Vec<Value>,
    source: Option<SourceRef>,
    start_index: usize,
    output: String,
    capabilities: Value,
    storefront: String,
    next: bool,
    ended: bool,
    pos_ms: Option<i64>,
    index: Option<usize>,
    from: Option<usize>,
    to: Option<usize>,
    shuffle: Option<bool>,
    repeat: Option<String>,
    autoplay: Option<bool>,
    crossfade_ms: Option<u32>,
}

fn decode(r: &Request) -> Result<Req, Response> {
    if r.body.is_empty() {
        return Ok(Req::default());
    }
    if r.body.len() > 4 << 20 {
        return Err(Response::error(400, "request body too large"));
    }
    crate::jsonin::from_slice(&r.body).map_err(|e| Response::error(400, &format!("invalid JSON: {e}")))
}

fn modes(req: &Req) -> Result<Modes, Response> {
    let repeat = match &req.repeat {
        None => None,
        Some(s) => Some(Repeat::parse(s).ok_or_else(|| Response::error(400, "repeat is off, one or all"))?),
    };
    Ok(Modes {
        shuffle: req.shuffle,
        repeat,
        autoplay: req.autoplay,
        crossfade_ms: req.crossfade_ms,
    })
}

/// The items to queue: the ones given, or the tracks of an album or playlist; and the station when that is the source.
fn items_of(e: &Arc<Engine>, r: &Request, req: &Req) -> Result<(Vec<Value>, Option<String>), Response> {
    let Some(source) = &req.source else {
        if req.items.len() > MAX_ENTRIES {
            return Err(Response::error(400, "too many items"));
        }
        if req.items.iter().any(|i| crate::queue::asset_id(i).is_empty()) {
            return Err(Response::error(400, "every item needs an id"));
        }
        return Ok((req.items.clone(), None));
    };
    if !super::library::CATALOG_ID_RE.is_match(&source.id) {
        return Err(Response::error(400, "invalid source id"));
    }
    if source.kind == "station" {
        return Ok((Vec::new(), Some(source.id.clone())));
    }
    let mut sub = e_request(r);
    sub.params = vec![("id".to_owned(), source.id.clone())];
    let page = match source.kind.as_str() {
        "album" => super::pages::album(e, &sub),
        "playlist" => super::pages::playlist(e, &sub),
        _ => return Err(Response::error(400, "source kind is album, playlist or station")),
    };
    if page.status >= 300 {
        return Err(page);
    }
    let page = answer(page).map_err(|m| Response::error(502, &m))?;
    let tracks: Vec<Value> = page["sections"]
        .as_array()
        .and_then(|s| s.iter().find(|s| s["id"] == "tracks"))
        .and_then(|s| s["items"].as_array().cloned())
        .unwrap_or_default();
    if tracks.is_empty() {
        return Err(Response::error(404, "nothing to play there"));
    }
    Ok((tracks, None))
}

/// A GET with the caller's language and storefront, for calling a page handler.
fn e_request(r: &Request) -> Request {
    Request {
        method: "GET".to_owned(),
        path: String::new(),
        raw_query: r.raw_query.clone(),
        host: r.host.clone(),
        headers: r.headers.clone(),
        body: Vec::new(),
        params: Vec::new(),
        ctx: r.ctx.clone(),
    }
}

fn no_entry() -> Response {
    Response::error(404, "no such queue entry")
}

fn found(v: Option<Value>) -> Response {
    v.map_or_else(no_entry, |v| Response::json(200, &v))
}

fn route(e: &Arc<Engine>, q: &Queue, r: &Request, name: &str) -> Response {
    let req = match decode(r) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    match name {
        "set" | "add" => {
            let engine = match req.output.as_str() {
                "engine" => true,
                "" | "client" => false,
                _ => return Response::error(400, "output is client or engine"),
            };
            if engine && !(e.direct.supported() && e.direct.enabled()) {
                return Response::error(503, "no audio player");
            }
            let (items, station) = match items_of(e, r, &req) {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            if name == "add" {
                return Response::json(200, &q.add(items, req.next));
            }
            let modes = match modes(&req) {
                Ok(m) => m,
                Err(resp) => return resp,
            };
            {
                let mut c = q.backend.caller.lock().unwrap_or_else(|e| e.into_inner());
                c.0.headers.clone_from(&r.headers);
                c.1 = if req.capabilities.is_object() {
                    req.capabilities.clone()
                } else {
                    json!({})
                };
                c.2.clone_from(&req.storefront);
            }
            let load = Load {
                items,
                start: req.start_index,
                station,
                engine,
            };
            Response::json(200, &q.set(load, modes))
        }
        "next" => Response::json(200, &q.next(req.ended)),
        "previous" => Response::json(200, &q.previous(req.pos_ms)),
        "jump" => found(req.index.and_then(|i| q.jump(i))),
        "move" => found(req.from.zip(req.to).and_then(|(a, b)| q.move_entry(a, b))),
        "remove" => found(r.param("index").parse().ok().and_then(|i| q.remove(i))),
        "mode" => match modes(&req) {
            Ok(m) => Response::json(200, &q.modes(m)),
            Err(resp) => resp,
        },
        "clear" => Response::json(200, &q.clear()),
        _ => Response::json(200, &q.snapshot()),
    }
}

pub(crate) fn register(e: &Arc<Engine>, mux: &mut Mux<Handler>) -> Queue {
    let q: Queue = Arc::new(Player::new(EngineBackend {
        engine: Arc::downgrade(e),
        caller: Default::default(),
    }));
    let routes = [
        ("GET /api/v1/queue", "get"),
        ("POST /api/v1/queue", "set"),
        ("DELETE /api/v1/queue", "clear"),
        ("POST /api/v1/queue/add", "add"),
        ("POST /api/v1/queue/next", "next"),
        ("POST /api/v1/queue/previous", "previous"),
        ("POST /api/v1/queue/jump", "jump"),
        ("POST /api/v1/queue/move", "move"),
        ("DELETE /api/v1/queue/items/{index}", "remove"),
        ("PUT /api/v1/queue/mode", "mode"),
    ];
    for (pattern, name) in routes {
        // Weak: the routes must not keep the engine alive through their own engine handle.
        let (w, q) = (Arc::downgrade(e), q.clone());
        let h: Handler = Arc::new(move |r: Request| match w.upgrade() {
            Some(e) => route(&e, &q, &r, name),
            None => Response::error(503, "shutting down"),
        });
        mux.handle(pattern, h);
    }
    // The thread that follows the engine's player. It ends with the engine.
    let (w, weak) = (Arc::downgrade(e), Arc::downgrade(&q));
    let spawned = std::thread::Builder::new().name("queue".into()).spawn(move || {
        loop {
            std::thread::sleep(TICK);
            let (Some(e), Some(q)) = (w.upgrade(), weak.upgrade()) else {
                break;
            };
            if e.shutdown_ctx.err().is_some() {
                break;
            }
            drop(e);
            q.tick();
        }
    });
    if let Err(err) = spawned {
        eprintln!("[queue] the engine will not advance by itself: {err}");
    }
    q
}
