//! Очередь воспроизведения: контекст (альбом/плейлист) + ручная очередь сверху.

use std::collections::VecDeque;

use rand::seq::SliceRandom;
use sp_proto::{Repeat, Track};

#[derive(Debug, Default)]
pub struct Queue {
    context: Vec<Track>,
    /// Порядок проигрывания контекста (индексы в `context`).
    order: Vec<usize>,
    /// Позиция в `order`.
    pos: usize,
    user: VecDeque<Track>,
    current: Option<Track>,
    /// Текущий трек взят из ручной очереди, а не из контекста.
    current_from_user: bool,
    pub context_name: Option<String>,
    pub shuffle: bool,
    pub repeat: Repeat,
}

impl Queue {
    pub fn current(&self) -> Option<&Track> {
        self.current.as_ref()
    }

    /// Заменяет контекст и ставит текущим трек `index`.
    pub fn set_context(
        &mut self,
        tracks: Vec<Track>,
        index: usize,
        name: Option<String>,
    ) -> Option<Track> {
        if tracks.is_empty() {
            return None;
        }
        let index = index.min(tracks.len() - 1);
        self.context = tracks;
        self.context_name = name;
        self.order = (0..self.context.len()).collect();
        self.pos = index;
        if self.shuffle {
            self.reshuffle_keep(index);
        }
        self.current_from_user = false;
        self.current = Some(self.context[self.order[self.pos]].clone());
        self.current.clone()
    }

    pub fn enqueue(&mut self, tracks: impl IntoIterator<Item = Track>) {
        self.user.extend(tracks);
    }

    pub fn clear_upcoming(&mut self) {
        self.user.clear();
        self.context.truncate(0);
        self.order.clear();
        self.pos = 0;
        if let Some(cur) = self.current.clone() {
            self.context.push(cur);
            self.order.push(0);
        }
        self.current_from_user = false;
    }

    /// Следующий трек. `auto` — трек закончился сам (для repeat one).
    pub fn advance(&mut self, auto: bool) -> Option<Track> {
        if auto && self.repeat == Repeat::One && self.current.is_some() {
            return self.current.clone();
        }
        if let Some(t) = self.user.pop_front() {
            self.current = Some(t);
            self.current_from_user = true;
            return self.current.clone();
        }
        if self.order.is_empty() {
            self.current = None;
            return None;
        }
        let next = if self.current_from_user {
            self.pos + 1
        } else {
            self.pos + 1
        };
        if next < self.order.len() {
            self.pos = next;
        } else if self.repeat != Repeat::Off {
            if self.shuffle {
                self.order.shuffle(&mut rand::rng());
            }
            self.pos = 0;
        } else {
            self.current = None;
            self.current_from_user = false;
            return None;
        }
        self.current_from_user = false;
        self.current = Some(self.context[self.order[self.pos]].clone());
        self.current.clone()
    }

    /// Что заиграет следующим (для предзагрузки), без изменения состояния.
    pub fn peek_next(&self) -> Option<&Track> {
        if self.repeat == Repeat::One {
            return self.current.as_ref();
        }
        if let Some(t) = self.user.front() {
            return Some(t);
        }
        let next = self.pos + 1;
        if next < self.order.len() {
            Some(&self.context[self.order[next]])
        } else if self.repeat == Repeat::All && !self.order.is_empty() && !self.shuffle {
            Some(&self.context[self.order[0]])
        } else {
            None
        }
    }

    pub fn back(&mut self) -> Option<Track> {
        if self.order.is_empty() {
            return self.current.clone();
        }
        if self.current_from_user {
            // вернуться к треку контекста, на котором остановились
            self.current_from_user = false;
        } else if self.pos > 0 {
            self.pos -= 1;
        } else if self.repeat == Repeat::All {
            self.pos = self.order.len() - 1;
        }
        self.current = Some(self.context[self.order[self.pos]].clone());
        self.current.clone()
    }

    /// Переход к элементу `index` из `upcoming()`.
    pub fn jump_to(&mut self, index: usize) -> Option<Track> {
        if index < self.user.len() {
            self.user.drain(..index);
            return self.advance(false);
        }
        let ctx_index = index - self.user.len();
        self.user.clear();
        let target = self.pos + 1 + ctx_index;
        if target >= self.order.len() {
            return None;
        }
        self.pos = target;
        self.current_from_user = false;
        self.current = Some(self.context[self.order[self.pos]].clone());
        self.current.clone()
    }

    pub fn upcoming(&self, limit: usize) -> Vec<Track> {
        self.user
            .iter()
            .cloned()
            .chain(
                self.order
                    .iter()
                    .skip(self.pos + 1)
                    .map(|&i| self.context[i].clone()),
            )
            .take(limit)
            .collect()
    }

    pub fn upcoming_len(&self) -> usize {
        self.user.len() + self.order.len().saturating_sub(self.pos + 1)
    }

    pub fn set_shuffle(&mut self, on: bool) {
        if on == self.shuffle {
            return;
        }
        self.shuffle = on;
        if self.order.is_empty() {
            return;
        }
        let cur = self.order[self.pos];
        if on {
            self.reshuffle_keep(cur);
        } else {
            self.order = (0..self.context.len()).collect();
            self.pos = cur;
        }
    }

    /// Перемешивает порядок, ставя `keep` первым.
    fn reshuffle_keep(&mut self, keep: usize) {
        let mut rest: Vec<usize> = (0..self.context.len()).filter(|&i| i != keep).collect();
        rest.shuffle(&mut rand::rng());
        self.order = std::iter::once(keep).chain(rest).collect();
        self.pos = 0;
    }

    /// Обновляет метаданные текущего трека (например, после TrackChanged от плеера).
    pub fn patch_current(&mut self, f: impl FnOnce(&mut Track)) {
        if let Some(t) = self.current.as_mut() {
            f(t);
        }
    }

    /// Ставит трек текущим без контекста (одиночный трек).
    pub fn set_single(&mut self, track: Track) -> Option<Track> {
        self.set_context(vec![track], 0, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(n: u32) -> Track {
        Track {
            uri: format!("spotify:track:{n}"),
            name: format!("t{n}"),
            artists: vec![],
            album: String::new(),
            album_uri: None,
            duration_ms: 1000,
            cover: None,
            cover_small: None,
        }
    }

    fn names(q: &Queue) -> Vec<String> {
        q.upcoming(100).into_iter().map(|t| t.name).collect()
    }

    #[test]
    fn linear_playback() {
        let mut q = Queue::default();
        assert_eq!(
            q.set_context(vec![t(1), t(2), t(3)], 0, None).unwrap().name,
            "t1"
        );
        assert_eq!(q.advance(true).unwrap().name, "t2");
        assert_eq!(q.advance(true).unwrap().name, "t3");
        assert!(q.advance(true).is_none());
    }

    #[test]
    fn user_queue_goes_first_and_resumes_context() {
        let mut q = Queue::default();
        q.set_context(vec![t(1), t(2), t(3)], 0, None);
        q.enqueue([t(9)]);
        assert_eq!(names(&q), ["t9", "t2", "t3"]);
        assert_eq!(q.advance(false).unwrap().name, "t9");
        assert_eq!(q.advance(false).unwrap().name, "t2");
        assert_eq!(q.peek_next().unwrap().name, "t3");
    }

    #[test]
    fn back_and_repeat() {
        let mut q = Queue::default();
        q.set_context(vec![t(1), t(2)], 1, None);
        assert_eq!(q.back().unwrap().name, "t1");
        assert_eq!(q.back().unwrap().name, "t1");
        q.repeat = Repeat::All;
        q.advance(true);
        assert_eq!(q.advance(true).unwrap().name, "t1");
        q.repeat = Repeat::One;
        assert_eq!(q.advance(true).unwrap().name, "t1");
        assert_eq!(q.advance(false).unwrap().name, "t2");
    }

    #[test]
    fn shuffle_keeps_current_and_all_tracks() {
        let mut q = Queue::default();
        q.set_context((0..20).map(t).collect(), 5, None);
        q.set_shuffle(true);
        assert_eq!(q.current().unwrap().name, "t5");
        let mut up = names(&q);
        up.sort();
        assert_eq!(up.len(), 19);
        q.set_shuffle(false);
        assert_eq!(names(&q).first().unwrap(), "t6");
    }

    #[test]
    fn jump() {
        let mut q = Queue::default();
        q.set_context(vec![t(1), t(2), t(3), t(4)], 0, None);
        q.enqueue([t(8), t(9)]);
        assert_eq!(q.jump_to(1).unwrap().name, "t9");
        assert_eq!(q.jump_to(1).unwrap().name, "t3");
        assert_eq!(names(&q), ["t4"]);
    }
}
