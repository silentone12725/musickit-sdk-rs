//! What a UI needs to act on the listener's account: favourite, suggest less, rating, delete from library, playlists,
//! profile name, the next songs of a station and the file of an uploaded video. Each asks Apple what the web player asks.

use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::Arc;

use musickit_ampapi::pages;
use musickit_core::context::Context;
use serde::Deserialize;
use serde_json::{Value, json};

use super::library::CATALOG_ID_RE;
use crate::app::{Handler, Request, Response};
use crate::engine::Engine;
use crate::router::Mux;

const AMP: &str = "https://amp-api.music.apple.com";
const BODY_LIMIT: usize = 4 << 10;
const KINDS: [&str; 10] = [
    "songs",
    "albums",
    "artists",
    "playlists",
    "music-videos",
    "library-songs",
    "library-albums",
    "library-artists",
    "library-playlists",
    "library-music-videos",
];

pub fn register(e: &Arc<Engine>, mux: &mut Mux<Handler>) {
    type Route = fn(&Engine, &Request) -> Response;
    let routes: [(&str, Route); 8] = [
        ("GET /api/v1/account/rating", rating),
        ("PUT /api/v1/account/favorite", favorite),
        ("PUT /api/v1/account/suggest-less", suggest_less),
        ("DELETE /api/v1/account/library/{kind}/{id}", delete_from_library),
        ("GET /api/v1/account/playlists", playlists),
        ("GET /api/v1/account/profile", profile),
        ("POST /api/v1/account/stations/{id}/next", station_next),
        ("GET /api/v1/account/uploaded-videos/{id}", uploaded_video),
    ];
    for (pattern, f) in routes {
        let e = e.clone();
        let h: Handler = Arc::new(move |r| f(&e, &r));
        mux.handle(pattern, h);
    }
}

/// curl's config file, `option = "value"`. Tokens go to curl on its standard input: a command line can be read by every
/// user of the computer.
fn curl_config(headers: &[String]) -> String {
    headers
        .iter()
        .map(|h| {
            let h = h.replace(['\r', '\n'], "").replace('\\', "\\\\").replace('"', "\\\"");
            format!("header = \"{h}\"\n")
        })
        .collect()
}

/// One signed-in request. `Ok` holds Apple's body; `Err` the response to give the client.
#[allow(clippy::result_large_err)]
fn apple(e: &Engine, method: &str, path: &str, body: Option<&str>) -> Result<Vec<u8>, Response> {
    let user = e.music_user_token();
    if user.is_empty() {
        return Err(Response::error(401, "no Music-User-Token available; sign in first"));
    }
    let failed = |m: &str| Response::error(502, m);
    let mut c = Command::new("curl");
    // -g: the brackets of `ids[artists]` are part of the address, not a pattern.
    c.args(["-sfg", "--max-time", "20", "-X", method, "-K", "-"]).args([
        "-H",
        "Origin: https://music.apple.com",
        "-H",
        "Content-Type: application/json",
    ]);
    // A POST with no body still states its length.
    if let Some(b) = body.or((method == "POST").then_some("")) {
        c.args(["-d", b]);
    }
    c.arg(format!("{AMP}{path}"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = c.spawn().map_err(|_| failed("could not run curl"))?;
    let headers = [
        format!("Authorization: Bearer {}", e.ensure_token(&Context::background())),
        format!("Music-User-Token: {user}"),
    ];
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(curl_config(&headers).as_bytes())
            .map_err(|_| failed("could not run curl"))?;
    }
    let out = child.wait_with_output().map_err(|_| failed("could not run curl"))?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        Err(failed("Apple did not accept the request"))
    }
}

#[allow(clippy::result_large_err)]
fn apple_json(e: &Engine, method: &str, path: &str, body: Option<&str>) -> Result<Value, Response> {
    let bytes = apple(e, method, path, body)?;
    serde_json::from_slice(&bytes).map_err(|_| Response::error(502, "Apple's answer was not JSON"))
}

#[allow(clippy::result_large_err)]
fn item(kind: &str, id: &str) -> Result<(), Response> {
    if KINDS.contains(&kind) && CATALOG_ID_RE.is_match(id) {
        Ok(())
    } else {
        Err(Response::error(400, "invalid kind or id"))
    }
}

fn country(e: &Engine) -> String {
    let sf = e.storefront().to_lowercase();
    if sf.len() == 2 && sf.bytes().all(|b| b.is_ascii_lowercase()) {
        sf
    } else {
        "us".to_owned()
    }
}

#[derive(Deserialize)]
struct Change {
    kind: String,
    id: String,
    on: bool,
}

#[allow(clippy::result_large_err)]
fn change_body(r: &Request) -> Result<Change, Response> {
    let c: Change = (r.body.len() <= BODY_LIMIT)
        .then(|| serde_json::from_slice(&r.body).ok())
        .flatten()
        .ok_or_else(|| Response::error(400, "expected {\"kind\":…,\"id\":…,\"on\":true|false}"))?;
    item(&c.kind, &c.id)?;
    Ok(c)
}

fn done(r: Result<Vec<u8>, Response>) -> Response {
    match r {
        Ok(_) => Response::json(200, &json!({ "ok": true })),
        Err(resp) => resp,
    }
}

fn favorite(e: &Engine, r: &Request) -> Response {
    let c = match change_body(r) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    let method = if c.on { "POST" } else { "DELETE" };
    done(apple(
        e,
        method,
        &format!("/v1/me/favorites?ids[{}]={}", c.kind, c.id),
        None,
    ))
}

/// "Suggest Less" is a rating of -1; `on: false` removes it.
fn suggest_less(e: &Engine, r: &Request) -> Response {
    let c = match change_body(r) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    let path = format!("/v1/me/ratings/{}/{}", c.kind, c.id);
    let body = c.on.then_some(r#"{"type":"rating","attributes":{"value":-1}}"#);
    done(apple(e, if c.on { "PUT" } else { "DELETE" }, &path, body))
}

/// The listener's rating: 1 a favourite, -1 suggested less, 0 neither.
fn rating(e: &Engine, r: &Request) -> Response {
    let (kind, id) = (r.query("kind"), r.query("id"));
    if let Err(resp) = item(&kind, &id) {
        return resp;
    }
    let base = if kind.starts_with("library-") {
        "/v1/me/library".to_owned()
    } else {
        format!("/v1/catalog/{}", country(e))
    };
    let path = format!(
        "{base}?platform=web&omit[resource]=autos&relate=library&ids[{kind}]={id}&fields[{kind}]=personalRating"
    );
    match apple_json(e, "GET", &path, None) {
        Ok(v) => {
            let value = v["resources"][kind.as_str()][id.as_str()]["attributes"]["personalRating"]
                .as_i64()
                .or_else(|| v["data"][0]["attributes"]["personalRating"].as_i64());
            Response::json(200, &json!({ "rating": value.unwrap_or(0) }))
        }
        Err(resp) => resp,
    }
}

fn delete_from_library(e: &Engine, r: &Request) -> Response {
    let (kind, id) = (r.param("kind").to_owned(), r.param("id").to_owned());
    if let Err(resp) = item(&kind, &id) {
        return resp;
    }
    // The route's kind is the library's own name for it: "songs", not "library-songs".
    let kind = kind.strip_prefix("library-").unwrap_or(&kind);
    done(apple(e, "DELETE", &format!("/v1/me/library/{kind}/{id}"), None))
}

fn playlists(e: &Engine, _r: &Request) -> Response {
    match apple_json(e, "GET", "/v1/me/library/playlists?limit=100", None) {
        Ok(v) => {
            let list: Vec<Value> = v["data"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|p| json!({"id": p["id"], "name": p["attributes"]["name"], "canEdit": p["attributes"]["canEdit"]}))
                .collect();
            Response::json(200, &json!({ "playlists": list }))
        }
        Err(resp) => resp,
    }
}

fn profile(e: &Engine, _r: &Request) -> Response {
    match apple_json(e, "GET", "/v1/me/social-profile", None) {
        Ok(v) => Response::json(200, &json!({ "name": v["data"][0]["attributes"]["name"] })),
        Err(resp) => resp,
    }
}

/// The next songs of a station. Apple answers differently every time: ask again before the queue runs out.
pub(crate) fn station_next(e: &Engine, r: &Request) -> Response {
    let id = r.param("id");
    if !CATALOG_ID_RE.is_match(id) {
        return Response::error(400, "invalid station id");
    }
    match apple_json(
        e,
        "POST",
        &format!("/v1/me/stations/next-tracks/{id}?limit=10"),
        Some("{}"),
    ) {
        Ok(next) => {
            let page = pages::playlist_page(&json!({ "data": [] }), &next);
            let items: Vec<_> = page
                .sections
                .into_iter()
                .flat_map(|s| s.items)
                .filter(|i| i.kind.contains("song"))
                .collect();
            Response::json(200, &json!({ "items": items }))
        }
        Err(resp) => resp,
    }
}

/// The address of an uploaded video's file (it carries a key that expires: ask again each time).
fn uploaded_video(e: &Engine, r: &Request) -> Response {
    let id = r.param("id");
    if id.is_empty() || id.len() > 32 || !id.bytes().all(|b| b.is_ascii_digit()) {
        return Response::error(400, "invalid video id");
    }
    match apple_json(
        e,
        "GET",
        &format!("/v1/catalog/{}/uploaded-videos/{id}", country(e)),
        None,
    ) {
        Ok(v) => {
            let height = r.query("maxHeight").parse().unwrap_or(1080);
            match pick_url(&v["data"][0]["attributes"]["assetTokens"], height) {
                Some(url) => Response::json(200, &json!({ "url": url })),
                None => Response::error(404, "this video has no file to play"),
            }
        }
        Err(resp) => resp,
    }
}

/// The best file within `max_height`: the 1080p one from 1000 up, the 720-wide one from 540, else the 480p one.
fn pick_url(tokens: &Value, max_height: i32) -> Option<String> {
    let order: &[&str] = if max_height >= 1000 {
        &["1080pHdVideo", "sd480pVideo", "sdVideo"]
    } else if max_height >= 540 {
        &["sd480pVideo", "sdVideo", "1080pHdVideo"]
    } else {
        &["sdVideo", "sd480pVideo", "1080pHdVideo"]
    };
    order
        .iter()
        .find_map(|k| tokens.get(*k)?.as_str())
        .filter(|u| u.starts_with("https://"))
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{App, test_request};

    fn call(method: &str, path: &str, query: &str, body: &str) -> u16 {
        let e = Arc::new(Engine::bare(20025));
        let mut a = App::new(e.port);
        register(&e, &mut a.mux);
        let mut r = test_request(method, path, "127.0.0.1:20025");
        r.raw_query = query.to_owned();
        r.body = body.as_bytes().to_vec();
        a.handle(r).status
    }

    #[test]
    fn bad_input_is_refused_before_anything_is_sent() {
        assert_eq!(call("PUT", "/api/v1/account/favorite", "", "nope"), 400);
        let bad = r#"{"kind":"songs","id":"1&x=2","on":true}"#;
        assert_eq!(call("PUT", "/api/v1/account/favorite", "", bad), 400);
        let kind = r#"{"kind":"accounts","id":"1","on":true}"#;
        assert_eq!(call("PUT", "/api/v1/account/suggest-less", "", kind), 400);
        assert_eq!(call("GET", "/api/v1/account/rating", "kind=songs&id=a%20b", ""), 400);
        assert_eq!(call("DELETE", "/api/v1/account/library/nothing/1", "", ""), 400);
        assert_eq!(call("GET", "/api/v1/account/uploaded-videos/abc", "", ""), 400);
    }

    #[test]
    fn signed_out_requests_are_401() {
        let good = r#"{"kind":"songs","id":"1","on":true}"#;
        assert_eq!(call("PUT", "/api/v1/account/favorite", "", good), 401);
        assert_eq!(call("GET", "/api/v1/account/playlists", "", ""), 401);
        assert_eq!(call("POST", "/api/v1/account/stations/ra.1/next", "", ""), 401);
    }

    #[test]
    fn headers_cannot_break_out_of_curls_config() {
        let c = curl_config(&["A: \"x\"\nurl = evil".to_owned()]);
        assert_eq!(c.lines().count(), 1);
        assert!(c.contains("\\\"x\\\""));
    }

    #[test]
    fn the_video_file_follows_the_height() {
        let t = json!({"1080pHdVideo": "https://a/1080", "sdVideo": "https://a/sd"});
        assert_eq!(pick_url(&t, 1080).as_deref(), Some("https://a/1080"));
        assert_eq!(pick_url(&t, 400).as_deref(), Some("https://a/sd"));
        assert_eq!(pick_url(&json!({"sdVideo": "file:///etc/passwd"}), 400), None);
    }
}
