use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use super::{
    PendingUpdate, SwitchEvent, UPDATER, channel_name, current_channel, display_version,
    note_later, pending_update, set_pending,
};
use crate::coordinator::{AppCoordinator, ShellEffect};
use crate::linux_update_kind::{
    self as kind, CheckOutcome, HELPER_NAME, InstallKind, MARKER_NAME, MAX_MARKER_BYTES,
    MAX_RELEASES_BYTES, PackageManager, RELEASES_URL, RpmRepositories, UpdateNotice,
};

const PREFERENCES_FILE: &str = "updater.json";
const LAST_CHECK_KEY: &str = "ACUpdateLastCheckMs";
const AUTOMATIC_KEYS: [&str; 2] = ["SUEnableAutomaticChecks", "SUAutomaticallyUpdate"];
const HELPER_PATH: &str = "/usr/sbin:/usr/bin:/sbin:/bin";
const KIND_DEADLINE: Duration = Duration::from_secs(10);
const KIND_POLL: Duration = Duration::from_millis(50);
const MAX_REPOSITORY_FILE_BYTES: u64 = 64 * 1024;

static COORDINATOR: Mutex<Option<Weak<AppCoordinator>>> = Mutex::new(None);
static PREFERENCES: Mutex<Option<Preferences>> = Mutex::new(None);
static KIND: Mutex<Option<InstallKind>> = Mutex::new(None);
static CHECKING: AtomicBool = AtomicBool::new(false);

struct Preferences {
    file: Option<PathBuf>,
    values: serde_json::Map<String, serde_json::Value>,
}

pub fn attach(coordinator: &Arc<AppCoordinator>) {
    *COORDINATOR.lock() = Some(Arc::downgrade(coordinator));
    let file = coordinator
        .config()
        .data_dir
        .as_ref()
        .map(|dir| dir.join(PREFERENCES_FILE));
    let values = file
        .as_deref()
        .and_then(|file| std::fs::read(file).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    *PREFERENCES.lock() = Some(Preferences { file, values });
}

pub fn held_update_dropped() {}

pub fn remember_install_failure(_build: u64) {}

pub fn after_launch(_coordinator: &AppCoordinator) {}

pub fn flush_settings(_wait_at_most: Duration) {}

pub fn channel_switched(_channel: super::UpdateChannel) {
    if pending_update().is_some() {
        set_pending(None);
    }
}

fn coordinator() -> Option<Arc<AppCoordinator>> {
    COORDINATOR.lock().as_ref().and_then(Weak::upgrade)
}

fn preference(key: &str) -> Option<serde_json::Value> {
    PREFERENCES.lock().as_ref()?.values.get(key).cloned()
}

fn set_preference(key: &str, value: serde_json::Value) {
    let mut preferences = PREFERENCES.lock();
    let preferences = preferences.get_or_insert_with(|| Preferences {
        file: None,
        values: serde_json::Map::new(),
    });
    if preferences.values.get(key) == Some(&value) {
        return;
    }
    preferences.values.insert(key.to_owned(), value);
    let Some(file) = preferences.file.clone() else {
        return;
    };
    let text = serde_json::Value::Object(preferences.values.clone()).to_string();
    let written = file
        .parent()
        .map(|dir| dir.join(format!(".{PREFERENCES_FILE}.part")))
        .ok_or_else(|| std::io::Error::other("no folder"))
        .and_then(|part| std::fs::write(&part, text).and_then(|()| std::fs::rename(part, &file)));
    if let Err(problem) = written {
        log::warn!("[updater] couldn't save the update settings: {problem}");
    }
}

pub fn short_version() -> Option<String> {
    Some(crate::cli::current_app_version())
}

pub fn build_channel() -> super::UpdateChannel {
    super::channel_of_version(&crate::cli::current_app_version())
}

pub fn info_string(key: &str) -> Option<String> {
    match key {
        "SUFeedURL" => option_env!("ARDIA_RELEASE_VERSION").map(|_| RELEASES_URL.to_owned()),
        _ => None,
    }
}

pub fn keyless_feed(feed: &str) -> bool {
    releases_url(feed).is_some()
}

fn releases_url(feed: &str) -> Option<String> {
    if feed == RELEASES_URL {
        return Some(RELEASES_URL.to_owned());
    }
    kind::test_feed_releases_url(feed)
}

pub fn default_string(key: &str) -> Option<String> {
    preference(key)?.as_str().map(str::to_owned)
}

pub fn set_default_string(key: &str, value: &str) {
    set_preference(key, serde_json::Value::from(value));
}

pub fn default_bool(key: &str) -> bool {
    preference(key)
        .and_then(|value| value.as_bool())
        .unwrap_or(AUTOMATIC_KEYS.contains(&key))
}

pub fn set_default_bool(key: &str, on: bool) {
    set_preference(key, serde_json::Value::from(on));
}

pub fn set_default_integer(key: &str, value: i64) {
    set_preference(key, serde_json::Value::from(value));
}

pub fn show_not_set_up() {
    show(kind::not_set_up());
}

pub fn retry_after(after: Duration) {
    later(after, super::retry_switch);
}

pub fn later(after: Duration, job: impl FnOnce() + Send + 'static) {
    if let Some(coordinator) = coordinator() {
        coordinator.later_under("updater", crate::counted::token(), after, move |_| job());
    }
}

pub fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() as i64)
}

pub fn read_feed(
    build: String,
    channel: super::UpdateChannel,
    generation: u64,
    _feed: String,
    _allowed: Vec<String>,
) {
    super::staged_checked(build, channel, generation, Ok(None))
}

fn show(notice: UpdateNotice) {
    let Some(coordinator) = coordinator() else {
        return;
    };
    if coordinator.config().background {
        return log::info!("[updater] {}: {}", notice.title, notice.message);
    }
    coordinator.effect(ShellEffect::UpdateNotice(notice, crate::counted::carried()));
}

pub fn present_notice(
    cx: &mut gpui::App,
    notice: UpdateNotice,
    carried: crate::counted::Carried,
    palette: impl FnOnce(gpui::WindowAppearance) -> ardia_ui::look::Palette + 'static,
    open_page: impl Fn(&str) -> Result<(), String> + 'static,
) -> bool {
    present_with(notice, carried, open_page, |alert, mut answer| {
        ardia_ui::alert::open_alert_with(
            cx,
            alert,
            palette,
            move |choice, _| {
                answer(choice);
                ardia_ui::alert::AfterChoice::Close
            },
            |_| {},
        )
        .map(|_| ())
    })
}

fn present_with(
    notice: UpdateNotice,
    carried: crate::counted::Carried,
    open_page: impl Fn(&str) -> Result<(), String> + 'static,
    open: impl FnOnce(ardia_ui::alert::AlertSpec, Box<dyn FnMut(usize)>) -> anyhow::Result<()>,
) -> bool {
    let release_page = notice.release_page.clone();
    let answering = carried.clone();
    let answer = Box::new(move |choice: usize| {
        let _counting = answering.enter();
        match (choice, release_page.as_deref()) {
            (0, Some(url)) => match open_page(url) {
                Ok(()) => ardia_telemetry::counts::count("update_release_page_opens"),
                Err(problem) => log::warn!("[updater] the release page didn't open: {problem}"),
            },
            (1, Some(_)) => ardia_telemetry::counts::count("update_notices_dismissed"),
            _ => {}
        }
    });
    match open(notice.alert(), answer) {
        Ok(()) => {
            if let Some(manager) = notice.manager {
                let _counting = carried.enter();
                ardia_telemetry::counts::count(manager.offer_field());
            }
            true
        }
        Err(problem) => {
            log::info!("[updater] couldn't show {:?}: {problem:#}", notice.title);
            false
        }
    }
}

fn install_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()?
        .parent()
        .map(Path::to_path_buf)
}

fn executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path)
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

fn helper_env(read: impl Fn(&str) -> Option<String>) -> Vec<(&'static str, String)> {
    let absolute = |name: &str| read(name).filter(|value| value.starts_with('/'));
    let mut env = vec![("PATH", HELPER_PATH.to_owned()), ("LC_ALL", "C".to_owned())];
    if let Some(appimage) = absolute("APPIMAGE") {
        env.push(("APPIMAGE", appimage));
        if let Some(mount) = absolute("APPDIR") {
            env.push(("APPDIR", mount));
        }
    }
    if let Some(flatpak) = read("FLATPAK_ID").filter(|id| !id.is_empty()) {
        env.push(("FLATPAK_ID", flatpak));
    }
    env
}

fn run_kind_helper(helper: &Path) -> InstallKind {
    let failed = || InstallKind::Unsupported("helperFailed".to_owned());
    let mut command = Command::new(helper);
    command
        .arg("kind")
        .env_clear()
        .envs(helper_env(|name| std::env::var(name).ok()))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let Ok(mut child) = command.spawn() else {
        return failed();
    };
    let deadline = Instant::now() + KIND_DEADLINE;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(KIND_POLL),
            _ => break None,
        }
    };
    if !status.is_some_and(|status| status.success()) {
        let _ = child.kill();
        let _ = child.wait();
        log::warn!("[updater] ardia-update kind didn't answer");
        return failed();
    }
    let mut output = String::new();
    let read = child
        .stdout
        .take()
        .map(|stdout| stdout.take(4096).read_to_string(&mut output));
    match read {
        Some(Ok(_)) => kind::read_kind(&output),
        _ => failed(),
    }
}

fn install_kind(dir: Option<&Path>) -> InstallKind {
    if let Some(known) = KIND.lock().clone() {
        return known;
    }
    let helper = dir.map(|dir| dir.join(HELPER_NAME));
    let read = match helper.as_deref().filter(|helper| executable(helper)) {
        Some(helper) => run_kind_helper(helper),
        None => InstallKind::Unsupported("noHelper".to_owned()),
    };
    if read != InstallKind::Unsupported("helperFailed".to_owned()) {
        *KIND.lock() = Some(read.clone());
    }
    read
}

fn package_manager(dir: Option<&Path>) -> PackageManager {
    let mut bytes = Vec::new();
    let read = dir
        .and_then(|dir| std::fs::File::open(dir.join(MARKER_NAME)).ok())
        .and_then(|file| {
            file.take(MAX_MARKER_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
                .ok()
        });
    kind::read_marker(read.map(|_| bytes.as_slice()))
}

fn rpm_repositories() -> RpmRepositories {
    RpmRepositories {
        dnf: repository_enabled_in(kind::DNF_REPOSITORY_FILE),
        zypper: repository_enabled_in(kind::ZYPPER_REPOSITORY_FILE),
    }
}

fn repository_enabled_in(file: &str) -> bool {
    let mut text = String::new();
    std::fs::File::open(file)
        .and_then(|file| {
            file.take(MAX_REPOSITORY_FILE_BYTES)
                .read_to_string(&mut text)
        })
        .is_ok_and(|_| kind::repository_enabled(&text))
}

struct Checked {
    kind: InstallKind,
    manager: PackageManager,
    rpm_repositories: RpmRepositories,
    outcome: CheckOutcome,
}

fn fetch_releases(url: &str) -> Option<Vec<kind::Release>> {
    let transport = crate::net::shared()?;
    let reply = transport
        .send(
            "GET",
            url,
            &[("Accept", "application/vnd.github+json".to_owned())],
            None,
        )
        .ok()?;
    if !reply.ok() || reply.body.len() > MAX_RELEASES_BYTES {
        log::warn!("[updater] the release list answered {}", reply.status);
        return None;
    }
    kind::parse_releases(&reply.body)
}

fn run_check(url: &str, current: &str, channel: super::UpdateChannel) -> Option<Checked> {
    let releases = fetch_releases(url)?;
    let dir = install_dir();
    let kind = install_kind(dir.as_deref());
    let manager = match kind {
        InstallKind::Managed => package_manager(dir.as_deref()),
        _ => PackageManager::Package,
    };
    Some(Checked {
        kind,
        rpm_repositories: if manager == PackageManager::Rpm {
            rpm_repositories()
        } else {
            RpmRepositories::NONE
        },
        manager,
        outcome: kind::outcome(current, &releases, channel),
    })
}

fn quiet_switch_check() -> bool {
    UPDATER.with(|cell| {
        cell.try_borrow().ok().is_some_and(|cell| {
            cell.as_ref()
                .is_some_and(|updater| updater.switch.pending() && !updater.switch.user_asked())
        })
    })
}

fn finish_check(
    checked: Option<Checked>,
    asked: bool,
    channel: super::UpdateChannel,
    current: String,
) {
    CHECKING.store(false, Ordering::SeqCst);
    if channel != current_channel() {
        log::info!(
            "[updater] dropped the {} check's result: the channel changed while it ran",
            channel_name(channel)
        );
        note_later(SwitchEvent::Finished { failed: false });
        return super::settle_now();
    }
    let quiet = !asked || quiet_switch_check();
    let shown_current = display_version(&current);
    let Some(checked) = checked else {
        ardia_telemetry::counts::count("update_check_failures");
        note_later(SwitchEvent::Finished { failed: true });
        if !quiet {
            show(kind::check_failed());
        }
        return super::settle_now();
    };
    set_default_string(LAST_CHECK_KEY, &(now_secs() * 1000).to_string());
    match &checked.outcome {
        CheckOutcome::Found(release) => {
            ardia_telemetry::counts::count("update_checks_found");
            let shown = display_version(&release.version);
            set_pending(Some(PendingUpdate {
                version: shown.clone(),
                downloaded: false,
            }));
            note_later(SwitchEvent::Found(shown.clone()));
            if asked {
                show(kind::offer(
                    &checked.kind,
                    checked.manager,
                    checked.rpm_repositories,
                    &shown_current,
                    release,
                    &shown,
                ));
            }
        }
        CheckOutcome::UpToDate | CheckOutcome::NewerThanLatest => {
            let newer_than_latest = checked.outcome == CheckOutcome::NewerThanLatest;
            if pending_update().is_some() {
                set_pending(None);
            }
            note_later(SwitchEvent::NotFound { newer_than_latest });
            if !quiet {
                show(kind::up_to_date(&shown_current, channel, newer_than_latest));
            }
        }
    }
    note_later(SwitchEvent::Finished { failed: false });
    super::settle_now();
}

fn start_check(url: String, asked: bool) {
    if CHECKING.swap(true, Ordering::SeqCst) {
        return;
    }
    ardia_telemetry::counts::count(if asked {
        "update_checks_asked"
    } else {
        "update_checks_automatic"
    });
    let channel = current_channel();
    let current = crate::cli::current_app_version();
    let Some(coordinator) = coordinator() else {
        CHECKING.store(false, Ordering::SeqCst);
        return;
    };
    let posted = Arc::downgrade(&coordinator);
    let started =
        crate::counted::thread_under("linux-update-check", crate::counted::token(), move || {
            let checked = run_check(&url, &current, channel);
            if let Some(coordinator) = posted.upgrade() {
                coordinator.post(move |_| finish_check(checked, asked, channel, current));
            } else {
                CHECKING.store(false, Ordering::SeqCst);
            }
        });
    if started.is_err() {
        CHECKING.store(false, Ordering::SeqCst);
        note_later(SwitchEvent::Finished { failed: true });
    }
}

pub struct Sparkle {
    releases: String,
}

impl Sparkle {
    pub fn start() -> Option<Sparkle> {
        let feed = super::Updater::feed_override().or_else(|| info_string("SUFeedURL"))?;
        releases_url(&feed).map(|releases| Sparkle { releases })
    }
    pub fn automatic_checks(&self) -> bool {
        default_bool(AUTOMATIC_KEYS[0])
    }
    pub fn automatic_downloads(&self) -> bool {
        default_bool(AUTOMATIC_KEYS[1])
    }
    pub fn set_automatic(&self, on: bool) {
        for key in AUTOMATIC_KEYS {
            set_default_bool(key, on);
        }
    }
    pub fn can_check(&self) -> bool {
        !CHECKING.load(Ordering::SeqCst)
    }
    pub fn session_in_progress(&self) -> bool {
        CHECKING.load(Ordering::SeqCst)
    }
    pub fn last_check_ms(&self) -> Option<f64> {
        default_string(LAST_CHECK_KEY)?.parse().ok()
    }
    pub fn check(&self) {
        start_check(self.releases.clone(), true);
    }
    pub fn check_in_background(&self) {
        start_check(self.releases.clone(), false);
    }
    pub fn feed_url(&self) -> Option<String> {
        Some(self.releases.clone())
    }
    pub fn install(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use ardia_ui::host::{SwitchPhase, UpdateChannel};

    use super::*;

    fn names(env: &[(&'static str, String)]) -> Vec<&'static str> {
        env.iter().map(|(name, _)| *name).collect()
    }

    #[test]
    fn the_helper_gets_the_flatpak_id_and_appimage_paths_and_nothing_else() {
        let flatpak = helper_env(|name| match name {
            "FLATPAK_ID" => Some("dev.ardia.Ardia".to_owned()),
            "APPIMAGE" => Some("relative.AppImage".to_owned()),
            "HOME" => Some("/home/someone".to_owned()),
            _ => None,
        });
        assert_eq!(names(&flatpak), ["PATH", "LC_ALL", "FLATPAK_ID"]);
        assert!(flatpak.contains(&("FLATPAK_ID", "dev.ardia.Ardia".to_owned())));
        assert!(flatpak.contains(&("PATH", HELPER_PATH.to_owned())));
        let appimage = helper_env(|name| match name {
            "APPIMAGE" => Some("/apps/Ardia.AppImage".to_owned()),
            "APPDIR" => Some("/tmp/.mount_Ardia".to_owned()),
            "FLATPAK_ID" => Some(String::new()),
            _ => None,
        });
        assert_eq!(names(&appimage), ["PATH", "LC_ALL", "APPIMAGE", "APPDIR"]);
        assert_eq!(names(&helper_env(|_| None)), ["PATH", "LC_ALL"]);
    }

    fn found(version: &str) -> Checked {
        Checked {
            kind: InstallKind::Managed,
            manager: PackageManager::Rpm,
            rpm_repositories: RpmRepositories::NONE,
            outcome: CheckOutcome::Found(kind::Release {
                version: version.to_owned(),
                url: format!("{}/tag/v{version}", kind::RELEASES_PAGE),
                prerelease: version.contains("-nightly."),
            }),
        }
    }

    fn switch_phase() -> Option<SwitchPhase> {
        UPDATER.with(|slot| {
            slot.borrow()
                .as_ref()
                .and_then(|updater| updater.switch.report())
                .map(|report| report.phase)
        })
    }

    #[test]
    fn a_result_for_a_channel_left_while_it_ran_is_dropped_and_the_switched_check_starts() {
        let mut updater = super::super::Updater::new(true, false);
        updater.sparkle = Some(Sparkle {
            releases: RELEASES_URL.to_owned(),
        });
        updater
            .switch
            .handle(SwitchEvent::Switched(UpdateChannel::Stable));
        super::super::CHANNEL.with(|channel| channel.set(UpdateChannel::Stable));
        set_pending(None);
        UPDATER.with(|slot| *slot.borrow_mut() = Some(updater));
        assert_eq!(switch_phase(), Some(SwitchPhase::Waiting));

        finish_check(
            Some(found("0.2.99-nightly.1")),
            true,
            UpdateChannel::Nightly,
            "0.2.51-nightly.1".to_owned(),
        );
        assert_eq!(pending_update(), None, "the Nightly result is dropped");
        assert_eq!(
            switch_phase(),
            Some(SwitchPhase::Checking),
            "the Stable check waiting on it starts"
        );

        finish_check(
            Some(found("0.2.99")),
            true,
            UpdateChannel::Stable,
            "0.2.51-nightly.1".to_owned(),
        );
        assert_eq!(
            pending_update().map(|pending| pending.version),
            Some("0.2.99".to_owned()),
            "a result for the current channel is still published"
        );
        assert_eq!(switch_phase(), Some(SwitchPhase::Found));

        UPDATER.with(|slot| *slot.borrow_mut() = None);
        set_pending(None);
        super::super::NOTED.with(|noted| noted.borrow_mut().clear());
    }

    fn rpm_offer() -> UpdateNotice {
        let release = kind::Release {
            version: "0.2.99".to_owned(),
            url: format!("{}/tag/v0.2.99", kind::RELEASES_PAGE),
            prerelease: false,
        };
        kind::offer(
            &InstallKind::Managed,
            PackageManager::Rpm,
            RpmRepositories::BOTH,
            "0.2.51",
            &release,
            "0.2.99",
        )
    }

    #[test]
    fn switching_channel_takes_down_the_left_channel_offer() {
        set_pending(Some(PendingUpdate {
            version: "0.2.99 Nightly 1".to_owned(),
            downloaded: false,
        }));
        channel_switched(UpdateChannel::Stable);
        assert_eq!(pending_update(), None);
    }

    #[test]
    fn a_managed_offer_is_counted_only_when_its_alert_opens_under_the_check_consent() {
        let _started = crate::telemetry::test_client::start_isolated(true);
        let consent = ardia_telemetry::consent_now();
        let opened: Rc<RefCell<Vec<String>>> = Rc::default();
        let mut answers: Vec<Box<dyn FnMut(usize)>> = Vec::new();
        let carried =
            ardia_telemetry::counts::counting_under(consent.clone(), crate::counted::carried);
        ardia_telemetry::counts::counting_under(None, || {
            assert!(!present_with(
                rpm_offer(),
                carried.clone(),
                |_| Ok(()),
                |_, _| Err(anyhow::anyhow!("no display"))
            ));
            for _ in 0..2 {
                let opened = opened.clone();
                assert!(present_with(
                    rpm_offer(),
                    carried.clone(),
                    move |url| {
                        opened.borrow_mut().push(url.to_owned());
                        Ok(())
                    },
                    |alert, answer| {
                        assert_eq!(alert.buttons.len(), 2);
                        answers.push(answer);
                        Ok(())
                    },
                ));
            }
        });
        answers[0](0);
        answers[1](1);
        assert_eq!(
            *opened.borrow(),
            [format!("{}/tag/v0.2.99", kind::RELEASES_PAGE)]
        );
        let counts = ardia_telemetry::counts::take(consent.as_ref());
        let field = |name: &str| {
            counts
                .get(name)
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0)
        };
        assert_eq!(field("update_offers_managed_rpm"), 2, "{counts:?}");
        assert_eq!(field("update_release_page_opens"), 1, "{counts:?}");
        assert_eq!(field("update_notices_dismissed"), 1, "{counts:?}");
    }
}
