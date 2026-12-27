// SPDX-FileCopyrightText: 2026 dombyte
// SPDX-License-Identifier: Apache-2.0

//! Chart shapes: axes, gridlines and lines. Only positions become fractions.

use folio_core::Currency;
use folio_ui::{ChartTick, LinePlot, LinePoint};
use slint::{ModelRc, VecModel};
use time::Date;

use super::dates::key;
use super::figures::fraction;
use crate::format;

/// The side of a chart's coordinate square.
pub(super) const BOX: i128 = 1000;

/// A line through `values`, evenly spaced, in a square of side [`BOX`]; each value is its height from
/// below within `low..high`. Nothing for fewer than two values.
pub(super) fn line(values: &[i64], low: i64, high: i64) -> String {
    let Some(steps) = i128::try_from(values.len()).ok().map(|n| n - 1).filter(|n| *n > 0) else { return String::new() };
    let mut out = String::new();
    for (i, v) in (0i128..).zip(values) {
        let y = BOX - BOX * (i128::from(*v) - i128::from(low)).max(0) / (i128::from(high) - i128::from(low)).max(1);
        let step = if i == 0 { 'M' } else { 'L' };
        out.push_str(&format!("{step} {} {} ", i * BOX / steps, y.max(0)));
    }
    out
}

/// An axis around `values` with round steps, at most five of them: its ends and the step. `unit` is
/// what one step counts in (100 for cents, 10 for tenths of a percent). With `zero`, zero is on it.
pub(super) fn scale(values: impl Iterator<Item = i64>, unit: i64, zero: bool) -> (i64, i64, i64) {
    let (mut low, mut high) = values.fold((i64::MAX, i64::MIN), |(l, h), v| (l.min(v), h.max(v)));
    if low > high {
        (low, high) = (0, 0);
    }
    if zero {
        (low, high) = (low.min(0), high.max(0));
    }
    let span = high.saturating_sub(low).max(unit);
    let mut step = unit;
    let mut factors = [2, 5, 10].iter().copied().cycle();
    let mut base = unit;
    while step.saturating_mul(4) < span {
        let factor = factors.next().unwrap_or(10);
        step = base.saturating_mul(factor);
        if factor == 10 {
            base = step;
        }
        if step == i64::MAX {
            break;
        }
    }
    let bottom = low.div_euclid(step).saturating_mul(step);
    let mut top = high.div_euclid(step).saturating_mul(step);
    if top < high || top <= bottom {
        top = top.saturating_add(step);
    }
    (bottom, top, step)
}

/// Where `value` is between `low` and `high`, from below.
pub(super) fn height(value: i64, low: i64, high: i64) -> f32 {
    fraction(value.saturating_sub(low), high.saturating_sub(low))
}

/// The gridlines of [`scale`], written in whole units.
pub(super) fn ticks(low: i64, high: i64, step: i64, unit: i64, german: bool) -> ModelRc<ChartTick> {
    let mut out = Vec::new();
    let mut at = low;
    while at <= high && out.len() < 8 {
        let (text, scale) = tick(at / unit.max(1), step / unit.max(1), german);
        out.push(ChartTick { at: height(at, low, high), text: text.into(), scale });
        let Some(next) = at.checked_add(step.max(1)) else { break };
        at = next;
    }
    model(out)
}

/// A value on an axis, short enough for its width: the number and what it counts in (1 thousands from
/// ten thousand on, 2 millions likewise). `step` is the distance to the next one, which one decimal must still tell apart.
fn tick(value: i64, step: i64, german: bool) -> (String, i32) {
    let sign = if value < 0 { "−" } else { "" };
    let all = value.unsigned_abs();
    let (tenths, scale) = match all {
        10_000_000.. if step % 100_000 == 0 => (all / 100_000, 2),
        10_000.. if step % 100 == 0 => (all / 100, 1),
        _ => (all.saturating_mul(10), 0),
    };
    let whole = format::count(usize::try_from(tenths / 10).unwrap_or(0), german);
    let tenth = if tenths % 10 == 0 { String::new() } else { format!("{}{}", if german { ',' } else { '.' }, tenths % 10) };
    (format!("{sign}{whole}{tenth}"), scale)
}

/// A point to draw: its day, how that is named (see `LinePoint`), the value, and how it reads.
pub(super) struct Value {
    pub date: Date,
    pub kind: i32,
    pub value: i64,
    pub text: String,
    pub unit: i32,
}

/// A line chart of `values`.
pub(super) fn plot(values: Vec<Value>, unit: i64, zero: bool, german: bool) -> LinePlot {
    let (low, high, step) = scale(values.iter().map(|v| v.value), unit, zero);
    let shape = line(&values.iter().map(|v| v.value).collect::<Vec<_>>(), low, high);
    // The fill reaches to zero, or to the foot of an axis that does not show it.
    let base = if low <= 0 && high >= 0 {
        BOX - BOX * i128::from(low.saturating_neg()) / i128::from(high.saturating_sub(low).max(1))
    } else {
        BOX
    };
    let area = if shape.is_empty() { String::new() } else { format!("{shape}L {BOX} {base} L 0 {base} Z") };
    let points = values
        .into_iter()
        .map(|v| LinePoint { date: key(v.date), kind: v.kind, at: height(v.value, low, high), text: v.text.into(), unit: v.unit })
        .collect();
    LinePlot { line: shape.into(), area: area.into(), points: model(points), ticks: ticks(low, high, step, unit, german) }
}

/// The balance at the end of each day from the one before `from` on, as a line.
pub(super) fn worth_plot(values: &[i64], from: Date, c: Currency, german: bool) -> LinePlot {
    let mut day = from.previous_day().unwrap_or(from);
    let mut points = Vec::with_capacity(values.len());
    for v in values {
        let text = format::balance(*v, c, german);
        // Over more than a year a day alone does not say which one it is.
        points.push(Value { date: day, kind: if values.len() > 367 { 4 } else { 0 }, value: *v, text, unit: 0 });
        day = day.next_day().unwrap_or(day);
    }
    plot(points, 100, false, german)
}

pub(super) fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(items))
}

/// A position the screen sends; negative means none.
pub(super) fn index(i: i32) -> Option<usize> {
    usize::try_from(i).ok()
}

pub(super) fn int(n: usize) -> i32 {
    i32::try_from(n).unwrap_or(i32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::figures::{fraction, tenths};

    #[test]
    fn charts_stay_in_their_square() {
        assert_eq!(line(&[0, 50, 100], 0, 100), "M 0 1000 L 500 500 L 1000 0 ");
        assert_eq!((line(&[7], 0, 10), line(&[], 0, 10)), (String::new(), String::new()));
        assert_eq!(line(&[i64::MIN, i64::MAX], i64::MIN, i64::MAX), "M 0 1000 L 1000 0 ");
        assert_eq!((fraction(1, 3), fraction(-1, 3), fraction(5, 3), fraction(1, 0)), (0.333, 0., 1., 0.));
        let of = |v: &[i64], zero| scale(v.iter().copied(), 100, zero);
        assert_eq!(of(&[], true), (0, 100, 100));
        assert_eq!(of(&[0, 348_000], true), (0, 400_000, 100_000));
        // Without zero the axis keeps near the values; below zero it goes on in the same steps.
        assert_eq!(of(&[4_120_000, 4_826_000], false), (4_000_000, 5_000_000, 200_000));
        assert_eq!(of(&[-1_500, 2_500], true), (-2_000, 3_000, 1_000));
        let (low, high, step) = of(&[i64::MIN, i64::MAX], true);
        assert!(low < 0 && high > 0 && step > 0);
        assert_eq!(
            [tick(9_000, 1_000, true), tick(-82_500, 500, true), tick(25_000_000, 5_000_000, false)],
            [("9.000".into(), 0), ("−82,5".into(), 1), ("25".into(), 2)]
        );
        // Steps finer than a decimal of "k" or "M" are written out, so that no two labels read the same.
        assert_eq!([tick(45_150, 50, false), tick(10_501, 1, false)], [("45,150".into(), 0), ("10,501".into(), 0)]);
        assert_eq!(tenths(-300, 1_000), Some(-300));
        assert_eq!(tenths(1, 0), None);
    }
}
