//! Five-field cron expressions (minute hour day-of-month month day-of-week),
//! evaluated in UTC: `*`, lists, ranges and steps (`*/15`, `1-5`, `0,30`).

#[derive(Clone, Debug, PartialEq)]
pub struct Cron {
    fields: [Vec<bool>; 5],
    dom_any: bool,
    dow_any: bool,
}

const RANGES: [(u32, u32); 5] = [(0, 59), (0, 23), (1, 31), (1, 12), (0, 7)];

fn parse_field(s: &str, (lo, hi): (u32, u32)) -> Result<Vec<bool>, String> {
    let mut v = vec![false; hi as usize + 1];
    for part in s.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((r, st)) => (r, st.parse::<u32>().map_err(|_| format!("bad step in {part}"))?),
            None => (part, 1),
        };
        if step == 0 {
            return Err(format!("zero step in {part}"));
        }
        let (a, b) = if range == "*" {
            (lo, hi)
        } else if let Some((a, b)) = range.split_once('-') {
            (a.parse().map_err(|_| format!("bad value {a}"))?, b.parse().map_err(|_| format!("bad value {b}"))?)
        } else {
            let x: u32 = range.parse().map_err(|_| format!("bad value {range}"))?;
            (x, if part.contains('/') { hi } else { x })
        };
        if a < lo || b > hi || a > b {
            return Err(format!("{part} out of range {lo}-{hi}"));
        }
        let mut x = a;
        while x <= b {
            v[x as usize] = true;
            x += step;
        }
    }
    Ok(v)
}

impl Cron {
    pub fn parse(s: &str) -> Result<Cron, String> {
        let s = match s.trim() {
            "@hourly" => "0 * * * *",
            "@daily" | "@midnight" => "0 0 * * *",
            "@weekly" => "0 0 * * 0",
            "@monthly" => "0 0 1 * *",
            x => x,
        };
        let parts: Vec<&str> = s.split_whitespace().collect();
        if parts.len() != 5 {
            return Err(format!("cron needs 5 fields, got {}", parts.len()));
        }
        let mut fields: [Vec<bool>; 5] = Default::default();
        for i in 0..5 {
            fields[i] = parse_field(parts[i], RANGES[i])?;
        }
        if fields[4][7] {
            fields[4][0] = true;
        }
        Ok(Cron { fields, dom_any: parts[2] == "*", dow_any: parts[4] == "*" })
    }

    /// Does the minute starting at Unix time `t` (seconds, UTC) match?
    pub fn matches(&self, t: u64) -> bool {
        let (_, mo, d, h, mi, wd) = civil(t);
        let f = &self.fields;
        if !f[0][mi as usize] || !f[1][h as usize] || !f[3][mo as usize] {
            return false;
        }
        let dom = f[2][d as usize];
        let dow = f[4][wd as usize];
        // Classic cron: when both day fields are restricted, either may match.
        match (self.dom_any, self.dow_any) {
            (true, true) => true,
            (true, false) => dow,
            (false, true) => dom,
            (false, false) => dom || dow,
        }
    }
}

/// (year, month, day, hour, minute, weekday 0=Sunday) of a Unix time, UTC.
pub fn civil(t: u64) -> (i64, u32, u32, u32, u32, u32) {
    let days = (t / 86400) as i64;
    let secs = t % 86400;
    let wd = ((days + 4).rem_euclid(7)) as u32;
    // Howard Hinnant's days-to-civil.
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    (y, m, d, (secs / 3600) as u32, ((secs % 3600) / 60) as u32, wd)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn civil_and_match() {
        // 2026-12-14 03:00 UTC is a Monday.
        let t = 1797217200;
        assert_eq!(civil(t), (2026, 12, 14, 3, 0, 1));
        assert!(Cron::parse("0 3 * * *").unwrap().matches(t));
        assert!(Cron::parse("*/15 * * * 1-5").unwrap().matches(t));
        assert!(!Cron::parse("0 3 * * 0").unwrap().matches(t));
        assert!(Cron::parse("@daily").unwrap().matches(t - 3 * 3600));
        assert!(Cron::parse("0 3 15 * 1").unwrap().matches(t));
        assert!(Cron::parse("61 * * * *").is_err());
        assert!(Cron::parse("* * *").is_err());
    }
}
