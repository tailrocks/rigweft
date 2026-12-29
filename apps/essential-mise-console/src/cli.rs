//! Clap command tree for `essential-mise-console`, verbatim from
//! `implementation-spec.md` §2.
//!
//! Behavior lands in later tasks (T3.2 implements `plan --json` and
//! `apply --dry-run` with golden tests; T3.4 `setup`; T4 `tui`). This module
//! owns the parseable tree, the exit-code contract, config-dir resolution
//! (L6), and the stock `exec` hint. `-E` and `-y` are global (repeatable and
//! visible on every subcommand); `--manager` on `packages` is console-side
//! filtering via `origin_map` (`packages status` has no `-m`).

use std::path::{Path, PathBuf};

use super::backend::{Action, ApplyLine, ApplyOutcome, ApplyPhase, ApplyRequest, Backend};

/// Exit 0: ok. For the console: nothing differs, or you left before any work.
pub const EXIT_OK: u8 = 0;
/// Exit 1: a part failed (or usage error). For the console: the apply stopped,
/// the check failed, or you pressed Ctrl+C.
pub const EXIT_ERROR: u8 = 1;
/// Exit 3: partial apply (phase 1 ok, phase 2 failed). 2 is taken by plan
/// would-change, so partial apply must not reuse it. For the console: changes
/// are still pending when you leave, or a config checkpoint is not exactly
/// satisfied. The mise child has already exited 0 in that last case.
pub const EXIT_PARTIAL: u8 = 3;

/// `essential-mise-console`: module multi-select, package checklist,
/// two-phase apply, and verify over stock `mise bootstrap`.
#[derive(Debug, Clone, clap::Parser)]
#[command(
    name = "essential-mise-console",
    version,
    after_help = "Exit codes: 0 done (nothing differs, or you left before any work), 3 changes are still pending, 1 error, stopped apply or cancel."
)]
pub struct Cli {
    /// Use this `mise` binary instead of `mise` on `PATH`.
    #[arg(long, global = true, value_name = "PATH")]
    pub mise: Option<PathBuf>,

    /// Config dir; else `$MISE_CONFIG_DIR`, else `~/.config/mise` (L6).
    #[arg(long, global = true, value_name = "DIR")]
    pub config_dir: Option<PathBuf>,

    /// Load these environments (repeatable or comma-separated, stock form).
    #[arg(short = 'E', long = "env", global = true, value_name = "ENV")]
    pub env: Vec<String>,

    /// Skip confirmation prompts.
    #[arg(short = 'y', long = "yes", global = true)]
    pub yes: bool,

    /// Increase verbosity (repeatable).
    #[arg(short = 'v', global = true, action = clap::ArgAction::Count, conflicts_with = "quiet")]
    pub verbose: u8,

    /// Silence non-essential output.
    #[arg(short = 'q', long = "quiet", global = true)]
    pub quiet: bool,

    /// Subcommand; omitted means the TUI modules screen on a tty, and a
    /// fail-closed error when piped.
    #[command(subcommand)]
    pub command: Option<Commands>,
}

/// All ten subcommands.
#[derive(Debug, Clone, clap::Subcommand)]
pub enum Commands {
    /// List environments with descriptions.
    Modules {
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
        /// Substring filter over names and descriptions.
        query: Option<String>,
    },
    /// Checklist data: packages with console-side `declared_by` origins.
    Packages {
        /// Only show packages from this manager (console-side filter).
        #[arg(long, value_name = "M")]
        manager: Option<String>,
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show what applying would change.
    Plan {
        /// Emit machine-readable JSON.
        #[arg(short = 'J', long = "json")]
        json: bool,
        /// Exit 0 clean, 2 would-change, 1 error-or-unknown.
        #[arg(long)]
        detailed_exitcode: bool,
        /// How many jobs to run in parallel.
        #[arg(short = 'j', long = "jobs", value_name = "JOBS")]
        jobs: Option<u64>,
    },
    /// Apply configuration and packages. Without PKG or `--manager`, runs one
    /// `mise bootstrap` (all packages unless `--only`/`--skip` narrows the
    /// parts, with upgrades unless disabled). With PKG or `--manager`, runs
    /// the base parts and then `bootstrap packages apply` separately.
    Apply {
        /// Skip these parts in phase 1 (comma-separated).
        #[arg(long, value_delimiter = ',', conflicts_with = "only_parts")]
        skip: Vec<String>,
        /// Run only these parts in phase 1 (comma-separated).
        #[arg(long = "only", value_delimiter = ',', value_name = "PART")]
        only_parts: Vec<String>,
        /// Only apply packages for this manager (phase-2 passthrough).
        #[arg(short = 'm', long = "manager", value_name = "M")]
        manager: Option<String>,
        /// Kept packages as `manager:package`. With none and no `--manager`,
        /// the whole bootstrap runs in one call (all packages unless
        /// `--only`/`--skip` narrows the parts); with packages or a manager,
        /// the base parts and `bootstrap packages apply` run separately.
        #[arg(value_name = "PKG")]
        packages: Vec<String>,
        /// Refresh package manager metadata and update repositories (off unless passed).
        #[arg(long, action = clap::ArgAction::SetTrue)]
        update: bool,
        /// Do not refresh package manager metadata or repositories (default).
        #[arg(long = "no-update", conflicts_with = "update")]
        no_update: bool,
        /// Upgrade installed packages and tools as well (default on).
        #[arg(long, action = clap::ArgAction::SetTrue)]
        upgrade: bool,
        /// Do not upgrade installed packages and tools.
        #[arg(long = "no-upgrade", conflicts_with = "upgrade")]
        no_upgrade: bool,
        /// Preview only; never spawns a child.
        #[arg(short = 'n', long = "dry-run")]
        dry_run: bool,
        /// Ask mise to prompt for missing bootstrap secret inputs.
        #[arg(long = "prompt-secrets")]
        prompt_secrets: bool,
    },
    /// Show current state.
    Status {
        /// Emit machine-readable JSON.
        #[arg(short = 'J', long = "json")]
        json: bool,
        /// Exit 1 on drift (all parts still listed).
        #[arg(long)]
        missing: bool,
    },
    /// Re-run `status --json` plus `plan` per env; prints the stock
    /// `foundation doctor` hint.
    Verify {
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Stages 1–6 orchestration: CLT, Homebrew, mise, repository access,
    /// config adoption, base modules.
    Setup {
        /// Print the staged plan; spawn nothing.
        #[arg(long)]
        dry_run: bool,
        /// Config repository: OWNER/REPO, an HTTPS or SSH URL, or a file://
        /// URL. Falls back to `$ESSENTIAL_MISE_CONFIG`. Required only when
        /// the config dir is missing or empty.
        #[arg(long, value_name = "SOURCE")]
        config: Option<String>,
    },
    /// Check a config repository against the `#:` header contract.
    Lint,
    /// Open the interactive console at an optional screen.
    Tui {
        /// Screen to open on.
        screen: Option<TuiScreen>,
    },
    /// Check Google Mail and Calendar, or open the accounts pane.
    GoogleAccounts {
        /// `check`, `guide`, or `open`.
        #[command(subcommand)]
        command: GoogleAccountsCommand,
    },
}

/// `google-accounts` actions.
#[derive(Debug, Clone, clap::Subcommand)]
pub enum GoogleAccountsCommand {
    /// Read the Accounts database and print what is missing. Exits 0 either way.
    Check {
        /// Print the full report as JSON instead of sentences.
        #[arg(long)]
        json: bool,
        /// Comma-separated email addresses.
        #[arg(long)]
        accounts: Option<String>,
        /// Accounts database. Defaults to ~/Library/Accounts/Accounts4.sqlite.
        #[arg(long)]
        db: Option<PathBuf>,
    },
    /// Wait on the terminal until Mail and Calendar are on, or until you skip.
    Guide {
        /// Comma-separated email addresses.
        #[arg(long)]
        accounts: Option<String>,
        /// Accounts database. Defaults to ~/Library/Accounts/Accounts4.sqlite.
        #[arg(long)]
        db: Option<PathBuf>,
    },
    /// Open the Internet Accounts pane in System Settings.
    Open,
}

/// TUI screens, in journey order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum TuiScreen {
    /// Module multi-select.
    Modules,
    /// Per-package checklist.
    Packages,
    /// Live two-phase apply.
    Apply,
    /// Verify screen.
    Result,
}

/// Resolve the config dir per L6: `--config-dir`, else `$MISE_CONFIG_DIR`,
/// else `~/.config/mise`.
pub fn resolve_config_dir(flag: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(dir) = flag {
        return Ok(dir.to_path_buf());
    }
    if let Ok(dir) = std::env::var("MISE_CONFIG_DIR")
        && !dir.is_empty()
    {
        return Ok(PathBuf::from(dir));
    }
    let home = std::env::var("HOME")
        .map_err(|_| "HOME is not set; pass --config-dir or set MISE_CONFIG_DIR".to_string())?;
    if home.is_empty() {
        return Err("HOME is empty; pass --config-dir or set MISE_CONFIG_DIR".to_string());
    }
    Ok(PathBuf::from(home).join(".config/mise"))
}

/// Flatten stock `-E` forms: repeated flags and comma-separated lists.
pub fn resolve_envs(flags: &[String]) -> Vec<String> {
    flags
        .iter()
        .flat_map(|f| f.split(','))
        .filter(|e| !e.is_empty())
        .map(|e| e.to_string())
        .collect()
}

/// Stock `exec` hint printed wherever the console declines to run a command
/// itself (`exec` stays out of the console).
pub fn exec_hint(envs: &[String]) -> String {
    if envs.is_empty() {
        "mise exec -- <command>".to_string()
    } else {
        format!("mise -E {} exec -- <command>", envs.join(","))
    }
}

/// Dispatch a parsed CLI against a backend, writing envelopes and logs to
/// `out` and human notes to stderr. Returns the process exit code.
pub fn run(backend: std::sync::Arc<dyn Backend>, cli: &Cli, out: &mut dyn std::io::Write) -> u8 {
    match &cli.command {
        None => run_tui(backend, cli, None, out),
        Some(Commands::Modules { json, query }) => run_modules(cli, *json, query.as_deref(), out),
        Some(Commands::Packages { manager, json }) => {
            run_packages(&backend, cli, manager.as_deref(), *json, out)
        }
        Some(Commands::Plan {
            json,
            detailed_exitcode,
            jobs,
        }) => run_plan(&backend, cli, *json, *detailed_exitcode, *jobs, out),
        Some(Commands::Apply {
            skip,
            only_parts,
            manager,
            packages,
            update,
            no_update,
            upgrade,
            no_upgrade,
            dry_run,
            prompt_secrets,
        }) => run_apply(
            &backend,
            cli,
            skip,
            only_parts,
            manager.as_deref(),
            packages,
            *update && !*no_update,
            *upgrade || !*no_upgrade,
            *dry_run,
            *prompt_secrets,
            out,
        ),
        Some(Commands::Status { json, missing }) => run_status(&backend, cli, *json, *missing, out),
        Some(Commands::Verify { json }) => run_verify(&backend, cli, *json, out),
        Some(Commands::Lint) => run_lint(cli, out),
        Some(Commands::Setup { dry_run, config }) => {
            let code = crate::setup::run_setup(cli, config.as_deref(), *dry_run, out);
            if *dry_run || code != EXIT_OK {
                code
            } else {
                run_tui(backend, cli, None, out)
            }
        }
        Some(Commands::Tui { screen }) => run_tui(backend, cli, *screen, out),
        Some(Commands::GoogleAccounts { command }) => run_google_accounts(command, out),
    }
}

fn run_google_accounts(command: &GoogleAccountsCommand, out: &mut dyn std::io::Write) -> u8 {
    use crate::google_accounts;
    match command {
        GoogleAccountsCommand::Check { json, accounts, db } => {
            let Some(accounts) = accounts_arg(accounts) else {
                return EXIT_ERROR;
            };
            let path = db.clone().unwrap_or_else(google_accounts::default_db_path);
            let report = google_accounts::check(&path, &accounts);
            if !json {
                for line in google_accounts::report_lines(&report) {
                    let _ = writeln!(out, "{line}");
                }
                return EXIT_OK;
            }
            match serde_json::to_string(&report) {
                Ok(json) => {
                    let _ = writeln!(out, "{json}");
                    EXIT_OK
                }
                Err(err) => {
                    eprintln!("google-accounts: {err}");
                    EXIT_ERROR
                }
            }
        }
        GoogleAccountsCommand::Guide { accounts, db } => {
            let Some(accounts) = accounts_arg(accounts) else {
                return EXIT_ERROR;
            };
            let path = db.clone().unwrap_or_else(google_accounts::default_db_path);
            google_accounts::guide_from_tty(&path, &accounts)
        }
        GoogleAccountsCommand::Open => match google_accounts::open_accounts_pane() {
            Ok(()) => EXIT_OK,
            Err(err) => {
                eprintln!("{err}");
                EXIT_ERROR
            }
        },
    }
}

fn accounts_arg(accounts: &Option<String>) -> Option<Vec<String>> {
    let Some(value) = accounts else {
        eprintln!("google-accounts: --accounts needs a list");
        return None;
    };
    match crate::google_accounts::parse_accounts(value) {
        Ok(accounts) => Some(accounts),
        Err(err) => {
            eprintln!("{err}");
            None
        }
    }
}

/// `lint`: one line per problem on stdout; exit 0 when the config repository
/// is valid, 1 otherwise.
fn run_lint(cli: &Cli, out: &mut dyn std::io::Write) -> u8 {
    let config_dir = match resolve_config_dir(cli.config_dir.as_deref()) {
        Ok(dir) => dir,
        Err(error) => {
            eprintln!("essential-mise-console: {error}");
            return EXIT_ERROR;
        }
    };
    let problems = crate::lint::lint(&config_dir);
    for problem in &problems {
        let _ = writeln!(out, "{problem}");
    }
    if problems.is_empty() {
        let _ = writeln!(out, "lint: {} is valid", config_dir.display());
        EXIT_OK
    } else {
        EXIT_ERROR
    }
}

fn run_modules(cli: &Cli, json: bool, query: Option<&str>, out: &mut dyn std::io::Write) -> u8 {
    let config_dir = match resolve_config_dir(cli.config_dir.as_deref()) {
        Ok(dir) => dir,
        Err(error) => {
            eprintln!("essential-mise-console: {error}");
            return EXIT_ERROR;
        }
    };
    let manifest = match crate::metadata::Manifest::load(&config_dir) {
        Ok(manifest) => manifest,
        Err(error) => {
            eprintln!("essential-mise-console: modules failed: {error}");
            return EXIT_ERROR;
        }
    };
    let needle = query.map(str::to_ascii_lowercase);
    let modules: Vec<&crate::metadata::Module> = manifest
        .modules
        .iter()
        .filter(|module| {
            needle.as_ref().is_none_or(|needle| {
                module.name.to_ascii_lowercase().contains(needle)
                    || module.description.to_ascii_lowercase().contains(needle)
            })
        })
        .collect();
    if json {
        let rows: Vec<serde_json::Value> = modules
            .iter()
            .map(|module| {
                serde_json::json!({
                    "name": module.name,
                    "description": module.description,
                })
            })
            .collect();
        let _ = writeln!(
            out,
            "{}",
            serde_json::to_string_pretty(&rows).expect("modules serialize")
        );
    } else {
        for module in &modules {
            let _ = writeln!(out, "{}\t{}", module.name, module.description);
        }
    }
    EXIT_OK
}

fn run_packages(
    backend: &std::sync::Arc<dyn Backend>,
    cli: &Cli,
    manager: Option<&str>,
    json: bool,
    out: &mut dyn std::io::Write,
) -> u8 {
    let envs = resolve_envs(&cli.env);
    let resolved = match backend.resolved_packages(&envs) {
        Ok(resolved) => resolved,
        Err(e) => {
            eprintln!("essential-mise-console: packages failed: {e}");
            return EXIT_ERROR;
        }
    };
    let config_dir = match resolve_config_dir(cli.config_dir.as_deref()) {
        Ok(dir) => dir,
        Err(error) => {
            eprintln!("essential-mise-console: {error}");
            return EXIT_ERROR;
        }
    };
    let origins = backend.origin_map(&config_dir).unwrap_or_default();
    let mut rows: Vec<serde_json::Value> = Vec::new();
    for package in resolved {
        if let Some(filter) = manager
            && package.manager != filter
        {
            continue;
        }
        let mut declared_by: Vec<String> = origins
            .iter()
            .filter(|(id, _)| id.kind == package.manager && id.name == package.name)
            .flat_map(|(_, envs)| envs.iter().cloned())
            .collect();
        if declared_by.is_empty() {
            declared_by = origins
                .iter()
                .filter(|(id, _)| id.kind == "unknown" && id.name == package.name)
                .flat_map(|(_, envs)| envs.iter().cloned())
                .collect();
        }
        declared_by.sort();
        declared_by.dedup();
        if json {
            rows.push(serde_json::json!({
                "manager": package.manager,
                "name": package.name,
                "spec": package.spec(),
                "state": package.state,
                "absent": package.absent,
                "requested_version": package.requested_version,
                "installed_version": package.installed_version,
                "display_name": package.display_name,
                "declared_by": declared_by,
            }));
        } else {
            let version = package
                .installed_version
                .as_deref()
                .map(|v| format!(" ({v})"))
                .unwrap_or_default();
            let declared = if declared_by.is_empty() {
                String::new()
            } else {
                format!(" [{}]", declared_by.join(", "))
            };
            let _ = writeln!(
                out,
                "{} {}{} {}{}",
                package.manager, package.name, version, package.state, declared
            );
        }
    }
    if json {
        let _ = writeln!(
            out,
            "{}",
            serde_json::to_string_pretty(&rows).expect("packages serialize")
        );
    }
    EXIT_OK
}

fn status_json(report: &crate::status::StatusReport) -> serde_json::Value {
    let areas: Vec<serde_json::Value> = report
        .areas
        .iter()
        .map(|area| {
            let entries: Vec<serde_json::Value> = area
                .entries
                .iter()
                .map(|entry| {
                    serde_json::json!({
                        "item": entry.item,
                        "spec": entry.spec,
                        "now": entry.now,
                        "wanted": entry.wanted,
                        "skipped": entry.skipped,
                        "verdict": match entry.verdict {
                            crate::status::Verdict::Satisfied => "satisfied",
                            crate::status::Verdict::Differs => "differs",
                            crate::status::Verdict::Unrecognized => "unrecognized",
                        },
                    })
                })
                .collect();
            serde_json::json!({
                "key": area.key.status_key(),
                "label": area.key.label(),
                "health": match area.health() {
                    crate::status::Health::UpToDate => "up_to_date",
                    crate::status::Health::NeedsChanges => "needs_changes",
                    crate::status::Health::Unknown => "unknown",
                    crate::status::Health::Skipped => "skipped",
                },
                "entries": entries,
            })
        })
        .collect();
    serde_json::json!({
        "checked_at": report.checked_at,
        "areas": areas,
    })
}

fn run_status(
    backend: &std::sync::Arc<dyn Backend>,
    cli: &Cli,
    json: bool,
    missing: bool,
    out: &mut dyn std::io::Write,
) -> u8 {
    let envs = resolve_envs(&cli.env);
    let report = match backend.status(&envs) {
        Ok(report) => report,
        Err(e) => {
            eprintln!("essential-mise-console: status failed: {e}");
            return EXIT_ERROR;
        }
    };
    if json {
        let _ = writeln!(
            out,
            "{}",
            serde_json::to_string_pretty(&status_json(&report)).expect("status serializes")
        );
    } else {
        write_status_report(&report, out);
    }
    if missing && !report.needs_changes().is_empty() {
        EXIT_ERROR
    } else {
        EXIT_OK
    }
}

fn run_verify(
    backend: &std::sync::Arc<dyn Backend>,
    cli: &Cli,
    json: bool,
    out: &mut dyn std::io::Write,
) -> u8 {
    let envs = resolve_envs(&cli.env);
    let report = match backend.status(&envs) {
        Ok(report) => report,
        Err(e) => {
            eprintln!("essential-mise-console: verify failed: {e}");
            return EXIT_ERROR;
        }
    };
    let plan = match backend.plan_report(&envs, None) {
        Ok(plan) => plan,
        Err(e) => {
            eprintln!("essential-mise-console: verify failed: {e}");
            return EXIT_ERROR;
        }
    };
    if json {
        let resources: Vec<serde_json::Value> = plan
            .entries
            .iter()
            .map(|entry| {
                serde_json::json!({
                    "kind": entry.kind,
                    "name": entry.name,
                    "current": entry.current,
                    "desired": entry.desired,
                    "action": entry.action.as_str(),
                })
            })
            .collect();
        let doc = serde_json::json!({
            "envs": envs,
            "status": status_json(&report),
            "plan": {"resources": resources},
        });
        let _ = writeln!(
            out,
            "{}",
            serde_json::to_string_pretty(&doc).expect("verify serializes")
        );
    } else {
        write_status_report(&report, out);
        eprintln!(
            "hint: run `{}` to check the login shell",
            verify_hint(&envs)
        );
    }
    let healthy = report.needs_changes().is_empty()
        && report.areas.iter().all(|area| {
            area.health() != crate::status::Health::NeedsChanges
                && area.health() != crate::status::Health::Unknown
        })
        && !plan.entries.iter().any(|entry| entry.action.is_change());
    if healthy { EXIT_OK } else { EXIT_PARTIAL }
}

fn write_status_report(report: &crate::status::StatusReport, out: &mut dyn std::io::Write) {
    for area in &report.areas {
        let health = match area.health() {
            crate::status::Health::UpToDate => "ok",
            crate::status::Health::NeedsChanges => "needs changes",
            crate::status::Health::Unknown => "unknown",
            crate::status::Health::Skipped => "skipped",
        };
        let _ = writeln!(
            out,
            "{}: {} ({} entries)",
            area.key.label(),
            health,
            area.total()
        );
        for entry in area.changes() {
            let _ = writeln!(out, "  {}: {} -> {}", entry.item, entry.now, entry.wanted);
        }
        for entry in area.unrecognized() {
            let _ = writeln!(out, "  {}: could not check ({})", entry.item, entry.now);
        }
    }
}

fn verify_hint(envs: &[String]) -> String {
    if envs.is_empty() {
        "mise exec -- foundation doctor".to_string()
    } else {
        format!("mise -E {} exec -- foundation doctor", envs.join(","))
    }
}

/// Mock backend for screenshots and headless runs (`EMC_MOCK=1`): the T2.2
/// fixtures plus canned S2 origins for the fixture envs
/// (`neovim`, `terminal`, `shell`). `EMC_MOCK_FAIL=packages|base` scripts a
/// phase failure. `EMC_MOCK_DELAY_MS` keeps the worker active for live-state
/// and cancellation journeys. `EMC_MOCK_STATUS=differs` makes the machine need
/// one change; `differs-then-clean` fixes it after the first apply. `EMC_MOCK_FOLLOW_UPS=1` makes a successful apply
/// log the relaunch hint and a skipped plugin hook.
pub fn mock_backend() -> super::backend::mock::MockBackend {
    use super::backend::ApplyPhase;
    let mut mock = super::backend::mock::MockBackend::new()
        .with_origin("brew", "neovim", &["neovim"])
        .with_origin("brew", "ripgrep", &["neovim"])
        .with_origin("brew", "starship", &["terminal", "shell"])
        .with_origin("brew", "bat", &["terminal"])
        .with_origin("npm", "pyright", &["shell"]);
    match std::env::var("EMC_MOCK_STATUS").as_deref() {
        Ok("differs") => mock = mock.with_status_differs(false),
        Ok("differs-then-clean") => mock = mock.with_status_differs(true),
        _ => {}
    }
    if std::env::var_os("EMC_MOCK_FOLLOW_UPS").is_some() {
        mock = mock.with_follow_up_log();
    }
    match std::env::var("EMC_MOCK_FAIL").as_deref() {
        Ok("packages") => mock = mock.with_failure(ApplyPhase::Packages),
        Ok("base") => mock = mock.with_failure(ApplyPhase::Base),
        _ => {}
    }
    if let Ok(delay) = std::env::var("EMC_MOCK_DELAY_MS")
        && let Ok(delay) = delay.parse::<u64>()
    {
        mock = mock.with_apply_delay(std::time::Duration::from_millis(delay));
    }
    mock
}

/// `tui`: open the interactive console (mock when `EMC_MOCK=1` is set;
/// the binary entrypoint selects the backend).
pub fn run_tui(
    backend: std::sync::Arc<dyn Backend>,
    cli: &Cli,
    screen: Option<TuiScreen>,
    out: &mut dyn std::io::Write,
) -> u8 {
    let config_dir = match resolve_config_dir(cli.config_dir.as_deref()) {
        Ok(dir) => dir,
        Err(error) => {
            eprintln!("essential-mise-console: {error}");
            return EXIT_ERROR;
        }
    };
    let mut app = match crate::app::App::new_with_envs(backend.clone(), &config_dir, &cli.env) {
        Ok(app) => app,
        Err(e) => {
            eprintln!("essential-mise-console: cannot start the console: {e}");
            return EXIT_ERROR;
        }
    };
    if let Some(screen) = screen {
        app.jump_to(screen);
    }
    loop {
        if app.authentication_pending() {
            app.finish_authentication(backend.authenticate());
        }
        if let Err(e) = termrock::runtime::run(&mut app) {
            eprintln!("essential-mise-console: console loop failed: {e}");
            return EXIT_ERROR;
        }
        if !app.authentication_pending() {
            write_exit_summary(out, &app.exit_summary());
            return app.exit_code().unwrap_or(EXIT_ERROR);
        }
    }
}

/// Print the closing summary to the normal terminal (the console used the
/// alternate screen, so nothing of it would otherwise remain).
pub fn write_exit_summary(out: &mut dyn std::io::Write, lines: &[String]) {
    if lines.is_empty() {
        return;
    }
    let _ = writeln!(out);
    for line in lines {
        let _ = writeln!(out, "{line}");
    }
}

/// `plan`: query the backend, print the console envelope
/// `{"envs","resources","summary"}` on stdout and a human line on stderr.
fn run_plan(
    backend: &std::sync::Arc<dyn Backend>,
    cli: &Cli,
    json: bool,
    detailed_exitcode: bool,
    jobs: Option<u64>,
    out: &mut dyn std::io::Write,
) -> u8 {
    let envs = resolve_envs(&cli.env);
    let report = match backend.plan_report(&envs, jobs) {
        Ok(report) => report,
        Err(e) => {
            eprintln!("essential-mise-console: plan failed: {e}");
            return EXIT_ERROR;
        }
    };
    let entries = report.entries;
    let mut create = 0u64;
    let mut update = 0u64;
    let mut remove = 0u64;
    let mut unchanged = 0u64;
    let mut run = 0u64;
    let mut unknown = 0u64;
    let mut resources = Vec::with_capacity(entries.len());
    for e in &entries {
        match e.action {
            Action::Create => create += 1,
            Action::Update => update += 1,
            Action::Remove => remove += 1,
            Action::Noop => unchanged += 1,
            Action::Run => run += 1,
            Action::Unknown => unknown += 1,
        }
        let mut resource = serde_json::json!({
            "kind": e.kind,
            "name": e.name,
            "current": e.current,
            "desired": e.desired,
            "action": e.action.as_str(),
        });
        if let Some(origin) = &e.origin {
            resource["origin"] = origin.clone();
        }
        if let Some(phase) = &e.phase {
            resource["phase"] = phase.clone();
        }
        if let Some(hook_phase) = &e.hook_phase {
            resource["hook_phase"] = serde_json::Value::String(hook_phase.clone());
        }
        if e.needs_sudo {
            resource["needs_sudo"] = serde_json::Value::Bool(true);
        }
        if !e.depends_on.is_empty() {
            resource["depends_on"] = serde_json::Value::Array(e.depends_on.clone());
        }
        if !e.order_after.is_empty() {
            resource["order_after"] = serde_json::Value::Array(e.order_after.clone());
        }
        resources.push(resource);
    }
    let summary = report.summary.unwrap_or(crate::backend::PlanSummary {
        create,
        update,
        remove,
        unchanged,
        run,
        unknown,
    });
    if json {
        let doc = serde_json::json!({
            "envs": envs,
            "resources": resources,
            "summary": {
                "create": summary.create,
                "update": summary.update,
                "remove": summary.remove,
                "unchanged": summary.unchanged,
                "run": summary.run,
                "unknown": summary.unknown,
            },
        });
        if writeln!(
            out,
            "{}",
            serde_json::to_string_pretty(&doc).expect("envelope serializes")
        )
        .is_err()
        {
            eprintln!("essential-mise-console: failed to write plan output");
            return EXIT_ERROR;
        }
    } else {
        for e in &entries {
            let _ = writeln!(
                out,
                "{} {} {}: {} -> {}",
                e.action.as_str(),
                e.kind,
                e.name,
                e.current,
                e.desired
            );
        }
    }
    eprintln!(
        "plan: {} create, {} update, {} remove, {} unchanged, {} run, {} unknown",
        summary.create,
        summary.update,
        summary.remove,
        summary.unchanged,
        summary.run,
        summary.unknown
    );
    if detailed_exitcode {
        if summary.unknown > 0 || unknown > 0 {
            EXIT_ERROR
        } else if summary.create + summary.update + summary.remove > 0 {
            2
        } else {
            EXIT_OK
        }
    } else {
        EXIT_OK
    }
}

/// `apply`: one full bootstrap or a split two-phase apply, with exit mapping
/// 0 ok / 1 failed / 3 partial (phase 1 ok, phase 2 failed). `--dry-run`
/// previews and never spawns.
#[allow(clippy::too_many_arguments)]
fn run_apply(
    backend: &std::sync::Arc<dyn Backend>,
    cli: &Cli,
    skip: &[String],
    only: &[String],
    manager: Option<&str>,
    packages: &[String],
    update: bool,
    upgrade: bool,
    dry_run: bool,
    prompt_secrets: bool,
    out: &mut dyn std::io::Write,
) -> u8 {
    let envs = resolve_envs(&cli.env);
    let keep: Vec<String> = packages.to_vec();
    let full_bootstrap = keep.is_empty() && manager.is_none();
    if !dry_run && !cli.yes && !confirm(&envs, &keep, full_bootstrap, manager, upgrade, skip, only)
    {
        return EXIT_ERROR;
    }
    if !dry_run && let Err(e) = backend.authenticate() {
        eprintln!("essential-mise-console: apply cannot start: {e}");
        return EXIT_ERROR;
    }
    let req = ApplyRequest {
        envs,
        keep,
        manager: manager.map(|m| m.to_string()),
        skip_parts: skip.to_vec(),
        only_parts: only.to_vec(),
        run_base: true,
        update,
        upgrade,
        full_bootstrap,
        packages_all: false,
        prompt_secrets,
        dry_run,
    };
    let (tx, rx) = termrock::runtime::external_channel();
    let handle = match backend.spawn_apply(&req, tx) {
        Ok(handle) => handle,
        Err(e) => {
            eprintln!("essential-mise-console: apply failed to start: {e}");
            return EXIT_ERROR;
        }
    };
    let outcome = handle.join();
    let mut lines = Vec::new();
    while let Some(m) = rx.try_recv() {
        if let Some(line) = m.downcast_ref::<ApplyLine>() {
            let _ = writeln!(out, "{}", line.text);
            lines.push(line.text.clone());
        }
    }
    match outcome {
        ApplyOutcome::Success if dry_run => EXIT_OK,
        ApplyOutcome::Success => checkpoint_after_success(&lines, out),
        ApplyOutcome::Failed {
            phase: ApplyPhase::Packages,
            ..
        } => EXIT_PARTIAL,
        ApplyOutcome::Failed { .. } => EXIT_ERROR,
        ApplyOutcome::Cancelled => EXIT_ERROR,
    }
}

/// After mise exits 0, a checkpoint line is the same gate as the TUI screen.
/// Dry-run does not call this. No sentinel stays 0. A malformed line is exit 3
/// and does not spawn. A check that is not exactly satisfied is exit 3, not 1.
fn checkpoint_after_success(lines: &[String], out: &mut dyn std::io::Write) -> u8 {
    use crate::checkpoint::{self, Plan};
    let mut record = checkpoint::Record::None;
    for line in lines {
        checkpoint::observe(&mut record, line);
    }
    let decision = match checkpoint::plan(&record) {
        Plan::Clear => checkpoint::decide(&record, None),
        Plan::Blocked(_) => checkpoint::decide(&record, None),
        Plan::Run(sentinel) => {
            let result = checkpoint::run_check(
                &crate::google_accounts::default_db_path(),
                &sentinel.accounts,
            );
            checkpoint::decide(&record, Some(result))
        }
    };
    for line in &decision.lines {
        let _ = writeln!(out, "{line}");
    }
    decision.code
}

/// The confirmation line for a mutating apply, naming what the apply will do.
fn confirm_prompt(
    envs: &[String],
    keep: &[String],
    full_bootstrap: bool,
    manager: Option<&str>,
    upgrade: bool,
    skip_parts: &[String],
    only_parts: &[String],
) -> String {
    let upgrade_note = if upgrade {
        ", upgrading installed packages"
    } else {
        ""
    };
    let mode = if full_bootstrap {
        let filters = if !only_parts.is_empty() {
            format!(" --only {}", only_parts.join(","))
        } else if !skip_parts.is_empty() {
            format!(" --skip {}", skip_parts.join(","))
        } else {
            String::new()
        };
        let packages = if !only_parts.is_empty() {
            if only_parts.iter().any(|part| part == "packages") {
                "all packages included"
            } else {
                "packages not included"
            }
        } else if skip_parts.iter().any(|part| part == "packages") {
            "packages skipped"
        } else {
            "all packages"
        };
        format!("one mise bootstrap{filters}: {packages}{upgrade_note}")
    } else {
        let phase1 = if !only_parts.is_empty() {
            format!("parts {}", only_parts.join(","))
        } else if !skip_parts.is_empty() {
            format!("base parts skipping {}", skip_parts.join(","))
        } else {
            "base parts".to_string()
        };
        let packages = if let Some(manager) = manager {
            format!("packages for manager {manager}, {} kept", keep.len())
        } else if keep.is_empty() {
            "no package phase".to_string()
        } else {
            format!(
                "{} package{} kept",
                keep.len(),
                if keep.len() == 1 { "" } else { "s" }
            )
        };
        format!("{phase1}, then {packages}{upgrade_note}")
    };
    format!("Apply to [{}] ({mode})? [y/N] ", envs.join(","))
}

/// Confirm a mutating apply on stderr/stdin. Anything but `y`/`yes` aborts.
fn confirm(
    envs: &[String],
    keep: &[String],
    full_bootstrap: bool,
    manager: Option<&str>,
    upgrade: bool,
    skip_parts: &[String],
    only_parts: &[String],
) -> bool {
    use std::io::Write as _;
    let _ = write!(
        std::io::stderr(),
        "{}",
        confirm_prompt(
            envs,
            keep,
            full_bootstrap,
            manager,
            upgrade,
            skip_parts,
            only_parts
        )
    );
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    if std::io::stdin().read_line(&mut line).is_err() {
        return false;
    }
    matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confirm_prompt_names_the_actual_apply_scope() {
        let envs = vec!["terminal".to_string()];
        let full = confirm_prompt(&envs, &[], true, None, true, &[], &[]);
        assert!(full.contains("one mise bootstrap"), "{full}");
        assert!(full.contains("all packages"), "{full}");
        assert!(full.contains("upgrading"), "{full}");
        let skip = confirm_prompt(&envs, &[], true, None, true, &["packages".to_string()], &[]);
        assert!(skip.contains("--skip packages"), "{skip}");
        assert!(skip.contains("packages skipped"), "{skip}");
        assert!(!skip.contains("all packages"), "{skip}");
        let only = confirm_prompt(&envs, &[], true, None, true, &[], &["files".to_string()]);
        assert!(only.contains("--only files"), "{only}");
        assert!(only.contains("packages not included"), "{only}");
        let split = confirm_prompt(&envs, &["brew:jq".to_string()], false, None, true, &[], &[]);
        assert!(split.contains("1 package kept"), "{split}");
        assert!(!split.contains("one mise bootstrap"), "{split}");
        let manager = confirm_prompt(&envs, &[], false, Some("brew"), false, &[], &[]);
        assert!(manager.contains("manager brew"), "{manager}");
        assert!(!manager.contains("upgrading"), "{manager}");
        let split_skip = confirm_prompt(
            &envs,
            &["brew:jq".to_string()],
            false,
            None,
            false,
            &["files".to_string()],
            &[],
        );
        assert!(split_skip.contains("skipping files"), "{split_skip}");
    }

    #[test]
    fn resolve_envs_splits_commas_and_repeats() {
        assert_eq!(
            resolve_envs(&["a,b".to_string(), "c".to_string(), String::new()]),
            vec!["a".to_string(), "b".to_string(), "c".to_string()]
        );
        assert!(resolve_envs(&[]).is_empty());
    }
}
