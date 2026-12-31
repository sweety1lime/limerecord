//! Which game the last minutes belong to. With two games open the one in front at the moment of
//! saving may be the one that has just been switched to.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use limerecord_common::game::Game;

/// Looks further apart than this have nothing to do with each other: the computer has slept.
const GAP: Duration = Duration::from_secs(5);

struct Stretch {
    /// `None` for the desktop, without any game running.
    title: Option<String>,
    from: Instant,
    until: Instant,
}

struct Played {
    game: Game,
    /// When it was in front for the first time and for the last one.
    first: Instant,
    last: Instant,
    running: bool,
}

#[derive(Default)]
pub struct History {
    /// The oldest first. While a game runs and something else is in front there is none.
    stretches: VecDeque<Stretch>,
    games: Vec<Played>,
    looked: Option<Instant>,
}

impl History {
    /// Belongs to every look at the window in front. The current game is the last one that runs,
    /// and `in_front` tells whether its window is. Nothing older than `kept` is remembered.
    pub fn look(&mut self, running: &[Game], in_front: bool, now: Instant, kept: Duration) {
        for played in &mut self.games {
            played.running = running.contains(&played.game);
        }
        if let Some(game) = running.last().filter(|_| in_front) {
            match self.games.iter_mut().find(|played| played.game == *game) {
                Some(played) => played.last = now,
                None => self.games.push(Played {
                    game: game.clone(),
                    first: now,
                    last: now,
                    running: true,
                }),
            }
        }
        let outdated = |time: Instant| now.duration_since(time) > kept;
        self.games
            .retain(|played| played.running || !outdated(played.last));

        let before = self.looked.replace(now);
        let from = before
            .filter(|before| now.duration_since(*before) <= GAP)
            .unwrap_or(now);
        if in_front || running.is_empty() {
            let title = running.last().map(|game| game.title.clone());
            match self.stretches.back_mut() {
                Some(last) if last.title == title && last.until == from => last.until = now,
                _ => self.stretches.push_back(Stretch {
                    title,
                    from,
                    until: now,
                }),
            }
        }
        while self
            .stretches
            .front()
            .is_some_and(|stretch| outdated(stretch.until))
        {
            self.stretches.pop_front();
        }
    }

    /// Where the replay of a game begins that reaches back to `since` at most: the desktop from
    /// before is none of it. `None` without a game.
    pub fn began(&self, since: Option<Instant>) -> Option<Instant> {
        let current = self
            .games
            .iter()
            .filter(|played| played.running)
            .max_by_key(|played| played.last)?;
        // A game that was started again after a crash goes on, and so does one that another game
        // has only interrupted.
        self.games
            .iter()
            .filter(|played| played.running || played.game.title == current.game.title)
            .filter(|played| since.is_none_or(|since| played.last >= since))
            .map(|played| played.first)
            .min()
            .or(Some(current.first))
    }

    /// Whose the time after `since` is: the game that was in front for most of it, or `None` for
    /// the desktop.
    pub fn owner(&self, since: Option<Instant>) -> Option<&str> {
        let mut shares: Vec<(Option<&str>, Duration)> = Vec::new();
        // The latest first: it wins a tie.
        for stretch in self.stretches.iter().rev() {
            let from = since.map_or(stretch.from, |since| since.max(stretch.from));
            let time = stretch.until.saturating_duration_since(from);
            let title = stretch.title.as_deref();
            match shares.iter_mut().find(|(known, _)| *known == title) {
                Some((_, share)) => *share += time,
                None => shares.push((title, time)),
            }
        }
        let longest = shares.iter().map(|(_, share)| *share).max()?;
        let (title, _) = shares.iter().find(|(_, share)| *share == longest)?;
        *title
    }

    /// Whether the video may take the size of the current game. While most of the replay belongs
    /// to another game that still runs, a look at this one must not cut it in two.
    pub fn leads(&self, title: &str, since: Option<Instant>) -> bool {
        let runs = |owner: &str| {
            let mut games = self.games.iter();
            games.any(|played| played.running && played.game.title == owner)
        };
        self.owner(since)
            .is_none_or(|owner| owner == title || !runs(owner))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEPT: Duration = Duration::from_secs(600);

    fn game(title: &str) -> Game {
        Game {
            pid: title.len() as u32,
            exe: format!("{title}.exe"),
            title: title.into(),
        }
    }

    /// Plays through a list of seconds, games that run and whether the last of them is in front.
    struct Play {
        history: History,
        start: Instant,
        now: Instant,
    }

    impl Play {
        fn new() -> Self {
            let start = Instant::now() + KEPT;
            Self {
                history: History::default(),
                start,
                now: start,
            }
        }

        fn pass(&mut self, seconds: u64, running: &[&str], in_front: bool) -> &mut Self {
            let running: Vec<Game> = running.iter().map(|title| game(title)).collect();
            for _ in 0..seconds {
                self.now += Duration::from_secs(1);
                self.history.look(&running, in_front, self.now, KEPT);
            }
            self
        }

        fn since(&self) -> Option<Instant> {
            Some(self.now - KEPT)
        }

        /// Second at which a replay of now begins.
        fn began(&self) -> Option<u64> {
            let began = self.history.began(self.since())?;
            Some((began - self.start).as_secs())
        }

        fn owner(&self) -> Option<&str> {
            let since = self.since().max(self.history.began(self.since()));
            self.history.owner(since)
        }
    }

    #[test]
    fn a_glance_at_another_game_changes_nothing() {
        let mut play = Play::new();
        play.pass(60, &[], false).pass(300, &["GTA"], true);
        assert_eq!((play.owner(), play.began()), (Some("GTA"), Some(61)));
        // The other one is new, so it has only just begun.
        play.pass(20, &["GTA", "Cell"], true);
        assert_eq!((play.owner(), play.began()), (Some("GTA"), Some(61)));
        assert!(!play.history.leads("Cell", play.since()));
        assert!(play.history.leads("GTA", play.since()));
        // Its last seconds are its own all the same.
        let last = Some(play.now - Duration::from_secs(10));
        assert_eq!(play.history.owner(last), Some("Cell"));
        play.pass(400, &["GTA", "Cell"], true);
        assert_eq!(play.owner(), Some("Cell"));
        assert!(play.history.leads("Cell", play.since()));
    }

    #[test]
    fn a_game_forgotten_in_the_background_does_not_count() {
        let mut play = Play::new();
        play.pass(100, &["Idle"], true).pass(2000, &["Idle"], false);
        assert_eq!(play.owner(), None);
        play.pass(60, &["Idle", "GTA"], true);
        assert_eq!((play.owner(), play.began()), (Some("GTA"), Some(2101)));
    }

    #[test]
    fn what_was_played_last_keeps_its_name_for_a_while() {
        let mut play = Play::new();
        play.pass(500, &["GTA"], true).pass(100, &[], false);
        assert_eq!((play.owner(), play.began()), (Some("GTA"), None));
        play.pass(400, &[], false);
        assert_eq!(play.owner(), None);
    }

    #[test]
    fn a_game_that_was_started_again_goes_on() {
        let mut play = Play::new();
        play.pass(200, &["GTA"], true).pass(30, &[], false);
        let again = [Game {
            pid: 77,
            ..game("GTA")
        }];
        play.now += Duration::from_secs(1);
        play.history.look(&again, true, play.now, KEPT);
        assert_eq!(play.began(), Some(1));
        // Another one begins with itself.
        let mut play = Play::new();
        play.pass(200, &["GTA"], true).pass(30, &[], false);
        play.pass(5, &["Cell"], true);
        assert_eq!(play.began(), Some(231));
        assert!(play.history.leads("Cell", play.since()));
    }

    #[test]
    fn a_sleep_belongs_to_nobody() {
        let mut play = Play::new();
        play.pass(20, &["GTA"], true);
        play.now += Duration::from_secs(300);
        play.pass(40, &["GTA", "Cell"], true);
        assert_eq!(play.owner(), Some("Cell"));
    }
}
