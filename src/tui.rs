//! Terminal UI: a live, read-only view over the usage database.
//!
//! The screen is rebuilt from a snapshot of aggregated rows. Snapshots are
//! re-read from SQLite at most every [`REFRESH`] and only between input polls,
//! so key handling is never blocked by a database read.

use std::io::{self, Stdout};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use crossterm::cursor::{Hide, Show};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph, Row, Table, TableState};
use ratatui::{Frame, Terminal};
use rusqlite::Connection;

use crate::config::Config;
use crate::report::{self, Agg, Group, Prices, RawRow, YearMonth};

/// How often the database is re-read while the UI is idle.
const REFRESH: Duration = Duration::from_secs(2);

const HINTS: &str = " q quit · tab/shift-tab switch · 1-5 jump · [ ] month · t this month · m recent · j/k scroll · pgup/pgdn page · g/G top/bottom · r reload";

const HEADERS: [&str; 6] = ["reqs", "input", "cached", "hit", "output", "cost(USD)"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Screen {
    Overview,
    Devices,
    Ips,
    Models,
    Keys,
}

impl Screen {
    const ALL: [Screen; 5] = [
        Screen::Overview,
        Screen::Devices,
        Screen::Ips,
        Screen::Models,
        Screen::Keys,
    ];

    fn index(self) -> usize {
        match self {
            Screen::Overview => 0,
            Screen::Devices => 1,
            Screen::Ips => 2,
            Screen::Models => 3,
            Screen::Keys => 4,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Screen::Overview => "Overview",
            Screen::Devices => "Devices",
            Screen::Ips => "IPs",
            Screen::Models => "Models",
            Screen::Keys => "Keys",
        }
    }

    /// The group a screen aggregates by; the overview shows the day table.
    fn group(self) -> Group {
        match self {
            Screen::Overview => Group::Day,
            Screen::Devices => Group::Device,
            Screen::Ips => Group::Ip,
            Screen::Models => Group::Model,
            Screen::Keys => Group::Key,
        }
    }
}

/// Time window shown by every TUI screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Period {
    Month(YearMonth),
    Recent,
}

impl Period {
    fn initial(now: time::OffsetDateTime) -> Self {
        Self::Month(YearMonth::current(now))
    }

    fn label(self, retention_days: i64) -> String {
        match self {
            Period::Month(month) => format!("month {} (UTC)", month.label()),
            Period::Recent => format!("last {retention_days} day(s)"),
        }
    }

    /// Moves one calendar month back or forward, never past the current month.
    fn shift(self, delta: i32, now: time::OffsetDateTime) -> Self {
        let current = YearMonth::current(now);
        let base = match self {
            Period::Month(month) => month,
            Period::Recent => current,
        };
        let target = if delta < 0 {
            base.previous()
        } else {
            base.next().min(current)
        };
        Self::Month(target)
    }

    fn toggle_recent(self, now: time::OffsetDateTime) -> Self {
        match self {
            Period::Month(_) => Self::Recent,
            Period::Recent => Self::Month(YearMonth::current(now)),
        }
    }

    fn bounds_ms(self, retention_days: i64, now_ms: i64) -> Result<(i64, i64)> {
        match self {
            Period::Month(month) => month.bounds_ms(),
            Period::Recent => Ok((report::window_start_ms(now_ms, retention_days), i64::MAX)),
        }
    }
}

/// Aggregated rows for every screen, read from the database in one pass.
struct Snapshot {
    totals: Agg,
    days: Vec<Agg>,
    devices: Vec<Agg>,
    ips: Vec<Agg>,
    models: Vec<Agg>,
    keys: Vec<Agg>,
}

impl Snapshot {
    fn load(conn: &Connection, period: Period, retention_days: i64) -> Result<Self> {
        Self::load_at(conn, period, retention_days, crate::now_ms())
    }

    fn load_at(
        conn: &Connection,
        period: Period,
        retention_days: i64,
        now_ms: i64,
    ) -> Result<Self> {
        let (since, until) = period.bounds_ms(retention_days, now_ms)?;
        let prices = Prices::load(conn)?;
        let rows: Vec<RawRow> = report::load_rows(conn, since, until)?;
        Ok(Self {
            totals: report::totals(&rows, &prices),
            days: report::aggregate(&rows, Group::Day, &prices, true),
            devices: report::aggregate(&rows, Group::Device, &prices, false),
            ips: report::aggregate(&rows, Group::Ip, &prices, false),
            models: report::aggregate(&rows, Group::Model, &prices, false),
            keys: report::aggregate(&rows, Group::Key, &prices, false),
        })
    }

    fn rows_for(&self, screen: Screen) -> &[Agg] {
        match screen {
            Screen::Overview => &self.days,
            Screen::Devices => &self.devices,
            Screen::Ips => &self.ips,
            Screen::Models => &self.models,
            Screen::Keys => &self.keys,
        }
    }
}

struct App<'a> {
    config: &'a Config,
    screen: Screen,
    period: Period,
    states: [TableState; 5],
    /// Rows that fit in the table body, refreshed on every draw.
    page: usize,
    snapshot: Option<Snapshot>,
    error: Option<String>,
    last_read: Option<i64>,
    last_refresh: Instant,
    dirty: bool,
    quit: bool,
}

impl<'a> App<'a> {
    fn new(config: &'a Config) -> Self {
        Self {
            config,
            screen: Screen::Overview,
            period: Period::initial(time::OffsetDateTime::now_utc()),
            states: Default::default(),
            page: 10,
            snapshot: None,
            error: None,
            last_read: None,
            last_refresh: Instant::now(),
            dirty: false,
            quit: false,
        }
    }

    fn current_rows(&self) -> usize {
        self.snapshot
            .as_ref()
            .map(|snapshot| snapshot.rows_for(self.screen).len())
            .unwrap_or(0)
    }

    fn state(&mut self) -> &mut TableState {
        &mut self.states[self.screen.index()]
    }

    fn move_by(&mut self, delta: isize) {
        let len = self.current_rows();
        if len == 0 {
            self.state().select(None);
            return;
        }
        let last = len as isize - 1;
        let state = self.state();
        let current = state.selected().unwrap_or(0) as isize;
        state.select(Some((current + delta).clamp(0, last) as usize));
    }

    fn select(&mut self, index: usize) {
        let len = self.current_rows();
        if len == 0 {
            self.state().select(None);
        } else {
            self.state().select(Some(index.min(len - 1)));
        }
    }

    fn cycle(&mut self, delta: isize) {
        let count = Screen::ALL.len() as isize;
        let index = (self.screen.index() as isize + delta).rem_euclid(count);
        self.screen = Screen::ALL[index as usize];
    }

    fn set_period(&mut self, period: Period) {
        if self.period == period {
            return;
        }
        self.period = period;
        self.dirty = true;
        for state in &mut self.states {
            state.select(None);
        }
    }

    fn handle_key(&mut self, key: KeyEvent) {
        self.handle_key_at(key, time::OffsetDateTime::now_utc());
    }

    fn handle_key_at(&mut self, key: KeyEvent, now: time::OffsetDateTime) {
        if key.kind != KeyEventKind::Press {
            return;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && matches!(key.code, KeyCode::Char('c')) {
            self.quit = true;
            return;
        }
        let page = self.page.max(1) as isize;
        match key.code {
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Char('r') => self.dirty = true,
            KeyCode::Char('[') => self.set_period(self.period.shift(-1, now)),
            KeyCode::Char(']') => self.set_period(self.period.shift(1, now)),
            KeyCode::Char('t') => self.set_period(Period::Month(YearMonth::current(now))),
            KeyCode::Char('m') => self.set_period(self.period.toggle_recent(now)),
            KeyCode::Tab | KeyCode::Right | KeyCode::Char('l') => self.cycle(1),
            KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h') => self.cycle(-1),
            KeyCode::Char(digit @ '1'..='5') => {
                self.screen = Screen::ALL[digit as usize - '1' as usize];
            }
            KeyCode::Down | KeyCode::Char('j') => self.move_by(1),
            KeyCode::Up | KeyCode::Char('k') => self.move_by(-1),
            KeyCode::PageDown => self.move_by(page),
            KeyCode::PageUp => self.move_by(-page),
            KeyCode::Char('g') | KeyCode::Home => self.select(0),
            KeyCode::Char('G') | KeyCode::End => {
                let len = self.current_rows();
                if len > 0 {
                    self.select(len - 1);
                }
            }
            _ => {}
        }
    }

    fn needs_refresh(&self) -> bool {
        self.dirty || self.last_refresh.elapsed() >= REFRESH
    }
}

/// Reloads the snapshot, keeping the previous one (and reporting the error in
/// the footer) when the database cannot be read.
fn reload(conn: &Connection, app: &mut App<'_>) {
    match Snapshot::load(conn, app.period, app.config.retention_days) {
        Ok(snapshot) => {
            app.snapshot = Some(snapshot);
            app.error = None;
            app.last_read = Some(crate::now_ms());
            clamp_selection(app);
        }
        Err(err) => app.error = Some(format!("{err:#}")),
    }
    app.last_refresh = Instant::now();
    app.dirty = false;
}

fn clamp_selection(app: &mut App<'_>) {
    let Some(snapshot) = &app.snapshot else {
        return;
    };
    for screen in Screen::ALL {
        let len = snapshot.rows_for(screen).len();
        let state = &mut app.states[screen.index()];
        if len == 0 {
            state.select(None);
        } else if let Some(selected) = state.selected() {
            state.select(Some(selected.min(len - 1)));
        }
    }
}

/// Restores the terminal on every exit path, including errors and panics.
struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> io::Result<Self> {
        enable_raw_mode()?;
        if let Err(err) = execute!(io::stdout(), EnterAlternateScreen, Hide) {
            let _ = disable_raw_mode();
            return Err(err);
        }
        Ok(Self)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen, Show);
    }
}

pub fn run(conn: rusqlite::Connection, config: &crate::config::Config) -> anyhow::Result<()> {
    let mut app = App::new(config);
    reload(&conn, &mut app);
    let _guard = TerminalGuard::enter().context("failed to set up the terminal")?;
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))
        .context("failed to create the terminal")?;
    terminal.clear().context("failed to clear the terminal")?;
    event_loop(&mut terminal, &conn, &mut app)
}

fn event_loop(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    conn: &Connection,
    app: &mut App<'_>,
) -> Result<()> {
    while !app.quit {
        terminal
            .draw(|frame| draw(frame, app))
            .context("failed to draw the screen")?;

        let wait = REFRESH.saturating_sub(app.last_refresh.elapsed());
        if event::poll(wait).context("failed to poll for input")? {
            if let Event::Key(key) = event::read().context("failed to read input")? {
                app.handle_key(key);
            }
        }
        if app.needs_refresh() {
            reload(conn, app);
        }
    }
    Ok(())
}

fn draw(frame: &mut Frame<'_>, app: &mut App<'_>) {
    let [header, tabs, body, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(4),
        Constraint::Length(1),
    ])
    .areas(frame.area());

    frame.render_widget(Paragraph::new(header_line(app)), header);
    frame.render_widget(Paragraph::new(tab_line(app)), tabs);
    match app.screen {
        Screen::Overview => draw_overview(frame, app, body),
        screen => draw_group_table(frame, app, body, screen),
    }
    frame.render_widget(Paragraph::new(footer_line(app)), footer);
}

fn header_line(app: &App<'_>) -> Line<'static> {
    let read = match app.last_read {
        Some(ms) => format!("read {}", clock(ms)),
        None => "no data".to_string(),
    };
    Line::from(vec![
        Span::styled(
            " ai-proxy tui ",
            Style::new()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
        Span::styled(
            app.period.label(app.config.retention_days),
            Style::new().fg(Color::Gray),
        ),
        Span::raw("  "),
        Span::styled(
            app.config.db_path.display().to_string(),
            Style::new().fg(Color::DarkGray),
        ),
        Span::raw("  "),
        Span::styled(read, Style::new().fg(Color::DarkGray)),
    ])
}

fn tab_line(app: &App<'_>) -> Line<'static> {
    let mut spans = Vec::new();
    for (index, screen) in Screen::ALL.iter().enumerate() {
        if index > 0 {
            spans.push(Span::raw(" "));
        }
        let label = format!(" {} {} ", index + 1, screen.title());
        let style = if *screen == app.screen {
            Style::new()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::new().fg(Color::Gray)
        };
        spans.push(Span::styled(label, style));
    }
    Line::from(spans)
}

fn footer_line(app: &App<'_>) -> Line<'static> {
    if let Some(error) = &app.error {
        return Line::from(vec![
            Span::styled(
                format!(" error: {error}"),
                Style::new().fg(Color::Red).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "  · q quit · r retry",
                Style::new().fg(Color::DarkGray),
            ),
        ]);
    }
    Line::from(Span::styled(HINTS, Style::new().fg(Color::DarkGray)))
}

fn draw_overview(frame: &mut Frame<'_>, app: &mut App<'_>, area: Rect) {
    let lines = summary_lines(app);
    let wanted = (lines.len() as u16 + 2).clamp(3, 12);
    let summary_height = wanted.min(area.height.saturating_sub(3).max(3));
    let [summary, table] = Layout::vertical([
        Constraint::Length(summary_height),
        Constraint::Min(3),
    ])
    .areas(area);
    let block = Block::bordered().title(Span::styled(
        " summary ",
        Style::new().add_modifier(Modifier::BOLD),
    ));
    frame.render_widget(Paragraph::new(lines).block(block), summary);

    let (rows, total) = match &app.snapshot {
        Some(snapshot) => (snapshot.days.clone(), snapshot.totals.clone()),
        None => (Vec::new(), empty_total()),
    };
    draw_table(
        frame,
        app,
        table,
        Group::Day.label(),
        " per day ",
        &rows,
        &total,
    );
}

fn draw_group_table(frame: &mut Frame<'_>, app: &mut App<'_>, area: Rect, screen: Screen) {
    let (rows, total) = match &app.snapshot {
        Some(snapshot) => (
            snapshot.rows_for(screen).to_vec(),
            report::fold(snapshot.rows_for(screen)),
        ),
        None => (Vec::new(), empty_total()),
    };
    draw_table(
        frame,
        app,
        area,
        screen.group().label(),
        &format!(" {} · {} row(s) ", screen.title(), rows.len()),
        &rows,
        &total,
    );
}

fn draw_table(
    frame: &mut Frame<'_>,
    app: &mut App<'_>,
    area: Rect,
    label: &str,
    title: &str,
    rows: &[Agg],
    total: &Agg,
) {
    let mut header = vec![label.to_string()];
    header.extend(HEADERS.iter().map(|header| header.to_string()));
    let header = Row::new(header)
        .style(Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD));

    let mut body: Vec<Row<'static>> = rows
        .iter()
        .map(|agg| Row::new(report::agg_row(agg)))
        .collect();
    body.push(
        Row::new(report::agg_row(total)).style(Style::new().add_modifier(Modifier::BOLD)),
    );

    let widths = [
        Constraint::Fill(1),
        Constraint::Length(7),
        Constraint::Length(11),
        Constraint::Length(11),
        Constraint::Length(6),
        Constraint::Length(11),
        Constraint::Length(12),
    ];
    let table = Table::new(body, widths)
        .header(header)
        .column_spacing(1)
        .block(Block::bordered().title(Span::styled(
            title.to_string(),
            Style::new().add_modifier(Modifier::BOLD),
        )))
        .row_highlight_style(Style::new().add_modifier(Modifier::REVERSED));

    app.page = area.height.saturating_sub(3).max(1) as usize;
    let state = &mut app.states[app.screen.index()];
    frame.render_stateful_widget(table, area, state);
}

fn summary_lines(app: &App<'_>) -> Vec<Line<'static>> {
    let Some(snapshot) = &app.snapshot else {
        return vec![Line::from(Span::styled(
            "  no data yet",
            Style::new().fg(Color::DarkGray),
        ))];
    };
    let total = &snapshot.totals;
    vec![
        summary_line("requests", report::fmt_int(total.requests)),
        summary_line("input", report::fmt_int(total.input)),
        summary_line(
            "cached",
            format!(
                "{}  (hit {})",
                report::fmt_int(total.cached),
                report::fmt_rate(total.hit_rate())
            ),
        ),
        summary_line("output", report::fmt_int(total.output)),
        summary_line("cost", report::fmt_cost(total)),
        summary_line("cache savings", report::fmt_usd(total.saved)),
    ]
    .into_iter()
    .chain(total.unpriced.iter().next().map(|_| {
        summary_line(
            "unpriced",
            total.unpriced.iter().cloned().collect::<Vec<_>>().join(", "),
        )
    }))
    .collect()
}

fn summary_line(label: &str, value: String) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("  {label:<14}"), Style::new().fg(Color::Gray)),
        Span::styled(value, Style::new().fg(Color::White)),
    ])
}

fn empty_total() -> Agg {
    Agg {
        label: "total".to_string(),
        ..Agg::default()
    }
}

fn clock(ms: i64) -> String {
    match time::OffsetDateTime::from_unix_timestamp(ms / 1000) {
        Ok(value) => format!(
            "{:02}:{:02}:{:02} UTC",
            value.hour(),
            value.minute(),
            value.second()
        ),
        Err(_) => "--:--:-- UTC".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::{Date, Month, OffsetDateTime};

    fn fixed_now() -> OffsetDateTime {
        Date::from_calendar_date(2026, Month::December, 21)
            .unwrap()
            .with_hms(12, 0, 0)
            .unwrap()
            .assume_utc()
    }

    fn test_config() -> Config {
        Config {
            listen: "127.0.0.1:0".to_string(),
            db_path: std::path::PathBuf::from(":memory:"),
            upstream_base_url: String::new(),
            upstream_api_key: String::new(),
            models: Vec::new(),
            retention_days: 30,
            capture_ttl_hours: 24,
            capture_max_bytes: 1024,
            max_body_bytes: 1024,
            connect_timeout_secs: 1,
            read_timeout_secs: 1,
            models_ttl_secs: 60,
            default_monthly_cap: 0,
            trusted_proxies: Vec::new(),
        }
    }

    #[test]
    fn period_starts_on_current_month_and_navigates() {
        let now = fixed_now();
        let current = Period::Month(YearMonth { year: 2026, month: Month::December });
        let november = Period::Month(YearMonth { year: 2026, month: Month::November });
        let period = Period::initial(now);
        assert_eq!(period, current);
        assert_eq!(period.label(30), "month 2026-12 (UTC)");
        assert_eq!(period.shift(-1, now), november);
        assert_eq!(november.shift(1, now), current);
        assert_eq!(current.shift(1, now), current, "future months are not browsable");
        assert_eq!(period.toggle_recent(now), Period::Recent);
        assert_eq!(Period::Recent.label(30), "last 30 day(s)");
        assert_eq!(Period::Recent.shift(-1, now), november);
        assert_eq!(Period::Recent.toggle_recent(now), current);
    }

    #[test]
    fn period_bounds_cover_calendar_month_or_rolling_days() {
        let now = fixed_now();
        let now_ms = now.unix_timestamp() * 1000;
        let (since, until) = Period::initial(now).bounds_ms(30, now_ms).unwrap();
        assert_eq!(since, Date::from_calendar_date(2026, Month::December, 1).unwrap().midnight().assume_utc().unix_timestamp() * 1000);
        assert_eq!(until, Date::from_calendar_date(2027, Month::January, 1).unwrap().midnight().assume_utc().unix_timestamp() * 1000);

        let (since, until) = Period::Recent.bounds_ms(30, now_ms).unwrap();
        assert_eq!(since, report::window_start_ms(now_ms, 30));
        assert_eq!(until, i64::MAX);
    }

    #[test]
    fn keys_change_period_and_request_refresh() {
        let config = test_config();
        let now = fixed_now();
        let mut app = App::new(&config);
        app.period = Period::initial(now);
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);

        app.handle_key_at(key(KeyCode::Char('[')), now);
        assert_eq!(app.period, Period::Month(YearMonth { year: 2026, month: Month::November }));
        assert!(app.dirty);

        app.dirty = false;
        app.handle_key_at(key(KeyCode::Char('m')), now);
        assert_eq!(app.period, Period::Recent);
        assert!(app.dirty);

        app.dirty = false;
        app.handle_key_at(key(KeyCode::Char('t')), now);
        assert_eq!(app.period, Period::Month(YearMonth { year: 2026, month: Month::December }));
        assert!(app.dirty);

        app.dirty = false;
        app.handle_key_at(key(KeyCode::Char(']')), now);
        assert_eq!(app.period, Period::Month(YearMonth { year: 2026, month: Month::December }));
        assert!(!app.dirty, "staying on the same month keeps the snapshot");
    }

    use rusqlite::params;

    fn utc_ms(month: Month, day: u8, hour: i64) -> i64 {
        Date::from_calendar_date(2026, month, day)
            .unwrap()
            .midnight()
            .assume_utc()
            .unix_timestamp()
            * 1000
            + hour * 3_600_000
    }

    fn insert_request(
        conn: &Connection,
        started_at: i64,
        device_id: i64,
        api_key_id: i64,
        client_ip: &str,
        model: &str,
        input: i64,
        output: i64,
    ) {
        conn.execute(
            "INSERT INTO request
                (started_at, device_id, api_key_id, client_ip, endpoint, model,
                 stream, usage_source, input_tokens, cached_input_tokens,
                 cache_write_tokens, output_tokens, reasoning_tokens)
             VALUES (?1, ?2, ?3, ?4, '/v1/chat/completions', ?5, 0, 'upstream',
                     ?6, 0, 0, ?7, 0)",
            params![
                started_at,
                device_id,
                api_key_id,
                client_ip,
                model,
                input,
                output
            ],
        )
        .unwrap();
    }

    type DisplayRow = (
        String,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        u64,
        u64,
        Vec<String>,
    );

    fn display_rows(snapshot: &Snapshot, screen: Screen) -> Vec<DisplayRow> {
        snapshot
            .rows_for(screen)
            .iter()
            .map(|agg| {
                (
                    agg.label.clone(),
                    agg.requests,
                    agg.input,
                    agg.cached,
                    agg.cache_write,
                    agg.output,
                    agg.reasoning,
                    agg.cost.to_bits(),
                    agg.saved.to_bits(),
                    agg.unpriced.iter().cloned().collect(),
                )
            })
            .collect()
    }

    #[test]
    fn snapshot_display_rows_are_stable_within_a_day() {
        let conn = crate::db::open(std::path::Path::new(":memory:")).unwrap();
        conn.execute_batch(
            "INSERT INTO device (id, name, created_at) VALUES (1, 'idle', 0), (2, 'active', 0);
             INSERT INTO api_key (id, device_id, key_hash, prefix, created_at)
             VALUES (1, 1, X'01', 'idle-key', 0), (2, 2, X'02', 'active-key', 0);",
        )
        .unwrap();

        // Rows just before the oldest displayed day must not enter the window.
        insert_request(
            &conn,
            utc_ms(Month::November, 21, 10),
            1,
            1,
            "192.0.2.1",
            "idle-model",
            100,
            100,
        );
        // Two idle requests on the oldest day of the 30-day window. The idle
        // device has no traffic after this day.
        insert_request(
            &conn,
            utc_ms(Month::November, 22, 10),
            1,
            1,
            "192.0.2.1",
            "idle-model",
            10,
            5,
        );
        insert_request(
            &conn,
            utc_ms(Month::November, 22, 10) + 60_000,
            1,
            1,
            "192.0.2.1",
            "idle-model",
            10,
            5,
        );
        // Three models tied on unpriced cost and request count today.
        for model in ["tie-zeta", "tie-alpha", "tie-mid"] {
            insert_request(
                &conn,
                utc_ms(Month::December, 21, 9),
                2,
                2,
                "192.0.2.2",
                model,
                10,
                5,
            );
        }

        let noon = utc_ms(Month::December, 21, 12);
        let evening = noon + 6 * 3_600_000;
        let first = Snapshot::load_at(&conn, Period::Recent, 30, noon).unwrap();
        let second = Snapshot::load_at(&conn, Period::Recent, 30, noon).unwrap();
        let later_same_day = Snapshot::load_at(&conn, Period::Recent, 30, evening).unwrap();

        for screen in Screen::ALL {
            assert_eq!(
                display_rows(&first, screen),
                display_rows(&second, screen),
                "repeat load differed on {}",
                screen.title()
            );
            assert_eq!(
                display_rows(&first, screen),
                display_rows(&later_same_day, screen),
                "same-day refresh drifted on {}",
                screen.title()
            );
        }

        let idle = first
            .devices
            .iter()
            .find(|agg| agg.label == "idle")
            .unwrap();
        assert_eq!(idle.requests, 2);
        assert_eq!(idle.input, 20);
        let idle_evening = later_same_day
            .devices
            .iter()
            .find(|agg| agg.label == "idle")
            .unwrap();
        assert_eq!(idle_evening.requests, 2);
        assert_eq!(idle_evening.input, 20);

        let model_labels: Vec<&str> = first
            .models
            .iter()
            .map(|agg| agg.label.as_str())
            .collect();
        assert_eq!(
            model_labels,
            vec!["idle-model", "tie-alpha", "tie-mid", "tie-zeta"]
        );

        // The oldest day leaves only when the UTC calendar day changes.
        let next_day = report::day_start_ms(noon) + report::DAY_MS + 1;
        let after_midnight = Snapshot::load_at(&conn, Period::Recent, 30, next_day).unwrap();
        assert!(after_midnight
            .devices
            .iter()
            .all(|agg| agg.label != "idle"));
        assert_eq!(after_midnight.models.len(), 3);
    }

    #[test]
    fn month_snapshot_covers_current_month_for_devices() {
        let conn = crate::db::open(std::path::Path::new(":memory:")).unwrap();
        conn.execute_batch(
            "INSERT INTO device (id, name, created_at) VALUES (1, 'laptop', 0), (2, 'old', 0);
             INSERT INTO api_key (id, device_id, key_hash, prefix, created_at)
             VALUES (1, 1, X'01', 'laptop-key', 0), (2, 2, X'02', 'old-key', 0);",
        )
        .unwrap();
        // Previous month must never leak into the current-month view.
        insert_request(
            &conn,
            utc_ms(Month::November, 30, 23),
            2,
            2,
            "192.0.2.9",
            "old-model",
            1000,
            1000,
        );
        insert_request(
            &conn,
            utc_ms(Month::December, 1, 0),
            1,
            1,
            "192.0.2.1",
            "current-model",
            40,
            10,
        );
        let now = fixed_now();
        let now_ms = now.unix_timestamp() * 1000;
        let snapshot =
            Snapshot::load_at(&conn, Period::initial(now), 30, now_ms).unwrap();
        let devices: Vec<&str> = snapshot
            .devices
            .iter()
            .map(|agg| agg.label.as_str())
            .collect();
        assert_eq!(devices, vec!["laptop"]);
        assert_eq!(snapshot.devices[0].requests, 1);
        assert_eq!(snapshot.devices[0].input, 40);
    }
}
