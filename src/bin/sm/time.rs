use sourcemanager::store::Timestamp;

const MS_PER_MINUTE: i64 = 60 * 1000;
const MS_PER_DAY: i64 = 24 * 60 * MS_PER_MINUTE;

struct Clock {
    date: String,
    ms_of_day: i64,
}

impl Clock {
    fn at(time: &Timestamp) -> Self {
        let offset = i64::from(time.offset_minutes) * MS_PER_MINUTE;
        let local = time.unix_ms.saturating_add(offset);
        let (year, month, day) = date_of(local.div_euclid(MS_PER_DAY));
        Self {
            date: format!("{year:04}-{month:02}-{day:02}"),
            ms_of_day: local.rem_euclid(MS_PER_DAY),
        }
    }

    fn hour_and_minute(&self) -> String {
        let minutes = self.ms_of_day / MS_PER_MINUTE;
        format!("{:02}:{:02}", minutes / 60, minutes % 60)
    }
}

fn date_of(days_since_1970: i64) -> (i64, i64, i64) {
    const MARCH_OF_YEAR_0: i64 = 719_468;
    const DAYS_PER_400_YEARS: i64 = 146_097;
    let days = days_since_1970 + MARCH_OF_YEAR_0;
    let era = days.div_euclid(DAYS_PER_400_YEARS);
    let day_of_era = days.rem_euclid(DAYS_PER_400_YEARS);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_from_march = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_from_march + 2) / 5 + 1;
    let month = (month_from_march + 2) % 12 + 1;
    let year = era * 400 + year_of_era + i64::from(month <= 2);
    (year, month, day)
}

pub fn to_minute(time: &Timestamp) -> String {
    let clock = Clock::at(time);
    format!("{} {}", clock.date, clock.hour_and_minute())
}

pub fn iso_8601(time: &Timestamp) -> String {
    let clock = Clock::at(time);
    let sign = if time.offset_minutes < 0 { '-' } else { '+' };
    let offset = time.offset_minutes.unsigned_abs();
    format!(
        "{}T{}:{:02}.{:03}{sign}{:02}:{:02}",
        clock.date,
        clock.hour_and_minute(),
        clock.ms_of_day / 1000 % 60,
        clock.ms_of_day % 1000,
        offset / 60,
        offset % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_written_in_their_own_zone() {
        let cases = [
            (0, 0, "1970-01-01T00:00:00.000+00:00"),
            (-1, 0, "1969-12-31T23:59:59.999+00:00"),
            (951_782_400_000, 540, "2000-02-29T09:00:00.000+09:00"),
            (1_709_251_199_999, 0, "2024-02-29T23:59:59.999+00:00"),
            (4_107_542_400_000, -210, "2100-02-28T20:30:00.000-03:30"),
            (1_798_761_599_000, 60, "2027-01-01T00:59:59.000+01:00"),
        ];
        for (unix_ms, offset_minutes, expected) in cases {
            let time = Timestamp {
                unix_ms,
                offset_minutes,
            };
            assert_eq!(iso_8601(&time), expected);
            assert_eq!(to_minute(&time).replace(' ', "T"), expected[..16]);
        }
    }
}
