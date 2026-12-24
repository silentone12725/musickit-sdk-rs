//! The sign-in flow a UI needs, kept here so a frontend only draws [`View`].
//!
//! The DRM layer does the signing in and reports snapshots; [`Flow::observe`] turns them into the screen to show: the form,
//! the six-digit code (a second challenge after a code means it was wrong), Apple's own dialogs, a device approval, and why
//! an attempt ended.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;

pub const CODE_LENGTH: usize = 6;
/// A sign-in that has not ended by now is given up.
pub const TIMEOUT: Duration = Duration::from_secs(600);

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Step {
    /// Show the form (also after a failed attempt, with `message`).
    #[default]
    SignedOut,
    SigningIn,
    /// Ask for the six-digit code.
    Code,
    /// Show Apple's dialog: `choice`.
    Choice,
    /// Wait for the approval on the person's other device.
    Approve,
    SignedIn,
}

#[derive(Clone, PartialEq, Debug, Serialize)]
pub struct Choice {
    pub title: String,
    pub description: String,
    pub buttons: Vec<String>,
}

#[derive(Clone, PartialEq, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct View {
    pub step: Step,
    /// Waiting on the engine or Apple: disable the controls.
    pub busy: bool,
    /// What to tell the person, ready to show.
    pub message: String,
    pub error: bool,
    /// Where a failure can be put right (reset a password, accept terms).
    pub fix_url: Option<String>,
    pub choice: Option<Choice>,
    /// Counts wrong codes, so a UI can shake and clear the boxes.
    pub wrong_codes: u32,
    pub code_length: usize,
}

#[derive(Default)]
pub struct Flow {
    view: View,
    challenge: Option<u64>,
    answered: Option<u64>,
    dismissed: HashSet<u64>,
    started: Option<Instant>,
    /// The snapshot from before the attempt: what it says is about an earlier one.
    stale: Value,
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or("").to_owned()
}

/// Apple's "check the account information you entered" dialog is exactly Retry and Cancel.
fn is_wrong_password(buttons: &[String]) -> bool {
    buttons.len() == 2
        && ["retry", "cancel"]
            .iter()
            .all(|w| buttons.iter().any(|b| b.eq_ignore_ascii_case(w)))
}

fn signed_in(v: &Value) -> bool {
    v["state"]["authentication"] == "signed_in"
        || v["state"]["fairplay"] == "ready"
        || v["capabilities"]["cbcs"] == true
}

impl Flow {
    pub fn view(&self) -> View {
        View {
            code_length: CODE_LENGTH,
            ..self.view.clone()
        }
    }

    fn set(&mut self, step: Step, busy: bool, message: &str, error: bool) {
        self.view.step = step;
        self.view.busy = busy;
        self.view.message = message.to_owned();
        self.view.error = error;
        self.view.fix_url = None;
        if step != Step::Choice {
            self.view.choice = None;
        }
        if matches!(step, Step::SignedOut | Step::SignedIn) {
            self.started = None;
        }
    }

    /// Whether an attempt is running.
    pub fn running(&self) -> bool {
        self.started.is_some()
    }

    /// The form was sent; `before` is the snapshot read just before.
    pub fn begin(&mut self, before: Value, now: Instant) {
        *self = Flow {
            started: Some(now),
            stale: before,
            ..Flow::default()
        };
        self.set(Step::SigningIn, true, "", false);
        self.started = Some(now);
    }

    /// The engine refused the attempt outright.
    pub fn refused(&mut self, message: &str) {
        self.set(Step::SignedOut, false, message, true);
    }

    /// A code was sent. Marked before the engine answers: Apple's re-ask can arrive first.
    pub fn code_sent(&mut self) {
        self.answered = self.challenge;
        self.set(Step::Code, true, "", false);
    }

    /// Resend, the text-message route or a dialog button was sent.
    pub fn reply_sent(&mut self) {
        self.view.busy = true;
        self.view.message.clear();
        self.view.error = false;
    }

    pub fn reply_failed(&mut self) {
        self.answered = None;
        self.view.busy = false;
        self.view.message = "Couldn’t send that. Please try again.".to_owned();
        self.view.error = true;
    }

    /// The button the engine must be sent for the person's choice, and whether the form comes back: retrying the
    /// wrong-password dialog with the same password would count as another wrong attempt, so it cancels instead.
    pub fn choose(&mut self, index: usize) -> Option<usize> {
        let buttons = self.view.choice.as_ref()?.buttons.clone();
        let label = buttons.get(index)?;
        self.answered = self.challenge;
        if is_wrong_password(&buttons) {
            let cancel = buttons.iter().position(|b| b.eq_ignore_ascii_case("cancel"))?;
            let retry = label.eq_ignore_ascii_case("retry");
            self.dismissed.extend(self.challenge);
            let message = if retry {
                "Check your Apple Account and password, then try again."
            } else {
                ""
            };
            self.set(Step::SignedOut, false, message, retry);
            return Some(cancel);
        }
        self.reply_sent();
        Some(index)
    }

    pub fn cancelled(&mut self) {
        self.dismissed.extend(self.challenge);
        self.set(Step::SignedOut, false, "", false);
    }

    /// Takes one status snapshot. True when the view changed.
    pub fn observe(&mut self, v: &Value, now: Instant) -> bool {
        let before = self.view.clone();
        self.apply(v, now);
        before != self.view
    }

    fn apply(&mut self, v: &Value, now: Instant) {
        if signed_in(v) {
            if self.view.step != Step::SignedIn {
                self.set(Step::SignedIn, false, "", false);
            }
            return;
        }
        // Signed out elsewhere, or the session was lost.
        if self.view.step == Step::SignedIn {
            self.set(Step::SignedOut, false, "", false);
        }
        let Some(started) = self.started else { return };
        if now.duration_since(started) > TIMEOUT {
            self.set(
                Step::SignedOut,
                false,
                "Signing in took too long. Please try again.",
                true,
            );
            return;
        }
        if !self.stale["timestamp"].is_null() && v["timestamp"] == self.stale["timestamp"] {
            return;
        }
        let c = &v["challenge"];
        let id = c["id"].as_u64();
        let fresh = id.is_some()
            && id != self.challenge
            && id != self.answered
            && !id.is_some_and(|i| self.dismissed.contains(&i));
        if v["state"]["authentication"] == "failed" && !fresh {
            let said = text(&v["failure"]["message"]);
            let message = match (said.is_empty(), self.view.step) {
                (false, _) => said.as_str(),
                (true, Step::Code) => "Sign-in ended before your code was accepted. Please sign in again.",
                (true, _) => "Couldn’t sign in. Check your Apple Account and password.",
            }
            .to_owned();
            self.set(Step::SignedOut, false, &message, true);
            self.view.fix_url = Some(text(&v["failure"]["url"])).filter(|u| u.starts_with("https://"));
            return;
        }
        if id.is_some_and(|i| self.dismissed.contains(&i)) {
            return;
        }
        match c["type"].as_str() {
            Some("two_factor") => {
                if self.view.step != Step::Code {
                    self.answered = None;
                    self.set(Step::Code, false, "", false);
                } else if self.answered.is_some() && id != self.answered {
                    self.answered = None;
                    self.view.wrong_codes += 1;
                    self.set(
                        Step::Code,
                        false,
                        "That code wasn’t right. Enter the new one sent to your devices.",
                        true,
                    );
                } else if self.answered.is_none() && id != self.challenge {
                    self.set(Step::Code, false, "", false);
                }
                self.challenge = id;
            }
            Some("dialog_choice") => {
                if self.view.step != Step::Choice || id != self.challenge {
                    let title = text(&c["title"]);
                    self.set(Step::Choice, false, "", false);
                    self.view.choice = Some(Choice {
                        title: if title.is_empty() {
                            "Recovery Options".to_owned()
                        } else {
                            title
                        },
                        description: text(&c["description"]),
                        buttons: text(&c["metadata"]["buttons"])
                            .split('\n')
                            .filter(|b| !b.is_empty())
                            .map(str::to_owned)
                            .collect(),
                    });
                }
                self.challenge = id;
            }
            Some("device_approval") if self.view.step != Step::Approve => {
                self.set(Step::Approve, true, &text(&c["description"]), false);
                self.challenge = id;
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn snap(auth: &str, t: u32, challenge: Option<(u64, &str, &str)>) -> Value {
        let mut v = json!({"state": {"authentication": auth}, "timestamp": t});
        if let Some((id, kind, buttons)) = challenge {
            v["challenge"] = json!({"id": id, "type": kind, "title": "", "metadata": {"buttons": buttons}});
        }
        v
    }

    fn running() -> (Flow, Instant) {
        let now = Instant::now();
        let mut f = Flow::default();
        f.begin(snap("failed", 1, None), now);
        (f, now)
    }

    #[test]
    fn an_earlier_failure_is_not_this_attempts() {
        let (mut f, now) = running();
        f.observe(&snap("failed", 1, None), now);
        assert_eq!(f.view().step, Step::SigningIn);
        let mut v = snap("failed", 2, None);
        v["failure"] = json!({"message": "Your account is locked.", "url": "https://iforgot.apple.com/"});
        assert!(f.observe(&v, now));
        let view = f.view();
        assert_eq!(
            (view.step, view.message.as_str()),
            (Step::SignedOut, "Your account is locked.")
        );
        assert_eq!(view.fix_url.as_deref(), Some("https://iforgot.apple.com/"));
        v["failure"]["url"] = json!("javascript:alert(1)");
        let (mut f, now) = running();
        f.observe(&v, now);
        assert!(f.view().fix_url.is_none());
    }

    #[test]
    fn a_second_challenge_after_a_code_means_it_was_wrong() {
        let (mut f, now) = running();
        f.observe(&snap("challenging", 2, Some((1, "two_factor", ""))), now);
        assert_eq!(f.view().step, Step::Code);
        f.code_sent();
        f.observe(&snap("challenging", 3, Some((1, "two_factor", ""))), now);
        assert!(f.view().busy, "the same challenge: still being checked");
        f.observe(&snap("challenging", 4, Some((2, "two_factor", ""))), now);
        let v = f.view();
        assert_eq!((v.step, v.busy, v.wrong_codes), (Step::Code, false, 1));
        assert!(v.error);
        f.code_sent();
        f.observe(&snap("signed_in", 5, None), now);
        assert_eq!(f.view().step, Step::SignedIn);
        f.observe(&snap("signed_out", 6, None), now);
        assert_eq!(f.view().step, Step::SignedOut);
    }

    #[test]
    fn retry_on_the_wrong_password_dialog_cancels_and_brings_the_form_back() {
        let (mut f, now) = running();
        f.observe(
            &snap("challenging", 2, Some((3, "dialog_choice", "Retry\nCancel"))),
            now,
        );
        assert_eq!(f.view().choice.unwrap().title, "Recovery Options");
        assert_eq!(f.choose(0), Some(1));
        assert_eq!(f.view().step, Step::SignedOut);
        assert!(f.view().error && !f.running());
    }

    #[test]
    fn other_dialogs_send_the_button_pressed_and_stale_or_dismissed_ones_stay_shut() {
        let (mut f, now) = running();
        f.observe(
            &snap("challenging", 2, Some((4, "dialog_choice", "Text Me\nCancel"))),
            now,
        );
        assert_eq!(f.choose(7), None);
        assert_eq!(f.choose(0), Some(0));
        assert!(f.view().busy);
        f.reply_failed();
        assert!(!f.view().busy && f.view().error);
        f.cancelled();
        f.observe(&snap("challenging", 3, Some((4, "two_factor", ""))), now);
        assert_eq!(f.view().step, Step::SignedOut);
    }

    #[test]
    fn a_device_approval_waits_and_an_attempt_does_not_run_forever() {
        let (mut f, now) = running();
        f.observe(&snap("challenging", 2, Some((1, "device_approval", ""))), now);
        assert_eq!((f.view().step, f.view().busy), (Step::Approve, true));
        f.observe(&snap("challenging", 3, None), now + TIMEOUT + Duration::from_secs(1));
        assert_eq!(f.view().step, Step::SignedOut);
    }

    #[test]
    fn a_session_restored_at_start_shows_as_signed_in() {
        let mut f = Flow::default();
        assert!(f.observe(&json!({"state": {"fairplay": "ready"}}), Instant::now()));
        assert_eq!(f.view().step, Step::SignedIn);
    }
}
