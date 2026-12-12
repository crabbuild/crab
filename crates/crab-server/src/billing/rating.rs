use serde::{Deserialize, Serialize};
use time::{Date, Month, OffsetDateTime};

use super::{BillingPlan, Error};

pub(super) const GIB: i128 = 1 << 30;
pub(super) const TEAM: BillingPlan = BillingPlan {
    team_cents: 3900,
    storage_cents_per_gib_month: 5,
    download_cents_per_gib: 8,
    included_storage_gib_months: 250,
    included_download_gib: 250,
    export_days: 30,
};

#[derive(Clone, Copy, Serialize, Deserialize)]
pub(super) struct Period {
    pub start: i64,
    pub end: i64,
}

impl Period {
    pub fn at(timestamp: OffsetDateTime) -> Result<Self, Error> {
        let (year, month, _) = timestamp.to_calendar_date();
        let (next_year, next_month) = if month == Month::December {
            (year + 1, Month::January)
        } else {
            (year, month.next())
        };
        let first = |year, month| {
            Date::from_calendar_date(year, month, 1)
                .map(|day| day.midnight().assume_utc().unix_timestamp())
                .map_err(|_| Error::InvalidPeriod)
        };
        Ok(Self {
            start: first(year, month)?,
            end: first(next_year, next_month)?,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Charges {
    pub team_cents: i64,
    pub storage_cents: i64,
    pub download_cents: i64,
}

pub(super) fn included(active_seconds: i128) -> (i128, i128) {
    (
        i128::from(TEAM.included_storage_gib_months) * GIB * active_seconds,
        i128::from(TEAM.included_download_gib) * GIB * active_seconds,
    )
}

impl Charges {
    pub fn total(self) -> Result<i64, Error> {
        self.team_cents
            .checked_add(self.storage_cents)
            .and_then(|sum| sum.checked_add(self.download_cents))
            .ok_or(Error::InvalidPeriod)
    }
}

pub(super) fn rate(
    period: Period,
    active_start: i64,
    active_end: i64,
    stored_byte_seconds: i128,
    download_bytes: i64,
) -> Result<Charges, Error> {
    if period.start >= period.end
        || active_start < period.start
        || active_end > period.end
        || active_start >= active_end
        || stored_byte_seconds < 0
        || download_bytes < 0
    {
        return Err(Error::InvalidPeriod);
    }
    let full = i128::from(period.end) - i128::from(period.start);
    let active = i128::from(active_end) - i128::from(active_start);
    let (included_storage, included_download) = included(active);
    let denominator = GIB * full;
    let cents = |value: i128, price: i64, den: i128| {
        value
            .max(0)
            .checked_mul(i128::from(price))
            .and_then(|value| value.checked_add(den / 2))
            .and_then(|value| i64::try_from(value / den).ok())
            .ok_or(Error::InvalidPeriod)
    };
    Ok(Charges {
        team_cents: cents(active, TEAM.team_cents, full)?,
        storage_cents: cents(
            stored_byte_seconds - included_storage,
            TEAM.storage_cents_per_gib_month,
            denominator,
        )?,
        download_cents: cents(
            i128::from(download_bytes) * full - included_download,
            TEAM.download_cents_per_gib,
            denominator,
        )?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_period_rates_the_documented_scenario() {
        let date = Date::from_calendar_date(2026, Month::December, 11).unwrap();
        let period = Period::at(date.midnight().assume_utc()).unwrap();
        let charges = rate(
            period,
            period.start,
            period.end,
            2500 * GIB * i128::from(period.end - period.start),
            3000 * GIB as i64,
        )
        .unwrap();
        assert_eq!(charges.total().unwrap(), 37150);
    }

    #[test]
    fn first_half_period_prorates_both_allowances() {
        let period = Period { start: 0, end: 200 };
        assert_eq!(
            rate(period, 100, 200, 500 * GIB * 100, 150 * GIB as i64)
                .unwrap()
                .total()
                .unwrap(),
            2775
        );
    }
}
