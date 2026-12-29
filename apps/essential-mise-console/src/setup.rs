//! `setup`: stages 1-6 orchestration.
//!
//! Mirrors the `bootstrap.sh` launcher's platform guards, then: Command Line
//! Tools, Homebrew, mise, repository access, config adoption, and the
//! config repository's base modules (`base = true`). The plan is pure data (`setup_plan`) so
//! `--dry-run` prints it with zero subprocesses, and the executor narrates
//! from the same plan.

use crate::backend::terminate_process_group;
use crate::cli::{Cli, EXIT_ERROR, EXIT_OK, resolve_config_dir};
use crate::metadata::{Manifest, check_min_console};
use crate::source::{ConfigSource, SourceKind};

/// Number of setup stages (`stage N/6`).
pub const STAGE_COUNT: u8 = 6;

/// Installer URLs, matching `bootstrap.sh` exactly.
pub const BREW_INSTALL_URL: &str =
    "https://raw.githubusercontent.com/Homebrew/install/HEAD/install.sh";
/// Installer URLs, matching `bootstrap.sh` exactly.
pub const MISE_INSTALL_URL: &str = "https://mise.run";

/// Printed when no config source is known and the config dir is missing or
/// empty.
pub const MISSING_CONFIG_MESSAGE: &str =
    "Pass --config OWNER/REPO. To create one, see docs/create-your-config.md.";

const BREW_BIN: &str = "/opt/homebrew/bin/brew";
const BREW_PREFIX: &str = "/opt/homebrew";
/// Pinned GitHub CLI used when a private GitHub HTTPS repository needs a
/// browser sign-in; never resolve `latest` during a credential-bearing step.
pub const GH_VERSION: &str = "2.108.0";
const GH_EXEC_FLAGS: &[&str] = &["--no-config", "--no-env", "--no-hooks", "exec"];

/// argv for a pinned `gh` invocation through mise with project config, env,
/// and hooks disabled.
fn gh_exec_args(gh_args: &[&str]) -> Vec<String> {
    let mut args: Vec<String> = GH_EXEC_FLAGS.iter().map(|a| a.to_string()).collect();
    args.push(format!("gh@{GH_VERSION}"));
    args.extend(["--".to_string(), "gh".to_string()]);
    args.extend(gh_args.iter().map(|a| a.to_string()));
    args
}

/// Resolve the setup executable even before the standalone installation exists.
pub fn resolve_mise_bin(
    override_path: Option<&std::path::Path>,
) -> Result<std::path::PathBuf, String> {
    let path = match override_path {
        Some(path) => path.to_path_buf(),
        None => std::path::PathBuf::from(
            std::env::var_os("HOME").ok_or_else(|| "HOME is not set.".to_string())?,
        )
        .join(".local/bin/mise"),
    };
    if path.is_absolute() {
        return Ok(path);
    }
    std::env::current_dir()
        .map(|dir| dir.join(path))
        .map_err(|e| format!("Cannot resolve the selected mise path: {e}"))
}

/// Resolved inputs for the setup plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupConfig {
    /// Config dir (`--config-dir` / `MISE_CONFIG_DIR` / `~/.config/mise`).
    pub config_dir: std::path::PathBuf,
    /// mise binary for stages 3–6 (`--mise` or `$HOME/.local/bin/mise`).
    pub mise_bin: std::path::PathBuf,
    /// Home directory (installer targets, `.zprofile`).
    pub home: std::path::PathBuf,
    /// Config repository from `--config` / `ESSENTIAL_MISE_CONFIG`.
    pub source: Option<ConfigSource>,
    /// Base modules (`base = true` files) when already known (dry-run preview of an
    /// existing checkout); the executor re-reads the headers after stage 5.
    pub base_modules: Option<Vec<String>>,
}

impl SetupConfig {
    /// Resolve from parsed CLI globals and the `--config` value (falling back
    /// to `ESSENTIAL_MISE_CONFIG`). `Err` is a user-facing message.
    pub fn from_cli(cli: &Cli, config_arg: Option<&str>) -> Result<Self, String> {
        let config_dir = resolve_config_dir(cli.config_dir.as_deref())?;
        let home = std::env::var_os("HOME").ok_or_else(|| "HOME is not set.".to_string())?;
        let mise_bin = resolve_mise_bin(cli.mise.as_deref())?;
        let from_env = std::env::var("ESSENTIAL_MISE_CONFIG")
            .ok()
            .filter(|v| !v.trim().is_empty());
        let source = config_arg
            .map(str::to_string)
            .or(from_env)
            .map(|raw| ConfigSource::parse(&raw))
            .transpose()?;
        Ok(Self {
            config_dir,
            mise_bin,
            home: std::path::PathBuf::from(home),
            source,
            base_modules: None,
        })
    }

    /// Whether the config dir is missing or an empty directory, so stage 5
    /// must adopt a repository.
    pub fn needs_adoption(&self) -> bool {
        let dir = &self.config_dir;
        !dir.exists()
            || (dir.is_dir()
                && std::fs::read_dir(dir)
                    .map(|mut d| d.next().is_none())
                    .unwrap_or(false))
    }
}

/// One setup command: a program plus argv, printed in the staged plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupCommand {
    /// Environment assignments printed before the program.
    pub env: Vec<(String, String)>,
    /// Program to spawn.
    pub program: String,
    /// Arguments.
    pub args: Vec<String>,
}

impl SetupCommand {
    fn new(program: impl Into<String>, args: &[&str]) -> Self {
        Self {
            env: Vec::new(),
            program: program.into(),
            args: args.iter().map(|a| a.to_string()).collect(),
        }
    }
}

fn shell_word(value: &str) -> String {
    if !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:=,@%+".contains(c))
    {
        value.to_string()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

impl std::fmt::Display for SetupCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (key, value) in &self.env {
            write!(f, "{key}={} ", shell_word(value))?;
        }
        write!(f, "{}", self.program)?;
        for a in &self.args {
            write!(f, " {a}")?;
        }
        Ok(())
    }
}

/// One numbered setup stage with human narration and commands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupStage {
    /// Stage number, 1–[`STAGE_COUNT`].
    pub number: u8,
    /// Title, mirroring the script's `say` lines.
    pub title: String,
    /// What this stage does (printed in the dry-run plan).
    pub detail: String,
    /// Commands, in order (`<tmp>` = the downloaded installer path).
    pub commands: Vec<SetupCommand>,
}

/// `git ls-remote` probe for a source, never prompting for credentials and
/// never hanging on SSH authentication.
fn probe_command(url: &str) -> SetupCommand {
    SetupCommand {
        env: vec![
            ("GIT_TERMINAL_PROMPT".to_string(), "0".to_string()),
            (
                "GIT_SSH_COMMAND".to_string(),
                "ssh -o BatchMode=yes -o ConnectTimeout=10".to_string(),
            ),
        ],
        program: "/usr/bin/git".to_string(),
        args: vec!["ls-remote".to_string(), url.to_string()],
    }
}

/// Probe that a branch exists before adoption clones it, so a tag or missing
/// branch fails without leaving a detached checkout in the config directory.
fn branch_probe_command(url: &str, ref_name: &str) -> SetupCommand {
    let mut command = probe_command(url);
    command.args = vec![
        "ls-remote".to_string(),
        "--exit-code".to_string(),
        "--heads".to_string(),
        url.to_string(),
        format!("refs/heads/{ref_name}"),
    ];
    command
}

fn repository_access_stage(cfg: &SetupConfig) -> SetupStage {
    let title = "Repository access".to_string();
    let Some(source) = &cfg.source else {
        return SetupStage {
            number: 4,
            title,
            detail: "Probes the config repository with `git ls-remote`. Skipped when no \
                     source is given and no checkout exists yet."
                .to_string(),
            commands: Vec::new(),
        };
    };
    let probe_url = source.base_url();
    let (detail, commands) = match source.kind {
        SourceKind::File => ("file:// sources are not probed.".to_string(), Vec::new()),
        SourceKind::GithubHttps => {
            let mise = cfg.mise_bin.display().to_string();
            (
                format!(
                    "Probes the repository with `git ls-remote`. When that fails, runs pinned \
                     `gh@{GH_VERSION}` through `mise --no-config --no-env --no-hooks exec` \
                     in an empty directory, signs in through the browser, registers `gh` as \
                     the git credential helper, and retries once."
                ),
                vec![
                    probe_command(probe_url),
                    SetupCommand {
                        env: Vec::new(),
                        program: mise.clone(),
                        args: gh_exec_args(&[
                            "auth",
                            "login",
                            "--hostname",
                            "github.com",
                            "--git-protocol",
                            "https",
                            "--web",
                        ]),
                    },
                    SetupCommand {
                        env: Vec::new(),
                        program: mise,
                        args: gh_exec_args(&["auth", "setup-git", "--hostname", "github.com"]),
                    },
                    probe_command(probe_url),
                ],
            )
        }
        SourceKind::GithubSsh | SourceKind::OtherSsh => (
            "Probes the repository with `git ls-remote`. When that fails, prints SSH key \
             instructions and stops."
                .to_string(),
            vec![probe_command(probe_url)],
        ),
        SourceKind::OtherHttps => (
            "Probes the repository with `git ls-remote`. When that fails, prints how to \
             configure git credentials and stops."
                .to_string(),
            vec![probe_command(probe_url)],
        ),
    };
    SetupStage {
        number: 4,
        title,
        detail,
        commands,
    }
}

/// `git clone` argv for a config source. The `?ref=` suffix is passed as
/// `--branch` instead of the URL (GitHub ignores unknown query strings, other
/// hosts may not).
fn git_clone_args(url: &str, ref_name: Option<&str>, dir: &std::path::Path) -> Vec<String> {
    let mut args = vec!["clone".to_string()];
    if let Some(ref_name) = ref_name {
        args.push("--branch".to_string());
        args.push(ref_name.to_string());
    }
    args.push("--".to_string());
    args.push(url.to_string());
    args.push(dir.display().to_string());
    args
}

fn adopt_stage(cfg: &SetupConfig) -> SetupStage {
    let source = cfg.source.as_ref();
    let url = source.map_or("<--config>", |source| source.base_url());
    let ref_name = source.and_then(|source| source.ref_name.as_deref());
    let mut commands = Vec::new();
    if let Some(ref_name) = ref_name {
        commands.push(branch_probe_command(url, ref_name));
    }
    commands.push(SetupCommand {
        env: vec![
            ("GIT_TERMINAL_PROMPT".to_string(), "0".to_string()),
            (
                "GIT_SSH_COMMAND".to_string(),
                "ssh -o BatchMode=yes -o ConnectTimeout=10".to_string(),
            ),
        ],
        program: "/usr/bin/git".to_string(),
        args: git_clone_args(url, ref_name, &cfg.config_dir),
    });
    SetupStage {
        number: 5,
        title: "Adopt your configuration repository".to_string(),
        detail: "Runs only when the config dir is missing or empty; when ?ref= names a \
                 branch, checks that branch exists first, then clones the repository with \
                 git into the config dir, without running any bootstrap part, and validates \
                 the worktree, origin, and requested branch. Uncommitted changes are allowed; \
                 headers and min_console are enforced before stage 6 applies base modules."
            .to_string(),
        commands,
    }
}

fn base_modules_stage(cfg: &SetupConfig, mise: &str) -> SetupStage {
    let config_dir = cfg.config_dir.display();
    let modules = cfg.base_modules.clone().unwrap_or_default();
    let mut args = Vec::new();
    if cfg.base_modules.is_some() {
        for module in &modules {
            args.push("-E".to_string());
            args.push(module.clone());
        }
    } else {
        args.push("-E".to_string());
        args.push("<base_modules>".to_string());
    }
    args.extend(["bootstrap".to_string(), "--upgrade".to_string()]);
    let commands = if cfg.base_modules.as_ref().is_some_and(|m| m.is_empty()) {
        Vec::new()
    } else {
        vec![SetupCommand {
            env: vec![
                ("MISE_CONFIG_DIR".to_string(), config_dir.to_string()),
                ("MISE_CEILING_PATHS".to_string(), config_dir.to_string()),
            ],
            program: mise.to_string(),
            args,
        }]
    };
    SetupStage {
        number: 6,
        title: "Base modules".to_string(),
        detail: format!(
            "Applies the modules marked `base = true` with `mise bootstrap --upgrade`, \
             MISE_CONFIG_DIR={config_dir}, and MISE_CEILING_PATHS={config_dir}. It does not \
             pull or update the config checkout. Also enforces `min_console`."
        ),
        commands,
    }
}

/// Pure staged plan for stages 1–6. No subprocesses, no I/O.
pub fn setup_plan(cfg: &SetupConfig) -> Vec<SetupStage> {
    let mise = cfg.mise_bin.display().to_string();
    vec![
        SetupStage {
            number: 1,
            title: "Apple Command Line Tools (Git)".to_string(),
            detail: "Skipped when `xcode-select -p` and `git --version` succeed; \
                     otherwise triggers the install dialog and waits on /dev/tty."
                .to_string(),
            commands: vec![SetupCommand::new("/usr/bin/xcode-select", &["--install"])],
        },
        SetupStage {
            number: 2,
            title: "Homebrew (latest)".to_string(),
            detail: "Skipped when /opt/homebrew/bin/brew is executable; otherwise \
                     downloads the official installer with curl -fsSL, verifies it \
                     is a non-empty shell script, runs it, then `brew update`."
                .to_string(),
            commands: vec![
                SetupCommand::new("/usr/bin/curl", &["-fsSL", BREW_INSTALL_URL, "-o", "<tmp>"]),
                SetupCommand::new("/bin/bash", &["<tmp>"]),
                SetupCommand::new("/opt/homebrew/bin/brew", &["update"]),
            ],
        },
        SetupStage {
            number: 3,
            title: "mise (latest stable)".to_string(),
            detail: "Installs from https://mise.run when the standalone binary is missing, \
                     including when the default path links to Homebrew's mise, then self-updates. \
                     If Homebrew also installed mise, updates shims to the standalone binary \
                     before uninstalling the formula."
                .to_string(),
            commands: vec![
                SetupCommand::new(BREW_BIN, &["list", "--formula"]),
                SetupCommand::new(BREW_BIN, &["--cellar", "mise"]),
                SetupCommand::new("/usr/bin/curl", &["-fsSL", MISE_INSTALL_URL, "-o", "<tmp>"]),
                SetupCommand {
                    env: vec![("MISE_INSTALL_PATH".to_string(), "<staged-mise>".to_string())],
                    ..SetupCommand::new("/bin/sh", &["<tmp>"])
                },
                SetupCommand::new("<staged-mise>", &["--version"]),
                SetupCommand::new(mise.clone(), &["self-update", "--yes", "--no-plugins"]),
                SetupCommand::new(mise.clone(), &["reshim", "--force"]),
                SetupCommand {
                    env: vec![("HOMEBREW_NO_AUTOREMOVE".to_string(), "1".to_string())],
                    ..SetupCommand::new(BREW_BIN, &["uninstall", "--formula", "--force", "mise"])
                },
                SetupCommand::new(BREW_BIN, &["list", "--formula"]),
            ],
        },
        repository_access_stage(cfg),
        adopt_stage(cfg),
        base_modules_stage(cfg, &mise),
    ]
}

/// Print the staged plan (`--dry-run`) or execute it. `config_arg` is the raw
/// `--config` value.
pub fn run_setup(
    cli: &Cli,
    config_arg: Option<&str>,
    dry_run: bool,
    out: &mut dyn std::io::Write,
) -> u8 {
    let mut cfg = match SetupConfig::from_cli(cli, config_arg) {
        Ok(cfg) => cfg,
        Err(message) => {
            eprintln!("essential-mise-console: {message}");
            return EXIT_ERROR;
        }
    };
    if dry_run {
        cfg.base_modules = Manifest::load(&cfg.config_dir).ok().map(|m| m.base_modules);
    }
    let stages = setup_plan(&cfg);
    if dry_run {
        for s in &stages {
            let _ = writeln!(out, "stage {}/{STAGE_COUNT}: {}", s.number, s.title);
            let _ = writeln!(out, "  {}", s.detail);
            for c in &s.commands {
                let _ = writeln!(out, "  $ {c}");
            }
        }
        return EXIT_OK;
    }
    if cfg.source.is_none() && cfg.needs_adoption() {
        eprintln!("essential-mise-console: {MISSING_CONFIG_MESSAGE}");
        return EXIT_ERROR;
    }
    match execute_setup_plan(&cfg, &stages, out) {
        Ok(()) => {
            let _ = writeln!(out, "setup complete; starting module selection");
            EXIT_OK
        }
        Err((stage, message)) => {
            eprintln!(
                "essential-mise-console: setup failed at stage {stage}/{STAGE_COUNT}: {message}"
            );
            EXIT_ERROR
        }
    }
}

/// Capture a short probe command; `Err` on spawn failure, nonzero exit, or
/// non-UTF8 output.
fn capture(program: &str, args: &[&str]) -> Result<String, String> {
    let out = std::process::Command::new(program)
        .args(args)
        .output()
        .map_err(|e| format!("failed to spawn {program}: {e}"))?;
    if !out.status.success() {
        return Err(format!("{program} exited {}", out.status));
    }
    String::from_utf8(out.stdout).map_err(|e| format!("{program} output not UTF-8: {e}"))
}

/// A git command with every inherited `GIT_*` variable removed, so caller or
/// project environment cannot inject config, URL rewrites, or credential
/// helpers. Only the noninteractive settings below are added back.
fn sanitized_git_command() -> std::process::Command {
    git_command_with_env(std::env::vars_os())
}

fn git_command_with_env(
    vars: impl IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
) -> std::process::Command {
    let mut command = std::process::Command::new("/usr/bin/git");
    for (key, _) in vars {
        if key.to_string_lossy().starts_with("GIT_") {
            command.env_remove(key);
        }
    }
    command.env("GIT_TERMINAL_PROMPT", "0").env(
        "GIT_SSH_COMMAND",
        "ssh -o BatchMode=yes -o ConnectTimeout=10",
    );
    command
}

fn git_capture(args: &[&str]) -> Result<String, String> {
    let out = sanitized_git_command()
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("failed to spawn /usr/bin/git: {e}"))?;
    if !out.status.success() {
        return Err(format!("/usr/bin/git exited {}", out.status));
    }
    String::from_utf8(out.stdout).map_err(|e| format!("/usr/bin/git output not UTF-8: {e}"))
}

fn brew_has_mise() -> Result<bool, String> {
    let formulae = capture(BREW_BIN, &["list", "--formula"])?;
    Ok(formulae.lines().any(|formula| formula == "mise"))
}

fn ensure_standalone_install_dir(dir: &std::path::Path) -> Result<(), String> {
    let prefix = std::fs::canonicalize(BREW_PREFIX)
        .map_err(|e| format!("Cannot resolve the Homebrew prefix: {e}"))?;
    for ancestor in dir.ancestors() {
        match std::fs::canonicalize(ancestor) {
            Ok(resolved) if resolved.starts_with(&prefix) => {
                return Err(format!(
                    "Selected mise directory {} is managed by Homebrew. Use a standalone install path.",
                    dir.display()
                ));
            }
            Ok(_) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("Cannot resolve {}: {e}", ancestor.display())),
        }
    }
    Err(format!(
        "Cannot resolve mise install directory {}",
        dir.display()
    ))
}

/// Download an official installer with `run_official_installer` hygiene
/// (`curl -fsSL`, non-empty, `#!` first line).
fn fetch_installer(
    url: &str,
    out: &mut dyn std::io::Write,
) -> Result<tempfile::NamedTempFile, String> {
    let script = tempfile::NamedTempFile::new()
        .map_err(|e| format!("failed to create installer file: {e}"))?;
    let status = std::process::Command::new("/usr/bin/curl")
        .args(["-fsSL", url, "-o"])
        .arg(script.path())
        .status()
        .map_err(|e| format!("failed to download {url}: {e}"))?;
    if !status.success() {
        return Err(format!("Failed to download {url}"));
    }
    let bytes = std::fs::read(script.path()).map_err(|e| format!("failed to read {url}: {e}"))?;
    if bytes.is_empty() {
        return Err(format!("Downloaded installer is empty: {url}"));
    }
    let first_line = bytes.split(|b| *b == b'\n').next().unwrap_or(&[]);
    if !first_line.starts_with(b"#!") {
        return Err(format!("Downloaded installer is not a shell script: {url}"));
    }
    let _ = writeln!(out, "downloaded {url} ({} bytes)", bytes.len());
    Ok(script)
}

/// Execute the staged plan; `Err(stage, message)` on the first failure.
fn execute_setup_plan(
    cfg: &SetupConfig,
    stages: &[SetupStage],
    out: &mut dyn std::io::Write,
) -> Result<(), (u8, String)> {
    setup_guards().map_err(|m| (0, m))?;
    let log_path = std::env::temp_dir().join(format!("emc-setup-{}.log", std::process::id()));
    let log_file =
        std::fs::File::create(&log_path).map_err(|e| (0, format!("cannot create log: {e}")))?;
    let mut log = std::io::BufWriter::new(log_file);
    let current = std::sync::Arc::new(std::sync::Mutex::new(None));
    let mut run =
        |program: &str, args: &[String], out: &mut dyn std::io::Write| -> Result<(), String> {
            let mut emit =
                |stream: crate::backend::Stream,
                 text: String,
                 log: &mut std::io::BufWriter<std::fs::File>| {
                    use std::io::Write as _;
                    let _ = writeln!(out, "{text}");
                    let _ = writeln!(log, "[{stream:?}] {text}");
                };
            let ceiling = &cfg.config_dir;
            match crate::backend::stream_child(
                std::path::Path::new(program),
                args,
                ceiling,
                &mut emit,
                &mut log,
                &current,
                false,
            ) {
                Ok(None) => Ok(()),
                Ok(code) => Err(format!("{program} exited {}", code.unwrap_or(-1))),
                Err(e) => Err(e),
            }
        };

    // Stage 1: CLT, skipped when the tools already answer.
    let clt_ready =
        capture("/usr/bin/xcode-select", &["-p"]).is_ok() && git_capture(&["--version"]).is_ok();
    if !clt_ready {
        let _ = writeln!(out, "stage 1/{STAGE_COUNT}: {}", stage_title(stages, 1));
        let _ = std::process::Command::new("/usr/bin/xcode-select")
            .arg("--install")
            .status();
        if std::fs::File::open("/dev/tty").is_err() {
            return Err((
                1,
                "Finish the Apple installation dialog in Terminal, then rerun this command."
                    .to_string(),
            ));
        }
        {
            use std::io::Write as _;
            let _ = write!(
                std::io::stderr(),
                "\nFinish the Apple installation dialog, then press Return to continue... "
            );
            let _ = std::io::stderr().flush();
        }
        let mut line = String::new();
        {
            use std::io::BufRead as _;
            let _ = std::io::BufReader::new(
                std::fs::File::open("/dev/tty").map_err(|_| (1, "no /dev/tty".to_string()))?,
            )
            .read_line(&mut line);
        }
        if capture("/usr/bin/xcode-select", &["-p"]).is_err() {
            return Err((
                1,
                "Command Line Tools are not ready. Finish installation, then rerun.".to_string(),
            ));
        }
        if git_capture(&["--version"]).is_err() {
            return Err((
                1,
                "Git is not ready. Finish Command Line Tools installation, then rerun.".to_string(),
            ));
        }
    }

    // Stage 2: Homebrew.
    {
        let _ = writeln!(out, "stage 2/{STAGE_COUNT}: {}", stage_title(stages, 2));
        let brew = std::path::Path::new("/opt/homebrew/bin/brew");
        if !is_executable(brew) {
            let script = fetch_installer(BREW_INSTALL_URL, out).map_err(|m| (2, m))?;
            run("/bin/bash", &[script.path().display().to_string()], out)
                .map_err(|m| (2, format!("Installer failed: {BREW_INSTALL_URL}: {m}")))?;
        }
        if !is_executable(brew) {
            return Err((
                2,
                format!("Homebrew installation did not produce {}", brew.display()),
            ));
        }
        let shellenv = capture("/opt/homebrew/bin/brew", &["shellenv"])
            .map_err(|_| (2, "brew shellenv failed.".to_string()))?;
        let prefix = capture("/opt/homebrew/bin/brew", &["--prefix"]).map_err(|e| (2, e))?;
        if prefix.trim() != BREW_PREFIX {
            return Err((2, "Homebrew prefix is not /opt/homebrew.".to_string()));
        }
        if shellenv.trim().is_empty() {
            return Err((2, "brew shellenv returned empty output.".to_string()));
        }
        run("/opt/homebrew/bin/brew", &["update".to_string()], out).map_err(|_| {
            (
                2,
                "Failed to update Homebrew and its package metadata.".to_string(),
            )
        })?;
        ensure_zprofile_brew_line().map_err(|m| (2, m))?;
        ensure_zshenv_path_line().map_err(|m| (2, m))?;
    }

    // Stage 3: mise.
    {
        let _ = writeln!(out, "stage 3/{STAGE_COUNT}: {}", stage_title(stages, 3));
        let mise = cfg.mise_bin.display().to_string();
        let remove_brew_mise = brew_has_mise().map_err(|e| (3, e))?;
        let already_executable = is_executable(&cfg.mise_bin);
        let mut linked_to_brew = false;
        if remove_brew_mise && already_executable {
            let cellar = capture(BREW_BIN, &["--cellar", "mise"]).map_err(|e| (3, e))?;
            let keg = std::fs::canonicalize(cellar.trim())
                .map_err(|e| (3, format!("Cannot resolve the Homebrew mise keg: {e}")))?;
            let selected = std::fs::canonicalize(&cfg.mise_bin)
                .map_err(|e| (3, format!("Cannot resolve the selected mise binary: {e}")))?;
            linked_to_brew = selected.starts_with(keg);
            if linked_to_brew && cfg.mise_bin != cfg.home.join(".local/bin/mise") {
                return Err((
                    3,
                    format!(
                        "{} resolves to Homebrew's mise. Select a standalone mise binary before running setup.",
                        cfg.mise_bin.display()
                    ),
                ));
            }
        }
        if !already_executable || linked_to_brew {
            let parent = cfg.mise_bin.parent().ok_or_else(|| {
                (
                    3,
                    format!(
                        "No parent directory for mise path {}",
                        cfg.mise_bin.display()
                    ),
                )
            })?;
            ensure_standalone_install_dir(parent).map_err(|e| (3, e))?;
            std::fs::create_dir_all(parent)
                .map_err(|e| (3, format!("Cannot create mise install directory: {e}")))?;
            ensure_standalone_install_dir(parent).map_err(|e| (3, e))?;
            let staging = tempfile::tempdir_in(parent).map_err(|e| {
                (
                    3,
                    format!("Cannot stage mise in its install directory: {e}"),
                )
            })?;
            let staged_binary = staging.path().join("mise");
            let script = fetch_installer(MISE_INSTALL_URL, out).map_err(|m| (3, m))?;
            let result = run(
                "/usr/bin/env",
                &[
                    format!("MISE_INSTALL_PATH={}", staged_binary.display()),
                    "/bin/sh".to_string(),
                    script.path().display().to_string(),
                ],
                out,
            );
            result.map_err(|m| (3, format!("Installer failed: {MISE_INSTALL_URL}: {m}")))?;
            if !is_executable(&staged_binary) {
                return Err((
                    3,
                    format!("mise installer did not produce {}", staged_binary.display()),
                ));
            }
            run(
                &staged_binary.display().to_string(),
                &["--version".to_string()],
                out,
            )
            .map_err(|e| (3, format!("Downloaded mise could not run: {e}")))?;
            std::fs::rename(&staged_binary, &cfg.mise_bin).map_err(|e| {
                (
                    3,
                    format!("Cannot install mise at {}: {e}", cfg.mise_bin.display()),
                )
            })?;
        }
        run(
            &mise,
            &[
                "self-update".to_string(),
                "--yes".to_string(),
                "--no-plugins".to_string(),
            ],
            out,
        )
        .map_err(|_| {
            (
                3,
                "Failed to upgrade mise to the latest stable release.".to_string(),
            )
        })?;
        if remove_brew_mise {
            run(&mise, &["reshim".to_string(), "--force".to_string()], out).map_err(|e| {
                (
                    3,
                    format!("Failed to update mise shims before migration: {e}"),
                )
            })?;
            run(
                "/usr/bin/env",
                &[
                    "HOMEBREW_NO_AUTOREMOVE=1".to_string(),
                    BREW_BIN.to_string(),
                    "uninstall".to_string(),
                    "--formula".to_string(),
                    "--force".to_string(),
                    "mise".to_string(),
                ],
                out,
            )
            .map_err(|e| {
                (
                    3,
                    format!("Failed to uninstall Homebrew's mise formula: {e}"),
                )
            })?;
            if brew_has_mise().map_err(|e| (3, e))? {
                return Err((3, "Homebrew still lists mise after uninstall.".to_string()));
            }
        }
    }

    // The repository to probe and validate: `--config`, else the existing
    // checkout's origin when it names a parseable remote.
    let dir = &cfg.config_dir;
    let adopting = cfg.needs_adoption();
    let source = match &cfg.source {
        Some(source) => Some(source.clone()),
        None if !adopting => capture_git_origin(dir)
            .ok()
            .and_then(|origin| ConfigSource::parse(&origin).ok()),
        None => None,
    };

    // Stage 4: repository access.
    {
        let _ = writeln!(out, "stage 4/{STAGE_COUNT}: {}", stage_title(stages, 4));
        if let Some(source) = &source {
            ensure_repository_access(source, &cfg.mise_bin.display().to_string())
                .map_err(|m| (4, m))?;
        }
    }

    // Stage 5: adopt the config repository, or validate the checkout.
    {
        let _ = writeln!(out, "stage 5/{STAGE_COUNT}: {}", stage_title(stages, 5));
        let abs_dir = absolute_config_path(dir).map_err(|m| (5, m))?;
        reject_symlink_components(&abs_dir).map_err(|m| (5, m))?;
        if adopting {
            let source = cfg
                .source
                .as_ref()
                .ok_or_else(|| (5, MISSING_CONFIG_MESSAGE.to_string()))?;
            if dir.to_string_lossy().contains(':') {
                return Err((
                    5,
                    format!(
                        "Config path {} contains a colon; choose a path without colons.",
                        dir.display()
                    ),
                ));
            }
            if let Some(ref_name) = source.ref_name.as_deref()
                && !probe_branch(source.base_url(), ref_name)
            {
                return Err((
                    5,
                    format!(
                        "No branch named {ref_name} at {}; --config ?ref= accepts branch names only.",
                        source.base_url()
                    ),
                ));
            }
            let parent = abs_dir.parent().ok_or_else(|| {
                (
                    5,
                    format!("Config path {} has no parent directory.", dir.display()),
                )
            })?;
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| (5, format!("cannot create {}: {e}", parent.display())))?;
            }
            reject_symlink_components(&abs_dir).map_err(|m| (5, m))?;
            let parent_canon = std::fs::canonicalize(parent)
                .map_err(|e| (5, format!("cannot resolve {}: {e}", parent.display())))?;
            let file_name = abs_dir.file_name().ok_or_else(|| {
                (
                    5,
                    format!("Config path {} has no file name.", dir.display()),
                )
            })?;
            let target = parent_canon.join(file_name);
            match std::fs::symlink_metadata(&target) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() {
                        return Err((
                            5,
                            format!(
                                "Config path {} is a symlink; choose a real directory.",
                                dir.display()
                            ),
                        ));
                    }
                    if !meta.is_dir() {
                        return Err((
                            5,
                            format!(
                                "Config path {} is not a directory; choose a real directory.",
                                dir.display()
                            ),
                        ));
                    }
                    let mut entries = std::fs::read_dir(&target)
                        .map_err(|e| (5, format!("cannot inspect {}: {e}", dir.display())))?;
                    if entries.next().is_some() {
                        return Err((
                            5,
                            format!(
                                "Config path {} became non-empty during setup; move it aside and rerun.",
                                dir.display()
                            ),
                        ));
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err((5, format!("cannot inspect {}: {e}", dir.display())));
                }
            }
            let staging = tempfile::Builder::new()
                .prefix(".emc-config-")
                .tempdir_in(&parent_canon)
                .map_err(|e| {
                    (
                        5,
                        format!(
                            "cannot create a temporary clone directory in {}: {e}",
                            parent_canon.display()
                        ),
                    )
                })?;
            let mut command = sanitized_git_command();
            command
                .args(git_clone_args(
                    source.base_url(),
                    source.ref_name.as_deref(),
                    staging.path(),
                ))
                .stdin(std::process::Stdio::null());
            crate::backend::apply_child_path(&mut command);
            let output = command
                .output()
                .map_err(|e| (5, format!("failed to spawn git clone: {e}")))?;
            if !output.status.success() {
                let detail = String::from_utf8_lossy(&output.stderr);
                return Err((
                    5,
                    format!("adoption failed: {} ({})", output.status, detail.trim()),
                ));
            }
            validate_config_checkout(staging.path()).map_err(|m| (5, m))?;
            let origin = capture_git_origin(staging.path()).map_err(|m| (5, m))?;
            check_clone_origin(source, &origin).map_err(|m| (5, m))?;
            if let Some(expected) = source.ref_name.as_deref() {
                let branch = checkout_branch(staging.path()).map_err(|m| (5, m))?;
                if branch != expected {
                    return Err((
                        5,
                        format!(
                            "Config checkout is on branch {branch}; --config asks for {expected}. \
                             Switch branches with Git first.",
                        ),
                    ));
                }
            }
            if std::fs::symlink_metadata(staging.path())
                .map(|meta| meta.file_type().is_symlink() || !meta.is_dir())
                .unwrap_or(true)
            {
                return Err((
                    5,
                    format!(
                        "Temporary clone directory {} was replaced during setup; refusing to adopt.",
                        staging.path().display()
                    ),
                ));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                std::fs::set_permissions(staging.path(), std::fs::Permissions::from_mode(0o755))
                    .map_err(|e| (5, format!("cannot set config directory permissions: {e}")))?;
            }
            std::fs::rename(staging.path(), &target).map_err(|e| {
                (
                    5,
                    format!("cannot move the cloned config into {}: {e}", dir.display()),
                )
            })?;
            let _ = staging.keep();
        }
        validate_config_checkout(dir).map_err(|m| (5, m))?;
        if !adopting {
            let origin = capture_git_origin(dir).unwrap_or_default();
            if origin.is_empty() {
                return Err((
                    5,
                    "Existing config has no origin remote; refusing to overwrite or pull."
                        .to_string(),
                ));
            }
            if let Some(source) = &cfg.source
                && !source.matches_origin(&origin)
            {
                return Err((
                    5,
                    format!(
                        "Existing config origin ({origin}) does not match --config ({}); \
                         refusing to overwrite or pull.",
                        source.url
                    ),
                ));
            }
        }
        if let Some(expected) = cfg
            .source
            .as_ref()
            .and_then(|source| source.ref_name.as_deref())
        {
            let branch = checkout_branch(dir).map_err(|m| (5, m))?;
            if branch != expected {
                return Err((
                    5,
                    format!(
                        "Config checkout is on branch {branch}; --config asks for {expected}. \
                         Switch branches with Git first.",
                    ),
                ));
            }
        }
    }

    // The headers are readable only now: enforce `min_console`, then read
    // the base modules.
    let manifest = Manifest::load(dir).map_err(|e| (5, e.to_string()))?;
    check_min_console(&manifest, env!("CARGO_PKG_VERSION")).map_err(|m| (5, m))?;

    // Stage 6: base modules.
    {
        let _ = writeln!(out, "stage 6/{STAGE_COUNT}: {}", stage_title(stages, 6));
        let modules = &manifest.base_modules;
        if modules.is_empty() {
            let _ = writeln!(out, "no base modules to apply");
        } else {
            let mise = cfg.mise_bin.display().to_string();
            let mut args: Vec<&str> = Vec::new();
            for module in modules {
                args.extend(["-E", module.as_str()]);
            }
            args.extend(["bootstrap", "--upgrade"]);
            let mut command = std::process::Command::new(&mise);
            command
                .args(&args)
                .current_dir(&cfg.config_dir)
                .env("MISE_CONFIG_DIR", &cfg.config_dir)
                .env("MISE_CEILING_PATHS", &cfg.config_dir);
            crate::backend::apply_child_path(&mut command);
            let mut child = command
                .spawn()
                .map_err(|e| (6, format!("failed to spawn base modules: {e}")))?;
            let status = child
                .wait()
                .map_err(|e| (6, format!("base modules wait failed: {e}")))?;
            if !status.success() {
                return Err((6, format!("base modules failed: {status}")));
            }
        }
    }

    {
        use std::io::Write as _;
        let _ = log.flush();
    }
    let _ = writeln!(out, "setup log: {}", log_path.display());
    Ok(())
}

/// Title lookup so the executor narrates from the same plan `--dry-run`
/// prints (single source of truth: [`setup_plan`]).
fn stage_title(stages: &[SetupStage], number: u8) -> &str {
    stages
        .iter()
        .find(|s| s.number == number)
        .map(|s| s.title.as_str())
        .unwrap_or("setup")
}

/// Platform guards mirroring `bootstrap.sh:39-48` (fail-closed, unused on the
/// single supported target except as documentation).
fn setup_guards() -> Result<(), String> {
    if std::env::consts::OS != "macos" {
        return Err("This setup runs only on macOS.".to_string());
    }
    if std::env::consts::ARCH != "aarch64" {
        return Err(
            "Use a native Apple Silicon Terminal; Intel and Rosetta are not supported.".to_string(),
        );
    }
    #[cfg(unix)]
    {
        let uid = capture("/usr/bin/id", &["-u"])
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        if uid == "0" {
            return Err(
                "Run as your normal macOS user; installers request elevated access only when necessary."
                    .to_string(),
            );
        }
    }
    if std::env::var("HOME").unwrap_or_default().is_empty() {
        return Err("HOME is not set.".to_string());
    }
    let version = capture("/usr/bin/sw_vers", &["-productVersion"])
        .map_err(|_| "Cannot determine macOS version.".to_string())?;
    let mut parts = version.trim().split('.');
    let major: u64 = parts
        .next()
        .unwrap_or("")
        .parse()
        .map_err(|_| format!("Cannot determine macOS version: {version}"))?;
    let minor: u64 = parts
        .next()
        .unwrap_or("0")
        .parse()
        .map_err(|_| format!("Cannot determine macOS version: {version}"))?;
    if major < 27 || (major == 27 && minor < 2) {
        return Err(
            "This setup requires macOS 27.2 or newer. Update macOS in System Settings, then run the same command again."
                .to_string(),
        );
    }
    Ok(())
}

/// Executable-bit check (mirrors `[[ -x … ]]`).
fn is_executable(path: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// Ensure `~/.zprofile` sources Homebrew (`bootstrap.sh:76-79`).
fn ensure_zprofile_brew_line() -> Result<(), String> {
    let home = std::env::var("HOME").map_err(|_| "HOME is not set.".to_string())?;
    let zprofile = std::path::PathBuf::from(home).join(".zprofile");
    let line = "eval \"$(/opt/homebrew/bin/brew shellenv)\"";
    let current = std::fs::read_to_string(&zprofile).unwrap_or_default();
    if current.lines().any(|l| l == line) {
        return Ok(());
    }
    use std::io::Write as _;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&zprofile)
        .map_err(|e| format!("cannot update {}: {e}", zprofile.display()))?;
    writeln!(file, "\n# Homebrew (essential-mise stage 0)\n{line}")
        .map_err(|e| format!("cannot update {}: {e}", zprofile.display()))?;
    Ok(())
}

/// Ensure `~/.zshenv` puts `~/.local/bin` and Homebrew on PATH before a
/// shell starts, so `mise` and `brew` resolve in scripts and hooks even
/// before shell activation runs.
fn ensure_zshenv_path_line() -> Result<(), String> {
    let home = std::env::var("HOME").map_err(|_| "HOME is not set.".to_string())?;
    let zshenv = std::path::PathBuf::from(home).join(".zshenv");
    let line = "export PATH=\"$HOME/.local/bin:/opt/homebrew/bin:/opt/homebrew/sbin:$PATH\"";
    let current = std::fs::read_to_string(&zshenv).unwrap_or_default();
    if current.lines().any(|l| l == line) {
        return Ok(());
    }
    use std::io::Write as _;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&zshenv)
        .map_err(|e| format!("cannot update {}: {e}", zshenv.display()))?;
    writeln!(
        file,
        "\n# mise and Homebrew PATH (essential-mise setup)\n{line}"
    )
    .map_err(|e| format!("cannot update {}: {e}", zshenv.display()))?;
    Ok(())
}

fn absolute_config_path(dir: &std::path::Path) -> Result<std::path::PathBuf, String> {
    if dir.is_absolute() {
        Ok(dir.to_path_buf())
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(dir))
            .map_err(|e| format!("Cannot resolve the current directory: {e}"))
    }
}

/// Refuse any existing path component that is a symlink, including the config
/// directory itself.
fn reject_symlink_components(path: &std::path::Path) -> Result<(), String> {
    for ancestor in path.ancestors() {
        if ancestor.as_os_str().is_empty() {
            continue;
        }
        match std::fs::symlink_metadata(ancestor) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(format!(
                    "Config path {} contains a symlink component ({}); choose a real directory.",
                    path.display(),
                    ancestor.display()
                ));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("Cannot inspect {}: {e}", ancestor.display())),
        }
    }
    Ok(())
}

fn checkout_branch(dir: &std::path::Path) -> Result<String, String> {
    git_capture(&[
        "-C",
        &dir.display().to_string(),
        "rev-parse",
        "--abbrev-ref",
        "HEAD",
    ])
    .map(|branch| branch.trim().to_string())
    .map_err(|e| format!("Cannot read the config checkout branch: {e}"))
}

/// Validate the adopted config checkout (`bootstrap.sh:111-123`).
fn validate_config_checkout(dir: &std::path::Path) -> Result<(), String> {
    match std::fs::symlink_metadata(dir) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(format!(
                "Config path {} is a symlink; choose a real directory.",
                dir.display()
            ));
        }
        Ok(meta) if !meta.is_dir() => {
            return Err(format!(
                "Configuration directory was not created: {}",
                dir.display()
            ));
        }
        Ok(_) => {}
        Err(_) => {
            return Err(format!(
                "Configuration directory was not created: {}",
                dir.display()
            ));
        }
    }
    for name in ["miserc.local.toml", "miserc.toml"] {
        crate::backend::validate_miserc_file(dir, name)?;
    }
    let git = |args: &[&str]| git_capture(args);
    let inside = git(&[
        "-C",
        &dir.display().to_string(),
        "rev-parse",
        "--is-inside-work-tree",
    ])
    .map_err(|_| "Existing config is not a Git worktree.".to_string())?;
    if inside.trim() != "true" {
        return Err("Existing config is not a Git worktree.".to_string());
    }
    let bare = git(&[
        "-C",
        &dir.display().to_string(),
        "rev-parse",
        "--is-bare-repository",
    ])
    .map_err(|_| "Cannot determine Git repository type.".to_string())?;
    if bare.trim() != "false" {
        return Err("Existing config cannot be a bare repository.".to_string());
    }
    let top = git(&[
        "-C",
        &dir.display().to_string(),
        "rev-parse",
        "--show-toplevel",
    ])
    .map_err(|_| "Cannot determine the configuration worktree root.".to_string())?;
    let top_canon = std::fs::canonicalize(top.trim())
        .map_err(|e| format!("Cannot resolve the worktree root {}: {e}", top.trim()))?;
    let dir_canon = std::fs::canonicalize(dir)
        .map_err(|e| format!("Cannot resolve the config path {}: {e}", dir.display()))?;
    if top_canon != dir_canon {
        return Err(format!(
            "Config path must be the actual worktree root, not {}",
            top.trim()
        ));
    }
    Ok(())
}

/// Read the config checkout's origin URL.
fn check_clone_origin(source: &ConfigSource, origin: &str) -> Result<(), String> {
    let origin = origin.trim();
    if origin.is_empty() {
        return Err("Cloned config has no origin remote; refusing to adopt.".to_string());
    }
    if !source.matches_origin(origin) {
        return Err(format!(
            "Cloned config origin ({origin}) does not match --config ({}); refusing to adopt.",
            source.base_url()
        ));
    }
    Ok(())
}

fn capture_git_origin(dir: &std::path::Path) -> Result<String, String> {
    capture_git_origin_in(dir, None)
}

/// Read `remote.origin.url` from the local config without `insteadOf`
/// expansion, optionally with a test `HOME`.
fn capture_git_origin_in(
    dir: &std::path::Path,
    home: Option<&std::path::Path>,
) -> Result<String, String> {
    let mut command = sanitized_git_command();
    if let Some(home) = home {
        command.env("HOME", home).env("GIT_CONFIG_NOSYSTEM", "1");
    }
    let out = command
        .args([
            "-C",
            &dir.display().to_string(),
            "config",
            "--local",
            "--get",
            "remote.origin.url",
        ])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("failed to spawn /usr/bin/git: {e}"))?;
    if !out.status.success() {
        return Err(format!("/usr/bin/git exited {}", out.status));
    }
    String::from_utf8(out.stdout)
        .map(|s| s.trim().to_string())
        .map_err(|e| format!("/usr/bin/git output not UTF-8: {e}"))
}

/// Run a read-only git probe from an empty temporary directory without ever
/// prompting for credentials, with a deadline so an unreachable SSH host
/// cannot hang setup.
fn run_git_probe(args: &[&str]) -> bool {
    let Ok(work) = tempfile::Builder::new().prefix("emc-git-probe-").tempdir() else {
        return false;
    };
    let mut command = sanitized_git_command();
    command.args(args).current_dir(work.path());
    if let Some(parent) = work.path().parent() {
        command.env("GIT_CEILING_DIRECTORIES", parent);
    }
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    crate::backend::apply_child_path(&mut command);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    let Ok(mut child) = command.spawn() else {
        return false;
    };
    let started = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) => {}
            Err(_) => {
                terminate_process_group(&mut child);
                return false;
            }
        }
        if started.elapsed() >= std::time::Duration::from_secs(30) {
            terminate_process_group(&mut child);
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// Probe a repository without ever prompting for credentials.
fn probe_repository(url: &str) -> bool {
    run_git_probe(&["ls-remote", url])
}

/// Probe that a named branch exists without prompting for credentials.
fn probe_branch(url: &str, ref_name: &str) -> bool {
    let pattern = format!("refs/heads/{ref_name}");
    run_git_probe(&["ls-remote", "--exit-code", "--heads", url, &pattern])
}

/// Run an interactive command with the terminal attached.
fn run_attached(
    program: &str,
    args: &[String],
    current_dir: Option<&std::path::Path>,
    envs: &[(&str, &str)],
) -> Result<(), String> {
    let mut command = std::process::Command::new(program);
    command.args(args);
    if let Some(dir) = current_dir {
        command.current_dir(dir);
    }
    for (key, value) in envs {
        command.env(key, value);
    }
    crate::backend::apply_child_path(&mut command);
    let status = command
        .status()
        .map_err(|e| format!("failed to spawn {program}: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{program} exited {status}"))
    }
}

/// Stage 4: make sure `git` can reach the config repository.
fn ensure_repository_access(source: &ConfigSource, mise: &str) -> Result<(), String> {
    let probe_url = source.base_url();
    if source.kind == SourceKind::File || probe_repository(probe_url) {
        return Ok(());
    }
    match source.kind {
        SourceKind::GithubHttps => {
            let work = std::env::temp_dir().join(format!("emc-gh-{}", std::process::id()));
            std::fs::create_dir_all(&work)
                .map_err(|e| format!("cannot create {}: {e}", work.display()))?;
            let work_str = work.to_string_lossy().into_owned();
            let outcome = (|| {
                let envs = [
                    ("MISE_CONFIG_DIR", work_str.as_str()),
                    ("MISE_CEILING_PATHS", work_str.as_str()),
                ];
                run_attached(
                    mise,
                    &gh_exec_args(&[
                        "auth",
                        "login",
                        "--hostname",
                        "github.com",
                        "--git-protocol",
                        "https",
                        "--web",
                    ]),
                    Some(&work),
                    &envs,
                )
                .map_err(|e| format!("GitHub sign-in failed: {e}"))?;
                run_attached(
                    mise,
                    &gh_exec_args(&["auth", "setup-git", "--hostname", "github.com"]),
                    Some(&work),
                    &envs,
                )
                .map_err(|e| format!("Failed to register gh as the git credential helper: {e}"))
            })();
            let _ = std::fs::remove_dir_all(&work);
            outcome?;
            if probe_repository(probe_url) {
                Ok(())
            } else {
                Err(format!(
                    "Cannot reach {} after signing in. Check the repository name and that your \
                     account can read it, then rerun this command.",
                    probe_url
                ))
            }
        }
        SourceKind::GithubSsh | SourceKind::OtherSsh => Err(format!(
            "Cannot reach {} over SSH. Register an SSH key with the host, load it in \
             ssh-agent, check it with `ssh -T <user>@<host>`, then rerun this command.",
            source.url
        )),
        SourceKind::OtherHttps | SourceKind::File => Err(format!(
            "Cannot reach {}. Configure git credentials for that host, then rerun this command.",
            source.url
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(source: Option<&str>) -> SetupConfig {
        SetupConfig {
            config_dir: "/cfg".into(),
            mise_bin: "/bin/mise".into(),
            home: "/home".into(),
            source: source.map(|s| ConfigSource::parse(s).expect("source")),
            base_modules: None,
        }
    }

    fn commands(stage: &SetupStage) -> Vec<String> {
        stage.commands.iter().map(|c| c.to_string()).collect()
    }

    #[test]
    fn plan_has_six_numbered_stages() {
        let plan = setup_plan(&cfg(Some("OWNER/REPO")));
        let numbers: Vec<u8> = plan.iter().map(|s| s.number).collect();
        assert_eq!(numbers, [1, 2, 3, 4, 5, 6]);
        assert_eq!(plan[3].title, "Repository access");
        assert_eq!(usize::from(STAGE_COUNT), plan.len());
    }

    #[test]
    fn stage_6_does_not_set_emc_apply() {
        let src = include_str!("setup.rs");
        let start = src
            .find("no base modules to apply")
            .expect("stage 6 marker");
        let rest = &src[start..];
        let end = rest.find("base modules failed").expect("stage 6 command");
        let stage6 = &rest[..end];
        assert!(
            !stage6.contains(".env(\"EMC_APPLY\""),
            "stage 6 must not set EMC_APPLY"
        );
        assert!(
            !stage6.contains("stream_child"),
            "stage 6 must not go through stream_child"
        );
    }

    #[test]
    fn github_https_access_stage_probes_then_falls_back_to_gh() {
        let plan = setup_plan(&cfg(Some("OWNER/REPO")));
        let probe = "GIT_TERMINAL_PROMPT=0 GIT_SSH_COMMAND='ssh -o BatchMode=yes -o ConnectTimeout=10' /usr/bin/git ls-remote https://github.com/OWNER/REPO.git";
        assert_eq!(
            commands(&plan[3]),
            [
                probe,
                "/bin/mise --no-config --no-env --no-hooks exec gh@2.108.0 -- gh auth login --hostname github.com --git-protocol https --web",
                "/bin/mise --no-config --no-env --no-hooks exec gh@2.108.0 -- gh auth setup-git --hostname github.com",
                probe,
            ]
        );
    }

    #[test]
    fn ssh_access_stage_only_probes() {
        let plan = setup_plan(&cfg(Some("git@github.com:OWNER/REPO.git")));
        assert_eq!(
            commands(&plan[3]),
            [
                "GIT_TERMINAL_PROMPT=0 GIT_SSH_COMMAND='ssh -o BatchMode=yes -o ConnectTimeout=10' /usr/bin/git ls-remote git@github.com:OWNER/REPO.git"
            ]
        );
    }

    #[test]
    fn file_and_missing_sources_skip_the_probe() {
        assert!(
            setup_plan(&cfg(Some("file:///tmp/repo")))[3]
                .commands
                .is_empty()
        );
        assert!(setup_plan(&cfg(None))[3].commands.is_empty());
    }

    #[test]
    fn ref_sources_probe_the_base_url_and_keep_the_ref_for_adoption() {
        let plan = setup_plan(&cfg(Some("OWNER/REPO?ref=laptop")));
        assert_eq!(
            commands(&plan[3])[0],
            "GIT_TERMINAL_PROMPT=0 GIT_SSH_COMMAND='ssh -o BatchMode=yes -o ConnectTimeout=10' /usr/bin/git ls-remote https://github.com/OWNER/REPO.git"
        );
        assert_eq!(
            commands(&plan[4])[0],
            "GIT_TERMINAL_PROMPT=0 GIT_SSH_COMMAND='ssh -o BatchMode=yes -o ConnectTimeout=10' /usr/bin/git ls-remote --exit-code --heads https://github.com/OWNER/REPO.git refs/heads/laptop"
        );
        assert!(commands(&plan[4])[1].contains(
            "/usr/bin/git clone --branch laptop -- https://github.com/OWNER/REPO.git /cfg"
        ));
    }

    #[test]
    fn adopt_stage_uses_the_normalized_source() {
        let plan = setup_plan(&cfg(Some("OWNER/REPO")));
        assert_eq!(
            commands(&plan[4]),
            [
                "GIT_TERMINAL_PROMPT=0 GIT_SSH_COMMAND='ssh -o BatchMode=yes -o ConnectTimeout=10' /usr/bin/git clone -- https://github.com/OWNER/REPO.git /cfg"
            ]
        );
    }

    #[test]
    fn base_modules_stage_follows_the_headers_when_known() {
        let mut c = cfg(None);
        assert_eq!(
            commands(&setup_plan(&c)[5]),
            [
                "MISE_CONFIG_DIR=/cfg MISE_CEILING_PATHS=/cfg /bin/mise -E <base_modules> bootstrap --upgrade"
            ]
        );
        c.base_modules = Some(vec!["foundation".into(), "extra".into()]);
        assert_eq!(
            commands(&setup_plan(&c)[5]),
            [
                "MISE_CONFIG_DIR=/cfg MISE_CEILING_PATHS=/cfg /bin/mise -E foundation -E extra bootstrap --upgrade"
            ]
        );
        c.base_modules = Some(Vec::new());
        assert!(setup_plan(&c)[5].commands.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn symlink_components_and_miserc_symlinks_are_rejected() {
        let base = std::fs::canonicalize(std::env::temp_dir()).expect("canonical temp");
        let root = base.join(format!("emc-setup-symlink-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let real = root.join("real");
        std::fs::create_dir_all(&real).expect("mkdir");
        let link = root.join("link");
        std::os::unix::fs::symlink(&real, &link).expect("symlink");
        let err = reject_symlink_components(&link.join("child")).expect_err("symlink path");
        assert!(err.contains("symlink"), "{err}");
        let config_dir = real.join("cfg");
        std::fs::create_dir_all(&config_dir).expect("mkdir cfg");
        let outside = real.join("outside.toml");
        std::fs::write(&outside, "x").expect("write");
        std::os::unix::fs::symlink(&outside, config_dir.join("miserc.local.toml"))
            .expect("symlink miserc");
        let err = validate_config_checkout(&config_dir).expect_err("symlink miserc");
        assert!(err.contains("miserc.local.toml"), "{err}");
        assert!(err.contains("symlink"), "{err}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sanitized_git_command_strips_inherited_git_variables() {
        let vars = [
            ("GIT_CONFIG_COUNT", "1"),
            ("GIT_CONFIG_KEY_0", "url.file:///tmp/x.insteadOf"),
            ("GIT_CONFIG_VALUE_0", "https://example.invalid/repo"),
            ("GIT_DIR", "/tmp/x"),
            ("GIT_CONFIG_GLOBAL", "/tmp/gitconfig"),
            ("PATH", "/usr/bin"),
        ]
        .into_iter()
        .map(|(key, value)| {
            (
                std::ffi::OsString::from(key),
                std::ffi::OsString::from(value),
            )
        });
        let command = git_command_with_env(vars);
        let envs: Vec<_> = command.get_envs().collect();
        for key in [
            "GIT_CONFIG_COUNT",
            "GIT_CONFIG_KEY_0",
            "GIT_CONFIG_VALUE_0",
            "GIT_DIR",
            "GIT_CONFIG_GLOBAL",
        ] {
            assert!(
                envs.iter()
                    .any(|(name, value)| { *name == std::ffi::OsStr::new(key) && value.is_none() }),
                "{key} must be removed: {envs:?}"
            );
        }
        assert_eq!(
            envs.iter()
                .find(|(name, _)| *name == std::ffi::OsStr::new("GIT_TERMINAL_PROMPT"))
                .and_then(|(_, value)| *value),
            Some(std::ffi::OsStr::new("0"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn clone_origin_check_ignores_instead_of_rewrites() {
        let base = std::fs::canonicalize(std::env::temp_dir()).expect("canonical temp");
        let root = base.join(format!("emc-setup-origin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let src = root.join("src");
        let home = root.join("home");
        let clone = root.join("clone");
        std::fs::create_dir_all(&src).expect("mkdir src");
        std::fs::create_dir_all(&home).expect("mkdir home");
        let run = |args: &[&str]| {
            let out = sanitized_git_command()
                .env("HOME", &home)
                .env("XDG_CONFIG_HOME", &home)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args(args)
                .output()
                .expect("git runs");
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run(&["init", "-q", &src.display().to_string()]);
        run(&[
            "-C",
            &src.display().to_string(),
            "-c",
            "user.email=test@example.com",
            "-c",
            "user.name=Test",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ]);
        std::fs::write(
            home.join(".gitconfig"),
            format!(
                "[url \"file://{}\"]\n\tinsteadOf = https://example.invalid/repo\n",
                src.display()
            ),
        )
        .expect("write gitconfig");
        let out = sanitized_git_command()
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["clone", "-q", "https://example.invalid/repo"])
            .arg(&clone)
            .output()
            .expect("git clone runs");
        assert!(
            out.status.success(),
            "rewritten clone succeeds: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let origin = capture_git_origin_in(&clone, Some(&home))
            .expect("stored origin reads without rewrite");
        assert_eq!(origin, "https://example.invalid/repo");
        let source = ConfigSource::parse("https://example.invalid/repo").expect("source");
        assert!(check_clone_origin(&source, &origin).is_ok());
        let mismatch = check_clone_origin(&source, "https://example.invalid/other")
            .expect_err("mismatched origin is rejected");
        assert!(mismatch.contains("does not match"), "{mismatch}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn needs_adoption_when_dir_missing_or_empty() {
        let dir = std::env::temp_dir().join(format!("emc-setup-adopt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut c = cfg(None);
        c.config_dir = dir.clone();
        assert!(c.needs_adoption());
        std::fs::create_dir_all(&dir).expect("mkdir");
        assert!(c.needs_adoption());
        std::fs::write(dir.join("x"), "").expect("write");
        assert!(!c.needs_adoption());
        std::fs::remove_dir_all(&dir).ok();
    }
}
