// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Savings goals. Each call is one transaction.

use folio_core::ports::{GoalRepository, UnitOfWork};
use folio_core::{DomainError, GoalSource, SavingsGoal};
use uuid::Uuid;

use crate::entry::{account_of, category_of};
use crate::{Error, Result};

/// All goals, ordered by name.
pub fn goals<U: UnitOfWork>(uow: &mut U) -> Result<Vec<SavingsGoal>> {
    uow.transaction(|tx| Ok(tx.goals()?))
}

/// Creates the goal or replaces the one with its id. The source must exist, and a newly picked one be active.
pub fn save_goal<U: UnitOfWork>(uow: &mut U, goal: SavingsGoal) -> Result<Uuid> {
    let goal = SavingsGoal::new(goal.id, &goal.name, goal.target_cents, goal.target_date, goal.source, goal.start)?;
    uow.transaction(|tx| {
        let kept = tx.goals()?.iter().any(|g| g.id == goal.id && g.source == goal.source);
        match goal.source {
            GoalSource::Account(id) => {
                if account_of(tx, id)?.archived && !kept {
                    return Err(DomainError::AccountArchived(id).into());
                }
            }
            GoalSource::NetWorth => {}
            GoalSource::Category(id) => {
                if category_of(tx, id)?.archived && !kept {
                    return Err(DomainError::CategoryArchived(id).into());
                }
            }
        }
        tx.save_goal(&goal)?;
        Ok(goal.id)
    })
}

pub fn delete_goal<U: UnitOfWork>(uow: &mut U, id: Uuid) -> Result<Uuid> {
    uow.transaction(|tx| {
        if !tx.goals()?.iter().any(|g| g.id == id) {
            return Err(Error::NotFound(id));
        }
        tx.delete_goal(id)?;
        Ok(id)
    })
}

#[cfg(test)]
mod tests {
    use folio_core::{AccountKind, Currency};
    use std::assert_matches;
    use time::macros::date;

    use super::*;
    use crate::entry::delete_account;
    use crate::entry::tests::Mem;
    use crate::{create_account, create_category, set_account_archived};

    #[test]
    fn goals_need_an_active_source_and_go_with_it() {
        let mut m = Mem::default();
        let a = create_account(&mut m, "Tagesgeld", AccountKind::Savings, Currency::EUR, 0, None).unwrap();
        let c = create_category(&mut m, "Sparen", None, Default::default()).unwrap();
        let goal = |source| SavingsGoal {
            id: Uuid::now_v7(),
            name: " Auto ".into(),
            target_cents: 100,
            target_date: Some(date!(2027 - 01 - 01)),
            source,
            start: date!(2026 - 01 - 01),
        };
        let car = goal(GoalSource::Account(a));
        save_goal(&mut m, car.clone()).unwrap();
        save_goal(&mut m, goal(GoalSource::Category(c))).unwrap();
        assert_eq!(goals(&mut m).unwrap()[0].name, "Auto", "trimmed");
        assert!(save_goal(&mut m, goal(GoalSource::Category(Uuid::now_v7()))).is_err());
        assert!(save_goal(&mut m, SavingsGoal { target_cents: 0, ..car.clone() }).is_err());
        set_account_archived(&mut m, a, true).unwrap();
        save_goal(&mut m, car.clone()).expect("a goal keeps the source it has");
        assert_matches!(save_goal(&mut m, goal(GoalSource::Account(a))), Err(Error::Domain(DomainError::AccountArchived(_))));
        set_account_archived(&mut m, a, false).unwrap();
        delete_account(&mut m, a).unwrap();
        assert_eq!(goals(&mut m).unwrap().len(), 1, "the account's goal went with it");
        assert_matches!(delete_goal(&mut m, car.id), Err(Error::NotFound(_)));
    }
}
