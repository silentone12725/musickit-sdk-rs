//! `/api/v1/auth`: the sign-in a frontend draws. The rules are in [`crate::signin`]; this sends what the person entered to
//! the DRM layer, follows its status, and keeps the password in the desktop keyring only when asked to.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use musickit_drm::backend::Credentials;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::app::{Handler, Request, Response};
use crate::engine::Engine;
use crate::router::Mux;
use crate::signin::{CODE_LENGTH, Flow, Step};

const TICK: Duration = Duration::from_millis(700);

#[derive(Default)]
struct State {
    flow: Flow,
    /// The account and password of the attempt running, kept until it succeeds.
    pending: Option<(String, String, bool)>,
}

#[derive(Default)]
struct Auth {
    state: Mutex<State>,
}

/// The desktop keyring through `secret-tool`; the password goes in on stdin, never on a command line.
mod keyring {
    use super::*;

    fn tool(args: &[&str], email: &str) -> Command {
        let mut c = Command::new("secret-tool");
        c.args(args)
            .args(["application", "musickit-sdk-rs", "account", email])
            .stderr(Stdio::null());
        c
    }

    pub fn available() -> bool {
        cfg!(all(target_os = "linux", not(test)))
            && std::env::var_os("PATH")
                .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join("secret-tool").is_file()))
    }

    pub fn store(email: &str, password: &str) -> bool {
        if !available() {
            return false;
        }
        let Ok(mut child) = tool(&["store", "--label=Apple Account (musickit)"], email)
            .stdin(Stdio::piped())
            .spawn()
        else {
            return false;
        };
        let wrote = child
            .stdin
            .take()
            .is_some_and(|mut i| i.write_all(password.as_bytes()).is_ok());
        child.wait().is_ok_and(|s| s.success()) && wrote
    }

    pub fn lookup(email: &str) -> Option<String> {
        if !available() {
            return None;
        }
        let out = tool(&["lookup"], email).output().ok().filter(|o| o.status.success())?;
        String::from_utf8(out.stdout).ok().filter(|p| !p.is_empty())
    }

    pub fn clear(email: &str) {
        if available() {
            let _ = tool(&["clear"], email).status();
        }
    }
}

/// What is remembered about the account: `{"email": …, "remember": …}`. Never the password.
fn account_file() -> Option<PathBuf> {
    let dir = musickit_appdir::config();
    (!cfg!(test)).then(|| dir.join("account.json"))
}

fn saved_account() -> (String, bool) {
    let v: Value = account_file()
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    (v["email"].as_str().unwrap_or("").to_owned(), v["remember"] == true)
}

fn save_account(email: &str, remember: bool) {
    let Some(path) = account_file() else { return };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    if let Ok(mut f) = o.open(path) {
        let _ = f.write_all(json!({"email": email, "remember": remember}).to_string().as_bytes());
    }
}

fn forget_password() {
    let (email, _) = saved_account();
    if !email.is_empty() {
        keyring::clear(&email);
        save_account(&email, false);
    }
}

impl Auth {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn snapshot(e: &Engine) -> Value {
        e.dm.as_ref()
            .and_then(|dm| serde_json::to_value(dm.status()).ok())
            .unwrap_or_default()
    }

    fn view(&self, e: &Engine) -> Value {
        let flow = self.lock().flow.view();
        let mut v = serde_json::to_value(flow).unwrap_or_default();
        let (email, remember) = saved_account();
        v["available"] = json!(e.dm.is_some());
        v["email"] = json!(email);
        v["remember"] = json!(remember);
        v["canRemember"] = json!(keyring::available());
        v["pausedSeconds"] = json!(e.dm.as_ref().map_or(0, |d| d.sign_in_paused_for().as_secs()));
        v
    }

    fn announce(&self, e: &Engine) -> Response {
        let v = self.view(e);
        e.events.emit("auth.changed", &v);
        Response::json(200, &v)
    }

    /// Starts an attempt. `unattended` is a saved password tried at start: no code is asked for.
    fn start(&self, e: &Arc<Engine>, email: String, password: String, remember: bool, unattended: bool) -> Response {
        let Some(dm) = e.dm.clone() else {
            return Response::error(503, "lossless support is not available: build drm/ (see the README)");
        };
        let paused = dm.sign_in_paused_for();
        if !paused.is_zero() {
            let mins = paused.as_secs().div_ceil(60).max(1);
            let message = format!("Too many wrong passwords. Try again in {mins} min.");
            self.lock().flow.refused(&message);
            return Response::error(429, &message).header("Retry-After", &(paused.as_secs() + 1).to_string());
        }
        if dm.sign_in_running() || self.lock().flow.running() {
            return Response::error(409, "a sign-in is already running");
        }
        {
            let mut s = self.lock();
            s.flow.begin(Self::snapshot(e), Instant::now());
            s.pending = Some((email.clone(), password.clone(), remember));
        }
        let ctx = e.shutdown_ctx.clone();
        std::thread::spawn(move || {
            if let Err(err) = dm.authenticate(
                &ctx,
                Credentials {
                    email,
                    password,
                    unattended,
                },
            ) {
                eprintln!("[auth] sign-in error: {err}");
            }
        });
        self.announce(e)
    }

    fn reply(&self, e: &Arc<Engine>, reply: &str) -> Response {
        let Some(dm) = &e.dm else {
            return Response::error(503, "not available");
        };
        if dm.submit_challenge(reply).is_err() {
            self.lock().flow.reply_failed();
        }
        self.announce(e)
    }

    fn cancel(&self, e: &Arc<Engine>) -> Response {
        let running = {
            let mut s = self.lock();
            let running = s.flow.running();
            s.flow.cancelled();
            s.pending = None;
            running
        };
        if let Some(dm) = e.dm.as_ref().filter(|_| running) {
            dm.cancel_sign_in();
        }
        self.announce(e)
    }

    fn tick(&self, e: &Engine) {
        let snapshot = Self::snapshot(e);
        let (changed, done, ended) = {
            let mut s = self.lock();
            let was_running = s.flow.running();
            let changed = s.flow.observe(&snapshot, Instant::now());
            let step = s.flow.view().step;
            let done = (step == Step::SignedIn).then(|| s.pending.take()).flatten();
            if step == Step::SignedOut && was_running {
                s.pending = None;
            }
            (changed, done, was_running && step == Step::SignedOut)
        };
        if let Some((email, password, remember)) = done {
            forget_password();
            save_account(&email, remember && keyring::store(&email, &password));
        }
        if ended
            && e.dm.as_ref().is_some_and(|d| d.sign_in_running())
            && let Some(dm) = &e.dm
        {
            dm.cancel_sign_in(); // the attempt timed out here
        }
        if changed {
            e.events.emit("auth.changed", &self.view(e));
        }
    }

    /// At start: signs in again with the remembered password when there is no session.
    fn sign_in_again(&self, e: &Arc<Engine>) {
        let (email, remember) = saved_account();
        if !remember || email.is_empty() || self.lock().flow.view().step != Step::SignedOut {
            return;
        }
        let v = Self::snapshot(e);
        if v["state"]["session"] == "valid" || v["state"]["authentication"] == "signing_in" {
            return;
        }
        if let Some(password) = keyring::lookup(&email) {
            self.start(e, email, password, true, true);
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Req {
    email: String,
    password: String,
    remember: bool,
    code: String,
    index: usize,
}

fn route(a: &Auth, e: &Arc<Engine>, r: &Request, name: &str) -> Response {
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
    let step = a.lock().flow.view().step;
    match name {
        "sign-in" => {
            let email = req.email.trim().to_owned();
            if email.is_empty() || req.password.is_empty() {
                return Response::error(400, "Enter your Apple Account and password.");
            }
            a.start(e, email, req.password, req.remember, false)
        }
        "code" => {
            if step != Step::Code {
                return Response::error(409, "no code is being asked for");
            }
            let code: String = req.code.chars().filter(|c| !c.is_whitespace()).collect();
            if code.len() != CODE_LENGTH || !code.bytes().all(|b| b.is_ascii_digit()) {
                return Response::error(400, "the code is six digits");
            }
            a.lock().flow.code_sent();
            a.reply(e, &code)
        }
        "resend" | "text-message" => {
            if step != Step::Code {
                return Response::error(409, "no code is being asked for");
            }
            a.lock().flow.reply_sent();
            a.reply(
                e,
                if name == "resend" {
                    "__resend__"
                } else {
                    "__cant_devices__"
                },
            )
        }
        "choice" => {
            let Some(send) = a.lock().flow.choose(req.index) else {
                return Response::error(409, "no such choice");
            };
            a.reply(e, &send.to_string())
        }
        "cancel" => a.cancel(e),
        "sign-out" => {
            let Some(dm) = &e.dm else {
                return Response::error(503, "not available");
            };
            a.cancel(e);
            forget_password();
            let (result, err) = dm.logout(&e.shutdown_ctx);
            // Some sign-outs finish in the next process: whoever runs the engine restarts it (exit code 3).
            if result.restart {
                std::thread::spawn(|| {
                    std::thread::sleep(Duration::from_millis(200));
                    std::process::exit(3);
                });
            }
            if let Err(err) = err {
                return Response::error(500, &err.to_string());
            }
            a.tick(e);
            a.announce(e)
        }
        _ => Response::json(200, &a.view(e)),
    }
}

pub fn register(e: &Arc<Engine>, mux: &mut Mux<Handler>) {
    let auth = Arc::new(Auth::default());
    let routes = [
        ("GET /api/v1/auth", "get"),
        ("POST /api/v1/auth/sign-in", "sign-in"),
        ("POST /api/v1/auth/code", "code"),
        ("POST /api/v1/auth/resend", "resend"),
        ("POST /api/v1/auth/text-message", "text-message"),
        ("POST /api/v1/auth/choice", "choice"),
        ("POST /api/v1/auth/cancel", "cancel"),
        ("POST /api/v1/auth/sign-out", "sign-out"),
    ];
    for (pattern, name) in routes {
        let (w, a) = (Arc::downgrade(e), auth.clone());
        let h: Handler = Arc::new(move |r: Request| match w.upgrade() {
            Some(e) => route(&a, &e, &r, name),
            None => Response::error(503, "shutting down"),
        });
        mux.handle(pattern, h);
    }
    if e.dm.is_some() {
        follow(Arc::downgrade(e), Arc::downgrade(&auth));
    }
}

/// The thread that follows the DRM layer's status. It ends with the engine.
fn follow(w: Weak<Engine>, a: Weak<Auth>) {
    let spawned = std::thread::Builder::new().name("auth".into()).spawn(move || {
        let start = Instant::now();
        let mut tried = false;
        loop {
            std::thread::sleep(TICK);
            let (Some(e), Some(a)) = (w.upgrade(), a.upgrade()) else {
                break;
            };
            if e.shutdown_ctx.err().is_some() {
                break;
            }
            a.tick(&e);
            // A moment for the engine to restore a session of its own first.
            if !tried && start.elapsed() > Duration::from_millis(3500) {
                tried = true;
                a.sign_in_again(&e);
            }
        }
    });
    if let Err(err) = spawned {
        eprintln!("[auth] sign-in progress will not be followed: {err}");
    }
}
