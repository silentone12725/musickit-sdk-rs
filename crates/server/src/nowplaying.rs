//! What is playing, followed over time: when a new track starts, and when it has been heard enough to scrobble.

use std::time::Instant;

use crate::scrobble::{Track, counts_as_played};

/// One look at the player.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Now {
    pub id: String,
    pub track: Track,
    pub playing: bool,
    pub pos_ms: i64,
}

#[derive(Debug, PartialEq)]
pub enum Event {
    Started(Track),
    Scrobble(Track, i64),
}

#[derive(Default)]
pub struct Tracker {
    id: String,
    announced: bool,
    scrobbled: bool,
    started_unix: i64,
    played_ms: i64,
    last: Option<(Instant, bool, i64)>,
}

impl Tracker {
    pub fn observe(&mut self, now: Option<&Now>, at: Instant, unix: i64) -> Vec<Event> {
        let Some(n) = now else {
            self.last = None;
            return Vec::new();
        };
        // Another track, or the same one again from the start (repeat-one).
        let again = self.scrobbled && self.last.is_some_and(|(_, _, pos)| pos > 5000 && n.pos_ms < 2000);
        if n.id != self.id || again {
            *self = Tracker {
                id: n.id.clone(),
                started_unix: unix - n.pos_ms / 1000,
                ..Tracker::default()
            };
        }
        // Time counts only while it played, and a gap (sleep, a stall) counts for little.
        if let Some((before, true, _)) = self.last {
            self.played_ms += (at.duration_since(before).as_millis() as i64).min(2000);
        }
        self.last = Some((at, n.playing, n.pos_ms));
        let mut out = Vec::new();
        if n.playing && !self.announced {
            self.announced = true;
            out.push(Event::Started(n.track.clone()));
        }
        if !self.scrobbled && counts_as_played(n.track.duration_s, self.played_ms) {
            self.scrobbled = true;
            out.push(Event::Scrobble(n.track.clone(), self.started_unix));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn now(id: &str, pos_ms: i64, playing: bool) -> Now {
        Now {
            id: id.into(),
            track: Track {
                duration_s: 60,
                ..Track::default()
            },
            playing,
            pos_ms,
        }
    }

    #[test]
    fn a_track_is_announced_once_and_scrobbled_after_half_of_it() {
        let mut t = Tracker::default();
        let start = Instant::now();
        let mut events = Vec::new();
        for s in 0..45 {
            events.extend(t.observe(
                Some(&now("1", s * 1000, true)),
                start + Duration::from_secs(s as u64),
                1000 + s,
            ));
        }
        assert_eq!(events.len(), 2);
        assert!(matches!(events[0], Event::Started(_)));
        assert!(matches!(events[1], Event::Scrobble(_, 1000)));
        // Repeat-one: from the top again is a new listen.
        let e = t.observe(Some(&now("1", 0, true)), start + Duration::from_secs(46), 1046);
        assert!(matches!(e[..], [Event::Started(_)]));
    }

    #[test]
    fn paused_time_and_gaps_do_not_count() {
        let mut t = Tracker::default();
        let start = Instant::now();
        t.observe(Some(&now("1", 0, false)), start, 0);
        assert!(
            t.observe(Some(&now("1", 0, false)), start + Duration::from_secs(100), 100)
                .is_empty()
        );
        t.observe(Some(&now("1", 0, true)), start + Duration::from_secs(101), 101);
        assert!(
            t.observe(Some(&now("1", 1000, true)), start + Duration::from_secs(500), 500)
                .is_empty()
        );
        assert!(t.observe(None, start + Duration::from_secs(501), 501).is_empty());
    }
}
