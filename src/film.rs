//! A film: how the screen looks at several moments in a row, all in one picture.
//! By the time a second command could look, an animation is over.

use crate::screen::{ranges, Screen};
use crate::server::Picture;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Film {
    pub picture: Picture,
    pub frames: u32,
    pub every_ms: u64,
}

/// A screen that has not changed for this long has come to rest, as everywhere
/// else in tuipeek. Two equal frames alone say little: an app can be slow.
const REST_MS: u128 = 120;

/// As long as it looked the same, it is one moment.
struct Moment {
    screen: Screen,
    from: u128,
    to: u128,
    frames: u32,
}

/// A film being made. Dropping it ends it.
pub struct Rolling {
    picture: Picture,
    subject: String,
    camera: JoinHandle<Vec<Moment>>,
    stop: Sender<()>,
}

impl Film {
    /// Returns once the first frame is taken, so that it shows how things were
    /// before whatever happens next.
    pub fn roll(self, subject: &str, look: impl Fn() -> Result<Screen, String> + Send + 'static) -> Rolling {
        let (stop, stopped) = channel();
        let mut moments = Vec::new();
        if let Ok(screen) = look() {
            add(&mut moments, 0, screen);
        }
        let start = Instant::now();
        let every = Duration::from_millis(self.every_ms);
        let camera = std::thread::spawn(move || shoot(moments, start, every, self.frames, look, stopped));
        Rolling { picture: self.picture, subject: subject.into(), camera, stop }
    }
}

fn shoot(
    mut moments: Vec<Moment>,
    start: Instant,
    every: Duration,
    frames: u32,
    look: impl Fn() -> Result<Screen, String>,
    stopped: Receiver<()>,
) -> Vec<Moment> {
    let mut taken = start;
    for _ in 1..frames {
        if moments.last().is_some_and(|m| m.screen.exited.is_some()) {
            break;
        }
        // From the last frame on: a late one must not make the next come too soon.
        let pause = (taken + every).saturating_duration_since(Instant::now());
        if stopped.recv_timeout(pause) != Err(RecvTimeoutError::Timeout) {
            break;
        }
        taken = Instant::now();
        if let Ok(screen) = look() {
            add(&mut moments, (taken - start).as_millis(), screen);
        }
    }
    moments
}

fn add(moments: &mut Vec<Moment>, at: u128, screen: Screen) {
    match moments.last_mut() {
        Some(last) if last.screen.same_as(&screen) => {
            last.to = at;
            last.frames += 1;
        }
        _ => moments.push(Moment { screen, from: at, to: at, frames: 1 }),
    }
}

impl Rolling {
    /// Wait for the end of the film and save it. `gone` tells whether nobody
    /// is waiting for it any more.
    pub fn finish(self, gone: impl Fn() -> bool) -> Result<String, String> {
        while !self.camera.is_finished() {
            if gone() {
                drop(self.stop);
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let moments = self.camera.join().map_err(|_| "the film failed".to_string())?;
        let story = format!("film{}{}\n", self.subject, story(&moments));
        let label = |m: &Moment| if m.from == m.to { format!("{} ms", m.from) } else { format!("{}-{} ms", m.from, m.to) };
        let shots: Vec<(String, Screen)> = moments.into_iter().map(|m| (label(&m), m.screen)).collect();
        Ok(story + &self.picture.save(&shots)?)
    }
}

/// What happened, in words: what moved, and whether it came to rest.
fn story(moments: &[Moment]) -> String {
    let Some(last) = moments.last() else { return ": there was nothing to see".into() };
    if let ([_], Some(code)) = (moments, last.screen.exited) {
        return format!(": the app has exited (code {code}); this is what it left behind");
    }
    let frames: u32 = moments.iter().map(|m| m.frames).sum();
    let length = format!(" ({frames} moments, 0-{} ms): ", last.to);
    if let Some(code) = last.screen.exited {
        return format!("{length}the app had exited by {} ms (code {code})", last.from);
    }
    if moments.len() == 1 {
        return length + "nothing moved";
    }
    let moved: BTreeSet<usize> = moments
        .windows(2)
        .flat_map(|m| m[1].screen.changed_rows(&m[0].screen).unwrap_or_else(|| (0..m[1].screen.rows).collect()))
        .collect();
    let end = if last.to - last.from >= REST_MS { format!("still from {} ms on", last.from) } else { "still moving at the end".into() };
    if moved.is_empty() {
        return length + "only the cursor moved";
    }
    format!("{length}changes on {}, {end}", ranges(&moved.into_iter().collect::<Vec<_>>()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screen::{Cell, Style};

    /// Films an app that shows these letters, one per frame, or has exited at `!`.
    fn film(letters: &'static str) -> Vec<Moment> {
        film_every(10, letters)
    }

    fn film_every(every_ms: u64, letters: &'static str) -> Vec<Moment> {
        let film = Film { picture: Picture { path: String::new(), ruler: false }, frames: letters.len() as u32, every_ms };
        let next = std::sync::Mutex::new(letters.chars());
        let look = move || match next.lock().unwrap().next() {
            Some(c) => Ok(Screen {
                cols: 1,
                rows: 1,
                cells: vec![Cell { ch: c.into(), style: Style::default() }],
                exited: (c == '!').then_some(3),
                ..Default::default()
            }),
            None => Err("no more".into()),
        };
        film.roll("", look).camera.join().unwrap()
    }

    #[test]
    fn moments_that_look_the_same_are_one_picture() {
        let moments = film("aabccc");
        let seen: Vec<_> = moments.iter().map(|m| (m.screen.cells[0].ch.as_str(), m.frames)).collect();
        assert_eq!(seen, [("a", 2), ("b", 1), ("c", 3)]);
        assert!(moments[0].from == 0 && moments[0].to >= 10 && moments[1].from >= 20, "{}", moments[1].from);
    }

    #[test]
    fn the_story_says_how_it_ended() {
        assert!(story(&film_every(61, "abccc")).contains("changes on row 0, still from "));
        assert!(story(&film("abccc")).contains("still moving at the end"), "20 ms are not a rest");
        assert!(story(&film("abcd")).contains("still moving at the end"));
        assert!(story(&film("aaaa")).contains("(4 moments, 0-") && story(&film("aaaa")).ends_with("nothing moved"));
        assert!(story(&film("ab!xxx")).contains("(3 moments") && story(&film("ab!xxx")).ends_with("(code 3)"));
        assert!(story(&film("!")).contains("left behind"));
    }
}
