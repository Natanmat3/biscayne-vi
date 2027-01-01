//! Even game ticks under non-Streamline frame generation (XeSS FG / FSR FG).
//!
//! Adapted from potatogamersauce/potato-launcher v5.0.9 (GPL-3.0-or-later).
//! The title advances its world by the interval between simulation ticks, so
//! paired ticks (e.g. 5 ms followed by 90 ms when XeLL returns 0.0 ms on a
//! GPU-bound 4 GB card) cause visible judder even if generated presents are
//! paced. Holding each tick to at least `SHARE` (85%) of the smoothed interval
//! (capped at `MOST` = 60 ms) breaks paired bursts while adding 0 ms when ticks
//! are already evenly spaced.
//!
//! `LARP_FG_EVEN_TICKS`: minimum share in percent (default `0` = off; e.g. `85`
//! to opt in). Default off in Pass 21.1 after RTX 3050 4 GB telemetry showed
//! update-thread holds compounding late GPU frames (`+13.8 ms` longest present).

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const DEFAULT_SHARE: u32 = 0;
#[cfg(test)]
const SHARE: u32 = 85;
/// A longer gap between ticks is a load or pause and resets the running mean.
const PAUSE: Duration = Duration::from_millis(250);
/// Upper bound on how long a single tick may be held back.
const MOST: Duration = Duration::from_millis(60);

#[derive(Default)]
struct Ticks {
    last: Option<Instant>,
    usual: Option<Duration>,
}

impl Ticks {
    /// Earliest instant a tick arriving at `now` should begin.
    fn start(&self, now: Instant, share: u32) -> Instant {
        let (Some(last), Some(usual)) = (self.last, self.usual) else {
            return now;
        };
        let earliest = last + (usual * share / 100).min(MOST);
        earliest.clamp(now, now + MOST)
    }

    /// Record that a tick actually started at `now`.
    fn started(&mut self, now: Instant) {
        let step = self.last.replace(now).map(|last| now - last);
        self.usual = match (step, self.usual) {
            (Some(step), _) if step > PAUSE => None,
            (Some(step), Some(usual)) => Some((usual * 7 + step) / 8),
            (step, None) => step,
            (None, usual) => usual,
        };
    }
}

fn parse_share(raw: Option<&str>) -> u32 {
    raw.and_then(|v| {
        let trimmed = v.trim();
        if trimmed.eq_ignore_ascii_case("off") || trimmed.eq_ignore_ascii_case("false") {
            Some(0)
        } else if trimmed.eq_ignore_ascii_case("on") || trimmed.eq_ignore_ascii_case("true") {
            Some(85)
        } else {
            trimmed.parse::<u32>().ok()
        }
    })
    .unwrap_or(DEFAULT_SHARE)
    .min(100)
}

fn share() -> u32 {
    static SHARE_ASKED: OnceLock<u32> = OnceLock::new();
    *SHARE_ASKED.get_or_init(|| {
        let share = parse_share(std::env::var("LARP_FG_EVEN_TICKS").ok().as_deref());
        if share != 0 {
            tracing::info!(
                share,
                "frame generation: even tick spacing (LARP_FG_EVEN_TICKS, 0 = off)"
            );
        }
        share
    })
}

/// Holds the title's next tick back until it is due; called on the update
/// thread before each tick while XeSS FG or FSR FG is actively generating.
pub(crate) fn wait() {
    static TICKS: Mutex<Ticks> = Mutex::new(Ticks { last: None, usual: None });
    let share = share();
    if share == 0 {
        return;
    }
    let now = Instant::now();
    let until = TICKS.lock().unwrap_or_else(|e| e.into_inner()).start(now, share);
    if until > now {
        std::thread::sleep(until - now);
    }
    let started = Instant::now();
    TICKS.lock().unwrap_or_else(|e| e.into_inner()).started(started);
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: fn(u64) -> Duration = Duration::from_millis;

    fn run(ticks: &mut Ticks, mut now: Instant, after: &[u64], n: usize) -> (Instant, Vec<u64>) {
        let mut steps = Vec::new();
        for i in 0..n {
            let start = ticks.start(now + MS(after[i % after.len()]), SHARE);
            ticks.started(start);
            steps.push((start - now).as_millis() as u64);
            now = start;
        }
        (now, steps)
    }

    #[test]
    fn pairs_are_parted() {
        let mut ticks = Ticks::default();
        let begin = Instant::now();
        ticks.started(begin);
        let (_, steps) = run(&mut ticks, begin, &[5, 90], 40);
        assert!(steps[30..].iter().all(|s| (35..=90).contains(s)), "{steps:?}");
    }

    #[test]
    fn even_ticks_are_not_held() {
        let mut ticks = Ticks::default();
        let begin = Instant::now();
        ticks.started(begin);
        let (_, steps) = run(&mut ticks, begin, &[45, 48, 42], 60);
        assert_eq!(steps[..3], [45, 48, 42]);
        assert_eq!(steps.iter().sum::<u64>(), 45 * 60);
    }

    #[test]
    fn a_faster_title_is_followed_and_a_load_forgotten() {
        let mut ticks = Ticks::default();
        let begin = Instant::now();
        ticks.started(begin);
        let (now, _) = run(&mut ticks, begin, &[50], 20);
        let (now, steps) = run(&mut ticks, now, &[25], 60);
        assert_eq!(steps[59], 25);
        let taken: u64 = steps.iter().sum();
        assert!(taken < 2_100, "{taken}");
        let (now, steps) = run(&mut ticks, now, &[3_000], 1);
        assert_eq!(steps, [3_000]);
        let (_, steps) = run(&mut ticks, now, &[1], 1);
        assert_eq!(steps, [1]);
    }

    #[test]
    fn parses_env_values_and_clamps() {
        assert_eq!(parse_share(None), 0);
        assert_eq!(parse_share(Some("0")), 0);
        assert_eq!(parse_share(Some("off")), 0);
        assert_eq!(parse_share(Some("on")), 85);
        assert_eq!(parse_share(Some("75")), 75);
        assert_eq!(parse_share(Some("200")), 100);
        assert_eq!(parse_share(Some("bad")), 0);
    }
}
