//! A local, opt-in report. Never send logs, paths or settings in the issue URL.
mod evidence;
mod redact;
#[cfg(test)]
mod tests;

use crate::{
    Config, Launcher, Reply, budget, config, hardware,
    process::{self, Kind, Line, crash::Crash},
    runtimes, settings, updater,
};
use redact::Redactor;
use serde::Serialize;
use std::{
    collections::VecDeque,
    fmt::Write,
    fs,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tauri::{State, async_runtime};

// The repository disables blank issues. Use the bug form's template name only.
pub(crate) const ISSUE_URL: &str = concat!(
    "https://github.com/Natanmat3/biscayne-vi/issues/new?template=bug_report.yml",
    "&title=The%20game%20closed%20unexpectedly"
);

const MAX_LINES: usize = 100;
const MAX_LINE_BYTES: usize = 4096;
// The core's own last words, such as why the graphics device was removed.
const FAILURE_LINE_BYTES: usize = 8 * 1024;
const SOURCE_BYTES: usize = 12 * 1024;
pub(crate) const REPORT_BYTES: usize = 60 * 1024;
// Disk session extraction bounds (read window, zip tail, copy fallback tail).
const DISK_LOG_READ_WINDOW: u64 = 8 * 1024 * 1024;
const ZIP_SESSION_HEAD_LINES: usize = 250;
const ZIP_SESSION_TAIL_BYTES: usize = 2 * 1024 * 1024;
const COPY_SESSION_HEAD_LINES: usize = 25;
const COPY_SESSION_TAIL_BYTES: usize = 6 * 1024;
const DLSS_LOG_MAX_BYTES: u64 = 256 * 1024;

/// Allow-listed runtime tuning environment variables that materially affect
/// VRAM budget, frame pacing, or logging. Never dump arbitrary host env vars.
const ALLOWED_ENV_KEYS: &[&str] = &[
    "LARP_DLSS_INT8",
    "LARP_DLSS_PRESET",
    "LARP_RR_PRESET",
    "LARP_STREAM_BUDGET_MB",
    "LARP_CARD_BUDGET_MB",
    "LARP_KEPT_MIPS_MB",
    "LARP_VRAM_RESERVE",
    "LARP_DRIVER_CORES",
    "LARP_SUBRENDER_WORKERS",
    "LARP_XEFG_ZERO_COPY",
    "LARP_XEFG_AUTO_EXPOSURE",
    "LARP_TWINS_REST",
    "LARP_FORCE_DIRECT_STORAGE",
    "LARP_ALLOW_TEARING",
    "LARP_VSYNC",
    "LARP_ASYNC_COMPUTE",
    "LARP_GPU_CRASH_DIAGNOSTICS",
    "LARP_LAZY_PIPELINES",
    "LARP_LOG",
    "RUST_LOG",
    "VODKA_PROFILE",
];
// A snapshot holds allow-listed choices only. Cap it anyway.
const SNAPSHOT_BYTES: usize = 4 * 1024;
// "-- attempt #4294967295 --" and its newline.
const MARKER_BYTES: usize = 32;
const UNKNOWN: &str = "unknown";

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Category {
    Launcher,
    Game,
    Shaders,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Level {
    Info,
    Warn,
    Error,
}

// Keep stdout/stderr for older clients. Category identifies the product source.
#[derive(Clone, Serialize)]
pub(crate) struct LogEvent<'a> {
    #[serde(flatten)]
    line: &'a Line,
    category: Category,
    level: Level,
}

impl<'a> LogEvent<'a> {
    pub(crate) fn new(line: &'a Line, kind: Kind, failed: bool) -> Self {
        let text = line.text.trim_start();
        let trace = text
            .split_once(' ')
            .filter(|(stamp, _)| {
                stamp.ends_with('Z') && stamp.starts_with(|c: char| c.is_ascii_digit())
            })
            .map_or(text, |(_, rest)| rest.trim_start());
        let mut fields = trace.split_whitespace();
        let first = fields.next().unwrap_or("").trim_matches(['[', ']', ':']);
        let target = fields.next().unwrap_or("");
        let category = if line.source == "launcher" || kind == Kind::Profile {
            Category::Launcher
        } else if kind == Kind::Shaders
            || matches!(
                first,
                "PROGRESS" | "programs" | "containers" | "DXIL" | "replaced"
            )
            || target.starts_with("larp_shader")
            || target.starts_with("larp_gpu::shader")
            || target.starts_with("larp_gpu::pipeline")
        {
            Category::Shaders
        } else {
            Category::Game
        };
        // Tracing sends informational messages to stderr as well.
        let level = if failed
            || first.eq_ignore_ascii_case("error")
            || first.eq_ignore_ascii_case("fatal")
            || text.contains("panicked at ")
            || text.starts_with("Reading process output:")
            || text.starts_with("LLVM ERROR:")
            || text.starts_with("larp: unhandled exception ")
            || text.starts_with("larp: host GPU failure:")
            || text.starts_with("larp: windows commit limit reached")
            || text.starts_with("larp: unimplemented import ")
        {
            Level::Error
        } else if first.eq_ignore_ascii_case("warn")
            || first.eq_ignore_ascii_case("warning")
            || text.starts_with("larp: first-chance exception ")
            || (line.source == "launcher"
                && (text.starts_with("Skipped ") || text.contains(" is missing.")))
        {
            Level::Warn
        } else {
            Level::Info
        };
        Self {
            line,
            category,
            level,
        }
    }
}

/// How an attempt ended, as its Play card or status line said.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Outcome {
    Running,
    Finished,
    Stopped,
    Failed(String),
}

/// One Play, Prepare Shaders or NVIDIA profile operation of this launcher
/// session, with the choices it was started with.
#[derive(Clone, Debug)]
struct Attempt {
    number: u32,
    kind: Kind,
    started: Instant,
    ended: Option<Instant>,
    /// Allow-listed launch choices after the launcher's own adjustments.
    launch: Option<String>,
    /// Saved game overrides as written for a Play.
    overrides: Option<String>,
    /// Changes the launcher made to this launch alone.
    adjusted: Vec<&'static str>,
    outcome: Outcome,
}

// launcher.log combines sessions and loses the operation kind. Retain bounded
// tails at the event producer so a busy source cannot evict another's errors.
// Each line keeps the attempt it belongs to. Only the latest attempt and the
// last failed one keep their choices.
#[derive(Clone, Default)]
pub(crate) struct History {
    lines: [VecDeque<(u32, String)>; 3],
    crash: Option<(u32, Crash)>,
    attempts: u32,
    latest: Option<Attempt>,
    failed: Option<Attempt>,
    evidence: evidence::Evidence,
}

impl History {
    /// The last Play crash and the attempt it ended (0 before any attempt).
    pub(crate) fn last_crash(&self) -> Option<(u32, &Crash)> {
        self.crash.as_ref().map(|(n, crash)| (*n, crash))
    }

    /// Starts the next attempt before any check that can fail.
    pub(crate) fn begin(&mut self, kind: Kind) -> u32 {
        self.attempts += 1;
        self.latest = Some(Attempt {
            number: self.attempts,
            kind,
            started: Instant::now(),
            ended: None,
            launch: None,
            overrides: None,
            adjusted: Vec::new(),
            outcome: Outcome::Running,
        });
        self.attempts
    }

    fn current(&mut self, number: u32) -> Option<&mut Attempt> {
        self.latest.as_mut().filter(|a| a.number == number)
    }

    /// The choices the attempt runs with: `launch` after the launcher's
    /// vendor adjustments, `overrides` as saved for a Play.
    pub(crate) fn snapshot(
        &mut self,
        number: u32,
        launch: &config::LaunchOptions,
        overrides: Option<&settings::Values>,
    ) {
        let launch = snapshot_text(&launch_choices(launch));
        let overrides = overrides.and_then(|o| serde_json::to_string(o).ok());
        if let Some(attempt) = self.current(number) {
            attempt.launch = Some(launch);
            attempt.overrides = overrides.as_deref().map(snapshot_text);
        }
    }

    /// A change the launcher made to the running attempt alone.
    pub(crate) fn adjusted(&mut self, number: u32, change: &'static str) {
        if let Some(attempt) = self.current(number) {
            attempt.adjusted.push(change);
        }
    }

    /// Ends the attempt, once: a later end leaves it as it ended. A failed
    /// one is kept until the next failure.
    pub(crate) fn end(&mut self, number: u32, outcome: Outcome) {
        let Some(attempt) = self.current(number).filter(|a| a.ended.is_none()) else {
            return;
        };
        attempt.ended = Some(Instant::now());
        attempt.outcome = match outcome {
            Outcome::Failed(why) => Outcome::Failed(snapshot_text(&why)),
            outcome => outcome,
        };
        if matches!(attempt.outcome, Outcome::Failed(_)) {
            self.failed = Some(attempt.clone());
        }
    }

    /// Keeps the lines of `attempt` (0 for lines outside any attempt).
    pub(crate) fn record(&mut self, attempt: u32, events: &[LogEvent<'_>], crash: Option<&Crash>) {
        if let Some(crash) = crash {
            self.crash = Some((attempt, crash.clone()));
        }
        for event in events {
            // The title's crash reporter lists its own setup, 40 lines and
            // more, right behind the crash.
            if event.line.text.contains(" INFO title: BacktraceBreakpad:") {
                continue;
            }
            if event.line.source == "stderr" {
                self.evidence.record(attempt, &event.line.text);
            }
            let lines = &mut self.lines[event.category as usize];
            if lines.len() == MAX_LINES {
                lines.pop_front();
            }
            let line = event.line;
            let text = shortened(&line.text);
            lines.push_back((attempt, format!("[{}] {text}", line.source)));
        }
    }

    fn append_attempts(&self, report: &mut String, scrub: &Redactor, current: &Current) {
        if self.attempts == 0 {
            return;
        }
        let _ = writeln!(report, "Attempts (current session): {}", self.attempts);
        let now = Instant::now();
        let latest = self.latest.iter().map(|a| ("Latest attempt", a));
        let failed = self.failed.iter().map(|a| ("Last failed attempt", a));
        for (title, attempt) in latest.chain(
            failed.filter(|(_, f)| self.latest.as_ref().is_none_or(|l| l.number != f.number)),
        ) {
            attempt.write(report, title, scrub, current, now);
        }
    }

    fn append_logs(&self, report: &mut String, scrub: &Redactor, count: usize) {
        for (name, lines) in ["Launcher", "Game", "Shaders"].into_iter().zip(&self.lines) {
            let _ = writeln!(report, "\n{name} (current session)");
            let mut remaining = SOURCE_BYTES;
            let mut tail = Vec::new();
            let mut newer = None;
            for (attempt, text) in lines.iter().rev().take(count.min(MAX_LINES)) {
                let line = scrub.line(text);
                // Each run of lines from one attempt starts with a marker.
                let marker = if *attempt != 0 && newer != Some(*attempt) {
                    MARKER_BYTES
                } else {
                    0
                };
                if line.len() + 1 + marker > remaining {
                    break;
                }
                remaining -= line.len() + 1 + marker;
                newer = Some(*attempt);
                tail.push((*attempt, line));
            }
            let mut shown = None;
            for (attempt, line) in tail.iter().rev() {
                if *attempt != 0 && shown != Some(*attempt) {
                    let _ = writeln!(report, "-- attempt #{attempt} --");
                }
                shown = Some(*attempt);
                let _ = writeln!(report, "{line}");
            }
        }
    }
}

/// A line as it is kept. A long one is cut between two of its parts, never
/// inside one: half a path would get past the redaction. One without parts is
/// left out.
fn shortened(text: &str) -> std::borrow::Cow<'_, str> {
    use std::borrow::Cow;
    let most = if text.starts_with("larp: ") {
        FAILURE_LINE_BYTES
    } else {
        MAX_LINE_BYTES
    };
    if text.len() <= most {
        return Cow::Borrowed(text);
    }
    let head = &text[..text.floor_char_boundary(most)];
    match head.rfind("; ").or_else(|| head.rfind(", ")) {
        Some(end) => Cow::Owned(format!(
            "{} [the other {} bytes of this line left out]",
            &text[..end],
            text.len() - end
        )),
        None => Cow::Borrowed("[oversized line omitted]"),
    }
}

/// The current choices a snapshot is compared with, when they are valid.
struct Current {
    launch: Option<String>,
    overrides: Option<String>,
}

impl Attempt {
    fn write(
        &self,
        report: &mut String,
        title: &str,
        scrub: &Redactor,
        current: &Current,
        now: Instant,
    ) {
        let ago = elapsed(now.saturating_duration_since(self.started));
        let _ = write!(
            report,
            "{title}: #{} {}, started {ago} before this report",
            self.number,
            self.kind.label()
        );
        if let Some(ended) = self.ended {
            let _ = write!(
                report,
                ", ran {}",
                elapsed(ended.saturating_duration_since(self.started))
            );
        }
        let _ = match &self.outcome {
            Outcome::Running => writeln!(report, ", still running"),
            Outcome::Finished => writeln!(report, ", finished"),
            Outcome::Stopped => writeln!(report, ", stopped from the launcher"),
            Outcome::Failed(why) => writeln!(report, ", failed: {}", scrub.line(why)),
        };
        let rows = [
            ("Launch settings", &self.launch, &current.launch),
            ("Game overrides", &self.overrides, &current.overrides),
        ];
        // Only Play writes game overrides.
        let shown = if self.kind == Kind::Play { 2 } else { 1 };
        for (name, value, now) in rows.into_iter().take(shown) {
            let text = match value {
                Some(value) => scrub.line(&compare(value, now.as_deref())),
                None => "unavailable".to_owned(),
            };
            let _ = writeln!(report, "  {name}: {text}");
        }
        if !self.adjusted.is_empty() {
            let _ = writeln!(
                report,
                "  Adjusted for this launch: {}",
                self.adjusted.join(", ")
            );
        }
    }
}

/// A snapshot as its differences from the current choices, or whole when
/// those are unavailable.
fn compare(then: &str, now: Option<&str>) -> String {
    use serde_json::Value;
    let Some(now) = now else {
        return then.to_owned();
    };
    let (Ok(Value::Object(then_map)), Ok(Value::Object(now_map))) =
        (serde_json::from_str(then), serde_json::from_str(now))
    else {
        return then.to_owned();
    };
    let mut changes: Vec<_> = then_map
        .iter()
        .filter(|(key, value)| now_map.get(*key) != Some(value))
        .map(|(key, value)| format!("{key}={value}"))
        .collect();
    changes.extend(
        now_map
            .keys()
            .filter(|key| !then_map.contains_key(*key))
            .map(|key| format!("{key} not set")),
    );
    if changes.is_empty() {
        "same as current".to_owned()
    } else {
        format!("as current except {}", changes.join(", "))
    }
}

fn elapsed(time: Duration) -> String {
    match time.as_secs() {
        s @ 0..60 => format!("{s} s"),
        s @ 60..3600 => format!("{} min", s / 60),
        s => format!("{} h {:02} min", s / 3600, s / 60 % 60),
    }
}

fn snapshot_text(text: &str) -> String {
    if text.len() <= SNAPSHOT_BYTES {
        return text.to_owned();
    }
    format!(
        "{} [truncated]",
        &text[..text.floor_char_boundary(SNAPSHOT_BYTES)]
    )
}

fn launch_choices(opt: &config::LaunchOptions) -> String {
    serde_json::Value::Object(launch_values(opt)).to_string()
}

/// The launch choices a report may show. Never add paths or free text.
fn launch_values(opt: &config::LaunchOptions) -> serde_json::Map<String, serde_json::Value> {
    let serde_json::Value::Object(values) = serde_json::json!({
        "console": opt.console, "resolution": opt.resolution, "rt": opt.rt,
        "dlssPreset": opt.dlss_preset, "rrPreset": opt.rr_preset, "dlssInt8": opt.dlss_int8,
        "useMfgUnlocker": opt.use_mfg_unlocker, "asyncCompute": opt.async_compute,
        "disableNativeMods": opt.disable_native_mods, "prepareMode": opt.prepare_mode,
        "lazyPipelines": opt.lazy_pipelines, "gpuCrashDiagnostics": opt.gpu_crash_diagnostics,
        "gpuCrashAuto": opt.gpu_crash_auto,
        "vsync": opt.vsync, "allowTearing": opt.allow_tearing, "ultrawide": opt.ultrawide,
        "mipBias": opt.mip_bias, "streamBudget": opt.stream_budget, "cardBudget": opt.card_budget,
        "keptMipsMb": opt.kept_mips_mb, "subrenderWorkers": opt.subrender_workers,
        "gameDisplay": crate::displays::kind(&opt.game_display),
    }) else {
        unreachable!("an object literal")
    };
    values
}

/// The report Copy diagnostics builds, on a fixed test machine.
#[cfg(test)]
pub(crate) fn report_for_tests(config: &Config, base: &Path, history: &History) -> String {
    report(config, base, history, 40, &tests::hardware_fixture())
}

#[tauri::command]
pub(crate) async fn build_diagnostics(
    state: State<'_, Launcher>,
    config: Config,
    lines_per_source: Option<usize>,
) -> Reply<String> {
    let base = state.base.clone();
    let history = state.runner.history.lock().unwrap().clone();
    async_runtime::spawn_blocking(move || {
        let mut hw = hardware::for_diagnostics();
        let screens = crate::platform::displays();
        (hw.display_width, hw.display_height) = crate::displays::output(&config).unzip();
        report_with_screens(
            &config,
            &base,
            &history,
            lines_per_source.unwrap_or(40),
            &hw,
            &screens,
        )
    })
    .await
    .map_err(|_| "Could not build diagnostics.".to_owned())
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ExportedBundle {
    pub(crate) path: String,
    pub(crate) filename: String,
    pub(crate) size_bytes: u64,
    pub(crate) included_files: Vec<String>,
}

#[tauri::command]
pub(crate) async fn export_diagnostics_zip(
    state: State<'_, Launcher>,
    config: Config,
) -> Reply<ExportedBundle> {
    let base = state.base.clone();
    let history = state.runner.history.lock().unwrap().clone();
    async_runtime::spawn_blocking(move || {
        let mut hw = hardware::for_diagnostics();
        let screens = crate::platform::displays();
        (hw.display_width, hw.display_height) = crate::displays::output(&config).unzip();
        let bundle = export_diagnostics_bundle(&config, &base, &history, &hw, &screens)
            .map_err(|e| format!("Could not export diagnostics bundle: {e}"))?;
        let _ = crate::platform::reveal_file(Path::new(&bundle.path));
        Ok(bundle)
    })
    .await
    .map_err(|_| "Could not export diagnostics bundle.".to_owned())?
}

/// Formats active allow-listed tuning environment overrides with values redacted.
fn active_env_lines_from(
    vars: &[(String, String)],
    scrub: &Redactor,
) -> Vec<String> {
    let mut pairs = Vec::new();
    for key in ALLOWED_ENV_KEYS {
        if let Some((_, val)) = vars.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                pairs.push(format!("{key}={}", scrub.line(trimmed)));
            }
        }
    }
    if pairs.is_empty() {
        Vec::new()
    } else {
        vec![format!("Active env overrides: {}", pairs.join(", "))]
    }
}

fn active_env_lines(scrub: &Redactor) -> Vec<String> {
    let vars: Vec<(String, String)> = ALLOWED_ENV_KEYS
        .iter()
        .filter_map(|key| std::env::var(key).ok().map(|v| ((*key).to_owned(), v)))
        .collect();
    active_env_lines_from(&vars, scrub)
}

/// Lists connected physical displays without monitor model names or device IDs.
fn display_topology_lines(screens: &[crate::displays::Screen]) -> Vec<String> {
    if screens.is_empty() {
        return Vec::new();
    }
    let mut lines = vec![format!("Displays connected: {}", screens.len())];
    for screen in screens {
        let tag = if screen.primary { " [primary]" } else { "" };
        lines.push(format!(
            "  Display #{}: {}x{}{tag}",
            screen.number, screen.width, screen.height
        ));
    }
    lines
}

fn read_tail_utf8(path: &Path, max_bytes: u64) -> Option<String> {
    let mut file = fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    if len == 0 {
        return None;
    }
    let mut skipped_partial = false;
    if len > max_bytes {
        let _ = file.seek(SeekFrom::Start(len - max_bytes));
        skipped_partial = true;
    }
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).ok()?;
    let mut text = String::from_utf8_lossy(&buf).into_owned();
    if skipped_partial && let Some(nl) = text.find('\n') {
        text.drain(..=nl);
    }
    Some(text)
}

fn is_session_marker(line: &str) -> bool {
    let trimmed = line.trim_start();
    trimmed.contains("vodka build version=")
        || trimmed.starts_with("--- ")
        || trimmed.starts_with("[launcher] Starting ")
        || trimmed.starts_with("Launcher ")
}

/// Extracts the most recent launch session from `logs/launcher.log` (or `.1`),
/// preserving startup headers plus the bounded tail, with every line redacted.
fn extract_last_disk_session(
    logs_dir: &Path,
    scrub: &Redactor,
    max_head_lines: usize,
    max_tail_bytes: usize,
) -> Option<String> {
    let raw = read_tail_utf8(&logs_dir.join("launcher.log"), DISK_LOG_READ_WINDOW)
        .or_else(|| read_tail_utf8(&logs_dir.join("launcher.log.1"), DISK_LOG_READ_WINDOW))?;
    let lines: Vec<&str> = raw.lines().collect();
    if lines.is_empty() {
        return None;
    }
    // Locate the newest core start (`vodka build version=`) or launcher separator.
    let mut start_idx = lines
        .iter()
        .rposition(|line| line.contains("vodka build version="))
        .or_else(|| lines.iter().rposition(|line| is_session_marker(line)))
        .unwrap_or(0);
    // Walk back up to 25 lines if launcher startup headers preceded the core banner.
    let lookback_floor = start_idx.saturating_sub(25);
    if let Some(rel) = lines[lookback_floor..start_idx]
        .iter()
        .rposition(|line| {
            let t = line.trim_start();
            t.starts_with("--- ") || t.starts_with("[launcher] Starting ") || t.starts_with("Launcher ")
        })
    {
        start_idx = lookback_floor + rel;
    }
    let session = &lines[start_idx..];
    if session.is_empty() {
        return None;
    }
    let total_bytes: usize = session.iter().map(|l| l.len() + 1).sum();
    let mut out = String::new();
    if session.len() <= max_head_lines || total_bytes <= max_tail_bytes {
        for line in session {
            let _ = writeln!(out, "{}", scrub.line(&shortened(line)));
        }
        return Some(out);
    }
    let head_end = max_head_lines.min(session.len());
    for line in &session[..head_end] {
        let _ = writeln!(out, "{}", scrub.line(&shortened(line)));
    }
    // Collect trailing lines from the end within `max_tail_bytes`.
    let rest = &session[head_end..];
    let mut tail_indices = Vec::new();
    let mut used = 0usize;
    for (idx, line) in rest.iter().enumerate().rev() {
        let clean = scrub.line(&shortened(line));
        if used + clean.len() + 1 > max_tail_bytes && !tail_indices.is_empty() {
            break;
        }
        used += clean.len() + 1;
        tail_indices.push((idx, clean));
    }
    let kept_tail = tail_indices.len();
    let omitted = rest.len().saturating_sub(kept_tail);
    if omitted > 0 {
        let _ = writeln!(
            out,
            "\n[... {omitted} middle lines omitted; startup header and final tail preserved ...]\n"
        );
    }
    for (_, clean) in tail_indices.into_iter().rev() {
        let _ = writeln!(out, "{clean}");
    }
    Some(out)
}

fn utc_stamp_for_filename() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let min = (rem % 3_600) / 60;
    let sec = rem % 60;
    // Howard Hinnant civil-from-days algorithm (UTC).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}{m:02}{d:02}-{hour:02}{min:02}{sec:02}Z")
}

fn find_dlss_int8_log(root: &Path) -> Option<PathBuf> {
    [
        root.join("dlss-int8").join("dlssg_sm86.log"),
        root.join("dlssg_sm86.log"),
    ]
    .into_iter()
    .find(|p| p.is_file())
}

pub(crate) fn export_diagnostics_bundle(
    config: &Config,
    base: &Path,
    history: &History,
    hw: &hardware::Hardware,
    screens: &[crate::displays::Screen],
) -> anyhow::Result<ExportedBundle> {
    use std::io::Write as _;

    let scrub = Redactor::new(&config.paths, base);
    let logs_dir = base.join("logs");
    fs::create_dir_all(&logs_dir)?;

    let filename = format!("biscayne-diagnostics-{}.zip", utc_stamp_for_filename());
    let zip_path = logs_dir.join(&filename);
    let file = fs::File::create(&zip_path)?;
    let mut zip = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    let mut included_files = Vec::new();

    // 1. Summary diagnostics report (hardware, displays, env overrides, configFit, attempts).
    let summary = report_with_screens(config, base, history, MAX_LINES, hw, screens);
    zip.start_file("00-summary.txt", opts)?;
    zip.write_all(summary.as_bytes())?;
    included_files.push("00-summary.txt".to_owned());

    // 2. Last session from launcher.log on disk (works even after batch/CLI launches or restarts).
    let disk_session = extract_last_disk_session(
        &logs_dir,
        &scrub,
        ZIP_SESSION_HEAD_LINES,
        ZIP_SESSION_TAIL_BYTES,
    )
    .unwrap_or_else(|| {
        "No disk launcher.log session was found yet. Run the game for 2-5 minutes first.\n"
            .to_owned()
    });
    zip.start_file("01-last-session.log", opts)?;
    zip.write_all(disk_session.as_bytes())?;
    included_files.push("01-last-session.log".to_owned());

    // 3. Full live console ring buffer retained in this GUI session.
    let mut live = String::new();
    history.append_logs(&mut live, &scrub, MAX_LINES);
    zip.start_file("02-live-console.log", opts)?;
    zip.write_all(live.trim_start().as_bytes())?;
    included_files.push("02-live-console.log".to_owned());

    // 4. Allow-listed game settings overrides (no paths, no free-text user fields).
    let overrides_json = config
        .paths
        .data_dir
        .is_absolute()
        .then(|| settings::load(&config.paths.data_dir).ok())
        .flatten()
        .and_then(|v| serde_json::to_string_pretty(&v).ok())
        .unwrap_or_else(|| "{}".to_owned());
    zip.start_file("03-settings-overrides.json", opts)?;
    zip.write_all(overrides_json.as_bytes())?;
    zip.write_all(b"\n")?;
    included_files.push("03-settings-overrides.json".to_owned());

    // 5. Optional DLSS INT8 wrapper log (redacted & bounded).
    if let Ok(root) = process::runtime_dir(&config.paths.larp_exe)
        && let Some(dlss_log) = find_dlss_int8_log(&root)
        && let Some(raw_dlss) = read_tail_utf8(&dlss_log, DLSS_LOG_MAX_BYTES)
    {
        let mut clean_dlss = String::new();
        for line in raw_dlss.lines() {
            let _ = writeln!(clean_dlss, "{}", scrub.line(&shortened(line)));
        }
        zip.start_file("04-dlss-int8.log", opts)?;
        zip.write_all(clean_dlss.as_bytes())?;
        included_files.push("04-dlss-int8.log".to_owned());
    }

    // 6. Bilingual instructions for safe sharing on GitHub Issues.
    let readme = concat!(
        "Biscayne Diagnostic Bundle (Redacted / Redigido)\n",
        "================================================\n\n",
        "PT-BR:\n",
        "- Este pacote foi redigido automaticamente pelo Biscayne: pastas locais (<GAME>, <DATA>, <CACHE>, <APP>),\n",
        "  nome de usuario do Windows, IPs e tokens sao mascarados antes da gravacao.\n",
        "- Revise os arquivos .txt/.log antes de anexar, se desejar.\n",
        "- Para relatar um problema ou queda de FPS, anexe este .zip em:\n",
        "  https://github.com/Natanmat3/biscayne-vi/issues/new?template=bug_report.yml\n",
        "- Informe: GPU + VRAM, versao do driver, monitor (interno vs HDMI externo) e o que aconteceu.\n\n",
        "EN:\n",
        "- Paths (<GAME>, <DATA>, <CACHE>, <APP>), Windows usernames, IPs and secrets were automatically redacted.\n",
        "- Attach this .zip to a bug report at:\n",
        "  https://github.com/Natanmat3/biscayne-vi/issues/new?template=bug_report.yml\n",
    );
    zip.start_file("README-SHARE.txt", opts)?;
    zip.write_all(readme.as_bytes())?;
    included_files.push("README-SHARE.txt".to_owned());

    zip.finish()?;
    let size_bytes = fs::metadata(&zip_path)?.len();
    Ok(ExportedBundle {
        path: zip_path.to_string_lossy().into_owned(),
        filename,
        size_bytes,
        included_files,
    })
}

fn runtime_version<'a>(build: Option<&str>, launcher_build: &str, version: &'a str) -> &'a str {
    // Only a paired release stamp identifies the runtime's release version.
    if build == Some(launcher_build) && launcher_build != "dev" {
        version
    } else {
        UNKNOWN
    }
}

pub(crate) fn startup_gpu_lines(hw: &hardware::Hardware) -> Vec<String> {
    gpu_lines(hw, None)
}

fn gpu_lines(hw: &hardware::Hardware, scrub: Option<&Redactor>) -> Vec<String> {
    let stamp =
        |label: &str, name: &str, arch: &str, vram: Option<usize>, version: Option<&str>| {
            let name = scrub.map_or_else(|| name.replace(['\r', '\n'], " "), |s| s.line(name));
            let memory = vram.map_or_else(|| UNKNOWN.to_owned(), |v| (v >> 20).to_string());
            let driver = version.unwrap_or(UNKNOWN);
            let sep = if scrub.is_some() { "\n" } else { " | " };
            format!(
                "{label}: {name}{sep}Arch: {arch}{sep}VRAM (MiB): {memory}{sep}Driver: {driver}"
            )
        };
    let mut lines = vec![stamp(
        "GPU",
        hw.gpu.as_deref().unwrap_or(UNKNOWN),
        &hw.arch,
        hw.vram_bytes,
        hw.driver_version.as_deref().or(hw.driver.as_deref()),
    )];
    for card in &hw.additional_adapters {
        lines.push(stamp(
            "Additional GPU",
            &card.gpu,
            &hardware::architecture(Some(&card.gpu)),
            Some(card.vram_bytes),
            card.driver_version.as_deref(),
        ));
    }
    lines
}

fn memory_field(value: &str) -> String {
    let cleaned: String = value
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() { "unknown".into() } else { trimmed.into() }
}

fn memory_lines(hw: &hardware::Hardware, scrub: Option<&Redactor>) -> Vec<String> {
    let modules = &hw.memory_modules;
    if modules.is_empty() {
        return Vec::new();
    }
    let total = modules.iter().fold(0u64, |total, m| total.saturating_add(m.capacity_bytes));
    let gib = total as f64 / (1u64 << 30) as f64;
    let size = if (gib - gib.round()).abs() < 0.05 {
        format!("{gib:.0} GB")
    } else {
        format!("{gib:.1} GB")
    };
    let layout = crate::memory::layout(modules);
    let speed = modules[0].speed_mts;
    let speed = if speed != 0 && modules.iter().all(|m| m.speed_mts == speed) {
        format!(", {speed} MT/s")
    } else {
        String::new()
    };
    let unit = if modules.len() == 1 { "module" } else { "modules" };
    let mut lines = vec![format!(
        "Memory: {size}, {} {unit}, {}{speed}",
        modules.len(),
        crate::memory::layout_label(&layout),
    )];
    for module in modules {
        let speed = if module.speed_mts == 0 {
            "unknown speed".to_owned()
        } else {
            format!("{} MT/s", module.speed_mts)
        };
        lines.push(format!(
            "RAM module: {} | Bank: {} | {} MiB | {speed} | {}",
            memory_field(&module.locator),
            memory_field(&module.bank),
            module.capacity_bytes >> 20,
            crate::memory::memory_type_name(module.memory_type),
        ));
    }
    if let Some(scrub) = scrub {
        lines.iter().map(|line| scrub.line(line)).collect()
    } else {
        lines
    }
}

pub(crate) fn startup_memory_lines(hw: &hardware::Hardware) -> Vec<String> {
    memory_lines(hw, None)
}

fn report(
    config: &Config,
    base: &Path,
    history: &History,
    count: usize,
    hw: &hardware::Hardware,
) -> String {
    report_with_screens(config, base, history, count, hw, &[])
}

fn report_with_screens(
    config: &Config,
    base: &Path,
    history: &History,
    count: usize,
    hw: &hardware::Hardware,
    screens: &[crate::displays::Screen],
) -> String {
    let scrub = Redactor::new(&config.paths, base);
    let exe = &config.paths.larp_exe;
    let root = process::runtime_dir(exe).ok();
    let build = root.as_ref().and_then(|_| updater::installed_build_id(exe));
    let launcher_build = env!("VODKA_BUILD_ID");
    let version = updater::CURRENT_VERSION;
    let runtime = runtime_version(build.as_deref(), launcher_build, version);
    let mut devices = gpu_lines(hw, Some(&scrub));
    devices.extend(memory_lines(hw, Some(&scrub)));
    let mut text = format!(
        "Biscayne diagnostics\nLauncher {version} (build {launcher_build})\nRuntime {runtime} (build {})\n\
         OS: {}\nProcessor: {}\n{}\nLogical cores: {}\n",
        build.as_deref().unwrap_or(UNKNOWN),
        scrub.line(&hw.os),
        crate::cpu::name().map_or_else(|| UNKNOWN.to_owned(), |name| scrub.line(&name)),
        devices.join("\n"),
        hw.logical_cores,
    );
    for line in display_topology_lines(screens)
        .into_iter()
        .chain(active_env_lines(&scrub))
    {
        let _ = writeln!(text, "{line}");
    }
    // Never serialize Config or free-form paths. Launch choice strings must
    // pass the same allow-lists as Play. settings::load returns known choices.
    let data = &config.paths.data_dir;
    let saved = data
        .is_absolute()
        .then(|| settings::load(data).ok())
        .flatten();
    let valid = config.validate().is_ok();
    if valid {
        let opt = &config.launch;
        let fit = budget::evaluate_config_fit(
            hw,
            config,
            saved.as_ref().unwrap_or(&settings::Values::new()),
        );
        if fit.verdict != "fits" {
            let mut active = Vec::new();
            for segment in &fit.segments {
                let key = segment.id;
                let value = match key {
                    "console" => Some(&opt.console),
                    "resolution" => Some(&opt.resolution),
                    _ => saved.as_ref().and_then(|s| s.get(key)),
                };
                #[cfg(target_os = "linux")]
                let value = config.linux.pins.get(key).or(value);
                active.push(match value.map_or("default", String::as_str) {
                    "on" => key.to_owned(),
                    value => format!("{key}={value}"),
                });
            }
            if fit.flagged_controls.contains(&"dlssPreset") {
                active.push(format!("dlss_preset={}", opt.dlss_preset));
            }
            if fit.flagged_controls.contains(&"dlssInt8") {
                active.push(format!("dlss_int8={}", opt.dlss_int8));
            }
            let memory = format!(
                "est. {:.1} / {:.1} GB usable on {:.1} GB",
                fit.estimated_gb, fit.budget_gb, fit.total_vram_gb
            );
            let _ = writeln!(
                text,
                "Config fit: {} ({memory} {}; active: {})",
                fit.verdict,
                fit.arch,
                active.join(", ")
            );
        }
        let mut launch = serde_json::Map::new();
        launch.insert("configFit".into(), serde_json::json!(fit));
        launch.extend(launch_values(opt));
        let _ = writeln!(
            text,
            "Current launch settings: {}",
            serde_json::Value::Object(launch)
        );
    } else {
        text.push_str("Current launch settings: unavailable\n");
    }
    let saved = saved.and_then(|values| serde_json::to_string(&values).ok());
    let _ = writeln!(
        text,
        "Saved game overrides: {}",
        saved.as_deref().unwrap_or(UNKNOWN)
    );
    let current = Current {
        launch: valid.then(|| snapshot_text(&launch_choices(&config.launch))),
        overrides: saved.as_deref().map(snapshot_text),
    };
    text.push_str("Runtime verification:\n");
    if let Some(root) = root {
        for status in runtimes::list(Some(&root)) {
            let _ = writeln!(text, "{}", status.verification());
        }
    } else {
        text.push_str("unavailable\n");
    }
    let crash = history
        .last_crash()
        .and_then(|(n, c)| Some((n, serde_json::to_string(c).ok()?)));
    let attempt = crash
        .as_ref()
        .filter(|(n, _)| *n != 0)
        .map_or_else(String::new, |(n, _)| format!(", attempt #{n}"));
    let _ = writeln!(
        text,
        "Last Play failure (current session{attempt}): {}",
        crash
            .map(|(_, c)| scrub.line(&c))
            .as_deref()
            .unwrap_or("none")
    );
    history.append_attempts(&mut text, &scrub, &current);
    if count > 0 {
        history.evidence.append(&mut text, |line| scrub.line(line));
    }
    history.append_logs(&mut text, &scrub, count);
    // When launched outside the GUI (e.g. batch/CLI) or after restarting,
    // include a redacted excerpt of the latest disk session so Copy diagnostics stays useful.
    if count > 0
        && history.lines[Category::Game as usize].is_empty()
        && let Some(disk_session) = extract_last_disk_session(
            &base.join("logs"),
            &scrub,
            COPY_SESSION_HEAD_LINES,
            COPY_SESSION_TAIL_BYTES,
        )
    {
        let _ = writeln!(text, "\nLast disk session (launcher.log, redacted)");
        text.push_str(&disk_session);
    }
    text.truncate(text.floor_char_boundary(REPORT_BYTES));
    text
}
