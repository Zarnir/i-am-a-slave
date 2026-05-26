use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};

use crate::error::CoreError;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Budget {
    pub spent_usd: Decimal,
    pub cap_usd: Decimal,
    #[serde(default = "default_warn_pct")]
    pub soft_warn_pct: u8,
}

fn default_warn_pct() -> u8 { 70 }

impl Budget {
    pub fn new(cap_usd: Decimal) -> Self {
        Self {
            spent_usd: Decimal::ZERO,
            cap_usd,
            soft_warn_pct: default_warn_pct(),
        }
    }

    pub fn remaining(&self) -> Decimal {
        let r = self.cap_usd - self.spent_usd;
        if r < Decimal::ZERO { Decimal::ZERO } else { r }
    }

    pub fn exceeded(&self) -> bool {
        self.spent_usd >= self.cap_usd
    }

    pub fn at_warn(&self) -> bool {
        let pct = Decimal::from(self.soft_warn_pct) / Decimal::from(100u32);
        self.spent_usd >= self.cap_usd * pct
    }

    pub fn fraction_spent(&self) -> f64 {
        if self.cap_usd <= Decimal::ZERO { return 0.0; }
        use rust_decimal::prelude::ToPrimitive;
        let s = self.spent_usd.to_f64().unwrap_or(0.0);
        let c = self.cap_usd.to_f64().unwrap_or(1.0);
        (s / c).clamp(0.0, 1.0)
    }
}

/// Thread-safe shared budget tracker. Wraps `Budget` in `Arc<Mutex<>>` so the orchestrator,
/// each story worker, and the TUI can all read/charge concurrently.
#[derive(Clone, Debug)]
pub struct BudgetTracker(Arc<Mutex<Budget>>);

impl BudgetTracker {
    pub fn new(cap_usd: Decimal) -> Self {
        Self(Arc::new(Mutex::new(Budget::new(cap_usd))))
    }

    pub fn from_budget(b: Budget) -> Self {
        Self(Arc::new(Mutex::new(b)))
    }

    pub fn snapshot(&self) -> Budget {
        self.0.lock().expect("budget mutex poisoned").clone()
    }

    /// Charge `amount` against the budget. Returns the new remaining balance, or
    /// `CoreError::BudgetExceeded` if the charge would cross the cap (in which case
    /// the budget is NOT modified).
    pub fn charge(&self, amount: Decimal) -> Result<Decimal, CoreError> {
        let mut b = self.0.lock().expect("budget mutex poisoned");
        let projected = b.spent_usd + amount;
        if projected > b.cap_usd {
            return Err(CoreError::BudgetExceeded { spent: b.spent_usd, cap: b.cap_usd });
        }
        b.spent_usd = projected;
        Ok(b.remaining())
    }

    /// Cheap check: would there be capacity for `reservation` worth of work? Used by
    /// the parallel scheduler's admission control before spawning a new story worker.
    pub fn can_reserve(&self, reservation: Decimal) -> bool {
        let b = self.0.lock().expect("budget mutex poisoned");
        b.spent_usd + reservation <= b.cap_usd
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn usd(s: &str) -> Decimal { Decimal::from_str(s).unwrap() }

    #[test]
    fn new_budget_is_unspent() {
        let b = Budget::new(usd("25.00"));
        assert_eq!(b.spent_usd, Decimal::ZERO);
        assert_eq!(b.remaining(), usd("25.00"));
        assert!(!b.exceeded());
        assert!(!b.at_warn());
    }

    #[test]
    fn warn_threshold_at_70_pct() {
        let mut b = Budget::new(usd("10.00"));
        b.spent_usd = usd("6.99");
        assert!(!b.at_warn());
        b.spent_usd = usd("7.00");
        assert!(b.at_warn());
    }

    #[test]
    fn tracker_charge_succeeds_and_refuses_overcap() {
        let t = BudgetTracker::new(usd("5.00"));
        assert_eq!(t.charge(usd("2.00")).unwrap(), usd("3.00"));
        assert_eq!(t.charge(usd("2.00")).unwrap(), usd("1.00"));
        let err = t.charge(usd("2.00")).unwrap_err();
        assert!(matches!(err, CoreError::BudgetExceeded { .. }));
        // budget unchanged after refused charge: two prior $2 charges leave spent=$4
        assert_eq!(t.snapshot().spent_usd, usd("4.00"));
        assert_eq!(t.snapshot().remaining(), usd("1.00"));
    }

    #[test]
    fn can_reserve_is_non_destructive() {
        let t = BudgetTracker::new(usd("10.00"));
        assert!(t.can_reserve(usd("10.00")));
        assert!(!t.can_reserve(usd("10.01")));
        assert_eq!(t.snapshot().spent_usd, Decimal::ZERO, "can_reserve must not mutate");
    }

    #[test]
    fn fraction_spent_clamps() {
        let mut b = Budget::new(usd("4.00"));
        b.spent_usd = usd("1.00");
        let f = b.fraction_spent();
        assert!((f - 0.25).abs() < 1e-9);
        b.spent_usd = usd("8.00");
        assert!((b.fraction_spent() - 1.0).abs() < 1e-9);
    }
}
