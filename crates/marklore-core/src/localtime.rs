//! System local-time and UTC-offset reader (`LocalTime::now`) and ISO timestamp parser.
//!
//! `now` takes a single UTC snapshot and derives both wall-clock fields and
//! `offset_minutes` from that same instant so they never straddle a second or
//! daylight-saving transition. When the platform conversion fails, it falls
//! back to UTC with `offset_minutes = 0`.

/// Local wall-clock timestamp with millisecond precision and UTC offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalTime {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    pub millisecond: u32,
    pub offset_minutes: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WallParts {
    year: i32,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
    millisecond: u32,
}

/// Days since 1970-01-01 using Howard Hinnant's civil calendar algorithm.
pub(crate) fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
    let y = i64::from(y) - i64::from(m <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = i64::from(m);
    let d = i64::from(d);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i32, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    (year as i32, m as u32, d as u32)
}

fn civil_secs(y: i32, m: u32, d: u32, h: u32, mi: u32, s: u32) -> i64 {
    days_from_civil(y, m, d) * 86_400
        + i64::from(h) * 3600
        + i64::from(mi) * 60
        + i64::from(s)
}

fn parts_from_epoch(secs: i64) -> (i32, u32, u32, u32, u32, u32) {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400) as u32;
    let (year, month, day) = civil_from_days(days);
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;
    (year, month, day, hour, minute, second)
}

fn utc_from_epoch(secs: i64, millisecond: u32) -> LocalTime {
    let (year, month, day, hour, minute, second) = parts_from_epoch(secs);
    LocalTime {
        year,
        month,
        day,
        hour,
        minute,
        second,
        millisecond,
        offset_minutes: 0,
    }
}

/// Computes `LocalTime` from a UTC instant and its optional local conversion.
///
/// The offset is computed before clamping a leap second (`60`) down to `59`,
/// so a leap second does not shift `offset_minutes` by one minute. When
/// `local` is `None`, the result is the same UTC instant with offset `0`.
fn from_utc_and_local(utc_secs: i64, utc_ms: u32, local: Option<WallParts>) -> LocalTime {
    match local {
        Some(local) => {
            let local_secs = civil_secs(
                local.year,
                local.month,
                local.day,
                local.hour,
                local.minute,
                local.second,
            );
            LocalTime {
                year: local.year,
                month: local.month,
                day: local.day,
                hour: local.hour,
                minute: local.minute,
                second: local.second.min(59),
                millisecond: local.millisecond,
                offset_minutes: ((local_secs - utc_secs) / 60) as i32,
            }
        }
        None => utc_from_epoch(utc_secs, utc_ms),
    }
}

#[cfg(any(test, not(windows)))]
fn current_utc_epoch() -> (i64, u32) {
    match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(dur) => (dur.as_secs() as i64, dur.subsec_millis()),
        Err(err) => {
            let dur = err.duration();
            let secs = dur.as_secs() as i64;
            let nanos = dur.subsec_nanos();
            if nanos == 0 {
                (-secs, 0)
            } else {
                (-secs - 1, (1_000_000_000 - nanos) / 1_000_000)
            }
        }
    }
}

#[cfg(windows)]
fn now_impl() -> LocalTime {
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct WinSystemTime {
        w_year: u16,
        w_month: u16,
        _w_day_of_week: u16,
        w_day: u16,
        w_hour: u16,
        w_minute: u16,
        w_second: u16,
        w_milliseconds: u16,
    }
    unsafe extern "system" {
        fn GetSystemTime(lp_system_time: *mut WinSystemTime);
        fn SystemTimeToTzSpecificLocalTime(
            lp_time_zone_information: *const core::ffi::c_void,
            lp_universal_time: *const WinSystemTime,
            lp_local_time: *mut WinSystemTime,
        ) -> i32;
    }
    let zero = WinSystemTime {
        w_year: 0,
        w_month: 0,
        _w_day_of_week: 0,
        w_day: 0,
        w_hour: 0,
        w_minute: 0,
        w_second: 0,
        w_milliseconds: 0,
    };
    let mut utc_st = zero;
    let mut local_st = zero;
    // SAFETY: `utc_st` and `local_st` are valid stack `#[repr(C)]` structs matching Win32 `SYSTEMTIME`;
    // the null time-zone pointer selects the current local time zone.
    let converted = unsafe {
        GetSystemTime(&mut utc_st);
        SystemTimeToTzSpecificLocalTime(core::ptr::null(), &utc_st, &mut local_st) != 0
    };
    let utc_secs = civil_secs(
        i32::from(utc_st.w_year),
        u32::from(utc_st.w_month),
        u32::from(utc_st.w_day),
        u32::from(utc_st.w_hour),
        u32::from(utc_st.w_minute),
        u32::from(utc_st.w_second),
    );
    let utc_ms = u32::from(utc_st.w_milliseconds);
    let local = converted.then_some(WallParts {
        year: i32::from(local_st.w_year),
        month: u32::from(local_st.w_month),
        day: u32::from(local_st.w_day),
        hour: u32::from(local_st.w_hour),
        minute: u32::from(local_st.w_minute),
        second: u32::from(local_st.w_second),
        millisecond: u32::from(local_st.w_milliseconds),
    });
    from_utc_and_local(utc_secs, utc_ms, local)
}

#[cfg(unix)]
fn now_impl() -> LocalTime {
    #[repr(C, align(8))]
    struct TmBuf {
        // POSIX `struct tm` begins with:
        // tm_sec, tm_min, tm_hour, tm_mday, tm_mon, tm_year (all c_int / i32).
        fields: [i32; 32],
    }
    unsafe extern "C" {
        fn localtime_r(timep: *const i64, result: *mut TmBuf) -> *mut TmBuf;
    }
    let (secs, ms) = current_utc_epoch();
    let mut tm = TmBuf { fields: [0; 32] };
    // SAFETY: `&secs` and `&mut tm` are valid for the call. Assumes 64-bit `time_t` (`i64`) and
    // that 128-byte 8-byte-aligned `TmBuf` is at least as large and aligned as POSIX `struct tm`
    // and begins with the six `c_int` fields `tm_sec..=tm_year` on 64-bit Linux and macOS.
    let ok = unsafe { !localtime_r(&secs, &mut tm).is_null() };
    let local = ok.then_some(WallParts {
        year: tm.fields[5] + 1900,
        month: (tm.fields[4] + 1) as u32,
        day: tm.fields[3] as u32,
        hour: tm.fields[2] as u32,
        minute: tm.fields[1] as u32,
        second: tm.fields[0].max(0) as u32,
        millisecond: ms,
    });
    from_utc_and_local(secs, ms, local)
}

#[cfg(not(any(windows, unix)))]
fn now_impl() -> LocalTime {
    let (secs, ms) = current_utc_epoch();
    from_utc_and_local(secs, ms, None)
}

impl LocalTime {
    /// Current local wall-clock time without external date/time crates.
    pub fn now() -> Self {
        now_impl()
    }

    /// UTC components `(year, month, day, hour, minute, second, millisecond)`.
    pub fn utc_parts(self) -> (i32, u32, u32, u32, u32, u32, u32) {
        let local_secs = civil_secs(
            self.year,
            self.month,
            self.day,
            self.hour,
            self.minute,
            self.second,
        );
        let utc_secs = local_secs - i64::from(self.offset_minutes) * 60;
        let (year, month, day, hour, minute, second) = parts_from_epoch(utc_secs);
        (year, month, day, hour, minute, second, self.millisecond)
    }

    pub fn date_string(self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }

    pub fn time_string(self) -> String {
        format!("{:02}:{:02}", self.hour, self.minute)
    }

    pub fn datetime_string(self) -> String {
        format!("{} {}", self.date_string(), self.time_string())
    }

    /// Parses `"YYYY-MM-DD[T ]HH:MM[:SS[.frac]][Z|[+-]HH[:]MM]"` for scripts/tests.
    pub fn parse(s: &str) -> Option<Self> {
        Self::parse_with_default_offset(s, || Self::now().offset_minutes)
    }

    fn parse_with_default_offset(s: &str, default_offset: impl FnOnce() -> i32) -> Option<Self> {
        let s = s.trim();
        let b = s.as_bytes();
        if b.len() < 16
            || b[4] != b'-'
            || b[7] != b'-'
            || (b[10] != b' ' && b[10] != b'T')
            || b[13] != b':'
        {
            return None;
        }
        if !b[0..4].iter().all(u8::is_ascii_digit)
            || !b[5..7].iter().all(u8::is_ascii_digit)
            || !b[8..10].iter().all(u8::is_ascii_digit)
            || !b[11..13].iter().all(u8::is_ascii_digit)
            || !b[14..16].iter().all(u8::is_ascii_digit)
        {
            return None;
        }
        let year: i32 = s[0..4].parse().ok()?;
        let month: u32 = s[5..7].parse().ok()?;
        let day: u32 = s[8..10].parse().ok()?;
        let hour: u32 = s[11..13].parse().ok()?;
        let minute: u32 = s[14..16].parse().ok()?;
        if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 {
            return None;
        }

        let mut pos = 16;
        let mut second: u32 = 0;
        let mut millisecond: u32 = 0;
        if pos < b.len() && b[pos] == b':' {
            if pos + 3 > b.len() || !b[pos + 1].is_ascii_digit() || !b[pos + 2].is_ascii_digit() {
                return None;
            }
            second = s[pos + 1..pos + 3].parse().ok()?;
            if second > 59 {
                return None;
            }
            pos += 3;
            if pos < b.len() && b[pos] == b'.' {
                let frac_start = pos + 1;
                let mut k = frac_start;
                while k < b.len() && b[k].is_ascii_digit() {
                    k += 1;
                }
                if k == frac_start {
                    return None;
                }
                let frac = &b[frac_start..k];
                let d0 = u32::from(frac[0] - b'0');
                let d1 = frac.get(1).map_or(0, |&c| u32::from(c - b'0'));
                let d2 = frac.get(2).map_or(0, |&c| u32::from(c - b'0'));
                millisecond = d0 * 100 + d1 * 10 + d2;
                pos = k;
            }
        }

        let tail = &b[pos..];
        let mut z_start = 0;
        while z_start < tail.len() && tail[z_start].is_ascii_whitespace() {
            z_start += 1;
        }
        let z = &tail[z_start..];
        let offset_minutes = if z.is_empty() {
            if z_start != 0 {
                return None;
            }
            default_offset()
        } else if z == b"Z" {
            0
        } else {
            let sign = match z.first() {
                Some(b'+') => 1,
                Some(b'-') => -1,
                _ => return None,
            };
            let (hh, mm) = if z.len() == 5 && z[1..5].iter().all(u8::is_ascii_digit) {
                let h = i32::from(z[1] - b'0') * 10 + i32::from(z[2] - b'0');
                let m = i32::from(z[3] - b'0') * 10 + i32::from(z[4] - b'0');
                (h, m)
            } else if z.len() == 6
                && z[1..3].iter().all(u8::is_ascii_digit)
                && z[3] == b':'
                && z[4..6].iter().all(u8::is_ascii_digit)
            {
                let h = i32::from(z[1] - b'0') * 10 + i32::from(z[2] - b'0');
                let m = i32::from(z[4] - b'0') * 10 + i32::from(z[5] - b'0');
                (h, m)
            } else {
                return None;
            };
            if hh > 23 || mm > 59 {
                return None;
            }
            sign * (hh * 60 + mm)
        };

        Some(Self {
            year,
            month,
            day,
            hour,
            minute,
            second,
            millisecond,
            offset_minutes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wall(y: i32, mo: u32, d: u32, h: u32, mi: u32, s: u32, ms: u32) -> WallParts {
        WallParts {
            year: y,
            month: mo,
            day: d,
            hour: h,
            minute: mi,
            second: s,
            millisecond: ms,
        }
    }

    #[test]
    fn pure_normal_negative_and_half_hour_offsets() {
        let cases = [
            // (utc, local, expected_offset, date, time, datetime)
            (
                (2026, 3, 14, 12, 0, 0, 125),
                (2026, 3, 14, 20, 0, 0, 125),
                480,
                "2026-03-14",
                "20:00",
                "2026-03-14 20:00",
            ),
            (
                (2026, 3, 14, 14, 5, 7, 250),
                (2026, 3, 14, 9, 5, 7, 250),
                -300,
                "2026-03-14",
                "09:05",
                "2026-03-14 09:05",
            ),
            (
                (2026, 3, 14, 10, 0, 0, 0),
                (2026, 3, 14, 15, 30, 0, 0),
                330,
                "2026-03-14",
                "15:30",
                "2026-03-14 15:30",
            ),
            (
                (2026, 3, 14, 10, 0, 0, 0),
                (2026, 3, 14, 6, 30, 0, 0),
                -210,
                "2026-03-14",
                "06:30",
                "2026-03-14 06:30",
            ),
            (
                (2026, 3, 14, 0, 5, 9, 7),
                (2026, 3, 14, 0, 5, 9, 7),
                0,
                "2026-03-14",
                "00:05",
                "2026-03-14 00:05",
            ),
        ];
        for (u, l, off, date_s, time_s, dt_s) in cases {
            let utc_secs = civil_secs(u.0, u.1, u.2, u.3, u.4, u.5);
            let got = from_utc_and_local(utc_secs, u.6, Some(wall(l.0, l.1, l.2, l.3, l.4, l.5, l.6)));
            assert_eq!(got.offset_minutes, off);
            assert_eq!(got.utc_parts(), u);
            assert_eq!(got.date_string(), date_s);
            assert_eq!(got.time_string(), time_s);
            assert_eq!(got.datetime_string(), dt_s);
        }
    }

    #[test]
    fn pure_across_day_and_year_boundaries() {
        // Positive offset crossing day boundary: UTC 2026-03-13 18:05Z -> 2026-03-14 02:05 +08:00
        let pos_day = from_utc_and_local(
            civil_secs(2026, 3, 13, 18, 5, 0),
            0,
            Some(wall(2026, 3, 14, 2, 5, 0, 0)),
        );
        assert_eq!(pos_day.offset_minutes, 480);
        assert_eq!(pos_day.utc_parts(), (2026, 3, 13, 18, 5, 0, 0));

        // Negative offset crossing day boundary: UTC 2026-03-14 02:05Z -> 2026-03-13 21:05 -05:00
        let neg_day = from_utc_and_local(
            civil_secs(2026, 3, 14, 2, 5, 0),
            0,
            Some(wall(2026, 3, 13, 21, 5, 0, 0)),
        );
        assert_eq!(neg_day.offset_minutes, -300);
        assert_eq!(neg_day.utc_parts(), (2026, 3, 14, 2, 5, 0, 0));

        // Positive offset crossing year boundary: UTC 2026-12-31 20:30Z -> 2027-01-01 04:30 +08:00
        let pos_year = from_utc_and_local(
            civil_secs(2026, 12, 31, 20, 30, 0),
            0,
            Some(wall(2027, 1, 1, 4, 30, 0, 0)),
        );
        assert_eq!(pos_year.offset_minutes, 480);
        assert_eq!(pos_year.utc_parts(), (2026, 12, 31, 20, 30, 0, 0));

        // Negative offset crossing year boundary: UTC 2027-01-01 02:30Z -> 2026-12-31 21:30 -05:00
        let neg_year = from_utc_and_local(
            civil_secs(2027, 1, 1, 2, 30, 0),
            0,
            Some(wall(2026, 12, 31, 21, 30, 0, 0)),
        );
        assert_eq!(neg_year.offset_minutes, -300);
        assert_eq!(neg_year.utc_parts(), (2027, 1, 1, 2, 30, 0, 0));

        // Leap day 2024-02-29 crossing into March in +08:00
        let leap = from_utc_and_local(
            civil_secs(2024, 2, 29, 20, 0, 0),
            0,
            Some(wall(2024, 3, 1, 4, 0, 0, 0)),
        );
        assert_eq!(leap.offset_minutes, 480);
        assert_eq!(leap.utc_parts(), (2024, 2, 29, 20, 0, 0, 0));
    }

    #[test]
    fn pure_both_sides_of_clock_change() {
        // Spring forward (America/Chicago, 2026-03-08): 01:59:59 -06:00 -> 03:00:00 -05:00
        let before_spring = from_utc_and_local(
            civil_secs(2026, 3, 8, 7, 59, 59),
            0,
            Some(wall(2026, 3, 8, 1, 59, 59, 0)),
        );
        assert_eq!(before_spring.offset_minutes, -360);
        assert_eq!(before_spring.utc_parts(), (2026, 3, 8, 7, 59, 59, 0));

        let after_spring = from_utc_and_local(
            civil_secs(2026, 3, 8, 8, 0, 0),
            0,
            Some(wall(2026, 3, 8, 3, 0, 0, 0)),
        );
        assert_eq!(after_spring.offset_minutes, -300);
        assert_eq!(after_spring.utc_parts(), (2026, 3, 8, 8, 0, 0, 0));

        // Fall back (America/Chicago, 2026-11-01): repeated 01:30:00 distinguished by UTC instant
        let first_fall = from_utc_and_local(
            civil_secs(2026, 11, 1, 6, 30, 0),
            0,
            Some(wall(2026, 11, 1, 1, 30, 0, 0)),
        );
        assert_eq!(first_fall.offset_minutes, -300);
        assert_eq!(first_fall.utc_parts(), (2026, 11, 1, 6, 30, 0, 0));

        let second_fall = from_utc_and_local(
            civil_secs(2026, 11, 1, 7, 30, 0),
            0,
            Some(wall(2026, 11, 1, 1, 30, 0, 0)),
        );
        assert_eq!(second_fall.offset_minutes, -360);
        assert_eq!(second_fall.utc_parts(), (2026, 11, 1, 7, 30, 0, 0));
    }

    #[test]
    fn pure_leap_second_computes_offset_before_clamping() {
        let utc_secs = civil_secs(2016, 12, 31, 23, 59, 60);

        let pos = from_utc_and_local(utc_secs, 500, Some(wall(2017, 1, 1, 7, 59, 60, 500)));
        assert_eq!(pos.second, 59);
        assert_eq!(pos.offset_minutes, 480);

        let half = from_utc_and_local(utc_secs, 0, Some(wall(2017, 1, 1, 5, 29, 60, 0)));
        assert_eq!(half.second, 59);
        assert_eq!(half.offset_minutes, 330);

        let neg = from_utc_and_local(utc_secs, 0, Some(wall(2016, 12, 31, 18, 59, 60, 0)));
        assert_eq!(neg.second, 59);
        assert_eq!(neg.offset_minutes, -300);

        let utc = from_utc_and_local(utc_secs, 0, Some(wall(2016, 12, 31, 23, 59, 60, 0)));
        assert_eq!(utc.second, 59);
        assert_eq!(utc.offset_minutes, 0);
    }

    #[test]
    fn pure_failed_call_falls_back_to_utc_not_1970() {
        let utc_secs = civil_secs(2026, 7, 4, 18, 22, 33);
        let got = from_utc_and_local(utc_secs, 456, None);
        assert_eq!(
            got,
            LocalTime {
                year: 2026,
                month: 7,
                day: 4,
                hour: 18,
                minute: 22,
                second: 33,
                millisecond: 456,
                offset_minutes: 0,
            }
        );
        assert_eq!(got.utc_parts(), (2026, 7, 4, 18, 22, 33, 456));
    }

    #[test]
    fn now_agrees_with_system_time_via_utc_parts() {
        let (before, _) = current_utc_epoch();
        let now = LocalTime::now();
        let (after, _) = current_utc_epoch();
        let (y, mo, d, h, mi, s, ms) = now.utc_parts();
        let got = civil_secs(y, mo, d, h, mi, s);
        assert!(
            (before - 2..=after + 2).contains(&got),
            "utc_parts {got} outside [{before}..={after}]"
        );
        assert!(ms < 1000, "millisecond out of range: {ms}");
        assert!(
            (-840..=840).contains(&now.offset_minutes),
            "offset_minutes out of range: {}",
            now.offset_minutes
        );
    }

    #[test]
    fn parse_accepts_datetime_and_full_stamp_inputs() {
        let no_zone = |s: &str| LocalTime::parse_with_default_offset(s, || 120);
        let expected_simple = LocalTime {
            year: 2026,
            month: 11,
            day: 26,
            hour: 12,
            minute: 34,
            second: 0,
            millisecond: 0,
            offset_minutes: 120,
        };
        assert_eq!(no_zone("2026-11-26 12:34"), Some(expected_simple));
        assert_eq!(no_zone("2026-11-26T12:34"), Some(expected_simple));
        assert_eq!(no_zone(" 2026-11-26 12:34 "), Some(expected_simple));
        assert_eq!(
            LocalTime::parse("2026-11-26 12:34"),
            Some(LocalTime {
                offset_minutes: LocalTime::now().offset_minutes,
                ..expected_simple
            })
        );
        assert_eq!(
            no_zone("2026-03-14 09:05:07"),
            Some(LocalTime {
                year: 2026,
                month: 3,
                day: 14,
                hour: 9,
                minute: 5,
                second: 7,
                millisecond: 0,
                offset_minutes: 120,
            })
        );

        let never = |s: &str| {
            LocalTime::parse_with_default_offset(s, || {
                panic!("default_offset must not run when zone is present")
            })
        };
        assert_eq!(
            never("2026-03-14T09:05:07.2Z"),
            Some(LocalTime {
                year: 2026,
                month: 3,
                day: 14,
                hour: 9,
                minute: 5,
                second: 7,
                millisecond: 200,
                offset_minutes: 0,
            })
        );
        assert_eq!(
            never("2026-03-14T09:05:07.25+08:00"),
            Some(LocalTime {
                year: 2026,
                month: 3,
                day: 14,
                hour: 9,
                minute: 5,
                second: 7,
                millisecond: 250,
                offset_minutes: 480,
            })
        );
        assert_eq!(
            never("2026-03-14T09:05:07.2509-0500"),
            Some(LocalTime {
                year: 2026,
                month: 3,
                day: 14,
                hour: 9,
                minute: 5,
                second: 7,
                millisecond: 250,
                offset_minutes: -300,
            })
        );
        assert_eq!(
            never("2026-03-14 09:05 +05:30"),
            Some(LocalTime {
                year: 2026,
                month: 3,
                day: 14,
                hour: 9,
                minute: 5,
                second: 0,
                millisecond: 0,
                offset_minutes: 330,
            })
        );
        assert_eq!(
            never("2026-03-14 09:05 -0330"),
            Some(LocalTime {
                year: 2026,
                month: 3,
                day: 14,
                hour: 9,
                minute: 5,
                second: 0,
                millisecond: 0,
                offset_minutes: -210,
            })
        );

        for bad in [
            "",
            "2026-03-14",
            "2026-03-14Z",
            "2026-03-14 09:05:07.",
            "2026-03-14 09:05+08:0",
            "2026-13-01 00:00",
            "2026-03-14 24:00",
            "2026-03-14 09:05:60",
            "2026-03-14 09:05extra",
            "2026-03-14 09:05\u{3000}+08:00",
        ] {
            assert_eq!(no_zone(bad), None, "{bad:?}");
        }
    }
}
