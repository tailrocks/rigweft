//! App-level tests: flows, keys, exit codes and what each screen renders.

use super::*;
use crate::backend::mock::MockBackend;
use ratatui::crossterm::event::{KeyCode, KeyModifiers};
use termrock::core::event::Key;
use termrock::runtime::Application;

fn key(code: KeyCode) -> Key {
    Key {
        code,
        mods: KeyModifiers::empty(),
    }
}

fn char_key(c: char) -> Key {
    Key {
        code: KeyCode::Char(c),
        mods: KeyModifiers::empty(),
    }
}

fn mock_app() -> App {
    mock_app_with(
        MockBackend::new()
            .with_origin("brew", "jq", &["alpha"])
            .with_origin("brew", "rg", &["beta"]),
    )
}

static APP_TEST_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn unique_test_dir(prefix: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "emc-test-{prefix}-{}-{}",
        std::process::id(),
        APP_TEST_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir
}

fn mock_app_with(backend: MockBackend) -> App {
    let dir = unique_test_dir("app");
    write_manifest(
        &dir,
        &[("alpha", "First module"), ("beta", "Second module")],
    );
    std::fs::write(
        dir.join("miserc.local.toml"),
        "env = [\"alpha\", \"beta\"]\n",
    )
    .expect("write local");
    let backend: Arc<dyn Backend> = Arc::new(backend);
    let mut app = App::new_with_envs(backend, &dir, &["alpha".to_string(), "beta".to_string()])
        .expect("app builds");
    app.arm_delay = Duration::ZERO;
    app
}

fn write_manifest(dir: &Path, modules: &[(&str, &str)]) {
    std::fs::write(
        dir.join("config.toml"),
        "#: schema = 1\n#: name = \"test\"\n",
    )
    .expect("write config.toml");
    for (index, (name, description)) in modules.iter().enumerate() {
        let text = format!(
            "#: description = \"{description}\"\n#: order = {}\n",
            index + 1
        );
        std::fs::write(dir.join(format!("config.{name}.toml")), text).expect("write module");
    }
}

fn mock_app_many_groups() -> App {
    let dir = unique_test_dir("groups");
    write_manifest(
        &dir,
        &[
            ("e0", "Zero"),
            ("e1", "One"),
            ("e2", "Two"),
            ("e3", "Three"),
            ("e4", "Four"),
            ("e5", "Five"),
        ],
    );
    std::fs::write(dir.join("miserc.local.toml"), "").expect("write local");
    let mut backend = MockBackend::new();
    for i in 0..6 {
        backend = backend.with_origin("brew", &format!("pkg{i}"), &[&format!("e{i}")]);
    }
    App::new_with_envs(
        Arc::new(backend),
        &dir,
        &["e0", "e1", "e2", "e3", "e4", "e5"]
            .iter()
            .map(|name| (*name).to_string())
            .collect::<Vec<_>>(),
    )
    .expect("app builds")
}

fn draw(app: &mut App, terminal: &mut ratatui::Terminal<ratatui::backend::TestBackend>) {
    terminal.draw(|frame| app.render(frame)).expect("draw app");
}

fn buffer_text(terminal: &ratatui::Terminal<ratatui::backend::TestBackend>) -> String {
    let buffer = terminal.backend().buffer();
    (0..buffer.area.height)
        .map(|y| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn click_id(app: &mut App, id: WidgetId) {
    let area = app
        .shell
        .hits
        .regions()
        .iter()
        .find(|region| region.id == id)
        .map(|region| region.area)
        .unwrap_or_else(|| panic!("missing hit region for {id:?}"));
    let pos = ratatui::layout::Position::new(area.x + area.width / 2, area.y + area.height / 2);
    app.handle(Input::Mouse(termrock::core::event::Mouse::new(
        termrock::core::event::MouseKind::Down,
        pos,
    )));
    app.handle(Input::Mouse(termrock::core::event::Mouse::new(
        termrock::core::event::MouseKind::Up,
        pos,
    )));
}

fn base64(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

// ---- drivers -------------------------------------------------------------

fn wait_until(app: &mut App, what: &str, done: impl Fn(&App) -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !done(app) {
        app.pump();
        assert!(std::time::Instant::now() < deadline, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Pump until the Review screen has finished its check.
fn wait_review(app: &mut App) {
    wait_until(
        app,
        "review check",
        |a| !matches!(&a.screen, Screen::Packages(o) if o.state.is_checking()),
    );
}

/// Pump until the Result screen has finished its check.
fn wait_check(app: &mut App) {
    wait_until(
        app,
        "result check",
        |a| !matches!(&a.screen, Screen::Result(o) if o.state.is_checking()),
    );
}

/// Pump until the apply stopped, or moved on to the Result screen.
fn finish_apply(app: &mut App) {
    wait_until(
        app,
        "apply outcome",
        |a| !matches!(&a.screen, Screen::Apply(o) if o.state.outcome().is_none()),
    );
}

fn to_review(app: &mut App) {
    app.handle_key(&key(KeyCode::Enter));
    assert_eq!(app.screen_name(), "packages");
    wait_review(app);
}

fn start_apply(app: &mut App) {
    to_review(app);
    app.handle_key(&key(KeyCode::Enter));
    assert_eq!(app.screen_name(), "apply");
}

fn to_result(app: &mut App) {
    start_apply(app);
    finish_apply(app);
    assert_eq!(app.screen_name(), "result", "success moves on by itself");
    wait_check(app);
}

fn fixture_report(name: &str) -> crate::status::StatusReport {
    let text = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name),
    )
    .expect("fixture readable");
    crate::status::StatusReport::parse(&text, crate::backend::mock::MOCK_CHECKED_AT)
        .expect("fixture parses")
}

fn app_with_status(name: &str) -> App {
    mock_app_with(
        MockBackend::new()
            .with_origin("brew", "jq", &["alpha"])
            .with_status_sequence(vec![fixture_report(name)]),
    )
}

/// An app whose `status` calls return these reports in order. The Review
/// screen's check consumes the first, so it is listed twice: the Result
/// screen's first check sees it too.
fn app_with_sequence(reports: &[&str]) -> (App, MockBackend) {
    let mut sequence = vec![fixture_report(reports[0])];
    sequence.extend(reports.iter().map(|n| fixture_report(n)));
    let mock = MockBackend::new()
        .with_origin("brew", "jq", &["alpha"])
        .with_status_sequence(sequence);
    let probe = mock.clone();
    (mock_app_with(mock), probe)
}

fn render(app: &mut App, w: u16, h: u16) -> String {
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).expect("terminal");
    draw(app, &mut terminal);
    buffer_text(&terminal)
}

// ---- step 1 --------------------------------------------------------------

#[test]
fn step1_reads_as_choose_modules_with_one_primary_line() {
    let mut app = mock_app();
    let screen = render(&mut app, 100, 30);
    assert!(screen.contains("Step 1 of 4 · Choose modules"), "{screen}");
    assert!(
        screen.contains("Nothing changes until you confirm"),
        "{screen}"
    );
    assert!(screen.contains("Enter  Review 2 modules"), "{screen}");
    assert!(screen.contains("2 of 2 selected"), "{screen}");
    assert!(screen.contains("Search"), "{screen}");
}

#[test]
fn step1_empty_selection_says_what_to_do_and_enter_waits() {
    let mut app = mock_app();
    app.handle_key(&char_key('n'));
    let screen = render(&mut app, 100, 30);
    assert!(
        screen.contains("Select at least one module (Space)"),
        "{screen}"
    );
    app.handle_key(&key(KeyCode::Enter));
    assert_eq!(app.screen_name(), "modules");
}

#[test]
fn step1_counts_selected_modules_hidden_by_search_and_explains_no_match() {
    let mut app = mock_app();
    app.handle_key(&char_key('/'));
    for c in "beta".chars() {
        app.handle_key(&char_key(c));
    }
    let screen = render(&mut app, 100, 30);
    assert!(screen.contains("1 selected hidden by search"), "{screen}");
    for _ in 0..4 {
        app.handle_key(&key(KeyCode::Backspace));
    }
    for c in "zzz".chars() {
        app.handle_key(&char_key(c));
    }
    let screen = render(&mut app, 100, 30);
    assert!(
        screen.contains("No modules match 'zzz'. Esc clears the search."),
        "{screen}"
    );
}

#[test]
fn step1_narrow_terminal_moves_the_focused_module_details_under_the_list() {
    let mut app = mock_app();
    let screen = render(&mut app, 80, 24);
    assert!(screen.contains("about"), "{screen}");
    assert!(screen.contains("First module"), "{screen}");
    assert!(screen.contains("1 package"), "{screen}");
    assert!(!screen.contains('…'), "nothing is cut: {screen}");
}

#[test]
fn step1_quit_before_any_work_exits_zero() {
    for quit in [key(KeyCode::Esc), char_key('q')] {
        let mut app = mock_app();
        app.handle_key(&quit);
        assert!(app.quit());
        assert_eq!(app.exit_code(), Some(0));
    }
}

#[test]
fn step1_review_uses_only_modules_left_selected() {
    let mut app = mock_app();
    app.handle_key(&Key {
        code: KeyCode::Char('a'),
        mods: KeyModifiers::CONTROL,
    });
    assert!(render(&mut app, 80, 24).contains("0 of 2 selected"));
    app.handle_key(&key(KeyCode::Down));
    app.handle_key(&char_key(' '));
    to_review(&mut app);
    assert_eq!(app.selected, vec!["beta".to_string()]);
}

#[test]
fn step1_the_review_button_in_the_detail_pane_still_works_with_the_pointer() {
    let mut app = mock_app();
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).expect("terminal");
    draw(&mut app, &mut terminal);
    click_id(&mut app, WidgetId::of("emc.s1.detail").sub("continue"));
    assert_eq!(app.screen_name(), "packages");
}

#[test]
fn step1_bulk_toggle_is_focusable_and_includes_hidden_modules() {
    let mut app = mock_app();
    app.handle_key(&char_key('/'));
    app.handle_key(&char_key('b'));
    app.handle_key(&key(KeyCode::Enter));
    let bulk = WidgetId::of("emc.s1.bulk");
    let screen = render(&mut app, 80, 24);
    assert!(screen.contains("Ctrl+A  Unselect all"), "{screen}");
    assert!(app.shell.ring.contains(bulk));
    app.shell.focus.focus(bulk);
    app.handle_key(&key(KeyCode::Enter));
    let screen = render(&mut app, 80, 24);
    assert!(screen.contains("0 of 2 selected"), "{screen}");
    assert!(screen.contains("Ctrl+A  Select all"), "{screen}");
}

#[test]
fn module_review_button_works_while_search_has_focus() {
    let mut app = mock_app();
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).expect("terminal");
    draw(&mut app, &mut terminal);
    app.handle_key(&char_key('/'));
    app.handle_key(&char_key('b'));
    draw(&mut app, &mut terminal);
    click_id(&mut app, crate::screens::paint::PRIMARY);
    assert_eq!(app.screen_name(), "packages");
    assert_eq!(app.selected, ["alpha", "beta"]);
}

#[test]
fn step1_wheel_reveals_later_modules() {
    let mut app = mock_app_many_groups();
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 22)).expect("terminal");
    draw(&mut app, &mut terminal);
    let master = WidgetId::of("emc.s1.master");
    let area = app
        .shell
        .hits
        .regions()
        .iter()
        .find(|region| region.id == master)
        .map(|region| region.area)
        .expect("module master hit region");
    let pos = ratatui::layout::Position::new(area.x + 2, area.y + 1);
    for _ in 0..5 {
        app.handle(Input::Mouse(termrock::core::event::Mouse::new(
            termrock::core::event::MouseKind::WheelDown,
            pos,
        )));
        draw(&mut app, &mut terminal);
    }
    assert!(
        buffer_text(&terminal).contains("e5"),
        "the final module is reachable"
    );
}

// ---- step 2 --------------------------------------------------------------

#[test]
fn step2_summarises_the_run_and_lists_only_what_changes() {
    let mut app = mock_app();
    app.handle_key(&char_key('a'));
    to_review(&mut app);
    let screen = render(&mut app, 100, 30);
    assert!(
        screen.contains("Step 2 of 4 · Review and confirm"),
        "{screen}"
    );
    assert!(
        screen.contains("2 modules · 2 packages to install"),
        "{screen}"
    );
    assert!(screen.contains("administrator password once"), "{screen}");
    assert!(screen.contains("Enter  Apply now"), "{screen}");
    assert!(screen.contains("jq"), "{screen}");
    assert!(
        !screen.contains("packages apply"),
        "no CLI syntax leaks: {screen}"
    );
}

#[test]
fn step2_enter_applies_only_after_the_check_and_never_on_a_held_key() {
    let mut app = mock_app_with(
        MockBackend::new()
            .with_origin("brew", "jq", &["alpha"])
            .with_status_delay(Duration::from_millis(200)),
    );
    app.arm_delay = DEFAULT_ARM_DELAY;
    app.handle_key(&key(KeyCode::Enter));
    assert_eq!(app.screen_name(), "packages");
    assert!(render(&mut app, 100, 30).contains("Checking"));
    app.handle_key(&key(KeyCode::Enter));
    assert_eq!(
        app.screen_name(),
        "packages",
        "Enter while checking does nothing"
    );
    wait_review(&mut app);
    app.handle_key(&key(KeyCode::Enter));
    assert_eq!(
        app.screen_name(),
        "packages",
        "a key held down from the previous screen must not start a real apply"
    );
    std::thread::sleep(DEFAULT_ARM_DELAY + Duration::from_millis(50));
    app.handle_key(&key(KeyCode::Enter));
    assert_eq!(app.screen_name(), "apply");
}

#[test]
fn step2_space_skips_a_package_this_time_and_the_apply_leaves_it_out() {
    let probe_backend = MockBackend::new()
        .with_origin("brew", "jq", &["alpha"])
        .with_origin("brew", "rg", &["alpha"]);
    let probe = probe_backend.clone();
    let mut app = mock_app_with(probe_backend);
    to_review(&mut app);
    app.handle_key(&char_key(' '));
    let screen = render(&mut app, 100, 30);
    assert!(screen.contains("skipped this time (not saved)"), "{screen}");
    app.handle_key(&key(KeyCode::Enter));
    assert_eq!(probe.requests()[0].keep, vec!["brew:rg"]);
    assert_eq!(app.skipped, vec!["brew:jq"]);
}

#[test]
fn step2_skipping_a_package_with_a_kept_removal_is_blocked_and_explained() {
    let backend = MockBackend::new()
        .with_origin("brew", "jq", &["alpha"])
        .with_absent_origin("brew", "old", &["alpha"]);
    let probe = backend.clone();
    let mut app = mock_app_with(backend);
    to_review(&mut app);
    app.handle_key(&char_key(' '));
    app.handle_key(&key(KeyCode::Enter));
    assert_eq!(app.screen_name(), "packages", "conflict stays in review");
    assert!(probe.requests().is_empty());
    let screen = render(&mut app, 100, 30);
    assert!(
        screen.contains("Cannot skip packages while removing one"),
        "{screen}"
    );
    app.handle_key(&char_key(' '));
    assert!(!render(&mut app, 100, 30).contains("Cannot skip packages while removing one"));
    app.handle_key(&key(KeyCode::Enter));
    assert_eq!(app.screen_name(), "apply");
    let request = &probe.requests()[0];
    assert!(request.full_bootstrap);
    assert!(request.packages_all);
    assert_eq!(request.keep, vec!["brew:jq", "brew:old"]);
}

#[test]
fn step3_retry_after_full_bootstrap_removal_failure_runs_bare_packages() {
    let backend = MockBackend::new()
        .with_origin("brew", "jq", &["alpha"])
        .with_absent_origin("brew", "old", &["alpha"])
        .with_failure(crate::backend::ApplyPhase::Packages);
    let probe = backend.clone();
    let mut app = mock_app_with(backend);
    start_apply(&mut app);
    finish_apply(&mut app);
    assert_eq!(app.screen_name(), "apply", "packages failed");
    assert!(probe.requests()[0].full_bootstrap);
    assert!(probe.requests()[0].packages_all);
    app.handle_key(&key(KeyCode::Enter));
    assert_eq!(app.screen_name(), "apply");
    let requests = probe.requests();
    assert_eq!(requests.len(), 2);
    assert!(!requests[1].run_base);
    assert!(!requests[1].full_bootstrap);
    assert!(requests[1].packages_all);
    assert_eq!(requests[1].keep, vec!["brew:jq", "brew:old"]);
    finish_apply(&mut app);
}

#[test]
fn step3_review_with_a_kept_removal_requests_bare_packages_apply() {
    let backend = MockBackend::new()
        .with_origin("brew", "jq", &["alpha"])
        .with_absent_origin("brew", "old", &["alpha"])
        .with_failure(crate::backend::ApplyPhase::Packages);
    let probe = backend.clone();
    let mut app = mock_app_with(backend);
    start_apply(&mut app);
    finish_apply(&mut app);
    assert_eq!(app.screen_name(), "apply", "packages failed");
    app.handle_key(&key(KeyCode::Esc));
    assert_eq!(app.screen_name(), "packages");
    wait_review(&mut app);
    app.handle_key(&key(KeyCode::Enter));
    assert_eq!(app.screen_name(), "apply");
    let requests = probe.requests();
    assert_eq!(requests.len(), 2);
    assert!(!requests[1].run_base);
    assert!(!requests[1].full_bootstrap);
    assert!(requests[1].packages_all);
    assert_eq!(requests[1].keep, vec!["brew:jq", "brew:old"]);
}

#[test]
fn step2_esc_goes_back_keeping_the_selection_and_q_exits_zero() {
    let mut app = mock_app();
    app.handle_key(&char_key('a'));
    to_review(&mut app);
    app.handle_key(&key(KeyCode::Esc));
    assert_eq!(app.screen_name(), "modules");
    assert!(render(&mut app, 100, 30).contains("2 of 2 selected"));
    to_review(&mut app);
    app.handle_key(&char_key('q'));
    assert!(app.quit());
    assert_eq!(app.exit_code(), Some(0));
}

// ---- step 3 --------------------------------------------------------------

#[test]
fn step3_authenticates_before_apply_and_retries_a_failed_prompt() {
    let backend = MockBackend::new().with_authentication_required();
    let probe = backend.clone();
    let mut app = mock_app_with(backend);
    to_review(&mut app);
    assert!(!app.authentication_pending());
    app.handle_key(&key(KeyCode::Enter));
    assert!(app.authentication_pending());
    assert!(app.quit(), "restore the terminal before prompting");
    assert!(probe.requests().is_empty());

    app.finish_authentication(Err(BackendError::Authentication(
        "sudo: authentication cancelled".to_string(),
    )));
    assert!(!app.authentication_pending());
    assert!(!app.quit());
    assert!(probe.requests().is_empty());
    let screen = render(&mut app, 100, 30);
    assert!(
        screen.contains("Stopped at: Administrator access"),
        "{screen}"
    );
    assert!(screen.contains("Try again"), "{screen}");

    app.handle_key(&key(KeyCode::Enter));
    assert!(app.authentication_pending());
    assert!(app.quit());
    app.finish_authentication(Ok(()));
    assert!(!app.authentication_pending());
    assert!(!app.quit());
    assert_eq!(probe.requests().len(), 1);
    finish_apply(&mut app);
}

#[test]
fn step3_success_moves_on_to_the_result_without_another_enter() {
    let mut app = mock_app();
    to_result(&mut app);
}

#[test]
fn step3_running_shows_the_plain_word_rail_and_how_to_stop() {
    let mut app = mock_app_with(
        MockBackend::new()
            .with_origin("brew", "jq", &["alpha"])
            .with_apply_delay(Duration::from_secs(5)),
    );
    start_apply(&mut app);
    let screen = render(&mut app, 100, 30);
    assert!(screen.contains("Step 3 of 4 · Applying"), "{screen}");
    assert!(
        screen.contains("Setting up your Mac. Keep this window open."),
        "{screen}"
    );
    for label in [
        "Administrator access",
        "Modules and settings",
        "Packages",
        "Check result",
    ] {
        assert!(screen.contains(label), "{label}: {screen}");
    }
    assert!(screen.contains("Esc  Stop (asks first)"), "{screen}");
    app.handle_key(&key(KeyCode::Esc));
    let screen = render(&mut app, 100, 30);
    assert!(screen.contains("Stop applying?"), "{screen}");
}

#[test]
fn step3_stop_confirm_cancels_and_offers_try_again_copy_and_quit() {
    let mut app = mock_app_with(
        MockBackend::new()
            .with_origin("brew", "jq", &["alpha"])
            .with_apply_delay(Duration::from_secs(5)),
    );
    start_apply(&mut app);
    app.handle_key(&key(KeyCode::Esc));
    app.handle_key(&key(KeyCode::Esc));
    assert!(
        matches!(&app.screen, Screen::Apply(o) if !o.state.cancel_armed()),
        "Esc keeps going"
    );
    app.handle_key(&char_key('q'));
    app.handle_key(&key(KeyCode::Right));
    app.handle_key(&key(KeyCode::Enter));
    finish_apply(&mut app);
    assert_eq!(
        app.screen_name(),
        "apply",
        "a stop stays on the Applying screen"
    );
    let screen = render(&mut app, 100, 30);
    assert!(
        screen.contains("Stopped. Some changes may already have been made."),
        "{screen}"
    );
    assert!(screen.contains("Enter  Try again"), "{screen}");
    assert!(screen.contains("c copy command"), "{screen}");
    let _ = app.take_output();
    app.handle_key(&char_key('c'));
    assert!(
        !app.take_output().is_empty(),
        "the command reaches the clipboard"
    );
    app.handle_key(&char_key('q'));
    assert!(app.quit());
    assert_eq!(app.exit_code(), Some(1));
}

#[test]
fn step3_package_failure_names_the_error_and_retries_only_packages() {
    let backend = MockBackend::new()
        .with_origin("brew", "jq", &["alpha"])
        .with_failure(crate::backend::ApplyPhase::Packages);
    let probe = backend.clone();
    let mut app = mock_app_with(backend);
    start_apply(&mut app);
    finish_apply(&mut app);
    let screen = render(&mut app, 100, 30);
    assert!(
        screen.contains("Stopped at: Packages (exit code 1)"),
        "{screen}"
    );
    assert!(screen.contains("Enter  Try again"), "{screen}");
    assert!(
        screen.contains("! mock: Packages failed (scripted)"),
        "{screen}"
    );
    assert!(screen.contains("Esc  Review packages"), "{screen}");
    app.handle_key(&key(KeyCode::Enter));
    assert_eq!(app.screen_name(), "apply");
    let requests = probe.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests[1],
        ApplyRequest {
            run_base: false,
            full_bootstrap: false,
            packages_all: false,
            ..requests[0].clone()
        }
    );
}

#[test]
fn step3_review_keeps_package_choices_and_does_not_replay_the_base() {
    let backend = MockBackend::new()
        .with_origin("brew", "jq", &["alpha"])
        .with_origin("brew", "rg", &["beta"])
        .with_follow_up_log()
        .with_failure(crate::backend::ApplyPhase::Packages);
    let probe = backend.clone();
    let mut app = mock_app_with(backend);
    to_review(&mut app);
    app.handle_key(&char_key(' '));
    app.handle_key(&key(KeyCode::Enter));
    finish_apply(&mut app);

    app.handle_key(&key(KeyCode::Esc));
    assert_eq!(app.screen_name(), "packages");
    wait_review(&mut app);
    let Screen::Packages(owner) = &app.screen else {
        panic!("expected package review");
    };
    assert_eq!(owner.state.skipped_specs(), ["brew:jq"]);
    assert_eq!(owner.state.install_specs(), ["brew:rg"]);
    app.handle_key(&char_key(' '));
    app.handle_key(&key(KeyCode::Down));
    app.handle_key(&char_key(' '));
    app.handle_key(&key(KeyCode::Enter));
    let requests = probe.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].keep, ["brew:jq"]);
    assert_eq!(requests[1].envs, requests[0].envs);
    assert!(!requests[1].run_base);
    finish_apply(&mut app);

    app.handle_key(&key(KeyCode::Esc));
    wait_review(&mut app);
    app.handle_key(&char_key('n'));
    app.handle_key(&key(KeyCode::Enter));
    assert_eq!(app.screen_name(), "result");
    assert_eq!(probe.requests().len(), 2);
    assert_eq!(app.skipped, ["brew:jq", "brew:rg"]);
    wait_check(&mut app);
    assert!(
        app.exit_summary()
            .iter()
            .any(|line| line.contains("killall Dock Finder SystemUIServer")),
        "the completed base phase's follow-ups survive two package failures"
    );
}

#[test]
fn step3_viewport_scrolling_anchors_during_new_output() {
    let mut app = mock_app_with(
        MockBackend::new()
            .with_origin("brew", "jq", &["alpha"])
            .with_apply_delay(Duration::from_secs(5)),
    );
    start_apply(&mut app);
    for seq in 1..=40 {
        app.feed_external(&External::new(crate::backend::ApplyLine {
            seq,
            stream: crate::backend::Stream::Stdout,
            text: format!("line {seq}"),
        }));
    }
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).expect("terminal");
    draw(&mut app, &mut terminal);
    app.handle_key(&key(KeyCode::Up));
    let Screen::Apply(owner) = &mut app.screen else {
        panic!("expected apply")
    };
    assert!(!owner.viewport.follow);
    let offset = owner.viewport.scroll.offset;
    app.feed_external(&External::new(crate::backend::ApplyLine {
        seq: 41,
        stream: crate::backend::Stream::Stdout,
        text: "line 41".to_string(),
    }));
    draw(&mut app, &mut terminal);
    let Screen::Apply(owner) = &mut app.screen else {
        panic!("expected apply")
    };
    assert_eq!(owner.viewport.scroll.offset, offset);
    app.handle_key(&key(KeyCode::End));
    let Screen::Apply(owner) = &app.screen else {
        panic!("expected apply")
    };
    assert!(owner.viewport.follow);
}

// ---- step 4 --------------------------------------------------------------

#[test]
fn result_shows_checking_at_once_then_the_checked_time() {
    let mut app = mock_app_with(
        MockBackend::new()
            .with_origin("brew", "jq", &["alpha"])
            .with_status_delay(Duration::from_millis(300)),
    );
    start_apply(&mut app);
    finish_apply(&mut app);
    // The Review check also takes 300 ms; the Result check starts now.
    let started = std::time::Instant::now();
    let screen = render(&mut app, 100, 30);
    assert!(started.elapsed() < Duration::from_millis(100));
    assert!(screen.contains("Step 4 of 4 · Checking"), "{screen}");
    assert!(screen.contains("Checking your Mac"), "{screen}");
    assert!(!screen.contains("Checked "), "{screen}");
    wait_check(&mut app);
    let done = render(&mut app, 100, 30);
    assert!(done.contains("Checked 12:04:31"), "{done}");
    assert!(!done.contains("Checking your Mac"), "{done}");
}

#[test]
fn recheck_shows_checking_again_with_the_check_number() {
    let mut app = app_with_status("status-one-differs.json");
    to_result(&mut app);
    app.handle_key(&char_key('R'));
    assert!(render(&mut app, 100, 30).contains("Checking your Mac"));
    wait_check(&mut app);
    assert!(render(&mut app, 100, 30).contains("(check #2)"));
}

#[test]
fn result_shows_up_to_date_for_sixty_six_already_set_defaults() {
    let mut app = app_with_status("status-applied.json");
    to_result(&mut app);
    let screen = render(&mut app, 100, 30);
    assert!(screen.contains("Step 4 of 4 · Done"), "{screen}");
    assert!(screen.contains("Your Mac is set up"), "{screen}");
    assert!(screen.contains("Enter  Finish and exit"), "{screen}");
    assert!(!screen.contains("Needs your attention"), "{screen}");
    assert!(!screen.contains("pending"), "{screen}");
    app.handle_key(&key(KeyCode::Enter));
    assert!(app.quit());
    assert_eq!(app.exit_code(), Some(0));
}

#[test]
fn result_names_the_single_differing_value_and_quit_exits_three() {
    let mut app = app_with_status("status-one-differs.json");
    to_result(&mut app);
    let screen = render(&mut app, 100, 30);
    assert!(screen.contains("Step 4 of 4 · Needs attention"), "{screen}");
    assert!(screen.contains("1 of 67 values differs"), "{screen}");
    assert!(screen.contains("com.apple.dock tilesize"), "{screen}");
    assert!(screen.contains("(now 48, wanted 36)"), "{screen}");
    assert!(
        screen.contains("Enter  Apply the 1 pending area again"),
        "{screen}"
    );
    app.handle_key(&char_key('q'));
    assert!(!app.quit(), "q asks first while changes are pending");
    assert!(render(&mut app, 100, 30).contains("Quit with 1 area"));
    app.handle_key(&char_key('y'));
    assert!(app.quit());
    assert_eq!(app.exit_code(), Some(3));
}

#[test]
fn result_with_a_failed_check_says_why_and_exits_one() {
    let mut app = mock_app_with(
        MockBackend::new()
            .with_origin("brew", "jq", &["alpha"])
            .with_status_error("mise exited 1"),
    );
    to_result(&mut app);
    let screen = render(&mut app, 100, 30);
    assert!(screen.contains("Could not check: "), "{screen}");
    assert!(screen.contains("Enter  Check again"), "{screen}");
    app.handle_key(&char_key('q'));
    assert_eq!(app.exit_code(), Some(1));
}

#[test]
fn enter_on_pending_applies_again_for_exactly_those_areas_then_checks() {
    let (mut app, probe) = app_with_sequence(&["status-one-differs.json", "status-applied.json"]);
    to_result(&mut app);
    app.handle_key(&key(KeyCode::Enter));
    assert_eq!(app.screen_name(), "apply", "Enter starts the re-apply");
    let requests = probe.requests();
    assert_eq!(requests.len(), 2, "first apply, then the re-apply");
    let again = &requests[1];
    assert_eq!(again.only_parts, vec!["macos-defaults"]);
    assert!(again.keep.is_empty() && again.run_base && !again.update && !again.upgrade);
    finish_apply(&mut app);
    wait_check(&mut app);
    let done = render(&mut app, 100, 30);
    assert!(done.contains("Step 4 of 4 · Done"), "{done}");
    assert!(!done.contains("Still different"), "{done}");
}

#[test]
fn details_view_shows_the_exact_command_and_enter_runs_it() {
    let (mut app, probe) = app_with_sequence(&["status-one-differs.json", "status-applied.json"]);
    to_result(&mut app);
    app.handle_key(&char_key('d'));
    let screen = render(&mut app, 100, 30);
    assert!(screen.contains("com.apple.dock tilesize"), "{screen}");
    assert!(screen.contains("setting"), "{screen}");
    assert!(
        screen.contains("bootstrap --only macos-defaults"),
        "the command Enter runs is shown: {screen}"
    );
    let _ = app.take_output();
    app.handle_key(&char_key('c'));
    let copied = app.take_output().concat();
    let shown = crate::reapply::commands(
        &*app.backend,
        &crate::reapply::plan(&fixture_report("status-one-differs.json"), &app.selected)
            .expect("pending")
            .request,
    );
    assert!(
        copied.contains(&base64(shown[0].as_bytes())),
        "the copied command is the shown command: {copied:?}"
    );
    app.handle_key(&key(KeyCode::Enter));
    assert_eq!(app.screen_name(), "apply");
    assert_eq!(probe.requests()[1].only_parts, vec!["macos-defaults"]);
}

#[test]
fn still_different_after_applying_stops_the_loop() {
    let (mut app, probe) =
        app_with_sequence(&["status-one-differs.json", "status-one-differs.json"]);
    to_result(&mut app);
    app.handle_key(&key(KeyCode::Enter));
    finish_apply(&mut app);
    wait_check(&mut app);
    let screen = render(&mut app, 100, 30);
    assert!(
        screen.contains("Still different after applying"),
        "{screen}"
    );
    assert!(screen.contains("com.apple.dock tilesize"), "{screen}");
    assert!(screen.contains("Enter  Finish anyway"), "{screen}");
    assert!(!screen.contains("Apply the"), "no second loop: {screen}");
    app.handle_key(&key(KeyCode::Enter));
    assert!(app.quit());
    assert_eq!(app.exit_code(), Some(3));
    assert_eq!(probe.requests().len(), 2, "no third apply");
}

#[test]
fn esc_never_traps_on_a_pending_result() {
    let mut app = app_with_status("status-one-differs.json");
    to_result(&mut app);
    app.handle_key(&key(KeyCode::Esc));
    app.handle_key(&key(KeyCode::Esc));
    assert!(!app.quit(), "Esc dismisses the question");
    app.handle_key(&char_key('q'));
    app.handle_key(&char_key('y'));
    assert!(app.quit());
    assert_eq!(app.exit_code(), Some(3));
}

#[test]
fn follow_ups_from_the_apply_log_are_typed_and_copyable() {
    let mut app = mock_app_with(
        MockBackend::new()
            .with_origin("brew", "jq", &["alpha"])
            .with_follow_up_log(),
    );
    to_result(&mut app);
    let screen = render(&mut app, 100, 30);
    assert!(
        screen.contains("Optional, for your information"),
        "{screen}"
    );
    assert!(
        screen.contains("Restart Dock, Finder and SystemUIServer to show new settings"),
        "{screen}"
    );
    assert!(
        screen.contains("$ killall Dock Finder SystemUIServer"),
        "{screen}"
    );
    assert!(
        screen.contains("Plugin hook skipped: example-plugin/Tool"),
        "{screen}"
    );
    assert!(screen.contains("c copy command"), "{screen}");
    let _ = app.take_output();
    app.handle_key(&char_key('c'));
    let output = app.take_output().concat();
    let payload = base64(b"killall Dock Finder SystemUIServer");
    assert!(
        output.contains(&format!("\x1b]52;c;{payload}")),
        "copy must reach the terminal as OSC 52: {output:?}"
    );
    assert!(render(&mut app, 100, 30).contains("Copied to the clipboard"));
}

// ---- exit -----------------------------------------------------------------

#[test]
fn exit_summary_for_pending_changes_prints_the_change_and_the_exact_command() {
    let mut app = app_with_status("status-one-differs.json");
    to_result(&mut app);
    let lines = app.exit_summary();
    let text = lines.join("\n");
    assert!(text.contains("5 of 6 areas up to date"), "{text}");
    assert!(text.contains("Needs changes: macOS settings"), "{text}");
    assert!(
        text.contains("com.apple.dock tilesize (now 48, wanted 36)"),
        "{text}"
    );
    let shown = crate::reapply::commands(
        &*app.backend,
        &crate::reapply::plan(&fixture_report("status-one-differs.json"), &app.selected)
            .expect("pending")
            .request,
    );
    assert!(
        text.contains(&format!("  $ {}", shown[0])),
        "the printed command is the shown and executed one: {text}"
    );
    let mut out = Vec::new();
    crate::cli::write_exit_summary(&mut out, &lines);
    let printed = String::from_utf8(out).expect("utf8");
    assert!(
        printed.starts_with('\n') && printed.contains("Needs changes"),
        "{printed}"
    );
}

#[test]
fn exit_summary_for_a_clean_machine_lists_follow_up_commands() {
    let mut app = mock_app_with(
        MockBackend::new()
            .with_origin("brew", "jq", &["alpha"])
            .with_follow_up_log(),
    );
    to_result(&mut app);
    let text = app.exit_summary().join("\n");
    assert!(text.contains("Your Mac is set up."), "{text}");
    assert!(
        text.contains("  $ killall Dock Finder SystemUIServer"),
        "{text}"
    );
    assert!(!text.contains("To apply the remaining changes"), "{text}");
}

#[test]
fn exit_summary_after_a_stopped_apply_names_where_and_how_to_try_again() {
    let mut app = mock_app_with(
        MockBackend::new()
            .with_origin("brew", "jq", &["alpha"])
            .with_failure(crate::backend::ApplyPhase::Packages),
    );
    start_apply(&mut app);
    finish_apply(&mut app);
    let text = app.exit_summary().join("\n");
    assert!(
        text.contains("Stopped at: Packages (exit code 1)"),
        "{text}"
    );
    assert!(text.contains("To try again:"), "{text}");
    assert!(
        text.contains("  $ MISE_CONFIG_DIR=/tmp/emc-mock-config mise -C /tmp/emc-mock-config -E alpha -E beta bootstrap packages apply"),
        "{text}"
    );
    assert!(!text.contains("--skip packages"), "{text}");
    assert!(text.contains("Full apply log:"), "{text}");
    app.handle_key(&key(KeyCode::Esc));
    app.handle_key(&char_key('q'));
    assert_eq!(app.exit_code(), Some(1));
    assert_eq!(app.exit_summary().join("\n"), text);
}

#[test]
fn leaving_before_any_work_prints_nothing_and_a_tiny_window_still_quits_cleanly() {
    let mut app = mock_app();
    assert!(app.exit_summary().is_empty());
    app.shell.too_small = true;
    app.handle_key(&char_key('q'));
    assert!(app.quit());
    assert_eq!(app.exit_code(), Some(0));
}

// ---- keys, help, theme ---------------------------------------------------

#[test]
fn question_mark_opens_help_on_every_screen_and_esc_closes_it() {
    let mut app = mock_app();
    app.handle_key(&char_key('?'));
    let screen = render(&mut app, 100, 30);
    assert!(screen.contains("Keys on this screen"), "{screen}");
    assert!(screen.contains("Words used here"), "{screen}");
    assert!(
        screen.contains("module") && screen.contains("a bundle of apps and"),
        "{screen}"
    );
    app.handle_key(&key(KeyCode::Esc));
    assert!(!render(&mut app, 100, 30).contains("Keys on this screen"));
    to_result(&mut app);
    app.handle_key(&char_key('?'));
    app.handle_key(&key(KeyCode::End));
    let screen = render(&mut app, 100, 30);
    assert!(
        screen.contains("Up to date") && screen.contains("already matches"),
        "{screen}"
    );
    app.handle_key(&char_key('?'));
    assert!(!app.quit(), "help swallows q instead of quitting");
}

#[test]
fn question_mark_is_typed_text_while_searching() {
    let mut app = mock_app();
    app.handle_key(&char_key('/'));
    app.handle_key(&char_key('?'));
    assert!(!render(&mut app, 100, 30).contains("Keys on this screen"));
}

#[test]
fn removed_keys_do_nothing() {
    let mut app = app_with_status("status-one-differs.json");
    to_result(&mut app);
    for removed in ['B', 'D', 'b'] {
        app.handle_key(&char_key(removed));
        assert_eq!(app.screen_name(), "result");
        assert!(!app.quit());
    }
    let mut app = mock_app();
    to_review(&mut app);
    app.handle_key(&key(KeyCode::Backspace));
    assert_eq!(app.screen_name(), "packages", "Backspace is no longer back");
}

#[test]
fn theme_honours_no_color_and_dumb_terminals() {
    use termrock::theme::{ColorLevel, Glyphs};
    let env = |pairs: &'static [(&'static str, &'static str)]| {
        move |k: &str| {
            pairs
                .iter()
                .find(|(key, _)| *key == k)
                .map(|(_, v)| (*v).to_string())
        }
    };
    let plain = theme_from(env(&[
        ("TERM", "xterm-256color"),
        ("COLORTERM", "truecolor"),
    ]));
    assert_eq!(plain.level, ColorLevel::TrueColor);
    let no_color = theme_from(env(&[("TERM", "xterm-256color"), ("NO_COLOR", "1")]));
    assert_eq!(no_color.level, ColorLevel::Mono);
    let dumb = theme_from(env(&[("TERM", "dumb")]));
    assert_eq!(dumb.level, ColorLevel::Mono);
    assert!(dumb.glyphs == Glyphs::ASCII);
}

#[test]
fn ascii_and_mono_rendering_still_tells_states_apart_by_glyph_and_word() {
    let mut app = app_with_status("status-one-differs.json");
    app.theme = theme_from(|k| (k == "TERM").then(|| "dumb".to_string()));
    to_result(&mut app);
    app.handle_key(&char_key('e'));
    let screen = render(&mut app, 100, 30);
    assert!(screen.contains("[ok] 5 of 6 areas up to date"), "{screen}");
    assert!(screen.contains("[!] 1 needs changes"), "{screen}");
    assert!(screen.contains("[!] macOS settings"), "{screen}");
    assert!(screen.contains("[ok] Dotfiles"), "{screen}");
    assert!(
        screen.is_ascii() || !screen.contains('✓'),
        "no Unicode state glyphs: {screen}"
    );
}

// ---- layout and vocabulary over every screen -----------------------------

/// Every screen and state, rendered at one size.
fn all_screens(w: u16, h: u16) -> Vec<(&'static str, String)> {
    let mut out: Vec<(&'static str, String)> = Vec::new();
    let mut shot = |name: &'static str, app: &mut App| out.push((name, render(app, w, h)));

    let mut app = mock_app();
    shot("modules", &mut app);
    app.handle_key(&char_key('n'));
    shot("modules, nothing selected", &mut app);
    app.handle_key(&char_key('/'));
    for c in "zzz".chars() {
        app.handle_key(&char_key(c));
    }
    shot("modules, no match", &mut app);
    app.handle_key(&key(KeyCode::Esc));
    app.handle_key(&char_key('?'));
    shot("modules, help", &mut app);

    let mut app = mock_app_with(
        MockBackend::new()
            .with_origin("brew", "jq", &["alpha"])
            .with_status_delay(Duration::from_millis(150)),
    );
    app.handle_key(&key(KeyCode::Enter));
    shot("review, checking", &mut app);
    wait_review(&mut app);
    shot("review", &mut app);
    app.handle_key(&char_key('h'));
    shot("review, installed shown", &mut app);

    let mut app = mock_app_with(
        MockBackend::new()
            .with_origin("brew", "jq", &["alpha"])
            .with_apply_delay(Duration::from_secs(30)),
    );
    start_apply(&mut app);
    shot("applying", &mut app);
    app.handle_key(&key(KeyCode::Esc));
    shot("applying, stop question", &mut app);
    app.handle_key(&key(KeyCode::Esc));
    app.handle_key(&char_key('?'));
    shot("applying, help", &mut app);

    let mut app = mock_app_with(
        MockBackend::new()
            .with_origin("brew", "jq", &["alpha"])
            .with_failure(crate::backend::ApplyPhase::Packages),
    );
    start_apply(&mut app);
    finish_apply(&mut app);
    shot("stopped at a phase", &mut app);

    let mut app = mock_app_with(
        MockBackend::new()
            .with_origin("brew", "jq", &["alpha"])
            .with_status_delay(Duration::from_millis(200)),
    );
    start_apply(&mut app);
    finish_apply(&mut app);
    shot("result, checking", &mut app);

    let mut app = app_with_status("status-applied.json");
    to_result(&mut app);
    shot("result, done", &mut app);

    let mut app = mock_app_with(
        MockBackend::new()
            .with_origin("brew", "jq", &["alpha"])
            .with_follow_up_log(),
    );
    to_result(&mut app);
    shot("result, done with follow-ups", &mut app);
    app.handle_key(&char_key('e'));
    shot("result, done, all good expanded", &mut app);

    let mut app = app_with_status("status-one-differs.json");
    to_result(&mut app);
    shot("result, needs attention", &mut app);
    app.handle_key(&char_key('d'));
    shot("result, details", &mut app);
    app.handle_key(&key(KeyCode::Esc));
    app.handle_key(&char_key('q'));
    shot("result, quit question", &mut app);
    app.handle_key(&char_key('n'));
    app.handle_key(&char_key('?'));
    shot("result, help", &mut app);

    let mut app = mock_app_with(
        MockBackend::new()
            .with_origin("brew", "jq", &["alpha"])
            .with_status_error("mise exited 1"),
    );
    to_result(&mut app);
    shot("result, check failed", &mut app);

    let (mut app, _) = app_with_sequence(&["status-one-differs.json", "status-one-differs.json"]);
    to_result(&mut app);
    app.handle_key(&key(KeyCode::Enter));
    finish_apply(&mut app);
    wait_check(&mut app);
    shot("result, still different", &mut app);
    out
}

/// Words that must never appear in the rendered interface (matched as whole
/// words, case-insensitive). Command lines (`$ ...`) are the one place CLI
/// syntax may appear, because the command is the thing being shown or copied.
const BANNED: &[&str] = &[
    "drift",
    "drifted",
    "kept",
    "omitted",
    "one-shot",
    "part",
    "parts",
    "environment",
    "environments",
    "s1",
    "s2",
    "s3",
    "s4",
    "-e",
    "macos_defaults",
    "macos_login_items",
    "mise_shell_activate",
    "login_shell",
    "user_services",
    "plugin_deps",
    "re-check",
];

fn banned_words(screen: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut in_command = false;
    for line in screen.lines() {
        let trimmed = line.trim_start().trim_start_matches('│').trim_start();
        if trimmed.starts_with("$ ") {
            in_command = true;
            continue;
        }
        if in_command && !trimmed.is_empty() && line.starts_with("  ") {
            continue;
        }
        in_command = false;
        let tokens: Vec<String> = line
            .split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '-'))
            .filter(|t| !t.is_empty())
            .map(str::to_lowercase)
            .collect();
        for (i, token) in tokens.iter().enumerate() {
            if BANNED.contains(&token.as_str()) {
                found.push(token.clone());
            }
            // "pending" is fine only in "the N pending areas again".
            if token == "pending"
                && !matches!(
                    tokens.get(i + 1).map(String::as_str),
                    Some("area" | "areas")
                )
            {
                found.push(token.clone());
            }
        }
    }
    found
}

#[test]
fn no_screen_uses_banned_vocabulary_at_100x30_or_80x24() {
    for (w, h) in [(100, 30), (80, 24)] {
        for (name, screen) in all_screens(w, h) {
            let found = banned_words(&screen);
            assert!(
                found.is_empty(),
                "{name} at {w}x{h} uses {found:?}:\n{screen}"
            );
        }
    }
}

#[test]
fn every_screen_shows_its_footer_and_nothing_is_cut_without_a_keyed_way_to_read_it() {
    for (w, h) in [(100, 30), (80, 24)] {
        for (name, screen) in all_screens(w, h) {
            let lines: Vec<&str> = screen.lines().collect();
            assert_eq!(lines.len(), h as usize, "{name}");
            let footer = lines[h as usize - 1];
            assert!(
                !footer.contains('…'),
                "{name} at {w}x{h} cuts its footer: {footer:?}\n{screen}"
            );
            assert!(
                footer.split_whitespace().count() >= 2,
                "{name} at {w}x{h} has no footer: {footer:?}\n{screen}"
            );
            if !name.ends_with("help")
                && !name.contains("stop question")
                && name != "result, checking"
            {
                let primary = lines[h as usize - 2];
                assert!(
                    primary.contains("Enter")
                        || primary.contains("Esc")
                        || primary.contains("Select at least")
                        || primary.contains("Checking")
                        || primary.contains("Quit with"),
                    "{name} at {w}x{h} has no primary line: {primary:?}\n{screen}"
                );
            }
            if (name.starts_with("result") || name == "review")
                && !name.contains("help")
                && !name.contains("details")
                && !name.contains("checking")
            {
                assert!(
                    !screen.contains('…'),
                    "{name} at {w}x{h} truncates text:\n{screen}"
                );
            }
        }
    }
}

#[test]
fn the_tiny_terminal_floor_says_what_size_is_needed() {
    let mut app = mock_app();
    let screen = render(&mut app, 60, 18);
    assert!(
        screen.contains("72") || screen.contains("small"),
        "{screen}"
    );
}

fn sentinel_app(line: &str) -> App {
    mock_app_with(
        MockBackend::new()
            .with_origin("brew", "jq", &["alpha"])
            .with_log_lines(&[line]),
    )
}

static CHECKPOINT_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn with_checkpoint_mock(value: &str, body: impl FnOnce()) {
    let _guard = CHECKPOINT_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let previous = std::env::var("EMC_MOCK_CHECKPOINT").ok();
    unsafe { std::env::set_var("EMC_MOCK_CHECKPOINT", value) };
    body();
    match previous {
        Some(value) => unsafe { std::env::set_var("EMC_MOCK_CHECKPOINT", value) },
        None => unsafe { std::env::remove_var("EMC_MOCK_CHECKPOINT") },
    }
}

fn settle_after_apply(app: &mut App) {
    start_apply(app);
    settle_after_apply_again(app);
}

fn settle_after_apply_again(app: &mut App) {
    finish_apply(app);
    wait_until(app, "checkpoint settled", |app| match &app.screen {
        Screen::Checkpoint(owner) => !owner.state.checking(),
        Screen::Result(_) => true,
        _ => false,
    });
}

#[test]
fn a_satisfied_checkpoint_skips_to_result_and_a_missing_one_does_too() {
    with_checkpoint_mock("ok", || {
        let mut app = sentinel_app(
            r#"essential-mise-checkpoint: {"check":"google-accounts","accounts":["user@example.com"]}"#,
        );
        settle_after_apply(&mut app);
        assert_eq!(app.screen_name(), "result");
    });
    with_checkpoint_mock("gaps", || {
        let mut app = mock_app();
        to_result(&mut app);
        assert_eq!(app.screen_name(), "result", "the mock is not a sentinel");
    });
}

#[test]
fn gaps_checkpoint_stays_on_step_3_and_quit_exits_3() {
    with_checkpoint_mock("gaps", || {
        let mut app = sentinel_app(
            r#"essential-mise-checkpoint: {"check":"google-accounts","accounts":["user@example.com"]}"#,
        );
        settle_after_apply(&mut app);
        assert_eq!(app.screen_name(), "checkpoint");
        let screen = render(&mut app, 100, 30);
        assert!(screen.contains("Step 3 of 4 · Accounts"), "{screen}");
        assert!(screen.contains("user@example.com"), "{screen}");
        assert!(screen.contains("Enter  Check again"), "{screen}");
        assert!(screen.contains("open the accounts pane"), "{screen}");
        let checks = match &app.screen {
            Screen::Checkpoint(owner) => owner.state.checks(),
            _ => panic!("checkpoint"),
        };
        click_id(&mut app, crate::screens::paint::PRIMARY);
        let checks_after = match &app.screen {
            Screen::Checkpoint(owner) => owner.state.checks(),
            _ => panic!("stays"),
        };
        assert_eq!(checks_after, checks + 1);
        app.handle_key(&key(KeyCode::Esc));
        assert!(!app.quit());
        app.handle_key(&key(KeyCode::Esc));
        assert_eq!(app.screen_name(), "checkpoint");
        assert!(!app.quit(), "dialog Esc stays");
        app.handle_key(&char_key('q'));
        app.handle_key(&key(KeyCode::Right));
        app.handle_key(&key(KeyCode::Enter));
        assert!(app.quit());
        assert_eq!(app.exit_code(), Some(3));
        assert!(app.exit_summary().join("\n").contains("user@example.com"));
    });
}

fn wait_result(app: &mut App) {
    wait_until(app, "result checked", |app| match &app.screen {
        Screen::Result(owner) => !owner.state.is_checking(),
        _ => false,
    });
}

const CHECKPOINT: &str =
    r#"essential-mise-checkpoint: {"check":"google-accounts","accounts":["user@example.com"]}"#;

#[test]
fn skipping_a_checkpoint_opens_result_and_lists_what_is_missing() {
    with_checkpoint_mock("gaps", || {
        let mut app = sentinel_app(CHECKPOINT);
        settle_after_apply(&mut app);
        for (w, h) in [(100, 30), (80, 24), (72, 20)] {
            let screen = render(&mut app, w, h);
            assert!(screen.contains("s skip"), "{w}x{h}\n{screen}");
        }
        app.handle_key(&char_key('s'));
        assert_eq!(app.screen_name(), "result");
        assert!(!app.quit());
        wait_result(&mut app);
        for (w, h) in [(100, 30), (80, 24), (72, 20)] {
            let screen = render(&mut app, w, h);
            assert!(screen.contains("Skipped for now (1)"), "{w}x{h}\n{screen}");
            assert!(screen.contains("user@example.com"), "{w}x{h}\n{screen}");
            assert!(!screen.contains("all up to date"), "{w}x{h}\n{screen}");
        }
        let Screen::Result(owner) = &app.screen else {
            panic!("result");
        };
        assert_eq!(owner.state.exit_code(), 3);
        let summary = app.exit_summary().join("\n");
        assert!(
            summary.contains("Skipped for now: user@example.com"),
            "{summary}"
        );
    });
}

#[test]
fn quitting_before_the_first_result_check_still_reports_the_skip() {
    with_checkpoint_mock("gaps", || {
        let mut app = mock_app_with(
            MockBackend::new()
                .with_origin("brew", "jq", &["alpha"])
                .with_status_delay(Duration::from_millis(200))
                .with_log_lines(&[CHECKPOINT]),
        );
        settle_after_apply(&mut app);
        app.handle_key(&char_key('s'));
        app.handle_key(&char_key('q'));
        assert!(app.quit());
        assert_eq!(app.exit_code(), Some(3));
        let summary = app.exit_summary().join("\n");
        assert!(
            summary.contains("Skipped for now: user@example.com"),
            "{summary}"
        );
    });
}

#[test]
fn a_skip_lasts_for_one_apply() {
    with_checkpoint_mock("gaps", || {
        let differs = || fixture_report("status-one-differs.json");
        let mut app = mock_app_with(
            MockBackend::new()
                .with_origin("brew", "jq", &["alpha"])
                .with_status_sequence(vec![
                    differs(),
                    differs(),
                    fixture_report("status-applied.json"),
                ])
                .with_log_lines(&[CHECKPOINT]),
        );
        settle_after_apply(&mut app);
        app.handle_key(&char_key('s'));
        wait_result(&mut app);
        unsafe { std::env::set_var("EMC_MOCK_CHECKPOINT", "ok") };
        app.handle_key(&key(KeyCode::Enter));
        assert_eq!(app.screen_name(), "apply", "applies again");
        finish_apply(&mut app);
        wait_result(&mut app);
        let summary = app.exit_summary().join("\n");
        assert!(!summary.contains("Skipped"), "{summary}");
    });
}

fn packages_differ() -> crate::status::StatusReport {
    crate::status::StatusReport::parse(
        r#"{"packages":{"brew":{"available":true,"packages":[
          {"package":"jq","desired_state":"present","state":"missing"}]}}}"#,
        crate::backend::mock::MOCK_CHECKED_AT,
    )
    .expect("parses")
}

#[test]
fn applying_only_packages_again_asks_the_skipped_checkpoint_again() {
    with_checkpoint_mock("gaps", || {
        let mock = MockBackend::new()
            .with_origin("brew", "jq", &["alpha"])
            .with_status_sequence(vec![packages_differ(), packages_differ()])
            .with_log_lines(&[CHECKPOINT]);
        let probe = mock.clone();
        let mut app = mock_app_with(mock);
        settle_after_apply(&mut app);
        app.handle_key(&char_key('s'));
        wait_result(&mut app);
        app.handle_key(&key(KeyCode::Enter));
        settle_after_apply_again(&mut app);
        assert!(!probe.requests().last().expect("applied").run_base);
        assert_eq!(app.screen_name(), "checkpoint");
    });
}

#[test]
fn retrying_failed_packages_still_asks_the_checkpoint() {
    with_checkpoint_mock("gaps", || {
        let mut app = mock_app_with(
            MockBackend::new()
                .with_origin("brew", "jq", &["alpha"])
                .with_failure(crate::backend::ApplyPhase::Packages)
                .with_log_lines(&[CHECKPOINT]),
        );
        start_apply(&mut app);
        finish_apply(&mut app);
        assert_eq!(app.screen_name(), "apply", "packages failed");
        let Screen::Apply(owner) = &app.screen else {
            panic!("apply");
        };
        let mut request = owner.state.retry_request();
        assert!(!request.run_base);
        request.keep.clear();
        app.prepare_apply(request);
        settle_after_apply_again(&mut app);
        assert_eq!(app.screen_name(), "checkpoint");
    });
}

#[test]
fn dropping_every_failed_package_still_asks_the_checkpoint() {
    with_checkpoint_mock("gaps", || {
        let mut app = mock_app_with(
            MockBackend::new()
                .with_origin("brew", "jq", &["alpha"])
                .with_failure(crate::backend::ApplyPhase::Packages)
                .with_log_lines(&[CHECKPOINT]),
        );
        start_apply(&mut app);
        finish_apply(&mut app);
        app.handle_key(&key(KeyCode::Esc));
        assert_eq!(app.screen_name(), "packages", "reviewing what failed");
        wait_review(&mut app);
        app.handle_key(&char_key('n'));
        app.handle_key(&key(KeyCode::Enter));
        assert_eq!(app.screen_name(), "checkpoint");
    });
}

#[test]
fn a_partial_base_phase_without_the_hook_keeps_the_checkpoint() {
    with_checkpoint_mock("gaps", || {
        let mock = MockBackend::new()
            .with_origin("brew", "jq", &["alpha"])
            .with_log_lines(&[CHECKPOINT]);
        let probe = mock.clone();
        let mut app = mock_app_with(mock);
        settle_after_apply(&mut app);
        app.handle_key(&char_key('s'));
        wait_result(&mut app);
        app.backend = std::sync::Arc::new(MockBackend::new());
        app.prepare_apply(crate::backend::ApplyRequest {
            only_parts: vec!["dotfiles".into()],
            keep: Vec::new(),
            ..probe.requests()[0].clone()
        });
        settle_after_apply_again(&mut app);
        assert_eq!(app.screen_name(), "checkpoint");
    });
}

#[test]
fn a_running_check_and_an_open_question_cannot_be_skipped() {
    with_checkpoint_mock("gaps", || {
        let mut app = sentinel_app(CHECKPOINT);
        settle_after_apply(&mut app);
        app.handle_key(&key(KeyCode::Enter));
        app.handle_key(&char_key('s'));
        assert_eq!(app.screen_name(), "checkpoint", "a check is running");
        wait_until(&mut app, "checked again", |app| match &app.screen {
            Screen::Checkpoint(owner) => !owner.state.checking(),
            _ => false,
        });
        app.handle_key(&char_key('q'));
        app.handle_key(&char_key('s'));
        assert_eq!(app.screen_name(), "checkpoint", "the question is open");
    });
}

#[test]
fn schema_checkpoint_hides_open_and_a_tiny_window_still_exits_3() {
    with_checkpoint_mock("schema", || {
        let mut app = sentinel_app(
            r#"essential-mise-checkpoint: {"check":"google-accounts","accounts":["user@example.com"]}"#,
        );
        settle_after_apply(&mut app);
        let screen = render(&mut app, 100, 30);
        assert!(screen.contains("not in the shape"), "{screen}");
        assert!(!screen.contains("open the accounts pane"), "{screen}");
        app.handle_key(&char_key('?'));
        let help = render(&mut app, 100, 30);
        assert!(help.contains("Keys on this screen"), "{help}");
        assert!(help.contains("check again"), "{help}");
        assert!(help.contains("go back or close"), "{help}");
        app.handle_key(&key(KeyCode::Esc));
        app.shell.too_small = true;
        app.handle_key(&char_key('q'));
        assert_eq!(app.exit_code(), Some(3));
        assert!(app.exit_summary().join("\n").contains("not in the shape"));
    });
}

#[test]
fn a_malformed_checkpoint_blocks_without_a_check() {
    let mut app = sentinel_app("essential-mise-checkpoint: not-json");
    settle_after_apply(&mut app);
    assert_eq!(app.screen_name(), "checkpoint");
    let checks = match &app.screen {
        Screen::Checkpoint(owner) => owner.state.checks(),
        _ => panic!("checkpoint"),
    };
    assert_eq!(checks, 0, "a bad line does not spawn");
    let screen = render(&mut app, 100, 30);
    assert!(screen.contains("not a JSON object"), "{screen}");
    assert!(!screen.contains("s skip"), "{screen}");
    app.handle_key(&char_key('s'));
    assert_eq!(
        app.screen_name(),
        "checkpoint",
        "a bad line cannot be skipped"
    );
    assert!(!screen.contains("open the accounts pane"), "{screen}");
    app.handle_key(&char_key('q'));
    app.handle_key(&key(KeyCode::Right));
    app.handle_key(&key(KeyCode::Enter));
    assert_eq!(app.exit_code(), Some(3));
}

/// Developer aid: `cargo nextest run --run-ignored only dump_all_screens
/// --no-capture` prints every screen at both sizes.
#[test]
#[ignore]
fn dump_all_screens() {
    for (w, h) in [(100, 30), (80, 24)] {
        for (name, screen) in all_screens(w, h) {
            println!("===== {name} {w}x{h}\n{screen}");
        }
    }
}

#[test]
fn selection_precedence_reads_miserc_local_then_mise_env_then_cli() {
    let dir = unique_test_dir("selection");
    write_manifest(
        &dir,
        &[("alpha", "First module"), ("beta", "Second module")],
    );
    std::fs::write(dir.join("miserc.local.toml"), "env = [\"beta\"]\n").expect("write local");
    let envs = vec![
        ModuleInfo {
            name: "alpha".into(),
            description: "First".into(),
        },
        ModuleInfo {
            name: "beta".into(),
            description: "Second".into(),
        },
    ];
    assert_eq!(
        select_modules(&dir, &[], None, &envs).unwrap(),
        vec!["beta".to_string()]
    );
    assert_eq!(
        select_modules(&dir, &[], Some("alpha"), &envs).unwrap(),
        vec!["alpha".to_string()]
    );
    assert_eq!(
        select_modules(&dir, &["alpha,beta".to_string()], Some("beta"), &envs).unwrap(),
        vec!["alpha".to_string(), "beta".to_string()]
    );
    std::fs::write(dir.join("miserc.local.toml"), "env = []\n").expect("write local");
    assert!(select_modules(&dir, &[], None, &envs).unwrap().is_empty());
}

#[test]
fn saved_selection_skips_a_local_file_without_env_and_expands_env_sets() {
    let dir = unique_test_dir("selection-local");
    write_manifest(
        &dir,
        &[("alpha", "First module"), ("beta", "Second module")],
    );
    let envs = vec![
        ModuleInfo {
            name: "alpha".into(),
            description: "First".into(),
        },
        ModuleInfo {
            name: "beta".into(),
            description: "Second".into(),
        },
    ];
    std::fs::write(dir.join("miserc.toml"), "env = [\"alpha\"]\n").expect("write shared");
    std::fs::write(dir.join("miserc.local.toml"), "# local overrides only\n").expect("write local");
    assert_eq!(
        select_modules(&dir, &[], None, &envs).unwrap(),
        vec!["alpha".to_string()]
    );
    std::fs::write(
        dir.join("miserc.toml"),
        "[env_sets]\nwork = [\"alpha\", \"beta\"]\n",
    )
    .expect("write env sets");
    std::fs::write(dir.join("miserc.local.toml"), "env = [\"work\"]\n").expect("write local");
    assert_eq!(
        select_modules(&dir, &[], None, &envs).unwrap(),
        vec!["alpha".to_string(), "beta".to_string()]
    );
    assert_eq!(
        select_modules(&dir, &[], Some("work"), &envs).unwrap(),
        vec!["alpha".to_string(), "beta".to_string()]
    );
    assert_eq!(
        select_modules(&dir, &["work".to_string()], None, &envs).unwrap(),
        vec!["alpha".to_string(), "beta".to_string()]
    );
}

#[cfg(unix)]
#[test]
fn miserc_symlink_refuses_startup() {
    let dir = unique_test_dir("miserc-symlink");
    write_manifest(&dir, &[("alpha", "First module")]);
    let outside = dir.join("outside.toml");
    std::fs::write(&outside, "env = [\"alpha\"]\n").expect("write outside");
    std::os::unix::fs::symlink(&outside, dir.join("miserc.local.toml")).expect("symlink");
    let backend: Arc<dyn Backend> = Arc::new(MockBackend::new());
    let err = match App::new_with_envs(backend, &dir, &[]) {
        Ok(_) => panic!("a symlinked miserc file must refuse startup"),
        Err(error) => error.to_string(),
    };
    assert!(err.contains("miserc.local.toml"), "{err}");
    assert!(err.contains("symlink"), "{err}");
}

#[test]
fn package_review_query_failure_shows_a_visible_note() {
    let mock = MockBackend::new()
        .with_packages_error("mise exited 1")
        .with_origin("brew", "jq", &["alpha"]);
    let mut app = mock_app_with(mock);
    app.handle_key(&key(KeyCode::Enter));
    assert_eq!(app.screen_name(), "modules");
    let screen = render(&mut app, 100, 30);
    assert!(
        screen.contains("Could not check packages:") && screen.contains("mise exited 1"),
        "{screen}"
    );
}

#[test]
fn save_key_persists_the_selection_and_shows_the_result() {
    let mut app = mock_app();
    app.handle_key(&char_key('s'));
    assert!(
        app.save_note()
            .is_some_and(|message| message.contains("saved env")),
        "{:?}",
        app.save_note()
    );
    let screen = render(&mut app, 100, 30);
    assert!(screen.contains("saved env"), "{screen}");
    assert!(
        app.exit_code().is_none(),
        "saving does not leave the console"
    );
}

#[test]
fn normal_apply_uses_one_full_bootstrap_and_does_not_pull() {
    let mock = MockBackend::new().with_origin("brew", "jq", &["alpha"]);
    let probe = mock.clone();
    let mut app = mock_app_with(mock);
    start_apply(&mut app);
    let requests = probe.requests();
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0].full_bootstrap,
        "normal apply is one full bootstrap"
    );
    assert!(!requests[0].update, "apply does not pull unexpectedly");
    assert!(requests[0].upgrade);
}
