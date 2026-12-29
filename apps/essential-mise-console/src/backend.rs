//! Stock-`mise bootstrap` backend: read-only queries plus full or split apply.
//!
//! Command construction follows locked input L6: `MISE_CONFIG_DIR=<config-dir>
//! MISE_CEILING_PATHS=<config-dir> mise -C <config-dir> -E <envs> bootstrap …`.
//! A normal apply runs one full `bootstrap --upgrade --yes`. A split apply
//! runs phase 1 `bootstrap --skip packages --upgrade --yes`, phase 2
//! `bootstrap packages apply [<kept…>] --yes`, and phase 3 `packages upgrade`.
//! In the split flow an empty keep-list skips phase 2 unless `packages_all`
//! asks for a bare `packages apply` (all packages: retry or removal repair).
//! The worker pipes stderr, so mise will not ask before it replaces a
//! copy-mode file that history does not keep. `--yes` answers that prompt.
//! The console confirms the apply before the worker starts.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Seek};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use termrock::runtime::ExternalSender;

use crate::status::StatusReport;

/// Refuse a `miserc.local.toml` or `miserc.toml` that is a symlink, a
/// non-regular file, or resolves outside `config_dir`. mise follows such a
/// symlink when it reads or writes the file, so the console must fail closed
/// before invoking it.
pub(crate) fn validate_miserc_file(config_dir: &Path, name: &str) -> Result<(), String> {
    let path = config_dir.join(name);
    match std::fs::symlink_metadata(&path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "{name} is a symlink; only a regular file inside the config directory is allowed"
                ));
            }
            if !meta.file_type().is_file() {
                return Err(format!("{name} is not a regular file"));
            }
            let root = std::fs::canonicalize(config_dir)
                .map_err(|e| format!("cannot resolve {}: {e}", config_dir.display()))?;
            let parent = path
                .parent()
                .ok_or_else(|| format!("{name} has no parent directory"))?;
            let parent = std::fs::canonicalize(parent)
                .map_err(|e| format!("cannot resolve {}: {e}", parent.display()))?;
            if parent != root {
                return Err(format!("{name} resolves outside the config directory"));
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("cannot inspect {name}: {e}")),
    }
}

/// A single planned resource change, from `mise bootstrap plan --json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanEntry {
    /// Resource kind (the `id.kind` field, e.g. `packages`).
    pub kind: String,
    /// Resource name (the `id.name` field).
    pub name: String,
    /// Currently observed state.
    pub current: String,
    /// Configured desired state.
    pub desired: String,
    /// What applying would do.
    pub action: Action,
    /// Declaring config origin when mise reports one.
    pub origin: Option<serde_json::Value>,
    /// File phase for files/directories/dotfiles resources.
    pub phase: Option<serde_json::Value>,
    /// Hook phase for hook resources.
    pub hook_phase: Option<String>,
    /// Whether the change needs sudo.
    pub needs_sudo: bool,
    /// Dependencies kept in plan order.
    pub depends_on: Vec<serde_json::Value>,
    /// Execution order dependencies kept as reported by mise.
    pub order_after: Vec<serde_json::Value>,
}

impl PlanEntry {
    /// Construct a plan entry without optional metadata (tests and mock).
    pub fn simple(
        kind: impl Into<String>,
        name: impl Into<String>,
        current: impl Into<String>,
        desired: impl Into<String>,
        action: Action,
    ) -> Self {
        Self {
            kind: kind.into(),
            name: name.into(),
            current: current.into(),
            desired: desired.into(),
            action,
            origin: None,
            phase: None,
            hook_phase: None,
            needs_sudo: false,
            depends_on: Vec::new(),
            order_after: Vec::new(),
        }
    }
}

/// Planned change kind. Unknown strings parse to [`Action::Unknown`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Resource would be created.
    Create,
    /// Resource would be updated.
    Update,
    /// Resource would be removed.
    Remove,
    /// Resource already matches (package rows only).
    Noop,
    /// A hook or task command that runs without predicting a diff.
    Run,
    /// Unrecognized action string.
    Unknown,
}

impl Action {
    /// Parse an action string tolerantly; anything unrecognized is [`Action::Unknown`].
    pub fn parse(s: &str) -> Self {
        match s {
            "create" => Self::Create,
            "update" => Self::Update,
            "remove" => Self::Remove,
            "noop" | "unchanged" => Self::Noop,
            "run" => Self::Run,
            _ => Self::Unknown,
        }
    }

    /// Canonical string form (round-trips through [`Action::parse`]).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Update => "update",
            Self::Remove => "remove",
            Self::Noop => "noop",
            Self::Run => "run",
            Self::Unknown => "unknown",
        }
    }

    /// Whether this action changes the machine (create, update, remove).
    pub fn is_change(self) -> bool {
        matches!(self, Self::Create | Self::Update | Self::Remove)
    }
}

/// Which stream an [`ApplyLine`] arrived on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stream {
    /// Child stdout.
    Stdout,
    /// Child stderr.
    Stderr,
    /// Backend-generated narration (phase headers, dry-run preview).
    System,
}

/// One streamed log line from a running apply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyLine {
    /// Monotonic sequence number within the apply.
    pub seq: u64,
    /// Origin stream.
    pub stream: Stream,
    /// Line text without the trailing newline.
    pub text: String,
}

/// Terminal state of an apply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyOutcome {
    /// Both phases finished with exit 0.
    Success,
    /// A phase failed.
    Failed {
        /// Failing exit code, when known.
        code: Option<i32>,
        /// The diagnostic to display above the worker log.
        detail: String,
        /// Which phase failed (drives the CLI 1/3 exit mapping).
        phase: ApplyPhase,
    },
    /// Cancelled via [`ApplyHandle::cancel`].
    Cancelled,
}

/// Which apply phase a line or outcome belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApplyPhase {
    /// Base phase: either one full `mise bootstrap --yes` or the filtered
    /// base parts (`bootstrap --skip packages … --yes`).
    Base,
    /// Package phases: `bootstrap packages apply [<kept…>] --yes` followed by
    /// `bootstrap packages upgrade` for a filtered apply with upgrades.
    Packages,
}

/// What to apply: selected envs plus the package keep-list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyRequest {
    /// Selected environments (passed as repeated `-E` flags).
    pub envs: Vec<String>,
    /// Kept packages as `manager:package`. Used by the split package phase
    /// unless `packages_all` asks for every package.
    pub keep: Vec<String>,
    /// Parts to skip in phase 1 (`--skip`). Mutually exclusive with `only_parts`.
    pub skip_parts: Vec<String>,
    /// Parts to run in phase 1 (`--only`). Mutually exclusive with `skip_parts`.
    pub only_parts: Vec<String>,
    /// Run phase 1 at all. A re-apply that only touches packages sets this
    /// to `false`.
    pub run_base: bool,
    /// Pass only packages for this manager to phase 2 (`packages apply -m`).
    pub manager: Option<String>,
    /// Pass `--update` (default true, matches `bootstrap.sh` step 6).
    pub update: bool,
    /// Pass `--upgrade` (matches `bootstrap.sh` step 6).
    pub upgrade: bool,
    /// Run one full `mise bootstrap` (including the packages phase, hooks
    /// around it and upgrades) instead of splitting base and packages.
    pub full_bootstrap: bool,
    /// In the split flow, run bare `packages apply`/`packages upgrade` even
    /// with an empty keep-list (all packages: retry/removal repair).
    pub packages_all: bool,
    /// Pass `--prompt-secrets` so mise asks for missing secret inputs.
    pub prompt_secrets: bool,
    /// Preview only: emit the planned commands, spawn nothing.
    pub dry_run: bool,
}

/// One package row resolved by mise (selected envs, selectors, unprefixed
/// keys, skipping and `state = "absent"` already applied by mise).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedPackage {
    /// Resolved package manager (e.g. `brew`, `brew-cask`, `mas`).
    pub manager: String,
    /// Package name in the manager's namespace.
    pub name: String,
    /// mise's package state string (`installed`, `missing`, …).
    pub state: String,
    /// Whether the declaring entry requests `state = "absent"`.
    pub absent: bool,
    /// Requested version or pin (`latest` or a manager-specific version).
    pub requested_version: Option<String>,
    /// Installed version reported by the manager.
    pub installed_version: Option<String>,
    /// Display name from the manager, when different from `name`.
    pub display_name: Option<String>,
}

impl ResolvedPackage {
    /// `manager:name` form used by `packages apply` and `packages upgrade`.
    pub fn spec(&self) -> String {
        format!("{}:{}", self.manager, self.name)
    }
}

/// Result of `mise bootstrap plan --json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanReport {
    /// Planned resources in mise order.
    pub entries: Vec<PlanEntry>,
    /// mise's own summary counters, when the document included them.
    pub summary: Option<PlanSummary>,
}

/// Package identity; `origin_map` values list the declaring envs.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ResId {
    /// Package manager (e.g. `brew`); `unknown` when the key has no colon.
    pub kind: String,
    /// Package name.
    pub name: String,
}

/// Backend failure modes.
#[derive(Debug)]
pub enum BackendError {
    /// Spawning or waiting on a child failed.
    Spawn(std::io::Error),
    /// Administrator authentication failed before an apply.
    Authentication(String),
    /// Output or config did not match the expected schema.
    Parse(String),
    /// A read-only query exceeded its deadline.
    Timeout,
}

impl std::fmt::Display for BackendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Spawn(e) => write!(f, "failed to run mise: {e}"),
            Self::Authentication(e) => write!(f, "administrator authentication failed: {e}"),
            Self::Parse(e) => write!(f, "schema mismatch: {e}"),
            Self::Timeout => write!(f, "mise query timed out"),
        }
    }
}

impl std::error::Error for BackendError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Spawn(e) => Some(e),
            Self::Authentication(_) | Self::Parse(_) | Self::Timeout => None,
        }
    }
}

impl From<std::io::Error> for BackendError {
    fn from(e: std::io::Error) -> Self {
        Self::Spawn(e)
    }
}

/// Stock-`mise bootstrap` backend over a config dir.
pub trait Backend: Send + Sync + 'static {
    /// Whether an apply needs terminal-owned administrator authentication.
    fn requires_authentication(&self) -> bool {
        true
    }
    /// Authenticate with the user's terminal before starting an apply.
    fn authenticate(&self) -> Result<(), BackendError>;
    /// Run `bootstrap plan --json` for the requested envs.
    fn plan(&self, envs: &[String], jobs: Option<u64>) -> Result<Vec<PlanEntry>, BackendError> {
        Ok(self.plan_report(envs, jobs)?.entries)
    }
    /// Run `bootstrap plan --json` and keep mise's summary.
    fn plan_report(&self, envs: &[String], jobs: Option<u64>) -> Result<PlanReport, BackendError>;
    /// Run `bootstrap status --json` for the requested envs and parse it.
    fn status(&self, envs: &[String]) -> Result<StatusReport, BackendError>;
    /// Run `bootstrap packages status --json` and return mise-resolved rows.
    fn resolved_packages(&self, envs: &[String]) -> Result<Vec<ResolvedPackage>, BackendError>;
    /// Persist the selected environments to `miserc.local.toml` through
    /// `mise bootstrap --save-env`.
    fn save_envs(&self, envs: &[String]) -> Result<String, BackendError>;
    /// Run phase 1 then phase 2 in a worker thread, streaming lines to `tx`.
    fn spawn_apply(
        &self,
        req: &ApplyRequest,
        tx: ExternalSender,
    ) -> Result<ApplyHandle, BackendError>;
    /// Map each `manager:package` key in every `config.<env>.toml`
    /// `[bootstrap.packages]` table to its declaring envs.
    fn origin_map(&self, config_dir: &Path) -> Result<HashMap<ResId, Vec<String>>, BackendError>;
    /// Phase 1 argv fragment (shared with rerun formatting).
    fn phase1_argv(&self, req: &ApplyRequest) -> Vec<String>;
    /// Phase 2 argv fragment, or `None` when phase 2 is skipped.
    fn phase2_argv(&self, req: &ApplyRequest) -> Option<Vec<String>>;
    /// Phase 3 argv fragment (filtered upgrade), or `None` when skipped.
    fn phase3_argv(&self, req: &ApplyRequest) -> Option<Vec<String>>;
    /// mise binary invoked for every child.
    fn mise_bin(&self) -> &Path;
    /// Config dir passed as `-C` and `MISE_CEILING_PATHS`.
    fn config_dir(&self) -> &Path;
}

/// Build a PATH that includes mise's standard install dir and Homebrew, so
/// hooks and tasks can run `mise`/`brew` even when setup started with a bare
/// PATH.
fn child_path() -> Option<std::ffi::OsString> {
    let mut entries: Vec<PathBuf> = Vec::new();
    if let Some(home) = std::env::var_os("HOME") {
        entries.push(PathBuf::from(home).join(".local/bin"));
    }
    entries.push(PathBuf::from("/opt/homebrew/bin"));
    entries.push(PathBuf::from("/opt/homebrew/sbin"));
    if let Some(existing) = std::env::var_os("PATH") {
        for entry in std::env::split_paths(&existing) {
            if !entries.contains(&entry) {
                entries.push(entry);
            }
        }
    }
    std::env::join_paths(entries).ok()
}

/// Set the augmented PATH on a command.
pub(crate) fn apply_child_path(command: &mut Command) {
    if let Some(path) = child_path() {
        command.env("PATH", path);
    }
}

fn default_mise_bin(home: Option<&Path>) -> PathBuf {
    home.and_then(|home| {
        let installed = home.join(".local/bin/mise");
        installed.is_file().then_some(installed)
    })
    .unwrap_or_else(|| PathBuf::from("mise"))
}

/// Live [`Backend`] over stock `mise bootstrap`.
#[derive(Debug, Clone)]
pub struct MiseBackend {
    /// Config dir passed as `-C` and `MISE_CEILING_PATHS`.
    config_dir: PathBuf,
    /// Mise binary installed by setup, or `mise` on `PATH` when absent.
    mise_bin: PathBuf,
}

impl MiseBackend {
    /// Build a backend for `config_dir`. Use `$HOME/.local/bin/mise` when
    /// setup installed it there; otherwise resolve `mise` through `PATH`.
    pub fn new(config_dir: impl Into<PathBuf>) -> Self {
        Self {
            config_dir: config_dir.into(),
            mise_bin: default_mise_bin(std::env::var_os("HOME").as_deref().map(Path::new)),
        }
    }

    /// Override the mise binary path.
    pub fn with_mise_bin(mut self, bin: impl Into<PathBuf>) -> Self {
        self.mise_bin = bin.into();
        self
    }

    fn validate_miserc_files(&self) -> Result<(), BackendError> {
        for name in ["miserc.local.toml", "miserc.toml"] {
            validate_miserc_file(&self.config_dir, name).map_err(BackendError::Parse)?;
        }
        Ok(())
    }

    /// Base `mise -C <dir> -E <envs> bootstrap` command per L6.
    fn base_command(&self, envs: &[String]) -> Command {
        let mut cmd = Command::new(&self.mise_bin);
        cmd.arg("-C");
        cmd.arg(&self.config_dir);
        for env in envs {
            cmd.arg("-E");
            cmd.arg(env);
        }
        cmd.arg("bootstrap");
        cmd.env("MISE_CEILING_PATHS", &self.config_dir);
        cmd.env("MISE_CONFIG_DIR", &self.config_dir);
        apply_child_path(&mut cmd);
        cmd
    }
}

/// Tolerant `plan --json` document: unknown fields ignored, all defaulted.
#[derive(Debug, Default, serde::Deserialize)]
pub(crate) struct PlanDoc {
    #[serde(default)]
    pub(crate) resources: Vec<PlanResource>,
    #[serde(default)]
    pub(crate) summary: Option<PlanSummary>,
}

/// mise's own plan summary, kept verbatim so the console never miscounts.
#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct PlanSummary {
    /// Resources to create.
    #[serde(default)]
    pub create: u64,
    /// Resources to update.
    #[serde(default)]
    pub update: u64,
    /// Resources to remove.
    #[serde(default)]
    pub remove: u64,
    /// Resources already matching.
    #[serde(default)]
    pub unchanged: u64,
    /// Hooks/tasks that run.
    #[serde(default)]
    pub run: u64,
    /// Unrecognized planned actions.
    #[serde(default)]
    pub unknown: u64,
}

/// Tolerant plan resource: required keys `{action,current,desired,id}` plus
/// the documented optional metadata.
#[derive(Debug, Default, serde::Deserialize)]
pub(crate) struct PlanResource {
    #[serde(default)]
    pub(crate) id: PlanId,
    #[serde(default)]
    pub(crate) current: String,
    #[serde(default)]
    pub(crate) desired: String,
    #[serde(default)]
    pub(crate) action: String,
    #[serde(default)]
    pub(crate) origin: Option<serde_json::Value>,
    #[serde(default)]
    pub(crate) phase: Option<serde_json::Value>,
    #[serde(default)]
    pub(crate) hook_phase: Option<String>,
    #[serde(default)]
    pub(crate) needs_sudo: bool,
    #[serde(default)]
    pub(crate) depends_on: Vec<serde_json::Value>,
    #[serde(default)]
    pub(crate) order_after: Vec<serde_json::Value>,
}

/// Tolerant resource id.
#[derive(Debug, Default, serde::Deserialize)]
pub(crate) struct PlanId {
    #[serde(default)]
    pub(crate) kind: String,
    #[serde(default)]
    pub(crate) name: String,
}

/// Parse `mise bootstrap plan --json` tolerantly: missing `resources` parses
/// as empty; unknown actions map to `Unknown` and never panic.
fn parse_plan(raw: &[u8]) -> Result<PlanReport, BackendError> {
    let doc: PlanDoc = serde_json::from_slice(raw)
        .map_err(|e| BackendError::Parse(format!("plan --json: {e}")))?;
    let entries = doc
        .resources
        .into_iter()
        .map(|r| PlanEntry {
            kind: r.id.kind,
            name: r.id.name,
            current: r.current,
            desired: r.desired,
            action: Action::parse(&r.action),
            origin: r.origin,
            phase: r.phase,
            hook_phase: r.hook_phase,
            needs_sudo: r.needs_sudo,
            depends_on: r.depends_on,
            order_after: r.order_after,
        })
        .collect();
    Ok(PlanReport {
        entries,
        summary: doc.summary,
    })
}

/// Tolerant `config.<env>.toml` document: only `[bootstrap.packages]` keys matter.
#[derive(Debug, Default, serde::Deserialize)]
struct EnvDoc {
    #[serde(default)]
    bootstrap: EnvBootstrap,
}

/// Tolerant `[bootstrap]` section.
#[derive(Debug, Default, serde::Deserialize)]
struct EnvBootstrap {
    /// Package keys mapped to arbitrary values (versions or tables); values ignored.
    #[serde(default)]
    packages: HashMap<String, toml::Value>,
}

/// Local wall-clock time as `HH:MM:SS` (from `date`, so the local time zone
/// applies without a time-zone dependency); UTC when `date` is unavailable.
fn wall_clock_hms() -> String {
    if let Ok(out) = Command::new("/bin/date").arg("+%H:%M:%S").output()
        && out.status.success()
    {
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if text.len() == 8 {
            return text;
        }
    }
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
        % 86_400;
    format!(
        "{:02}:{:02}:{:02}",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    )
}

/// Every `mise bootstrap` part name in run order, for clone-only or save-only
/// invocations that must not apply any declared resource or hook.
pub(crate) const ALL_BOOTSTRAP_PARTS: &str = "settings,accounts,plugins,files,packages,ssh,services,firewall,compose,repos,dotfiles,mise-shell-activate,macos-defaults,macos-launchd-agents,macos-launchd-daemons,linux-systemd-units,user,tools,task,final-hook";

const QUERY_TIMEOUT: Duration = Duration::from_secs(300);
/// `--save-env` only writes `miserc.local.toml`; keep the UI wait short.
const SAVE_TIMEOUT: Duration = Duration::from_secs(30);

/// Run a command to completion with a deadline; kill on expiry.
fn run_with_timeout(
    cmd: &mut Command,
    timeout: Duration,
) -> Result<std::process::Output, BackendError> {
    // A status report can exceed the OS pipe capacity. Anonymous files let
    // mise finish writing both streams while the parent enforces its deadline.
    let mut stdout = tempfile::tempfile()?;
    let mut stderr = tempfile::tempfile()?;
    cmd.stdin(Stdio::null());
    #[cfg(unix)]
    {
        cmd.process_group(0);
    }
    let mut child = cmd
        .stdout(stdout.try_clone()?)
        .stderr(stderr.try_clone()?)
        .spawn()?;
    let start = std::time::Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if start.elapsed() >= timeout {
            terminate_process_group(&mut child);
            return Err(BackendError::Timeout);
        }
        std::thread::sleep(Duration::from_millis(20).min(timeout.saturating_sub(start.elapsed())));
    };
    stdout.rewind()?;
    stderr.rewind()?;
    let mut output = std::process::Output {
        status,
        stdout: Vec::new(),
        stderr: Vec::new(),
    };
    stdout.read_to_end(&mut output.stdout)?;
    stderr.read_to_end(&mut output.stderr)?;
    Ok(output)
}

/// Kill a child and its process group (Unix), then reap the direct child.
pub(crate) fn terminate_process_group(child: &mut Child) {
    #[cfg(unix)]
    {
        let _ = Command::new("/bin/kill")
            .args(["-KILL", &format!("-{}", child.id())])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Build a package row list from `mise bootstrap packages status --json`.
fn parse_packages_status(raw: &[u8]) -> Result<Vec<ResolvedPackage>, BackendError> {
    let doc: serde_json::Value = serde_json::from_slice(raw)
        .map_err(|e| BackendError::Parse(format!("packages status --json: {e}")))?;
    let Some(managers) = doc.as_object() else {
        return Err(BackendError::Parse(
            "packages status --json: top level is not an object".to_string(),
        ));
    };
    let mut rows = Vec::new();
    for (manager, body) in managers {
        let Some(body) = body.as_object() else {
            continue;
        };
        let available = body
            .get("available")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(true);
        if !available {
            continue;
        }
        let Some(packages) = body.get("packages").and_then(serde_json::Value::as_array) else {
            continue;
        };
        for package in packages {
            let Some(obj) = package.as_object() else {
                continue;
            };
            let state = obj
                .get("state")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown")
                .to_string();
            if state == "skipped" && manager == "unprefixed" {
                continue;
            }
            let desired_state = obj
                .get("desired_state")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("present");
            let Some(name) = obj
                .get("package")
                .or_else(|| obj.get("name"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
            else {
                continue;
            };
            let display_name = obj
                .get("display_name")
                .and_then(serde_json::Value::as_str)
                .filter(|display| *display != name)
                .map(str::to_string);
            rows.push(ResolvedPackage {
                manager: manager.clone(),
                name,
                state,
                absent: desired_state == "absent",
                requested_version: obj
                    .get("requested_version")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string),
                installed_version: obj
                    .get("installed_version")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string),
                display_name,
            });
        }
    }
    rows.sort_by(|a, b| {
        (a.manager.as_str(), a.name.as_str()).cmp(&(b.manager.as_str(), b.name.as_str()))
    });
    Ok(rows)
}

/// Whether the selected phases can consume declared secret inputs. Packages-only
/// work, `--only` without files/dotfiles, and skipping both never render
/// secret-backed templates.
fn apply_needs_secrets(req: &ApplyRequest) -> bool {
    if req.dry_run || req.prompt_secrets || !req.run_base {
        return false;
    }
    if !req.only_parts.is_empty() {
        return req
            .only_parts
            .iter()
            .any(|part| part == "files" || part == "dotfiles");
    }
    let files_skipped = req.skip_parts.iter().any(|part| part == "files");
    let dotfiles_skipped = req.skip_parts.iter().any(|part| part == "dotfiles");
    !(files_skipped && dotfiles_skipped)
}

/// Check `bootstrap secrets status --json` for missing inputs that would stop
/// a full bootstrap before writing anything.
fn missing_secrets(
    mise_bin: &Path,
    config_dir: &Path,
    envs: &[String],
) -> Result<Vec<(String, String)>, String> {
    let mut cmd = Command::new(mise_bin);
    cmd.arg("-C").arg(config_dir);
    for env in envs {
        cmd.arg("-E").arg(env);
    }
    cmd.args(["bootstrap", "secrets", "status", "--json"]);
    cmd.env("MISE_CEILING_PATHS", config_dir);
    cmd.env("MISE_CONFIG_DIR", config_dir);
    let out = run_with_timeout(&mut cmd, Duration::from_secs(60))
        .map_err(|e| format!("secrets status failed: {e}"))?;
    if !out.status.success() {
        let detail = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "secrets status exited {}: {}",
            out.status,
            detail.trim()
        ));
    }
    let rows: serde_json::Value =
        serde_json::from_slice(&out.stdout).map_err(|e| format!("secrets status --json: {e}"))?;
    let Some(rows) = rows.as_array() else {
        return Err("secrets status --json: expected an array".to_string());
    };
    let mut missing = Vec::new();
    for row in rows {
        let state = row
            .get("state")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        if matches!(state, "missing" | "empty" | "invalid_unicode") {
            let name = row
                .get("name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("secret")
                .to_string();
            let env = row
                .get("env")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .to_string();
            missing.push((name, env));
        }
    }
    Ok(missing)
}

impl Backend for MiseBackend {
    fn authenticate(&self) -> Result<(), BackendError> {
        eprintln!("essential-mise-console: checking administrator access for installation");
        let status = Command::new("/usr/bin/sudo")
            .arg("-v")
            .status()
            .map_err(BackendError::Spawn)?;
        if status.success() {
            Ok(())
        } else {
            Err(BackendError::Authentication(format!(
                "sudo -v exited {status}"
            )))
        }
    }

    fn plan_report(&self, envs: &[String], jobs: Option<u64>) -> Result<PlanReport, BackendError> {
        self.validate_miserc_files()?;
        let mut cmd = self.base_command(envs);
        cmd.arg("plan").arg("--json");
        if let Some(j) = jobs {
            cmd.arg("--jobs").arg(j.to_string());
        }
        if !self.config_dir.exists() {
            return Err(BackendError::Parse(format!(
                "config dir does not exist: {}",
                self.config_dir.display()
            )));
        }
        // Plan is read-only; never prompt for sudo during a query.
        cmd.arg("--unprivileged");
        let out = run_with_timeout(&mut cmd, QUERY_TIMEOUT)?;
        if !out.status.success() {
            return Err(BackendError::Parse(format!(
                "mise bootstrap plan exited {}: {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        parse_plan(&out.stdout)
    }

    fn status(&self, envs: &[String]) -> Result<StatusReport, BackendError> {
        self.validate_miserc_files()?;
        let mut cmd = self.base_command(envs);
        cmd.arg("status").arg("--json");
        let out = run_with_timeout(&mut cmd, QUERY_TIMEOUT)?;
        if !out.status.success() {
            return Err(BackendError::Parse(format!(
                "mise bootstrap status exited {}: {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        let raw = String::from_utf8_lossy(&out.stdout);
        let mut report = StatusReport::parse(&raw, wall_clock_hms())
            .map_err(|e| BackendError::Parse(e.to_string()))?;
        let mut settings = self.base_command(envs);
        settings.args(["settings", "status", "--json"]);
        let out = run_with_timeout(&mut settings, QUERY_TIMEOUT)?;
        if !out.status.success() {
            return Err(BackendError::Parse(format!(
                "mise bootstrap settings status exited {}: {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        let raw = String::from_utf8_lossy(&out.stdout);
        report = report
            .with_settings_json(&raw)
            .map_err(|e| BackendError::Parse(e.to_string()))?;
        let mut secrets = self.base_command(envs);
        secrets.args(["secrets", "status", "--json"]);
        let out = run_with_timeout(&mut secrets, QUERY_TIMEOUT)?;
        if !out.status.success() {
            return Err(BackendError::Parse(format!(
                "mise bootstrap secrets status exited {}: {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        let raw = String::from_utf8_lossy(&out.stdout);
        report = report
            .with_secrets_json(&raw)
            .map_err(|e| BackendError::Parse(e.to_string()))?;
        Ok(report)
    }

    fn resolved_packages(&self, envs: &[String]) -> Result<Vec<ResolvedPackage>, BackendError> {
        self.validate_miserc_files()?;
        let mut cmd = self.base_command(envs);
        cmd.args(["packages", "status", "--json"]);
        let out = run_with_timeout(&mut cmd, QUERY_TIMEOUT)?;
        if !out.status.success() {
            return Err(BackendError::Parse(format!(
                "mise bootstrap packages status exited {}: {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        parse_packages_status(&out.stdout)
    }

    fn save_envs(&self, envs: &[String]) -> Result<String, BackendError> {
        self.validate_miserc_files()?;
        let mut cmd = self.base_command(envs);
        cmd.args(["--save-env", "--yes", "--skip", ALL_BOOTSTRAP_PARTS]);
        let out = run_with_timeout(&mut cmd, SAVE_TIMEOUT)?;
        if !out.status.success() {
            return Err(BackendError::Parse(format!(
                "mise bootstrap --save-env exited {}: {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        Ok(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }

    fn spawn_apply(
        &self,
        req: &ApplyRequest,
        tx: ExternalSender,
    ) -> Result<ApplyHandle, BackendError> {
        self.validate_miserc_files()?;
        static LOG_SEQ: AtomicU64 = AtomicU64::new(0);
        let log_path = std::env::temp_dir().join(format!(
            "emc-apply-{}-{}.log",
            std::process::id(),
            LOG_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let log_file = std::fs::File::create(&log_path).map_err(BackendError::Spawn)?;

        let worker_req = req.clone();
        let worker_mise = self.mise_bin.clone();
        let worker_dir = self.config_dir.clone();
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let worker_flag = Arc::clone(&cancel_flag);
        let current: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));
        let worker_current = Arc::clone(&current);

        let phase1 = req.run_base.then(|| self.phase1_argv(req));
        let phase2 = self.phase2_argv(req);
        let phase3 = self.phase3_argv(req);

        let thread_name = format!("emc-apply-{}", worker_req.envs.join(","));
        let worker = std::thread::Builder::new()
            .name(thread_name)
            .spawn(move || {
                run_apply_worker(
                    worker_mise,
                    worker_dir,
                    worker_req,
                    phase1,
                    phase2,
                    phase3,
                    tx,
                    log_file,
                    worker_flag,
                    worker_current,
                )
            })
            .map_err(BackendError::Spawn)?;

        Ok(ApplyHandle {
            worker: Some(worker),
            cancel_flag,
            current,
            log_path,
        })
    }

    fn origin_map(&self, config_dir: &Path) -> Result<HashMap<ResId, Vec<String>>, BackendError> {
        let mut paths = std::fs::read_dir(config_dir)
            .map_err(BackendError::Spawn)?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(BackendError::Spawn)?
            .into_iter()
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| {
                        name.strip_prefix("config.")
                            .and_then(|name| name.strip_suffix(".toml"))
                            .is_some_and(|env| !env.is_empty())
                    })
            })
            .collect::<Vec<_>>();
        paths.sort();

        let mut map: HashMap<ResId, Vec<String>> = HashMap::new();
        for path in paths {
            let env = path
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(|name| name.strip_prefix("config."))
                .and_then(|name| name.strip_suffix(".toml"))
                .expect("filtered module config filename")
                .to_string();
            let text = std::fs::read_to_string(&path).map_err(BackendError::Spawn)?;
            let doc: EnvDoc = toml::from_str(&text)
                .map_err(|e| BackendError::Parse(format!("{}: {e}", path.display())))?;
            for key in doc.bootstrap.packages.keys() {
                let (kind, name) = match key.split_once(':') {
                    Some((k, n)) => (k.to_string(), n.to_string()),
                    None => ("unknown".to_string(), key.clone()),
                };
                let envs = map.entry(ResId { kind, name }).or_default();
                if !envs.contains(&env) {
                    envs.push(env.clone());
                }
            }
        }
        Ok(map)
    }

    fn config_dir(&self) -> &Path {
        &self.config_dir
    }

    fn mise_bin(&self) -> &Path {
        &self.mise_bin
    }

    fn phase1_argv(&self, req: &ApplyRequest) -> Vec<String> {
        let mut argv = vec!["bootstrap".to_string()];
        if !req.only_parts.is_empty() {
            // `--only` cannot be combined with `--skip`; it already leaves
            // packages out unless they are named.
            argv.push("--only".to_string());
            argv.push(req.only_parts.join(","));
        } else if !req.full_bootstrap {
            // Split flow: base first, then the selected packages (or a
            // manager) and an explicit upgrade phase.
            argv.push("--skip".to_string());
            let mut skipped = vec!["packages".to_string()];
            skipped.extend(req.skip_parts.iter().cloned());
            argv.push(skipped.join(","));
        } else if !req.skip_parts.is_empty() {
            argv.push("--skip".to_string());
            argv.push(req.skip_parts.join(","));
        }
        if req.update {
            argv.push("--update".to_string());
        }
        if req.upgrade {
            // In the split flow `--skip packages` leaves the package phase
            // out, and phase 3 upgrades the kept packages explicitly.
            argv.push("--upgrade".to_string());
        }
        if req.prompt_secrets {
            argv.push("--prompt-secrets".to_string());
        }
        if req.dry_run {
            argv.push("--dry-run".to_string());
        }
        argv.push("--yes".to_string());
        argv
    }

    fn phase2_argv(&self, req: &ApplyRequest) -> Option<Vec<String>> {
        if req.full_bootstrap {
            return None;
        }
        if !req.packages_all && req.keep.is_empty() && req.manager.is_none() {
            return None;
        }
        let mut argv = vec![
            "bootstrap".to_string(),
            "packages".to_string(),
            "apply".to_string(),
        ];
        if let Some(ref m) = req.manager {
            argv.push("--manager".to_string());
            argv.push(m.clone());
        }
        if req.update {
            argv.push("--update".to_string());
        }
        if req.dry_run {
            argv.push("--dry-run".to_string());
        }
        if !req.packages_all {
            argv.extend(req.keep.iter().cloned());
        }
        argv.push("--yes".to_string());
        Some(argv)
    }

    fn phase3_argv(&self, req: &ApplyRequest) -> Option<Vec<String>> {
        if req.full_bootstrap || !req.upgrade {
            return None;
        }
        if !req.packages_all && req.keep.is_empty() && req.manager.is_none() {
            return None;
        }
        let mut argv = vec![
            "bootstrap".to_string(),
            "packages".to_string(),
            "upgrade".to_string(),
        ];
        if let Some(ref m) = req.manager {
            argv.push("--manager".to_string());
            argv.push(m.clone());
        }
        if req.dry_run {
            argv.push("--dry-run".to_string());
        }
        if !req.packages_all {
            argv.extend(req.keep.iter().cloned());
        }
        argv.push("--yes".to_string());
        Some(argv)
    }
}

/// Worker body: noninteractive sudo validation, phase 1, phase 2, streaming + tee.
#[allow(clippy::too_many_arguments)]
fn run_apply_worker(
    mise_bin: PathBuf,
    config_dir: PathBuf,
    req: ApplyRequest,
    phase1: Option<Vec<String>>,
    phase2: Option<Vec<String>>,
    phase3: Option<Vec<String>>,
    tx: ExternalSender,
    log_file: std::fs::File,
    cancel: Arc<AtomicBool>,
    current: Arc<Mutex<Option<Child>>>,
) -> ApplyOutcome {
    use std::io::Write as _;
    let mut log = std::io::BufWriter::new(log_file);
    let mut seq: u64 = 0;
    let mut emit = |stream: Stream, text: String, log: &mut std::io::BufWriter<std::fs::File>| {
        seq += 1;
        let _ = writeln!(log, "[{stream:?}:{seq}] {text}");
        let _ = log.flush();
        tx.send(ApplyLine { seq, stream, text });
    };

    let cancelled = || cancel.load(Ordering::Relaxed);

    if req.dry_run {
        if let Some(ref p1) = phase1 {
            emit(
                Stream::System,
                format!(
                    "dry-run: {}",
                    display_argv(&mise_bin, &full_argv(&config_dir, &req, p1))
                ),
                &mut log,
            );
        }
        if let Some(ref p2) = phase2 {
            emit(
                Stream::System,
                format!(
                    "dry-run: {}",
                    display_argv(&mise_bin, &full_argv(&config_dir, &req, p2))
                ),
                &mut log,
            );
        } else if !req.full_bootstrap {
            emit(
                Stream::System,
                "dry-run: keep-list empty, phase 2 skipped".to_string(),
                &mut log,
            );
        }
        if let Some(ref p3) = phase3 {
            emit(
                Stream::System,
                format!(
                    "dry-run: {}",
                    display_argv(&mise_bin, &full_argv(&config_dir, &req, p3))
                ),
                &mut log,
            );
        }
        return ApplyOutcome::Success;
    }

    if apply_needs_secrets(&req) {
        match missing_secrets(&mise_bin, &config_dir, &req.envs) {
            Ok(missing) if !missing.is_empty() => {
                let list = missing
                    .iter()
                    .map(|(name, env)| {
                        if env.is_empty() {
                            name.clone()
                        } else {
                            format!("{name} ({env})")
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                let detail = format!(
                    "Missing bootstrap secret inputs: {list}. Export them in the environment, or run `mise{} bootstrap --prompt-secrets --yes` in a terminal and then apply again.",
                    if req.envs.is_empty() {
                        String::new()
                    } else {
                        format!(" -E {}", req.envs.join(","))
                    }
                );
                emit(Stream::Stderr, detail.clone(), &mut log);
                return ApplyOutcome::Failed {
                    code: Some(1),
                    detail,
                    phase: ApplyPhase::Base,
                };
            }
            Ok(_) => {}
            Err(reason) => {
                let detail = format!(
                    "Secret preflight failed: {reason}. Fix the mise secrets query or rerun with `mise{} bootstrap --prompt-secrets --yes` in a terminal, then apply again.",
                    if req.envs.is_empty() {
                        String::new()
                    } else {
                        format!(" -E {}", req.envs.join(","))
                    }
                );
                emit(Stream::Stderr, detail.clone(), &mut log);
                return ApplyOutcome::Failed {
                    code: Some(1),
                    detail,
                    phase: ApplyPhase::Base,
                };
            }
        }
    }
    emit(
        Stream::System,
        "checking administrator access".to_string(),
        &mut log,
    );
    let sudo_check = Command::new("/usr/bin/sudo")
        .args(["-n", "-v"])
        .stdin(Stdio::inherit())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output();
    match sudo_check {
        Ok(output) if output.status.success() => {}
        Ok(output) => {
            let detail = String::from_utf8_lossy(&output.stderr).trim().to_string();
            emit(
                Stream::System,
                format!(
                    "administrator access expired; choose Try again to approve the terminal prompt{}",
                    if detail.is_empty() {
                        String::new()
                    } else {
                        format!(" ({detail})")
                    }
                ),
                &mut log,
            );
            return ApplyOutcome::Failed {
                code: output.status.code(),
                detail: if detail.is_empty() {
                    "Administrator access expired. Choose Try again to authenticate.".to_string()
                } else {
                    detail
                },
                phase: ApplyPhase::Base,
            };
        }
        Err(e) => {
            emit(
                Stream::System,
                format!("cannot check administrator access: {e}"),
                &mut log,
            );
            return ApplyOutcome::Failed {
                code: None,
                detail: format!("cannot check administrator access: {e}"),
                phase: ApplyPhase::Base,
            };
        }
    }
    emit(
        Stream::System,
        "administrator access confirmed".to_string(),
        &mut log,
    );
    let _keepalive = match SudoKeepalive::start() {
        Ok(keepalive) => keepalive,
        Err(e) => {
            emit(
                Stream::System,
                format!("cannot keep administrator access active: {e}"),
                &mut log,
            );
            return ApplyOutcome::Failed {
                code: None,
                detail: format!("cannot keep administrator access active: {e}"),
                phase: ApplyPhase::Base,
            };
        }
    };
    if phase2.is_none() && !req.full_bootstrap {
        emit(
            Stream::System,
            "keep-list empty, phase 2 skipped (bare `packages apply` means all)".to_string(),
            &mut log,
        );
    }
    let mut phases: Vec<(ApplyPhase, &str, Vec<String>)> = Vec::new();
    if let Some(ref p1) = phase1 {
        phases.push((
            ApplyPhase::Base,
            "phase 1: base",
            full_argv(&config_dir, &req, p1),
        ));
    }
    if let Some(ref p2) = phase2 {
        phases.push((
            ApplyPhase::Packages,
            "phase 2: packages",
            full_argv(&config_dir, &req, p2),
        ));
    }
    if let Some(ref p3) = phase3 {
        phases.push((
            ApplyPhase::Packages,
            "phase 3: upgrade",
            full_argv(&config_dir, &req, p3),
        ));
    }
    run_phases(
        &mise_bin,
        &config_dir,
        phases,
        &mut emit,
        &mut log,
        &cancelled,
        &current,
    )
}

struct SudoKeepalive {
    stop: std::sync::mpsc::Sender<()>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl SudoKeepalive {
    fn start() -> std::io::Result<Self> {
        let (stop, receiver) = std::sync::mpsc::channel();
        let worker = std::thread::Builder::new()
            .name("emc-sudo-keepalive".to_string())
            .spawn(move || {
                while receiver.recv_timeout(Duration::from_secs(30))
                    == Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                {
                    // Keep sudo's parent and terminal identical to the initial validation.
                    let valid = Command::new("/usr/bin/sudo")
                        .args(["-n", "-v"])
                        .stdin(Stdio::inherit())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status()
                        .is_ok_and(|status| status.success());
                    if !valid {
                        break;
                    }
                }
            })?;
        Ok(Self {
            stop,
            worker: Some(worker),
        })
    }
}

impl Drop for SudoKeepalive {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Keep a diagnostic from this phase even if its stderr ends with progress
/// output or with mise's version and verbosity notices.
#[derive(Default)]
struct PhaseDiagnostic {
    errors: Vec<String>,
    stderr: Vec<String>,
}

impl PhaseDiagnostic {
    fn observe(&mut self, stream: Stream, text: &str) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        let candidate = if let Some(message) = text.strip_prefix("mise ERROR ") {
            if message.starts_with("Version:") || message.starts_with("Run with --verbose") {
                return;
            }
            Some(message.to_string())
        } else if text.starts_with("error:") || text.starts_with("fatal:") {
            Some(text.to_string())
        } else {
            None
        };
        if let Some(message) = candidate {
            if self.errors.last().map(String::as_str) != Some(message.as_str()) {
                self.errors.push(message);
            }
        } else if stream == Stream::Stderr && self.stderr.last().map(String::as_str) != Some(text) {
            self.stderr.push(text.to_string());
        }
    }

    fn into_detail(self) -> String {
        let mut detail = if self.errors.is_empty() {
            // Keep the tail of stderr if mise printed no structured error.
            self.stderr
                .into_iter()
                .rev()
                .take(8)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            self.errors.join("\n")
        };
        let lower = detail.to_ascii_lowercase();
        if lower.contains("billing problem")
            || lower.contains("app store")
            || lower.contains("apple account")
            || lower.contains("mas install")
        {
            detail.push_str(
                "\nNext: sign in to the App Store, fix the Apple Account billing or sign-in issue, then Try again or Review packages.",
            );
        } else if lower.contains("operation not permitted")
            || lower.contains("sandboxed")
            || lower.contains("com.apple.siri")
            || lower.contains("full disk access")
        {
            detail.push_str(
                "\nNext: grant Full Disk Access or the requested macOS permission to the terminal app, then Try again.",
            );
        }
        detail
    }
}

/// Run phase 1 then phase 2, streaming all lines to the UI and the log.
fn run_phases(
    mise_bin: &Path,
    config_dir: &Path,
    phases: Vec<(ApplyPhase, &str, Vec<String>)>,
    emit: &mut impl FnMut(Stream, String, &mut std::io::BufWriter<std::fs::File>),
    log: &mut std::io::BufWriter<std::fs::File>,
    cancelled: &impl Fn() -> bool,
    current: &Arc<Mutex<Option<Child>>>,
) -> ApplyOutcome {
    for (phase, label, argv) in phases {
        emit(Stream::System, format!("{label}: {}", argv.join(" ")), log);
        if cancelled() {
            return ApplyOutcome::Cancelled;
        }
        let mut diagnostic = PhaseDiagnostic::default();
        let mut in_packages = false;
        let mut send = |stream: Stream,
                        text: String,
                        log: &mut std::io::BufWriter<std::fs::File>| {
            let trimmed = text.trim();
            if trimmed == "mise bootstrap: system packages" || trimmed == "mise bootstrap: packages"
            {
                in_packages = true;
                emit(
                    Stream::System,
                    "phase 2: packages: mise bootstrap packages phase".to_string(),
                    log,
                );
                return;
            }
            if trimmed.starts_with("mise bootstrap: ") && !trimmed.contains("packages") {
                in_packages = false;
            }
            diagnostic.observe(stream, &text);
            emit(stream, text, log);
        };
        match stream_child(mise_bin, &argv, config_dir, &mut send, log, current, true) {
            Ok(Some(code)) => {
                if cancelled() {
                    return ApplyOutcome::Cancelled;
                }
                let failure_phase = if phase == ApplyPhase::Base && in_packages {
                    ApplyPhase::Packages
                } else {
                    phase
                };
                return ApplyOutcome::Failed {
                    code: Some(code),
                    detail: diagnostic.into_detail(),
                    phase: failure_phase,
                };
            }
            Ok(None) => {}
            Err(detail) => {
                emit(Stream::Stderr, detail.clone(), log);
                return ApplyOutcome::Failed {
                    code: None,
                    detail,
                    phase,
                };
            }
        }
        if cancelled() {
            return ApplyOutcome::Cancelled;
        }
    }
    ApplyOutcome::Success
}

/// Prefix `-C <dir> -E <envs>` to a phase argv for display and execution.
fn full_argv(config_dir: &Path, req: &ApplyRequest, phase: &[String]) -> Vec<String> {
    let mut argv = vec!["-C".to_string(), config_dir.display().to_string()];
    for env in &req.envs {
        argv.push("-E".to_string());
        argv.push(env.clone());
    }
    argv.extend(phase.iter().cloned());
    argv
}

fn display_argv(mise_bin: &Path, argv: &[String]) -> String {
    let dir = argv.get(1).map(String::as_str).unwrap_or("");
    let mut parts = vec![
        format!("MISE_CONFIG_DIR={dir}"),
        mise_bin.display().to_string(),
    ];
    parts.extend(argv.iter().cloned());
    parts.join(" ")
}

/// Spawn one child, stream stdout/stderr lines with sequence numbers, wait.
/// Returns `Ok(Some(code))` on nonzero exit, `Ok(None)` on success,
/// `Err(tail)` when the child could not be spawned or waited on.
///
/// Shared worker pattern: `mise` apply phases (backend) and `setup` stages
/// (cli) both stream through here. `program`/`args` are spawned verbatim;
/// `ceiling` sets `MISE_CEILING_PATHS` (harmless for non-mise children).
///
/// `emc_apply` sets `EMC_APPLY=1` on this child only. Apply passes true so a
/// config hook prints a checkpoint sentinel instead of reading the terminal.
/// Setup passes false. The parent process is left unchanged.
pub(crate) fn stream_child(
    program: &Path,
    args: &[String],
    ceiling: &Path,
    emit: &mut impl FnMut(Stream, String, &mut std::io::BufWriter<std::fs::File>),
    log: &mut std::io::BufWriter<std::fs::File>,
    current: &Arc<Mutex<Option<Child>>>,
    emc_apply: bool,
) -> Result<Option<i32>, String> {
    let mut command = Command::new(program);
    command
        .args(args)
        .env("MISE_CEILING_PATHS", ceiling)
        .env("MISE_CONFIG_DIR", ceiling)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        command.process_group(0);
    }
    apply_child_path(&mut command);
    if emc_apply {
        command.env("EMC_APPLY", "1");
        if !args.iter().any(|arg| arg == "--prompt-secrets") {
            // Never hand mise the raw TUI terminal; a package manager waiting
            // on input (e.g. App Store/mas) would otherwise freeze the console.
            command.stdin(Stdio::null());
        }
    }
    let mut child = command
        .spawn()
        .map_err(|e| format!("failed to spawn mise: {e}"))?;

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let (lines_tx, lines_rx) = std::sync::mpsc::channel::<(Stream, String)>();
    let mut pipes: Vec<(Stream, Box<dyn std::io::Read + Send>)> = Vec::new();
    if let Some(pipe) = stdout {
        pipes.push((Stream::Stdout, Box::new(pipe)));
    }
    if let Some(pipe) = stderr {
        pipes.push((Stream::Stderr, Box::new(pipe)));
    }
    for (stream, pipe) in pipes {
        let lines_tx = lines_tx.clone();
        std::thread::Builder::new()
            .name(format!("emc-apply-reader-{stream:?}"))
            .spawn(move || {
                for line in BufReader::new(pipe).lines() {
                    match line {
                        Ok(text) => {
                            if lines_tx.send((stream, text)).is_err() {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
            })
            .map_err(|e| format!("failed to spawn log reader: {e}"))?;
    }
    drop(lines_tx);
    {
        let mut slot = current.lock().expect("apply child slot poisoned");
        *slot = Some(child);
    }

    let stall_limit = std::env::var("EMC_APPLY_STALL_TIMEOUT_SECS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .map_or(Duration::from_secs(1200), Duration::from_secs);
    let mut status: Option<std::process::ExitStatus> = None;
    let mut last_output = std::time::Instant::now();
    loop {
        while let Ok((stream, text)) = lines_rx.try_recv() {
            last_output = std::time::Instant::now();
            emit(stream, text, log);
        }
        if status.is_none() {
            let wait = {
                let mut slot = current.lock().expect("apply child slot poisoned");
                match slot.as_mut() {
                    Some(child) => child
                        .try_wait()
                        .map_err(|e| format!("failed to wait on mise: {e}"))?,
                    None => None,
                }
            };
            if let Some(done) = wait {
                status = Some(done);
            }
        }
        if let Some(done) = status {
            // Drain what is already buffered, then stop waiting on readers:
            // a background grandchild that inherited the pipes must not keep
            // the console waiting after mise itself exited.
            let deadline = std::time::Instant::now() + Duration::from_millis(250);
            while std::time::Instant::now() < deadline {
                match lines_rx.recv_timeout(Duration::from_millis(20)) {
                    Ok((stream, text)) => emit(stream, text, log),
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                }
            }
            let _ = current.lock().map(|mut slot| slot.take());
            return if done.success() {
                Ok(None)
            } else {
                Ok(done.code())
            };
        }
        if last_output.elapsed() >= stall_limit {
            if let Ok(mut slot) = current.lock()
                && let Some(mut child) = slot.take()
            {
                terminate_process_group(&mut child);
            }
            return Err(format!(
                "mise produced no output for {} minutes and was stopped. If mise was waiting for the App Store/mas sign-in or billing, sign in to the App Store and check the payment method, then choose Try again or Review packages.",
                stall_limit.as_secs() / 60
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Handle owning a running apply: join it or cancel it.
///
/// Cancellation sets the flag and kills the running child; the worker then
/// kills the sudo keepalive and reports [`ApplyOutcome::Cancelled`].
pub struct ApplyHandle {
    worker: Option<std::thread::JoinHandle<ApplyOutcome>>,
    cancel_flag: Arc<AtomicBool>,
    current: Arc<Mutex<Option<Child>>>,
    log_path: PathBuf,
}

impl ApplyHandle {
    /// True when the worker thread finished (join will not block).
    pub fn is_finished(&self) -> bool {
        self.worker.as_ref().is_some_and(|w| w.is_finished())
    }

    /// Cancel the apply: kill the running child; the worker cleans up.
    pub fn cancel(&mut self) -> ApplyOutcome {
        self.cancel_flag.store(true, Ordering::Relaxed);
        if let Ok(slot) = self.current.lock()
            && let Some(child) = slot.as_ref()
        {
            #[cfg(unix)]
            {
                let _ = Command::new("/bin/kill")
                    .args(["-KILL", &format!("-{}", child.id())])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
            let _ = Command::new("/bin/kill")
                .args(["-KILL", &child.id().to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        ApplyOutcome::Cancelled
    }

    /// Wait for the worker and return its outcome.
    pub fn join(mut self) -> ApplyOutcome {
        match self.worker.take() {
            Some(worker) => worker.join().unwrap_or(ApplyOutcome::Failed {
                code: None,
                detail: "apply worker panicked".to_string(),
                phase: ApplyPhase::Base,
            }),
            None => ApplyOutcome::Cancelled,
        }
    }

    /// Path of the temp file holding the FULL apply log.
    pub fn log_path(&self) -> &Path {
        &self.log_path
    }
}

/// Deterministic backend over the T2.2 fixtures (unit + screenshot tests).
pub mod mock;

#[cfg(test)]
mod tests;
