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

/// Creates the goal or replaces the one with its id. The source must exist and be active.
pub fn save_goal<U: UnitOfWork>(uow: &mut U, goal: SavingsGoal) -> Result<Uuid> {
    let goal = SavingsGoal::new(goal.id, &goal.name, goal.target_cents, goal.target_date, goal.source, goal.start)?;
    uow.transaction(|tx| {
        match goal.source {
            GoalSource::Account(id) => {
                if account_of(tx, id)?.archived {
                    return Err(DomainError::AccountArchived(id).into());
                }
            }
            GoalSource::Category(id) => {
                if category_of(tx, id)?.archived {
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
