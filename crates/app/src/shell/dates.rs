// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Periods, calendar months and the day numbers the date pickers use.

use super::chart::model;
use folio_ui::{App, DateParts, RangePick};
use slint::{ComponentHandle, Model, ModelRc};
use time::{Date, Month};

pub(super) use folio_workflow::today;

/// The periods every page offers. Months, quarters and years count from today's: 0 is the running one,
/// -1 the one before, so the arrows can step through them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Period {
    Month(i32),
    Quarter(i32),
    Last3Months,
    Year(i32),
    Last2Years,
    Last5Years,
    /// A range picked by hand, both days included.
    Custom(Date, Date),
    /// From a day on, without an end: what is dated ahead stays in view.
    Since(Date),
}

impl Default for Period {
    fn default() -> Self {
        Self::ThisMonth
    }
}

/// How far the arrows reach: further out, months leave the calendar.
const REACH: i32 = 600;

#[allow(non_upper_case_globals)]
impl Period {
    pub const ThisMonth: Self = Self::Month(0);
    pub const ThisQuarter: Self = Self::Quarter(0);
    pub const ThisYear: Self = Self::Year(0);

    /// The named ones, in the order of the menu.
    pub(super) const ALL: [Self; 6] =
        [Self::ThisMonth, Self::ThisQuarter, Self::Last3Months, Self::ThisYear, Self::Last2Years, Self::Last5Years];

    /// Its place in the menu; a picked range follows the named periods, and one the arrows reached has none.
    pub(super) fn index(self) -> i32 {
        let named = Self::ALL.iter().position(|p| *p == self);
        let custom = matches!(self, Self::Custom(..) | Self::Since(_)).then_some(Self::ALL.len());
        named.or(custom).and_then(|i| i32::try_from(i).ok()).unwrap_or(-1)
    }

    /// The one `by` further on; a rolling or picked range stays.
    pub(super) fn step(self, by: i32) -> Self {
        let moved = |n: i32| n.saturating_add(by).clamp(-REACH, REACH);
        match self {
            Self::Month(n) => Self::Month(moved(n)),
            Self::Quarter(n) => Self::Quarter(moved(n)),
            Self::Year(n) => Self::Year(moved(n)),
            other => other,
        }
    }

    /// What the arrows step (1 month, 2 quarter, 3 year, 0 nothing) and where it begins.
    pub(super) fn at(self, today: Date) -> folio_ui::PeriodAt {
        let unit = match self {
            Self::Month(_) => 1,
            Self::Quarter(_) => 2,
            Self::Year(_) => 3,
            _ => 0,
        };
        let from = self.bounds(today).0.filter(|_| unit != 0);
        folio_ui::PeriodAt { unit, month: from.map_or(0, |d| u8::from(d.month()).into()), year: from.map_or(0, Date::year) }
    }

    /// Its length in months; a picked range has none.
    pub(super) fn months(self) -> i32 {
        match self {
            Self::Month(_) => 1,
            Self::Quarter(_) | Self::Last3Months => 3,
            Self::Year(_) => 12,
            Self::Last2Years => 24,
            Self::Last5Years => 60,
            Self::Custom(..) | Self::Since(_) => 0,
        }
    }

    /// First and last day, both included; `None` is open.
    pub(super) fn bounds(self, today: Date) -> (Option<Date>, Option<Date>) {
        let first = |d: Date| d.replace_day(1).unwrap_or(d);
        let previous = |d: Date| first(first(d).previous_day().unwrap_or(d));
        // The running one is open at its end: what is dated ahead belongs to it.
        let stepped = |start: Option<Date>, n: i32| {
            let start = start.and_then(|d| month_from(d, n * self.months()));
            let next = start.and_then(|d| month_from(d, self.months()));
            (start, next.filter(|_| n != 0).and_then(Date::previous_day))
        };
        match self {
            Self::Month(n) => stepped(Some(first(today)), n),
            Self::Quarter(n) => {
                let month = Month::try_from((u8::from(today.month()) - 1) / 3 * 3 + 1).ok();
                stepped(month.and_then(|m| first(today).replace_month(m).ok()), n)
            }
            Self::Year(n) => stepped(today.replace_ordinal(1).ok(), n),
            Self::Last3Months => (Some(previous(previous(today))), None),
            Self::Last2Years | Self::Last5Years => (month_from(today, 1 - self.months()), None),
            Self::Custom(from, to) => (Some(from), Some(to)),
            Self::Since(from) => (Some(from), None),
        }
    }

    /// First and last day to count; a period still running ends today.
    pub(super) fn days(self, today: Date) -> (Date, Date) {
        let (from, to) = self.bounds(today);
        (from.unwrap_or(today), to.unwrap_or(today))
    }

    /// The stretch of the period before that figures are compared with: for a period still running as
    /// many days as have passed, from where its predecessor began; for a picked range the same number
    /// of days right before it.
    pub(super) fn before(self, today: Date) -> (Date, Date) {
        let (from, to) = self.days(today);
        let eve = from.previous_day().unwrap_or(from);
        if let Self::Custom(..) | Self::Since(_) = self {
            return (eve.checked_sub(to - from).unwrap_or(eve), eve);
        }
        let start = month_from(from, -self.months()).unwrap_or(from);
        let end = if to < today { eve } else { start.checked_add(to - from).map_or(eve, |d| d.min(eve)) };
        (start, end)
    }
}

/// A day as the calendar numbers it: year * 512 + month * 32 + day. It stays below 2^24: Slint
/// computes in `f32`, where larger numbers lose their last digit.
pub(super) fn key(d: Date) -> i32 {
    d.year() * 512 + i32::from(u8::from(d.month())) * 32 + i32::from(d.day())
}

pub(super) fn day(key: i32) -> Option<Date> {
    let month = Month::try_from(u8::try_from(key / 32 % 16).ok()?).ok()?;
    Date::from_calendar_date(key / 512, month, u8::try_from(key % 32).ok()?).ok()
}

pub(super) fn parts(date: Date) -> DateParts {
    DateParts {
        weekday: date.weekday().number_from_monday().into(),
        day: date.day().into(),
        month: u8::from(date.month()).into(),
        year: date.year(),
    }
}

/// The first day of the month `by` months from the one of `d`.
pub(super) fn month_from(d: Date, by: i32) -> Option<Date> {
    let months = d.year() * 12 + i32::from(u8::from(d.month())) - 1 + by;
    let month = Month::try_from(u8::try_from(months.rem_euclid(12) + 1).ok()?).ok()?;
    Date::from_calendar_date(months.div_euclid(12), month, 1).ok()
}

/// The range after a click on `picked`: a first click starts it, a second ends it, a third starts over.
fn clicked((from, to): (i32, i32), picked: i32) -> (i32, i32) {
    match (from, to) {
        (0, _) => (picked, 0),
        (_, 0) => (from.min(picked), from.max(picked)),
        _ => (picked, 0),
    }
}

/// The month `d` is in, as a calendar draws it.
pub(super) fn month_of(d: Date) -> folio_ui::Month {
    let first = d.replace_day(1).unwrap_or(d);
    folio_ui::Month {
        year: d.year(),
        month: u8::from(d.month()).into(),
        lead: first.weekday().number_days_from_monday().into(),
        days: d.month().length(d.year()).into(),
    }
}

/// The two months from `first` on, as the range picker shows them.
fn two_months(first: Date) -> ModelRc<folio_ui::Month> {
    let months: Vec<folio_ui::Month> = [0, 1].into_iter().filter_map(|by| month_from(first, by)).map(month_of).collect();
    model(months)
}

/// Where the picker starts: at a picked range's start, else at the month that today ends.
fn first_shown(from: i32, two: bool) -> Option<Date> {
    day(from).or_else(|| month_from(today(), if two { -1 } else { 0 }))
}

/// The two months `by` months from the ones shown.
fn paged(shown: &ModelRc<folio_ui::Month>, by: i32) -> Option<ModelRc<folio_ui::Month>> {
    let first = shown.row_data(0).and_then(|m| day(m.year * 512 + m.month * 32 + 1))?;
    month_from(first, by).map(two_months)
}

/// The range picker, the same for every page that has one.
pub(super) fn wire(app: &App) {
    let range = app.global::<RangePick>();
    let weak = app.as_weak();
    range.on_open(move |two, from, to| {
        let Some(app) = weak.upgrade() else { return };
        let range = app.global::<RangePick>();
        range.set_today(key(today()));
        range.set_from(from);
        range.set_to(to);
        if let Some(first) = first_shown(from, two) {
            range.set_months(two_months(first));
        }
    });
    let weak = app.as_weak();
    range.on_page(move |by| {
        let Some(app) = weak.upgrade() else { return };
        let range = app.global::<RangePick>();
        if let Some(months) = paged(&range.get_months(), by) {
            range.set_months(months);
        }
    });
    let weak = app.as_weak();
    range.on_pick_day(move |picked| {
        let Some(app) = weak.upgrade() else { return };
        let range = app.global::<RangePick>();
        let (from, to) = clicked((range.get_from(), range.get_to()), picked);
        range.set_from(from);
        range.set_to(to);
    });
}

#[cfg(test)]
mod tests {
    use time::macros::date;

    use super::*;

    #[test]
    fn periods_cover_whole_months() {
        let today = date!(2026 - 01 - 15);
        let from = |p: Period| p.bounds(today);
        assert_eq!(from(Period::ThisMonth), (Some(date!(2026 - 01 - 01)), None));
        assert_eq!(from(Period::Month(-1)), (Some(date!(2025 - 12 - 01)), Some(date!(2025 - 12 - 31))));
        assert_eq!(from(Period::ThisQuarter), (Some(date!(2026 - 01 - 01)), None));
        assert_eq!(Period::ThisQuarter.bounds(date!(2026 - 12 - 31)), (Some(date!(2026 - 10 - 01)), None));
        assert_eq!(from(Period::Last3Months), (Some(date!(2025 - 11 - 01)), None));
        assert_eq!(from(Period::ThisYear), (Some(date!(2026 - 01 - 01)), None));
        assert_eq!(from(Period::Year(-1)), (Some(date!(2025 - 01 - 01)), Some(date!(2025 - 12 - 31))));
        assert_eq!(Period::ALL.map(Period::index), [0, 1, 2, 3, 4, 5]);
        assert_eq!(from(Period::Last2Years), (Some(date!(2024 - 02 - 01)), None));
        assert_eq!(from(Period::Last5Years), (Some(date!(2021 - 02 - 01)), None));
        // The arrows step over the turn of the year, and a past one is closed.
        assert_eq!(Period::ThisMonth.step(-1), Period::Month(-1));
        assert_eq!(from(Period::ThisMonth.step(-2)), (Some(date!(2025 - 11 - 01)), Some(date!(2025 - 11 - 30))));
        assert_eq!(from(Period::ThisQuarter.step(-1)), (Some(date!(2025 - 10 - 01)), Some(date!(2025 - 12 - 31))));
        assert_eq!(from(Period::ThisYear.step(1)), (Some(date!(2027 - 01 - 01)), Some(date!(2027 - 12 - 31))));
        assert_eq!(Period::Month(-5).index(), -1);
        assert_eq!(Period::Last3Months.step(-1), Period::Last3Months);
        let far = Period::Year(0).step(i32::MIN);
        assert!(from(far).0.is_some() && from(far).1.is_some(), "never open both ways");
        let custom = Period::Custom(date!(2025 - 12 - 24), date!(2026 - 01 - 02));
        assert_eq!(custom.index(), 6);
        assert_eq!(custom.bounds(today), (Some(date!(2025 - 12 - 24)), Some(date!(2026 - 01 - 02))));
    }

    #[test]
    fn a_range_is_picked_by_two_clicks() {
        let (october, november, december) = (key(date!(2026 - 10 - 01)), key(date!(2026 - 11 - 10)), key(date!(2026 - 12 - 03)));
        assert_eq!(clicked((0, 0), december), (december, 0));
        assert_eq!(clicked((december, 0), november), (november, december), "either way round");
        assert_eq!(clicked((november, december), october), (october, 0), "starts over");
        assert_eq!(day(key(date!(2024 - 02 - 29))), Some(date!(2024 - 02 - 29)));
        assert_eq!(day(2026 * 512 + 2 * 32 + 30), None);
        assert!(key(date!(9999 - 12 - 31)) < 1 << 24, "exact in `f32`");
        assert_eq!(month_from(date!(2026 - 01 - 31), -1), Some(date!(2025 - 12 - 01)));
        assert_eq!(month_from(date!(2026 - 12 - 05), 1), Some(date!(2027 - 01 - 01)));
    }
}
