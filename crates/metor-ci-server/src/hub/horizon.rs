//! The snapshot horizon: the highest seq that is final.
//!
//! Testing each event's own `xid < xmin` is not enough: a transaction with a *lower* seq
//! can still be in flight when a higher one is visible. Instead the hub samples the sequence's
//! last value `M`, then takes a fresh xid `X`. Every transaction that drew a seq `<= M` had its
//! xid before `X`, so once some snapshot's `xmin >= X`, all of them have ended and every seq
//! `<= M` is final: committed and visible, or never to appear.

use std::collections::VecDeque;
use std::time::Instant;

use sqlx::PgPool;

use crate::db::sql;

/// A sampled `(M, X)` pair: every seq `<= m` is final once some snapshot has `xmin >= x`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Pair {
    pub m: i64,
    pub x: i64,
    /// When the pair was sampled, for stall reporting.
    pub at: Instant,
}

/// The pairs still waiting on in-flight transactions, and the seq they have released so far.
#[derive(Debug, Default)]
pub(crate) struct Horizon {
    pending: VecDeque<Pair>,
    safe_seq: i64,
}

impl Horizon {
    /// Samples `M`, allocates a fresh xid `X` only when `M` advanced past the highest queued seq,
    /// and releases every pair whose `X` is at or below the current snapshot's `xmin`. Returns the
    /// new safe seq.
    pub async fn advance(&mut self, pool: &PgPool) -> Result<i64, sqlx::Error> {
        let m: i64 = sqlx::query_scalar(sql::HORIZON_SEQ).fetch_one(pool).await?;
        let top = self.pending.back().map_or(self.safe_seq, |p| p.m);
        if m > top {
            let (x, xmin): (i64, i64) = sqlx::query_as(sql::HORIZON_PROBE).fetch_one(pool).await?;
            return Ok(self.apply(m, x, xmin, Instant::now()));
        }
        if !self.pending.is_empty() {
            let xmin: i64 = sqlx::query_scalar(sql::HORIZON_XMIN)
                .fetch_one(pool)
                .await?;
            return Ok(self.release(xmin));
        }
        Ok(self.safe_seq)
    }

    fn apply(&mut self, m: i64, x: i64, xmin: i64, at: Instant) -> i64 {
        let top = self.pending.back().map_or(self.safe_seq, |p| p.m);
        if m > top {
            self.pending.push_back(Pair { m, x, at });
        }
        self.release(xmin)
    }

    fn release(&mut self, xmin: i64) -> i64 {
        while let Some(p) = self.pending.front() {
            if xmin < p.x {
                break;
            }
            self.safe_seq = p.m;
            self.pending.pop_front();
        }
        self.safe_seq
    }

    /// Whether some pair is waiting on an in-flight transaction.
    pub fn is_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// The oldest pair still waiting on an in-flight transaction.
    pub fn oldest(&self) -> Option<Pair> {
        self.pending.front().copied()
    }

    /// The highest seq known to be final.
    pub fn safe_seq(&self) -> i64 {
        self.safe_seq
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn releases_in_order_once_xmin_passes() {
        let now = Instant::now();
        let mut h = Horizon::default();
        // Nothing in flight: released at once.
        assert_eq!(h.apply(5, 100, 100, now), 5);
        // A writer with xid 101 holds seq 6; seq 7 committed by a later xid.
        assert_eq!(h.apply(7, 103, 101, now), 5);
        assert_eq!(h.apply(9, 105, 101, now), 5);
        assert_eq!(h.apply(9, 106, 104, now), 7);
        assert_eq!(h.apply(9, 107, 107, now), 9);
        assert!(!h.is_pending());
    }

    #[test]
    fn no_new_pair_without_new_seq() {
        let now = Instant::now();
        let mut h = Horizon::default();
        assert_eq!(h.apply(0, 10, 9, now), 0);
        assert!(!h.is_pending());
        assert_eq!(h.apply(3, 11, 9, now), 0);
        assert_eq!(h.apply(3, 12, 9, now), 0);
        assert_eq!(h.oldest().map(|p| p.x), Some(11));
    }
}
