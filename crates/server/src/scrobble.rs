//! Scrobbles to Last.fm (signed requests) and ListenBrainz (a user token). Every request goes through curl with its
//! parameters on stdin, so keys and tokens are never on a command line.

use std::io::Write;
use std::process::{Command, Stdio};

use serde_json::{Value, json};

#[path = "scrobble_md5.rs"]
mod md5;
use md5::md5_hex;

const LASTFM_ROOT: &str = "https://ws.audioscrobbler.com/2.0/";
const LB_ROOT: &str = "https://api.listenbrainz.org";

/// The service's address, or a compatible server of your own (Libre.fm, a self-hosted ListenBrainz).
fn root(name: &str, default: &str) -> String {
    std::env::var(name)
        .ok()
        .filter(|v| v.starts_with("http"))
        .unwrap_or_else(|| default.to_owned())
}

/// The song as the services want it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Track {
    pub name: String,
    pub artist: String,
    pub album: String,
    pub duration_s: i64,
}

/// A track counts as played after half of it, or four minutes, and only if it is longer than 30 seconds.
pub fn counts_as_played(duration_s: i64, played_ms: i64) -> bool {
    duration_s >= 30 && played_ms >= (duration_s * 500).min(240_000)
}

/// Quoted for a curl config file, where a line break would start a new option.
fn quoted(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"").replace(['\n', '\r'], " ")
}

fn curl(args: &[&str], config: &[(&str, String)]) -> Option<Value> {
    if cfg!(test) {
        return None;
    }
    let mut child = Command::new("curl")
        .args(["-s", "-m", "15", "-K", "-"])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let text: String = config
        .iter()
        .map(|(k, v)| format!("{k} = \"{}\"\n", quoted(v)))
        .collect();
    child.stdin.take()?.write_all(text.as_bytes()).ok()?;
    serde_json::from_slice(&child.wait_with_output().ok()?.stdout).ok()
}

/// The developer's own Last.fm application, from `MUSICKIT_LASTFM_KEY` and `MUSICKIT_LASTFM_SECRET`.
#[derive(Clone)]
pub struct LastFm {
    key: String,
    secret: String,
}

impl LastFm {
    pub fn from_env() -> Option<LastFm> {
        let get = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        Some(LastFm {
            key: get("MUSICKIT_LASTFM_KEY")?,
            secret: get("MUSICKIT_LASTFM_SECRET")?,
        })
    }

    /// `md5(sorted name+value pairs + secret)`, without `format`.
    fn sign(&self, params: &[(&str, String)]) -> String {
        let mut p: Vec<_> = params.iter().filter(|(k, _)| *k != "format").collect();
        p.sort_by(|a, b| a.0.cmp(b.0));
        let mut s: String = p.iter().map(|(k, v)| format!("{k}{v}")).collect();
        s += &self.secret;
        md5_hex(s.as_bytes())
    }

    fn call(&self, mut params: Vec<(&str, String)>, post: bool) -> Result<Value, String> {
        params.push(("api_key", self.key.clone()));
        let sig = self.sign(&params);
        params.push(("api_sig", sig));
        params.push(("format", "json".to_owned()));
        let fields: Vec<(&str, String)> = params
            .iter()
            .map(|(k, v)| ("data-urlencode", format!("{k}={v}")))
            .collect();
        let url = root("MUSICKIT_LASTFM_URL", LASTFM_ROOT);
        let args: &[&str] = if post { &["-X", "POST", &url] } else { &["-G", &url] };
        curl(args, &fields).ok_or_else(|| "Last.fm did not answer".to_owned())
    }

    /// Starts a connection: the token, and the page where the person approves it.
    pub fn begin(&self) -> Result<(String, String), String> {
        let r = self.call(vec![("method", "auth.getToken".into())], false)?;
        let token = r["token"]
            .as_str()
            .ok_or_else(|| r["message"].as_str().unwrap_or("no token").to_owned())?;
        let url = format!("https://www.last.fm/api/auth/?api_key={}&token={token}", self.key);
        Ok((token.to_owned(), url))
    }

    /// After the approval: the session key and the user name.
    pub fn finish(&self, token: &str) -> Result<(String, String), String> {
        let r = self.call(
            vec![("method", "auth.getSession".into()), ("token", token.to_owned())],
            false,
        )?;
        let key = r["session"]["key"]
            .as_str()
            .ok_or_else(|| r["message"].as_str().unwrap_or("not approved yet").to_owned())?;
        Ok((key.to_owned(), r["session"]["name"].as_str().unwrap_or("").to_owned()))
    }

    fn params(t: &Track, method: &str, sk: &str) -> Vec<(&'static str, String)> {
        let mut p = vec![
            ("method", method.to_owned()),
            ("artist", t.artist.clone()),
            ("track", t.name.clone()),
            ("sk", sk.to_owned()),
        ];
        if !t.album.is_empty() {
            p.push(("album", t.album.clone()));
        }
        if t.duration_s > 0 {
            p.push(("duration", t.duration_s.to_string()));
        }
        p
    }

    pub fn now_playing(&self, sk: &str, t: &Track) {
        let _ = self.call(Self::params(t, "track.updateNowPlaying", sk), true);
    }

    pub fn scrobble(&self, sk: &str, t: &Track, started_unix: i64) {
        let mut p = Self::params(t, "track.scrobble", sk);
        p.push(("timestamp", started_unix.to_string()));
        let _ = self.call(p, true);
    }
}

fn lb_header(token: &str) -> (&'static str, String) {
    ("header", format!("Authorization: Token {token}"))
}

/// Checks a ListenBrainz user token; returns the user name.
pub fn lb_check(token: &str) -> Result<String, String> {
    if token.is_empty() || token.len() > 256 || token.chars().any(char::is_whitespace) {
        return Err("that is not a token".into());
    }
    let v = curl(
        &[&format!(
            "{}/1/validate-token",
            root("MUSICKIT_LISTENBRAINZ_URL", LB_ROOT)
        )],
        &[lb_header(token)],
    )
    .ok_or("ListenBrainz did not answer")?;
    if v["valid"] != true {
        return Err("ListenBrainz does not know that token".into());
    }
    Ok(v["user_name"].as_str().unwrap_or("").to_owned())
}

/// `started_unix` for a scrobble, `None` for "playing now".
pub fn lb_submit(token: &str, t: &Track, started_unix: Option<i64>) {
    let mut meta = json!({ "artist_name": t.artist, "track_name": t.name });
    if !t.album.is_empty() {
        meta["release_name"] = json!(t.album);
    }
    let body = match started_unix {
        Some(at) => json!({ "listen_type": "single", "payload": [{ "listened_at": at, "track_metadata": meta }] }),
        None => json!({ "listen_type": "playing_now", "payload": [{ "track_metadata": meta }] }),
    };
    let url = format!("{}/1/submit-listens", root("MUSICKIT_LISTENBRAINZ_URL", LB_ROOT));
    let config = [
        lb_header(token),
        ("header", "Content-Type: application/json".to_owned()),
        ("data", body.to_string()),
    ];
    let _ = curl(&["-X", "POST", &url], &config);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md5_and_the_signature() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        let f = LastFm {
            key: "k".into(),
            secret: "s".into(),
        };
        let p = [
            ("method", "m".to_owned()),
            ("api_key", "k".to_owned()),
            ("format", "json".to_owned()),
        ];
        assert_eq!(f.sign(&p), md5_hex(b"api_keykmethodms"));
    }

    #[test]
    fn a_value_cannot_add_a_curl_option() {
        assert_eq!(quoted("a\"b\nurl = x\\"), "a\\\"b url = x\\\\");
    }

    #[test]
    fn half_or_four_minutes_counts() {
        assert!(counts_as_played(200, 100_000) && !counts_as_played(200, 99_999));
        assert!(counts_as_played(3600, 240_000) && !counts_as_played(29, 29_000));
    }
}
