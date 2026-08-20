//! Google Calendar sync for numeric-priority, due-dated tasks.
//!
//! Writes go through the Google Calendar API. Private iCal URLs are kept in the
//! repo-local `.env` as read-only references, but they cannot authorize writes.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration as StdDuration;

use anyhow::{Context, Result, anyhow};
use chrono::{
    DateTime, Days, Duration, LocalResult, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Utc,
};
use chrono_tz::Tz;
use reqwest::Url;
use reqwest::blocking::{Client, Response};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::json;
use tiny_http::{Response as TinyResponse, Server};

use crate::calendar::{BusyInterval, PlannedEvent, plan_due_tasks_after};
use crate::todo::Task;

const ENV_TARGET_CALENDAR_ID: &str = "TUXEDO_GCAL_TARGET_CALENDAR_ID";
const ENV_BUSY_CALENDAR_IDS: &str = "TUXEDO_GCAL_BUSY_CALENDAR_IDS";
const ENV_TIMEZONE: &str = "TUXEDO_GCAL_TIMEZONE";
const ENV_CLIENT_ID: &str = "GOOGLE_CLIENT_ID";
const ENV_CLIENT_SECRET: &str = "GOOGLE_CLIENT_SECRET";
const ENV_REFRESH_TOKEN: &str = "GOOGLE_REFRESH_TOKEN";

const CALENDAR_SCOPE: &str = "https://www.googleapis.com/auth/calendar";
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const DEFAULT_TZ: &str = "America/Los_Angeles";
const MANAGED_PROP: &str = "tuxedo_managed";
const KEY_PROP: &str = "tuxedo_key";
const FREEBUSY_CHUNK_DAYS: i64 = 90;

#[derive(Debug, Clone)]
pub struct GcalConfig {
    env_path: PathBuf,
    target_calendar_id: String,
    busy_calendar_ids: Vec<String>,
    timezone: Tz,
    timezone_name: String,
    client_id: String,
    client_secret: String,
    refresh_token: Option<String>,
}

impl GcalConfig {
    pub fn load() -> Result<Self> {
        let env_path = find_env_path().unwrap_or_else(|| PathBuf::from(".env"));
        let env = read_env_file(&env_path)?;
        let get = |key: &str| -> Option<String> {
            std::env::var(key)
                .ok()
                .filter(|v| !v.trim().is_empty())
                .or_else(|| env.get(key).cloned().filter(|v| !v.trim().is_empty()))
        };

        let target_calendar_id = get(ENV_TARGET_CALENDAR_ID).ok_or_else(|| {
            anyhow!(
                "{ENV_TARGET_CALENDAR_ID} missing from {}",
                env_path.display()
            )
        })?;
        let busy_calendar_ids = split_csv(get(ENV_BUSY_CALENDAR_IDS).as_deref())
            .unwrap_or_else(|| vec![target_calendar_id.clone()]);
        let timezone_name = get(ENV_TIMEZONE).unwrap_or_else(|| DEFAULT_TZ.to_string());
        let timezone = timezone_name
            .parse::<Tz>()
            .with_context(|| format!("invalid {ENV_TIMEZONE}: {timezone_name}"))?;
        let client_id = get(ENV_CLIENT_ID).unwrap_or_default();
        let client_secret = get(ENV_CLIENT_SECRET).unwrap_or_default();
        let refresh_token = get(ENV_REFRESH_TOKEN);

        Ok(Self {
            env_path,
            target_calendar_id,
            busy_calendar_ids,
            timezone,
            timezone_name,
            client_id,
            client_secret,
            refresh_token,
        })
    }

    fn require_oauth_client(&self) -> Result<()> {
        if self.client_id.is_empty() || self.client_secret.is_empty() {
            return Err(anyhow!(
                "{ENV_CLIENT_ID} and {ENV_CLIENT_SECRET} must be set in {} before running `gcal auth`",
                self.env_path.display()
            ));
        }
        Ok(())
    }

    fn require_refresh_token(&self) -> Result<&str> {
        self.refresh_token.as_deref().ok_or_else(|| {
            anyhow!(
                "{ENV_REFRESH_TOKEN} missing from {}; run `tuxedo gcal auth` first",
                self.env_path.display()
            )
        })
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SyncReport {
    pub planned: usize,
    pub inserted: usize,
    pub updated: usize,
    pub deleted: usize,
    pub unscheduled: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncedTaskEvent {
    pub key: String,
    pub title: String,
    pub start: NaiveDateTime,
    pub end: NaiveDateTime,
}

pub fn auth() -> Result<()> {
    let mut cfg = GcalConfig::load()?;
    cfg.require_oauth_client()?;

    let server =
        Server::http("127.0.0.1:0").map_err(|e| anyhow!("starting OAuth callback server: {e}"))?;
    let port = server
        .server_addr()
        .to_ip()
        .ok_or_else(|| anyhow!("OAuth callback server did not bind an IP socket"))?
        .port();
    let redirect_uri = format!("http://127.0.0.1:{port}/oauth2callback");
    let auth_url = Url::parse_with_params(
        AUTH_URL,
        &[
            ("client_id", cfg.client_id.as_str()),
            ("redirect_uri", redirect_uri.as_str()),
            ("response_type", "code"),
            ("scope", CALENDAR_SCOPE),
            ("access_type", "offline"),
            ("prompt", "consent"),
        ],
    )?;

    println!("Open this URL, approve Calendar access, then return here:\n\n{auth_url}\n");
    let request = server
        .recv_timeout(StdDuration::from_secs(300))?
        .ok_or_else(|| anyhow!("timed out waiting for OAuth callback"))?;
    let callback_url = format!("http://localhost{}", request.url());
    let parsed = Url::parse(&callback_url).context("parsing OAuth callback")?;
    let mut code = None;
    let mut oauth_error = None;
    for (k, v) in parsed.query_pairs() {
        match k.as_ref() {
            "code" => code = Some(v.into_owned()),
            "error" => oauth_error = Some(v.into_owned()),
            _ => {}
        }
    }
    if let Some(e) = oauth_error {
        let _ = request.respond(TinyResponse::from_string("OAuth failed; return to tuxedo."));
        return Err(anyhow!("OAuth failed: {e}"));
    }
    let code = code.ok_or_else(|| anyhow!("OAuth callback did not include a code"))?;
    let _ = request.respond(TinyResponse::from_string(
        "tuxedo is authorized. You can close this tab.",
    ));

    let client = Client::new();
    let token = exchange_code(&client, &cfg, &redirect_uri, &code)?;
    let refresh = token
        .refresh_token
        .or_else(|| cfg.refresh_token.take())
        .ok_or_else(|| anyhow!("Google did not return a refresh token; retry `gcal auth`"))?;
    upsert_env_value(&cfg.env_path, ENV_REFRESH_TOKEN, &refresh)?;
    println!(
        "Google Calendar refresh token saved to {}",
        cfg.env_path.display()
    );
    Ok(())
}

pub fn plan(tasks: &[Task], today: &str) -> Result<Vec<PlannedEvent>> {
    let cfg = GcalConfig::load()?;
    let client = Client::new();
    let token = access_token(&client, &cfg)?;
    let (time_min, time_max) = sync_window(tasks, today)?;
    let target_events = list_events(
        &client,
        &cfg,
        &token,
        &cfg.target_calendar_id,
        time_min,
        time_max,
    )?;
    let busy = busy_intervals(&client, &cfg, &token, time_min, time_max, &target_events)?;
    Ok(plan_due_tasks_after(
        tasks,
        &busy,
        now_in_config_timezone(&cfg),
    ))
}

pub fn sync(tasks: &[Task], today: &str, source_path: &Path, dry_run: bool) -> Result<SyncReport> {
    let cfg = GcalConfig::load()?;
    let client = Client::new();
    let token = access_token(&client, &cfg)?;
    let (time_min, time_max) = sync_window(tasks, today)?;
    let target_events = list_events(
        &client,
        &cfg,
        &token,
        &cfg.target_calendar_id,
        time_min,
        time_max,
    )?;
    let busy = busy_intervals(&client, &cfg, &token, time_min, time_max, &target_events)?;
    let planned = plan_due_tasks_after(tasks, &busy, now_in_config_timezone(&cfg));
    let managed = managed_events_by_key(target_events);
    sync_plan(
        &client,
        &cfg,
        &token,
        tasks,
        source_path,
        &planned,
        managed,
        dry_run,
    )
}

pub fn synced_today(today: &str) -> Result<Vec<SyncedTaskEvent>> {
    let cfg = GcalConfig::load()?;
    let client = Client::new();
    let token = access_token(&client, &cfg)?;
    let date = NaiveDate::parse_from_str(today, "%Y-%m-%d").context("parsing today")?;
    let time_min = date.and_time(NaiveTime::MIN);
    let time_max = date
        .checked_add_days(Days::new(1))
        .unwrap_or(date)
        .and_time(NaiveTime::MIN);
    let mut events: Vec<SyncedTaskEvent> = list_events(
        &client,
        &cfg,
        &token,
        &cfg.target_calendar_id,
        time_min,
        time_max,
    )?
    .into_iter()
    .filter(GcalEvent::is_managed)
    .filter_map(|event| {
        let key = event.private_prop(KEY_PROP)?.to_string();
        let interval = event.interval(&cfg)?;
        (interval.start.date() == date).then_some(SyncedTaskEvent {
            key,
            title: event.summary.unwrap_or_else(|| "tuxedo task".to_string()),
            start: interval.start,
            end: interval.end,
        })
    })
    .collect();
    events.sort_by(|a, b| {
        a.start
            .cmp(&b.start)
            .then_with(|| a.end.cmp(&b.end))
            .then_with(|| a.title.cmp(&b.title))
    });
    Ok(events)
}

#[allow(clippy::too_many_arguments)]
fn sync_plan(
    client: &Client,
    cfg: &GcalConfig,
    token: &str,
    tasks: &[Task],
    source_path: &Path,
    planned: &[PlannedEvent],
    mut managed: HashMap<String, GcalEvent>,
    dry_run: bool,
) -> Result<SyncReport> {
    let mut report = SyncReport {
        planned: planned.len(),
        ..SyncReport::default()
    };
    let mut live_keys = HashSet::new();
    for event in planned {
        let key = task_key(event.task_index, &tasks[event.task_index]);
        let Some(start) = event.start else {
            report.unscheduled += 1;
            continue;
        };
        let Some(end) = event.end else {
            report.unscheduled += 1;
            continue;
        };
        live_keys.insert(key.clone());
        let payload = event_payload(cfg, source_path, event, &key, start, end);
        if let Some(existing) = managed.remove(&key) {
            if !dry_run {
                let id = existing
                    .id
                    .as_deref()
                    .ok_or_else(|| anyhow!("managed event missing id"))?;
                patch_event(client, cfg, token, id, &payload)?;
            }
            report.updated += 1;
        } else {
            if !dry_run {
                insert_event(client, cfg, token, &payload)?;
            }
            report.inserted += 1;
        }
    }

    for (key, event) in managed {
        if live_keys.contains(&key) {
            continue;
        }
        if !dry_run {
            let id = event
                .id
                .as_deref()
                .ok_or_else(|| anyhow!("managed event missing id"))?;
            delete_event(client, cfg, token, id)?;
        }
        report.deleted += 1;
    }
    Ok(report)
}

fn access_token(client: &Client, cfg: &GcalConfig) -> Result<String> {
    cfg.require_oauth_client()?;
    let refresh_token = cfg.require_refresh_token()?;
    let res = client
        .post(TOKEN_URL)
        .form(&[
            ("client_id", cfg.client_id.as_str()),
            ("client_secret", cfg.client_secret.as_str()),
            ("refresh_token", refresh_token),
            ("grant_type", "refresh_token"),
        ])
        .send()
        .context("refreshing Google Calendar access token")?;
    Ok(parse_response::<TokenResponse>(res, "refresh token")?.access_token)
}

fn exchange_code(
    client: &Client,
    cfg: &GcalConfig,
    redirect_uri: &str,
    code: &str,
) -> Result<TokenResponse> {
    let res = client
        .post(TOKEN_URL)
        .form(&[
            ("client_id", cfg.client_id.as_str()),
            ("client_secret", cfg.client_secret.as_str()),
            ("redirect_uri", redirect_uri),
            ("code", code),
            ("grant_type", "authorization_code"),
        ])
        .send()
        .context("exchanging OAuth code")?;
    parse_response(res, "OAuth code exchange")
}

fn list_events(
    client: &Client,
    cfg: &GcalConfig,
    token: &str,
    calendar_id: &str,
    time_min: NaiveDateTime,
    time_max: NaiveDateTime,
) -> Result<Vec<GcalEvent>> {
    let mut events = Vec::new();
    let mut page_token: Option<String> = None;
    loop {
        let mut url = calendar_events_url(calendar_id)?;
        {
            let mut pairs = url.query_pairs_mut();
            pairs.append_pair("timeMin", &to_rfc3339(cfg, time_min));
            pairs.append_pair("timeMax", &to_rfc3339(cfg, time_max));
            pairs.append_pair("singleEvents", "true");
            pairs.append_pair("showDeleted", "false");
            pairs.append_pair("maxResults", "2500");
            pairs.append_pair("orderBy", "startTime");
            if let Some(page) = &page_token {
                pairs.append_pair("pageToken", page);
            }
        }
        let res = client
            .get(url)
            .bearer_auth(token)
            .send()
            .with_context(|| format!("listing events for {calendar_id}"))?;
        let page: EventListResponse = parse_response(res, "events.list")?;
        events.extend(page.items);
        page_token = page.next_page_token;
        if page_token.is_none() {
            break;
        }
    }
    Ok(events)
}

fn busy_intervals(
    client: &Client,
    cfg: &GcalConfig,
    token: &str,
    time_min: NaiveDateTime,
    time_max: NaiveDateTime,
    target_events: &[GcalEvent],
) -> Result<Vec<BusyInterval>> {
    let mut busy: Vec<BusyInterval> = target_events
        .iter()
        .filter(|e| !e.is_managed() && e.is_busy())
        .filter_map(|e| e.interval(cfg))
        .collect();

    let other_ids: Vec<&str> = cfg
        .busy_calendar_ids
        .iter()
        .map(String::as_str)
        .filter(|id| *id != cfg.target_calendar_id)
        .collect();
    if other_ids.is_empty() {
        return Ok(busy);
    }

    for (chunk_min, chunk_max) in freebusy_windows(time_min, time_max) {
        busy.extend(query_freebusy(
            client, cfg, token, chunk_min, chunk_max, &other_ids,
        )?);
    }
    Ok(busy)
}

fn query_freebusy(
    client: &Client,
    cfg: &GcalConfig,
    token: &str,
    time_min: NaiveDateTime,
    time_max: NaiveDateTime,
    other_ids: &[&str],
) -> Result<Vec<BusyInterval>> {
    let items: Vec<_> = other_ids.iter().map(|id| json!({ "id": *id })).collect();
    let res = client
        .post("https://www.googleapis.com/calendar/v3/freeBusy")
        .bearer_auth(token)
        .json(&json!({
            "timeMin": to_rfc3339(cfg, time_min),
            "timeMax": to_rfc3339(cfg, time_max),
            "timeZone": cfg.timezone_name,
            "items": items,
        }))
        .send()
        .context("querying Google Calendar free/busy")?;
    let freebusy: FreeBusyResponse = parse_response(res, "freebusy.query")?;
    let mut busy = Vec::new();
    for id in other_ids {
        let Some(calendar) = freebusy.calendars.get(*id) else {
            return Err(anyhow!("freebusy response omitted calendar {id}"));
        };
        if let Some(errors) = &calendar.errors
            && !errors.is_empty()
        {
            let reasons = errors
                .iter()
                .map(|e| e.reason.clone().unwrap_or_else(|| "unknown".to_string()))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(anyhow!("freebusy failed for {id}: {reasons}"));
        }
        for period in &calendar.busy {
            if let Some(interval) = period.interval(cfg) {
                busy.push(interval);
            }
        }
    }
    Ok(busy)
}

fn freebusy_windows(
    time_min: NaiveDateTime,
    time_max: NaiveDateTime,
) -> impl Iterator<Item = (NaiveDateTime, NaiveDateTime)> {
    let mut start = time_min;
    std::iter::from_fn(move || {
        if start >= time_max {
            return None;
        }
        let end = start
            .checked_add_signed(Duration::days(FREEBUSY_CHUNK_DAYS))
            .map(|candidate| candidate.min(time_max))
            .unwrap_or(time_max);
        if end <= start {
            start = time_max;
            return None;
        }
        let window = (start, end);
        start = end;
        Some(window)
    })
}

fn insert_event(
    client: &Client,
    cfg: &GcalConfig,
    token: &str,
    payload: &serde_json::Value,
) -> Result<()> {
    let res = client
        .post(calendar_events_url(&cfg.target_calendar_id)?)
        .bearer_auth(token)
        .json(payload)
        .send()
        .context("inserting Google Calendar event")?;
    parse_empty_response(res, "events.insert")
}

fn patch_event(
    client: &Client,
    cfg: &GcalConfig,
    token: &str,
    event_id: &str,
    payload: &serde_json::Value,
) -> Result<()> {
    let res = client
        .patch(calendar_event_url(&cfg.target_calendar_id, event_id)?)
        .bearer_auth(token)
        .json(payload)
        .send()
        .context("patching Google Calendar event")?;
    parse_empty_response(res, "events.patch")
}

fn delete_event(client: &Client, cfg: &GcalConfig, token: &str, event_id: &str) -> Result<()> {
    let res = client
        .delete(calendar_event_url(&cfg.target_calendar_id, event_id)?)
        .bearer_auth(token)
        .send()
        .context("deleting Google Calendar event")?;
    parse_empty_response(res, "events.delete")
}

fn event_payload(
    cfg: &GcalConfig,
    source_path: &Path,
    event: &PlannedEvent,
    key: &str,
    start: NaiveDateTime,
    end: NaiveDateTime,
) -> serde_json::Value {
    let mut private = serde_json::Map::new();
    private.insert(MANAGED_PROP.to_string(), json!("1"));
    private.insert(KEY_PROP.to_string(), json!(key));
    json!({
        "summary": if event.title.is_empty() { "tuxedo task" } else { event.title.as_str() },
        "description": format!(
            "Managed by tuxedo.\nTask key: {key}\nSource: {}",
            source_path.display()
        ),
        "start": {
            "dateTime": start.format("%Y-%m-%dT%H:%M:%S").to_string(),
            "timeZone": cfg.timezone_name,
        },
        "end": {
            "dateTime": end.format("%Y-%m-%dT%H:%M:%S").to_string(),
            "timeZone": cfg.timezone_name,
        },
        "extendedProperties": {
            "private": private,
        },
    })
}

fn managed_events_by_key(events: Vec<GcalEvent>) -> HashMap<String, GcalEvent> {
    let mut out = HashMap::new();
    for event in events.into_iter().filter(GcalEvent::is_managed) {
        if let Some(key) = event.private_prop(KEY_PROP) {
            out.insert(key.to_string(), event);
        }
    }
    out
}

pub fn task_key(idx: usize, task: &Task) -> String {
    if let Some(uid) = kv_token(&task.raw, "uid") {
        format!("uid:{uid}")
    } else {
        format!("line:{}:{:016x}", idx + 1, fnv1a64(&task.editable_raw()))
    }
}

fn now_in_config_timezone(cfg: &GcalConfig) -> NaiveDateTime {
    Utc::now().with_timezone(&cfg.timezone).naive_local()
}

fn kv_token<'a>(raw: &'a str, key: &str) -> Option<&'a str> {
    raw.split_whitespace().find_map(|tok| {
        let (k, v) = tok.split_once(':')?;
        (k == key && !v.is_empty()).then_some(v)
    })
}

fn sync_window(tasks: &[Task], today: &str) -> Result<(NaiveDateTime, NaiveDateTime)> {
    let today = NaiveDate::parse_from_str(today, "%Y-%m-%d").context("parsing today")?;
    let mut min_date = today;
    let mut max_date = today.checked_add_days(Days::new(365)).unwrap_or(today);
    for task in tasks {
        let Some(due) = task.due.as_deref() else {
            continue;
        };
        let Ok(date) = NaiveDate::parse_from_str(due, "%Y-%m-%d") else {
            continue;
        };
        min_date = min_date.min(date);
        max_date = max_date.max(date);
    }
    let start = min_date.and_time(NaiveTime::MIN);
    let end = max_date
        .checked_add_days(Days::new(1))
        .unwrap_or(max_date)
        .and_time(NaiveTime::MIN);
    Ok((start, end))
}

fn to_rfc3339(cfg: &GcalConfig, dt: NaiveDateTime) -> String {
    match cfg.timezone.from_local_datetime(&dt) {
        LocalResult::Single(v) => v.to_rfc3339(),
        LocalResult::Ambiguous(a, _) => a.to_rfc3339(),
        LocalResult::None => cfg.timezone.from_utc_datetime(&dt).to_rfc3339(),
    }
}

fn from_api_datetime(cfg: &GcalConfig, s: &str) -> Option<NaiveDateTime> {
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|dt| dt.with_timezone(&cfg.timezone).naive_local())
}

fn date_start(s: &str) -> Option<NaiveDateTime> {
    NaiveDate::parse_from_str(s, "%Y-%m-%d")
        .ok()
        .map(|d| d.and_time(NaiveTime::MIN))
}

fn calendar_events_url(calendar_id: &str) -> Result<Url> {
    let mut url = Url::parse("https://www.googleapis.com/calendar/v3/calendars")?;
    url.path_segments_mut()
        .map_err(|_| anyhow!("invalid Google Calendar API base URL"))?
        .push(calendar_id)
        .push("events");
    Ok(url)
}

fn calendar_event_url(calendar_id: &str, event_id: &str) -> Result<Url> {
    let mut url = calendar_events_url(calendar_id)?;
    url.path_segments_mut()
        .map_err(|_| anyhow!("invalid Google Calendar API event URL"))?
        .push(event_id);
    Ok(url)
}

fn parse_response<T: DeserializeOwned>(res: Response, action: &str) -> Result<T> {
    let status = res.status();
    let text = res.text().unwrap_or_else(|_| String::new());
    if !status.is_success() {
        return Err(anyhow!("{action} failed with {status}: {text}"));
    }
    serde_json::from_str(&text).with_context(|| format!("parsing {action} response"))
}

fn parse_empty_response(res: Response, action: &str) -> Result<()> {
    let status = res.status();
    if status.is_success() {
        return Ok(());
    }
    let text = res.text().unwrap_or_else(|_| String::new());
    Err(anyhow!("{action} failed with {status}: {text}"))
}

fn find_env_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("TUXEDO_ENV").map(PathBuf::from)
        && path.exists()
    {
        return Some(path);
    }
    if let Ok(cwd) = std::env::current_dir() {
        let path = cwd.join(".env");
        if path.exists() {
            return Some(path);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        let mut cur = exe.parent();
        while let Some(dir) = cur {
            let path = dir.join(".env");
            if path.exists() {
                return Some(path);
            }
            cur = dir.parent();
        }
    }
    None
}

fn read_env_file(path: &Path) -> Result<HashMap<String, String>> {
    let body = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    Ok(parse_env(&body))
}

fn parse_env(body: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for line in body.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() {
            continue;
        }
        out.insert(key.to_string(), unquote(value.trim()).to_string());
    }
    out
}

fn upsert_env_value(path: &Path, key: &str, value: &str) -> Result<()> {
    let body = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let mut found = false;
    let mut out = String::new();
    for line in body.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with(key) && trimmed[key.len()..].trim_start().starts_with('=') {
            out.push_str(key);
            out.push('=');
            out.push_str(value);
            out.push('\n');
            found = true;
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    if !found {
        out.push_str(key);
        out.push('=');
        out.push_str(value);
        out.push('\n');
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, out).with_context(|| format!("writing {}", path.display()))
}

fn split_csv(raw: Option<&str>) -> Option<Vec<String>> {
    let values: Vec<String> = raw?
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    (!values.is_empty()).then_some(values)
}

fn unquote(s: &str) -> &str {
    let b = s.as_bytes();
    if b.len() >= 2 && b[0] == b'"' && b[b.len() - 1] == b'"' {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

fn fnv1a64(s: &str) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for b in s.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

#[derive(Debug, Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EventListResponse {
    items: Vec<GcalEvent>,
    next_page_token: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GcalEvent {
    id: Option<String>,
    summary: Option<String>,
    status: Option<String>,
    transparency: Option<String>,
    start: Option<GcalDateTime>,
    end: Option<GcalDateTime>,
    extended_properties: Option<GcalExtendedProperties>,
}

impl GcalEvent {
    fn is_managed(&self) -> bool {
        self.private_prop(MANAGED_PROP) == Some("1")
    }

    fn private_prop(&self, key: &str) -> Option<&str> {
        self.extended_properties
            .as_ref()?
            .private
            .as_ref()?
            .get(key)
            .map(String::as_str)
    }

    fn is_busy(&self) -> bool {
        self.status.as_deref() != Some("cancelled")
            && self.transparency.as_deref() != Some("transparent")
    }

    fn interval(&self, cfg: &GcalConfig) -> Option<BusyInterval> {
        let start = self.start.as_ref()?.to_naive(cfg)?;
        let end = self.end.as_ref()?.to_naive(cfg)?;
        BusyInterval::new(start, end)
    }
}

#[derive(Debug, Clone, Deserialize)]
struct GcalExtendedProperties {
    private: Option<HashMap<String, String>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GcalDateTime {
    date: Option<String>,
    date_time: Option<String>,
}

impl GcalDateTime {
    fn to_naive(&self, cfg: &GcalConfig) -> Option<NaiveDateTime> {
        if let Some(dt) = &self.date_time {
            from_api_datetime(cfg, dt)
        } else {
            self.date.as_deref().and_then(date_start)
        }
    }
}

#[derive(Debug, Deserialize)]
struct FreeBusyResponse {
    calendars: HashMap<String, FreeBusyCalendar>,
}

#[derive(Debug, Deserialize)]
struct FreeBusyCalendar {
    busy: Vec<FreeBusyPeriod>,
    errors: Option<Vec<FreeBusyError>>,
}

#[derive(Debug, Deserialize)]
struct FreeBusyError {
    reason: Option<String>,
}

#[derive(Debug, Deserialize)]
struct FreeBusyPeriod {
    start: String,
    end: String,
}

impl FreeBusyPeriod {
    fn interval(&self, cfg: &GcalConfig) -> Option<BusyInterval> {
        let start = from_api_datetime(cfg, &self.start)?;
        let end = from_api_datetime(cfg, &self.end)?;
        BusyInterval::new(start, end)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn parses_env_lines() {
        let env = parse_env(
            "\n# comment\nTUXEDO_GCAL_TARGET_CALENDAR_ID = primary\nGOOGLE_REFRESH_TOKEN=\"abc\"\n",
        );
        assert_eq!(
            env.get("TUXEDO_GCAL_TARGET_CALENDAR_ID")
                .map(String::as_str),
            Some("primary")
        );
        assert_eq!(
            env.get("GOOGLE_REFRESH_TOKEN").map(String::as_str),
            Some("abc")
        );
    }

    #[test]
    fn task_key_prefers_uid_token() {
        let task =
            crate::todo::parse_line("Call dentist due:2026-06-24 uid:abc123").expect("valid task");
        assert_eq!(task_key(4, &task), "uid:abc123");
    }

    #[test]
    fn task_key_fallback_is_deterministic() {
        let task = crate::todo::parse_line("Call dentist due:2026-06-24").expect("valid task");
        assert_eq!(task_key(0, &task), task_key(0, &task));
        assert_ne!(task_key(0, &task), task_key(1, &task));
    }

    #[test]
    fn task_key_fallback_ignores_internal_modified_metadata() {
        let original = crate::todo::parse_line("Call dentist due:2026-06-24").expect("valid task");
        let modified = crate::todo::parse_line(
            "Call dentist due:2026-06-24 modified:2026-07-20T21:30:00.000Z",
        )
        .expect("valid task");
        assert_eq!(task_key(0, &original), task_key(0, &modified));
    }

    #[test]
    fn calendar_events_url_has_single_calendar_segment() {
        let url = calendar_events_url("scottibrain@gmail.com").expect("valid url");
        assert_eq!(
            url.as_str(),
            "https://www.googleapis.com/calendar/v3/calendars/scottibrain@gmail.com/events"
        );
    }

    #[test]
    fn freebusy_windows_split_long_ranges() {
        let start =
            NaiveDateTime::parse_from_str("2026-06-24 00:00:00", "%Y-%m-%d %H:%M:%S").unwrap();
        let end =
            NaiveDateTime::parse_from_str("2027-06-25 00:00:00", "%Y-%m-%d %H:%M:%S").unwrap();

        let windows = freebusy_windows(start, end).collect::<Vec<_>>();

        assert_eq!(windows.first(), Some(&(start, start + Duration::days(90))));
        assert_eq!(windows.last().map(|(_, max)| *max), Some(end));
        assert!(
            windows
                .windows(2)
                .all(|pair| pair[0].1 == pair[1].0 && pair[0].0 < pair[0].1)
        );
        assert!(
            windows
                .iter()
                .all(|(min, max)| *max - *min <= Duration::days(FREEBUSY_CHUNK_DAYS))
        );
    }
}
