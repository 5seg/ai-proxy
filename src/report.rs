use std::collections::{BTreeMap, HashSet};

use anyhow::{Context, Result};
use rusqlite::{params, Connection};
use time::{Date, Month, OffsetDateTime};

/// Placeholder for fields the daily rollup table does not keep.
pub const ROLLUP_PLACEHOLDER: &str = "(rollup)";

pub const DAY_MS: i64 = 86_400_000;

/// Start of the UTC calendar day containing `now_ms`.
pub fn day_start_ms(now_ms: i64) -> i64 {
    now_ms.div_euclid(DAY_MS) * DAY_MS
}

/// Start of a display window of `days` whole UTC calendar days ending with
/// the day containing `now_ms`. Aligning to midnight keeps an idle day's
/// totals stable between refreshes (the rolling cutoff would make rows fall
/// out of the oldest day on every request boundary).
pub fn window_start_ms(now_ms: i64, days: i64) -> i64 {
    day_start_ms(now_ms) - (days.max(1) - 1) * DAY_MS
}

/// A UTC calendar month, matching the quota window boundaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct YearMonth {
    pub year: i32,
    pub month: Month,
}

impl YearMonth {
    pub fn parse(value: &str) -> Result<Self> {
        let (year, month) = value
            .split_once('-')
            .with_context(|| format!("expected YYYY-MM, got `{value}`"))?;
        let year: i32 = year.parse().with_context(|| format!("invalid year in `{value}`"))?;
        let month: u8 = month
            .parse()
            .with_context(|| format!("invalid month in `{value}`"))?;
        let month = Month::try_from(month).with_context(|| format!("invalid month in `{value}`"))?;
        Ok(Self { year, month })
    }

    pub fn current(now: OffsetDateTime) -> Self {
        Self {
            year: now.year(),
            month: now.month(),
        }
    }

    pub fn label(self) -> String {
        format!("{:04}-{:02}", self.year, self.month as u8)
    }

    pub fn previous(self) -> Self {
        match self.month {
            Month::January => Self {
                year: self.year.saturating_sub(1),
                month: Month::December,
            },
            month => Self {
                year: self.year,
                month: month.previous(),
            },
        }
    }

    pub fn next(self) -> Self {
        match self.month {
            Month::December => Self {
                year: self.year.saturating_add(1),
                month: Month::January,
            },
            month => Self {
                year: self.year,
                month: month.next(),
            },
        }
    }

    /// Start (inclusive) and end (exclusive) of the month in UTC milliseconds.
    pub fn bounds_ms(self) -> Result<(i64, i64)> {
        let label = self.label();
        let start = Date::from_calendar_date(self.year, self.month, 1)
            .with_context(|| format!("invalid month {label}"))?;
        let next = self.next();
        let end = Date::from_calendar_date(next.year, next.month, 1)
            .with_context(|| format!("invalid month {label}"))?;
        Ok((utc_midnight_ms(start), utc_midnight_ms(end)))
    }
}

fn utc_midnight_ms(date: Date) -> i64 {
    date.midnight().assume_utc().unix_timestamp() * 1000
}

#[derive(Debug, Clone, Copy)]
pub struct Price {
    pub input: f64,
    pub cached: f64,
    pub cache_write: f64,
    pub output: f64,
}

impl Price {
    pub const ZERO: Price = Price {
        input: 0.0,
        cached: 0.0,
        cache_write: 0.0,
        output: 0.0,
    };
}

pub struct Prices {
    rows: Vec<(String, String, Price)>,
}

impl Prices {
    pub fn load(conn: &Connection) -> Result<Self> {
        let mut stmt = conn.prepare(
            "SELECT model, effective_from, input_per_mtok, cached_per_mtok,
                    cache_write_per_mtok, output_per_mtok
             FROM price ORDER BY effective_from DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                Price {
                    input: row.get(2)?,
                    cached: row.get(3)?,
                    cache_write: row.get(4)?,
                    output: row.get(5)?,
                },
            ))
        })?;
        let mut all = Vec::new();
        for row in rows {
            all.push(row?);
        }
        Ok(Self { rows: all })
    }

    pub fn at(&self, model: &str, day: &str) -> Option<Price> {
        self.rows
            .iter()
            .find(|(candidate, from, _)| candidate == model && from.as_str() <= day)
            .map(|(_, _, price)| *price)
    }
}

#[derive(Debug, Clone)]
pub struct RawRow {
    pub day: String,
    pub device: String,
    pub client_ip: String,
    pub key_prefix: String,
    pub model: String,
    pub requests: i64,
    pub input: i64,
    pub cached: i64,
    pub cache_write: i64,
    pub output: i64,
    pub reasoning: i64,
}

impl RawRow {
    pub fn cost(&self, prices: &Prices) -> f64 {
        let price = prices.at(&self.model, &self.day).unwrap_or(Price::ZERO);
        let billable_input = self.input.saturating_sub(self.cached);
        (billable_input as f64 * price.input
            + self.cached as f64 * price.cached
            + self.cache_write as f64 * price.cache_write
            + self.output as f64 * price.output)
            / 1_000_000.0
    }

    pub fn cache_saving(&self, prices: &Prices) -> f64 {
        let price = prices.at(&self.model, &self.day).unwrap_or(Price::ZERO);
        (self.cached as f64 * (price.input - price.cached).max(0.0)) / 1_000_000.0
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Group {
    Day,
    Device,
    Ip,
    Model,
    Key,
}

impl Group {
    pub fn label(self) -> &'static str {
        match self {
            Group::Day => "date",
            Group::Device => "device",
            Group::Ip => "client ip",
            Group::Model => "model",
            Group::Key => "key",
        }
    }
}

#[derive(Default, Clone)]
pub struct Agg {
    pub label: String,
    pub requests: i64,
    pub input: i64,
    pub cached: i64,
    pub cache_write: i64,
    pub output: i64,
    pub reasoning: i64,
    pub cost: f64,
    pub saved: f64,
    /// Models seen here that have no price row for their day; their cost is missing from `cost`.
    pub unpriced: std::collections::BTreeSet<String>,
}

impl Agg {
    pub fn hit_rate(&self) -> Option<f64> {
        if self.input <= 0 {
            None
        } else {
            Some(self.cached as f64 / self.input as f64)
        }
    }

    fn add_row(&mut self, row: &RawRow, prices: &Prices) {
        self.requests += row.requests;
        self.input += row.input;
        self.cached += row.cached;
        self.cache_write += row.cache_write;
        self.output += row.output;
        self.reasoning += row.reasoning;
        self.cost += row.cost(prices);
        self.saved += row.cache_saving(prices);
        if prices.at(&row.model, &row.day).is_none() {
            self.unpriced.insert(row.model.clone());
        }
    }
}

pub fn load_rows(conn: &Connection, since_ms: i64, until_ms: i64) -> Result<Vec<RawRow>> {
    let mut all = load_request_rows(conn, since_ms, until_ms)?;
    let raw_days: HashSet<String> = all.iter().map(|row| row.day.clone()).collect();
    all.extend(load_rollup_rows(conn, since_ms, until_ms, &raw_days)?);
    Ok(all)
}

fn load_request_rows(conn: &Connection, since_ms: i64, until_ms: i64) -> Result<Vec<RawRow>> {
    let mut stmt = conn.prepare(
        "SELECT date(r.started_at / 1000, 'unixepoch') AS day,
                d.name,
                r.client_ip,
                k.prefix,
                r.model,
                COUNT(*),
                COALESCE(SUM(r.input_tokens), 0),
                COALESCE(SUM(r.cached_input_tokens), 0),
                COALESCE(SUM(r.cache_write_tokens), 0),
                COALESCE(SUM(r.output_tokens), 0),
                COALESCE(SUM(r.reasoning_tokens), 0)
         FROM request r
         JOIN device d ON d.id = r.device_id
         JOIN api_key k ON k.id = r.api_key_id
         WHERE r.started_at >= ?1 AND r.started_at < ?2
         GROUP BY day, r.device_id, r.client_ip, r.api_key_id, r.model
         ORDER BY day, r.device_id, r.client_ip, r.api_key_id, r.model",
    )?;
    let rows = stmt.query_map(params![since_ms, until_ms], |row| {
        Ok(RawRow {
            day: row.get(0)?,
            device: row.get(1)?,
            client_ip: row.get(2)?,
            key_prefix: row.get(3)?,
            model: row.get(4)?,
            requests: row.get(5)?,
            input: row.get(6)?,
            cached: row.get(7)?,
            cache_write: row.get(8)?,
            output: row.get(9)?,
            reasoning: row.get(10)?,
        })
    })?;
    let mut all = Vec::new();
    for row in rows {
        all.push(row?);
    }
    Ok(all)
}

/// Adds daily rollup rows for days that no longer have raw request rows.
/// Raw rows win for a day so that a partial day at the retention edge is not
/// double counted or replaced by a possibly stale rollup.
fn load_rollup_rows(
    conn: &Connection,
    since_ms: i64,
    until_ms: i64,
    raw_days: &HashSet<String>,
) -> Result<Vec<RawRow>> {
    let Some(since_day) = utc_day(since_ms) else {
        return Ok(Vec::new());
    };
    let until_day = if until_ms == i64::MAX {
        None
    } else {
        utc_day(until_ms.saturating_sub(1))
    };
    if until_day.as_deref().is_some_and(|day| day < since_day.as_str()) {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare(
        "SELECT r.day,
                d.name,
                r.model,
                r.requests,
                r.input_tokens,
                r.cached_input_tokens,
                r.cache_write_tokens,
                r.output_tokens,
                r.reasoning_tokens
         FROM daily_rollup r
         JOIN device d ON d.id = r.device_id
         WHERE r.day >= ?1 AND (?2 IS NULL OR r.day <= ?2)
         ORDER BY r.day",
    )?;
    let rows = stmt.query_map(params![since_day, until_day], |row| {
        Ok(RawRow {
            day: row.get(0)?,
            device: row.get(1)?,
            client_ip: ROLLUP_PLACEHOLDER.to_string(),
            key_prefix: ROLLUP_PLACEHOLDER.to_string(),
            model: row.get(2)?,
            requests: row.get(3)?,
            input: row.get(4)?,
            cached: row.get(5)?,
            cache_write: row.get(6)?,
            output: row.get(7)?,
            reasoning: row.get(8)?,
        })
    })?;
    let mut all = Vec::new();
    for row in rows {
        let row = row?;
        if !raw_days.contains(&row.day) {
            all.push(row);
        }
    }
    Ok(all)
}

fn utc_day(ms: i64) -> Option<String> {
    let seconds = ms.div_euclid(1000);
    let value = OffsetDateTime::from_unix_timestamp(seconds).ok()?;
    let date = value.date();
    Some(format!(
        "{:04}-{:02}-{:02}",
        date.year(),
        date.month() as u8,
        date.day()
    ))
}

fn row_sort_key(row: &RawRow) -> (&str, &str, &str, &str, &str, i64, i64, i64, i64, i64, i64) {
    (
        &row.day,
        &row.device,
        &row.client_ip,
        &row.key_prefix,
        &row.model,
        row.requests,
        row.input,
        row.cached,
        row.cache_write,
        row.output,
        row.reasoning,
    )
}

/// Canonical input order so floating-point sums do not depend on SQLite's or
/// a caller's row ordering.
fn canonical_rows(rows: &[RawRow]) -> Vec<&RawRow> {
    let mut ordered: Vec<&RawRow> = rows.iter().collect();
    ordered.sort_by_key(|row| row_sort_key(row));
    ordered
}

pub fn aggregate(rows: &[RawRow], group: Group, prices: &Prices, reverse: bool) -> Vec<Agg> {
    let mut buckets: BTreeMap<String, Agg> = BTreeMap::new();
    for row in canonical_rows(rows) {
        let key = match group {
            Group::Day => row.day.clone(),
            Group::Device => row.device.clone(),
            Group::Ip => row.client_ip.clone(),
            Group::Model => row.model.clone(),
            Group::Key => row.key_prefix.clone(),
        };
        buckets
            .entry(key.clone())
            .or_insert_with(|| Agg {
                label: key,
                ..Agg::default()
            })
            .add_row(row, prices);
    }
    let mut values: Vec<Agg> = buckets.into_values().collect();
    values.sort_by(|left, right| match group {
        Group::Day => {
            if reverse {
                right.label.cmp(&left.label)
            } else {
                left.label.cmp(&right.label)
            }
        }
        _ => right
            .cost
            .total_cmp(&left.cost)
            .then_with(|| right.requests.cmp(&left.requests))
            .then_with(|| left.label.cmp(&right.label)),
    });
    values
}

pub fn totals(rows: &[RawRow], prices: &Prices) -> Agg {
    let mut total = Agg {
        label: "total".to_string(),
        ..Agg::default()
    };
    for row in canonical_rows(rows) {
        total.add_row(row, prices);
    }
    total
}

/// Sums already-grouped rows into their total.
pub fn fold(aggs: &[Agg]) -> Agg {
    let mut total = Agg {
        label: "total".to_string(),
        ..Agg::default()
    };
    for agg in aggs {
        total.requests += agg.requests;
        total.input += agg.input;
        total.cached += agg.cached;
        total.cache_write += agg.cache_write;
        total.output += agg.output;
        total.reasoning += agg.reasoning;
        total.cost += agg.cost;
        total.saved += agg.saved;
        total.unpriced.extend(agg.unpriced.iter().cloned());
    }
    total
}

pub struct Table {
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub right_align: Vec<bool>,
}

impl Table {
    pub fn render(&self) -> String {
        let mut widths: Vec<usize> = self.headers.iter().map(|header| header.chars().count()).collect();
        for row in &self.rows {
            for (index, cell) in row.iter().enumerate() {
                widths[index] = widths[index].max(cell.chars().count());
            }
        }
        let mut out = String::new();
        out.push_str(&render_line(&self.headers, &widths, &self.right_align));
        out.push('\n');
        for row in &self.rows {
            out.push_str(&render_line(row, &widths, &self.right_align));
            out.push('\n');
        }
        out
    }
}

fn render_line(cells: &[String], widths: &[usize], right_align: &[bool]) -> String {
    cells
        .iter()
        .enumerate()
        .map(|(index, cell)| {
            if right_align.get(index).copied().unwrap_or(false) {
                format!("{cell:>width$}", width = widths[index])
            } else {
                format!("{cell:<width$}", width = widths[index])
            }
        })
        .collect::<Vec<_>>()
        .join("  ")
        .trim_end()
        .to_string()
}

pub fn fmt_int(value: i64) -> String {
    let negative = value < 0;
    let digits = value.abs().to_string();
    let mut out = String::new();
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    if negative {
        format!("-{out}")
    } else {
        out
    }
}

pub fn fmt_usd(value: f64) -> String {
    format!("${value:.6}")
}

pub fn fmt_rate(rate: Option<f64>) -> String {
    match rate {
        Some(rate) => format!("{:.1}%", rate * 100.0),
        None => "-".to_string(),
    }
}

pub fn fmt_cost(agg: &Agg) -> String {
    if agg.unpriced.is_empty() {
        fmt_usd(agg.cost)
    } else {
        format!("{}*", fmt_usd(agg.cost))
    }
}

pub fn agg_row(agg: &Agg) -> Vec<String> {
    vec![
        agg.label.clone(),
        fmt_int(agg.requests),
        fmt_int(agg.input),
        fmt_int(agg.cached),
        fmt_rate(agg.hit_rate()),
        fmt_int(agg.output),
        fmt_cost(agg),
    ]
}

/// Models that had no price row for their day, so the cost above is a lower bound.
pub fn unpriced_models(rows: &[RawRow], prices: &Prices) -> Vec<String> {
    let mut models: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
    for row in rows {
        if prices.at(&row.model, &row.day).is_none() {
            models.insert(row.model.as_str());
        }
    }
    models.into_iter().map(str::to_string).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::path::Path;
    use time::Month;

    fn utc_ms(year: i32, month: Month, day: u8, hour: u8) -> i64 {
        Date::from_calendar_date(year, month, day)
            .unwrap()
            .with_hms(hour, 0, 0)
            .unwrap()
            .assume_utc()
            .unix_timestamp()
            * 1000
    }

    #[test]
    fn year_month_parses_and_formats() {
        let ym = YearMonth::parse("2026-12").unwrap();
        assert_eq!(ym, YearMonth { year: 2026, month: Month::December });
        assert_eq!(ym.label(), "2026-12");
        assert!(YearMonth::parse("2026-13").is_err());
        assert!(YearMonth::parse("2026").is_err());
        assert!(YearMonth::parse("x-12").is_err());
    }

    #[test]
    fn year_month_navigation_crosses_year_boundaries() {
        let dec = YearMonth { year: 2026, month: Month::December };
        assert_eq!(dec.next(), YearMonth { year: 2027, month: Month::January });
        assert_eq!(dec.previous(), YearMonth { year: 2026, month: Month::November });
        let jan = YearMonth { year: 2026, month: Month::January };
        assert_eq!(jan.previous(), YearMonth { year: 2025, month: Month::December });
        assert_eq!(jan.next(), YearMonth { year: 2026, month: Month::February });
    }

    #[test]
    fn year_month_bounds_are_utc_midnights() {
        let ym = YearMonth::parse("2026-12").unwrap();
        let (since, until) = ym.bounds_ms().unwrap();
        assert_eq!(since, utc_ms(2026, Month::December, 1, 0));
        assert_eq!(until, utc_ms(2027, Month::January, 1, 0));

        let leap = YearMonth::parse("2028-02").unwrap();
        let (since, until) = leap.bounds_ms().unwrap();
        assert_eq!(until - since, 29 * 86_400_000);
    }

    #[test]
    fn load_rows_falls_back_to_rollup_only_for_days_without_raw_rows() {
        let conn = crate::db::open(Path::new(":memory:")).unwrap();
        conn.execute(
            "INSERT INTO device (id, name, created_at) VALUES (1, 'laptop', 0), (2, 'phone', 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO api_key (id, device_id, key_hash, prefix, created_at)
             VALUES (1, 1, x'00', 'abcd', 0), (2, 2, x'01', 'efgh', 0)",
            [],
        )
        .unwrap();
        let raw_ms = utc_ms(2026, Month::November, 30, 12);
        conn.execute(
            "INSERT INTO request
               (started_at, device_id, api_key_id, client_ip, endpoint, model, stream,
                input_tokens, cached_input_tokens, cache_write_tokens, output_tokens,
                reasoning_tokens, usage_source)
             VALUES (?1, 1, 1, '10.0.0.1', '/v1/chat/completions', 'deepseek/deepseek-v4.1-flash', 0,
                     100, 40, 5, 20, 2, 'upstream')",
            params![raw_ms],
        )
        .unwrap();
        conn.execute_batch(
            "INSERT INTO daily_rollup VALUES
               ('2026-11-01', 2, 'deepseek/deepseek-v4.1-flash', 3, 300, 100, 0, 60, 4),
               ('2026-11-30', 1, 'deepseek/deepseek-v4.1-flash', 9, 999, 0, 0, 999, 0);",
        )
        .unwrap();

        let ym = YearMonth::parse("2026-11").unwrap();
        let (since, until) = ym.bounds_ms().unwrap();
        let rows = load_rows(&conn, since, until).unwrap();
        assert_eq!(rows.len(), 2);

        let raw_day: Vec<_> = rows.iter().filter(|row| row.day == "2026-11-30").collect();
        assert_eq!(raw_day.len(), 1);
        assert_eq!(raw_day[0].device, "laptop");
        assert_eq!(raw_day[0].client_ip, "10.0.0.1");
        assert_eq!(raw_day[0].requests, 1);
        assert_eq!(raw_day[0].input, 100);

        let november = rows.iter().find(|row| row.day == "2026-11-01").unwrap();
        assert_eq!(november.device, "phone");
        assert_eq!(november.client_ip, ROLLUP_PLACEHOLDER);
        assert_eq!(november.key_prefix, ROLLUP_PLACEHOLDER);
        assert_eq!(november.requests, 3);
        assert_eq!(november.input, 300);
        assert_eq!(november.reasoning, 4);

        let prices = Prices::load(&conn).unwrap();
        let devices = aggregate(&rows, Group::Device, &prices, false);
        let by_device: HashMap<_, _> = devices
            .iter()
            .map(|agg| (agg.label.as_str(), (agg.requests, agg.input)))
            .collect();
        assert_eq!(by_device["laptop"], (1, 100));
        assert_eq!(by_device["phone"], (3, 300));
    }

    #[test]
    fn load_rows_filters_rollup_to_requested_days() {
        let conn = crate::db::open(Path::new(":memory:")).unwrap();
        conn.execute(
            "INSERT INTO device (id, name, created_at) VALUES (1, 'laptop', 0)",
            [],
        )
        .unwrap();
        conn.execute_batch(
            "INSERT INTO daily_rollup VALUES
               ('2026-10-31', 1, 'deepseek/deepseek-v4.1-flash', 1, 10, 0, 0, 1, 0),
               ('2026-11-01', 1, 'deepseek/deepseek-v4.1-flash', 2, 20, 0, 0, 2, 0),
               ('2026-11-30', 1, 'deepseek/deepseek-v4.1-flash', 3, 30, 0, 0, 3, 0),
               ('2026-12-01', 1, 'deepseek/deepseek-v4.1-flash', 4, 40, 0, 0, 4, 0);",
        )
        .unwrap();
        let ym = YearMonth::parse("2026-11").unwrap();
        let (since, until) = ym.bounds_ms().unwrap();
        let rows = load_rows(&conn, since, until).unwrap();
        let days: Vec<_> = rows.iter().map(|row| row.day.as_str()).collect();
        assert_eq!(days, ["2026-11-01", "2026-11-30"]);
        assert_eq!(rows.iter().map(|row| row.requests).sum::<i64>(), 5);
    }

    fn raw(
        day: &str,
        device: &str,
        ip: &str,
        key: &str,
        model: &str,
        requests: i64,
        input: i64,
        cached: i64,
        cache_write: i64,
        output: i64,
        reasoning: i64,
    ) -> RawRow {
        RawRow {
            day: day.to_string(),
            device: device.to_string(),
            client_ip: ip.to_string(),
            key_prefix: key.to_string(),
            model: model.to_string(),
            requests,
            input,
            cached,
            cache_write,
            output,
            reasoning,
        }
    }

    fn test_prices() -> Prices {
        Prices {
            rows: vec![(
                "priced".to_string(),
                "2026-01-01".to_string(),
                Price {
                    input: 0.15,
                    cached: 0.003,
                    cache_write: 0.2,
                    output: 0.6,
                },
            )],
        }
    }

    fn shuffle(rows: &mut [RawRow], seed: u64) {
        let mut state = seed;
        for i in (1..rows.len()).rev() {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let j = (state >> 33) as usize % (i + 1);
            rows.swap(i, j);
        }
    }

    #[test]
    fn tied_rows_have_a_stable_total_order() {
        let prices = Prices { rows: vec![] };
        let rows = vec![
            raw("2026-12-21", "d", "ip", "k", "zeta", 2, 10, 0, 0, 0, 0),
            raw("2026-12-21", "d", "ip", "k", "alpha", 2, 10, 0, 0, 0, 0),
            raw("2026-12-21", "d", "ip", "k", "mid", 2, 10, 0, 0, 0, 0),
            raw("2026-12-21", "d", "ip", "k", "omega", 3, 10, 0, 0, 0, 0),
        ];
        let expected = vec!["omega", "alpha", "mid", "zeta"];

        for _ in 0..64 {
            let labels: Vec<String> = aggregate(&rows, Group::Model, &prices, false)
                .into_iter()
                .map(|agg| agg.label)
                .collect();
            assert_eq!(labels, expected);
        }
        for seed in 0..32 {
            let mut shuffled = rows.clone();
            shuffle(&mut shuffled, seed);
            let labels: Vec<String> = aggregate(&shuffled, Group::Model, &prices, false)
                .into_iter()
                .map(|agg| agg.label)
                .collect();
            assert_eq!(labels, expected);
        }
    }

    #[test]
    fn aggregation_and_totals_do_not_depend_on_row_order() {
        let prices = test_prices();
        let rows = vec![
            raw("2026-12-20", "dev-b", "10.0.0.2", "key-b", "priced", 3, 11, 2, 1, 7, 1),
            raw("2026-12-20", "dev-a", "10.0.0.1", "key-a", "priced", 5, 101, 52, 7, 31, 2),
            raw("2026-12-20", "dev-c", "10.0.0.3", "key-c", "priced", 2, 3, 0, 0, 9, 0),
            raw("2026-12-19", "dev-a", "10.0.0.1", "key-a", "priced", 7, 1001, 502, 70, 301, 12),
        ];

        let expected_models = aggregate(&rows, Group::Model, &prices, false);
        let expected_devices = aggregate(&rows, Group::Device, &prices, false);
        let expected_total = totals(&rows, &prices);

        for seed in 0..32 {
            let mut shuffled = rows.clone();
            shuffle(&mut shuffled, seed);

            let models = aggregate(&shuffled, Group::Model, &prices, false);
            let devices = aggregate(&shuffled, Group::Device, &prices, false);
            let total = totals(&shuffled, &prices);

            assert_eq!(models.len(), expected_models.len());
            for (got, expected) in models.iter().zip(&expected_models) {
                assert_eq!(got.label, expected.label);
                assert_eq!(got.requests, expected.requests);
                assert_eq!(got.input, expected.input);
                assert_eq!(got.cached, expected.cached);
                assert_eq!(got.cache_write, expected.cache_write);
                assert_eq!(got.output, expected.output);
                assert_eq!(got.reasoning, expected.reasoning);
                assert_eq!(got.cost.to_bits(), expected.cost.to_bits());
                assert_eq!(got.saved.to_bits(), expected.saved.to_bits());
            }
            let device_labels: Vec<&str> = devices.iter().map(|agg| agg.label.as_str()).collect();
            let expected_device_labels: Vec<&str> = expected_devices
                .iter()
                .map(|agg| agg.label.as_str())
                .collect();
            assert_eq!(device_labels, expected_device_labels);
            for (got, expected) in devices.iter().zip(&expected_devices) {
                assert_eq!(got.cost.to_bits(), expected.cost.to_bits());
                assert_eq!(got.saved.to_bits(), expected.saved.to_bits());
            }
            assert_eq!(total.requests, expected_total.requests);
            assert_eq!(total.input, expected_total.input);
            assert_eq!(total.cached, expected_total.cached);
            assert_eq!(total.cache_write, expected_total.cache_write);
            assert_eq!(total.output, expected_total.output);
            assert_eq!(total.reasoning, expected_total.reasoning);
            assert_eq!(total.cost.to_bits(), expected_total.cost.to_bits());
            assert_eq!(total.saved.to_bits(), expected_total.saved.to_bits());
        }
    }

    #[test]
    fn display_window_is_aligned_to_utc_days() {
        let day = |month, day| {
            Date::from_calendar_date(2026, month, day)
                .unwrap()
                .midnight()
                .assume_utc()
                .unix_timestamp()
                * 1000
        };
        let noon = day(Month::December, 21) + 12 * 3_600_000 + 43 * 60_000;
        let expected = day(Month::November, 22);

        assert_eq!(window_start_ms(noon, 30), expected);
        assert_eq!(window_start_ms(day_start_ms(noon), 30), expected);
        assert_eq!(window_start_ms(day_start_ms(noon) + DAY_MS - 1, 30), expected);
        assert_eq!(
            window_start_ms(day_start_ms(noon) + DAY_MS, 30),
            expected + DAY_MS
        );
        assert_eq!(window_start_ms(noon, 1), day_start_ms(noon));
        // The displayed whole-day window never reaches behind the rolling
        // retention cutoff used by prune.
        assert!(expected > noon - 30 * DAY_MS);
    }
}
