//! Who gets a free slot of a `resource:<slug>` pool. The rule is the same for pools inside one
//! repository and for pools shared between projects; each store carries out the plan itself.

use chrono::{DateTime, Duration, Utc};

/// How long a free slot is held for the first agent in the queue before the next one gets it.
pub const SLOT_HOLD_SECONDS: i64 = 300;

/// An agent waiting for a slot, in queue order.
#[derive(Debug, Clone)]
pub struct Waiter {
    pub queue_id: String,
    /// When it was told that a slot is held for it.
    pub told_at: Option<DateTime<Utc>>,
    /// Its session has ended, so it can't take the slot.
    pub gone: bool,
}

/// What has to change in a queue so that every free slot is held for somebody in line.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct QueuePlan {
    /// Lose their place: a slot was held for them in vain, or they are gone.
    pub drop: Vec<String>,
    /// Get a slot held from now on.
    pub tell: Vec<String>,
    /// Were told, but the slot is taken after all. They are told again when one is free.
    pub untell: Vec<String>,
}

impl QueuePlan {
    pub fn is_empty(&self) -> bool {
        self.drop.is_empty() && self.tell.is_empty() && self.untell.is_empty()
    }
}

pub fn plan(waiters: &[Waiter], free_slots: usize, now: DateTime<Utc>) -> QueuePlan {
    let mut plan = QueuePlan::default();
    let mut served = 0;
    for w in waiters {
        if served >= free_slots {
            if w.told_at.is_some() {
                plan.untell.push(w.queue_id.clone());
            }
            continue;
        }
        let lapsed = w
            .told_at
            .is_some_and(|t| now - t >= Duration::seconds(SLOT_HOLD_SECONDS));
        if w.gone || lapsed {
            plan.drop.push(w.queue_id.clone());
            continue;
        }
        if w.told_at.is_none() {
            plan.tell.push(w.queue_id.clone());
        }
        served += 1;
    }
    plan
}

#[cfg(test)]
mod tests {
    use super::*;

    fn waiter(id: &str, told_seconds_ago: Option<i64>, gone: bool) -> Waiter {
        Waiter {
            queue_id: id.to_string(),
            told_at: told_seconds_ago.map(|s| at() - Duration::seconds(s)),
            gone,
        }
    }

    fn at() -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000, 0).unwrap()
    }

    #[test]
    fn test_free_slots_go_to_the_front_of_the_queue() {
        let queue = [
            waiter("late", Some(SLOT_HOLD_SECONDS), false),
            waiter("gone", None, true),
            waiter("told", Some(10), false),
            waiter("next", None, false),
            waiter("last", None, false),
        ];
        let p = plan(&queue, 2, at());
        assert_eq!(p.drop, ["late", "gone"]);
        assert_eq!(p.tell, ["next"]);
        assert!(p.untell.is_empty());
    }

    #[test]
    fn test_nobody_loses_a_place_while_all_slots_are_taken() {
        let queue = [
            waiter("told", Some(SLOT_HOLD_SECONDS * 2), false),
            waiter("gone", None, true),
        ];
        let p = plan(&queue, 0, at());
        assert!(p.drop.is_empty() && p.tell.is_empty());
        assert_eq!(p.untell, ["told"]);
    }
}
