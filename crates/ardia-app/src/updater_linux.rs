use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::Duration;

use ardia_ui::host::UpdateChannel;
use base64::Engine as _;
use parking_lot::Mutex;
use serde_json::Value;

use super::{
    PendingUpdate, SwitchEvent, current_channel, display_version, note_later, set_pending,
    settle_now,
};
use crate::coordinator::{AppCoordinator, ShellEffect};
use crate::linux_update_kind::{self as kind, UpdateNotice};
use crate::linux_updates::{self as updates, Backend, Feed, Install, Installed, Ready, Session};
use crate::windows_updates::Prefs;

const AUTOMATIC_CHECKS_KEY: &str = "SUEnableAutomaticChecks";
const AUTOMATIC_DOWNLOADS_KEY: &str = "SUAutomaticallyUpdate";
const LAST_CHECK_MS_KEY: &str = "ACUpdateLastCheckMs";

struct Attached {
    coordinator: Weak<AppCoordinator>,
    data_dir: Option<PathBuf>,
    scratch: bool,
    background: bool,
}

struct Found {
    channel: UpdateChannel,
    install: Install,
    offer: updates::Offer,
}

struct Relaunch {
    program: PathBuf,
    data_dir: Option<PathBuf>,
    background: bool,
}

static RELAUNCH: Mutex<Option<Relaunch>> = Mutex::new(None);

thread_local! {
    static ATTACHED: RefCell<Option<Attached>> = const { RefCell::new(None) };
    static PREFS: RefCell<Option<Prefs>> = const { RefCell::new(None) };
    static FOUND: RefCell<Option<Found>> = const { RefCell::new(None) };
    static INSTALLING: Cell<bool> = const { Cell::new(false) };
}

pub fn attach(coordinator: &Arc<AppCoordinator>) {
    let config = coordinator.config();
    let data_dir = config.data_dir.clone();
    PREFS.with(|prefs| {
        *prefs.borrow_mut() = Some(Prefs::open(
            data_dir.as_ref().map(|dir| dir.join(updates::PREFS_FILE)),
        ))
    });
    ATTACHED.with(|attached| {
        *attached.borrow_mut() = Some(Attached {
            coordinator: coordinator.weak(),
            data_dir,
            scratch: config.scratch,
            background: config.background,
        })
    });
}

fn with_attached<T>(read: impl FnOnce(&Attached) -> T) -> Option<T> {
    ATTACHED.with(|attached| attached.borrow().as_ref().map(read))
}

fn attached_coordinator() -> Weak<AppCoordinator> {
    with_attached(|attached| attached.coordinator.clone()).unwrap_or_default()
}

fn data_dir() -> Option<PathBuf> {
    with_attached(|attached| attached.data_dir.clone()).flatten()
}

fn feed() -> Option<Feed> {
    match super::Updater::feed_override() {
        Some(base) => with_attached(|attached| attached.scratch)
            .unwrap_or(false)
            .then(|| Feed::local(&base))
            .flatten(),
        None => option_env!("ARDIA_RELEASE_VERSION").map(|_| Feed::release()),
    }
}

fn lib_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()?
        .parent()
        .map(Path::to_path_buf)
}

fn with_prefs<T>(run: impl FnOnce(&mut Prefs) -> T) -> Option<T> {
    PREFS.with(|prefs| prefs.borrow_mut().as_mut().map(run))
}

fn automatic(key: &str) -> bool {
    with_prefs(|prefs| prefs.flag(key))
        .flatten()
        .unwrap_or(true)
}

pub fn held_update_dropped() {}
pub fn remember_install_failure(_build: u64) {}
pub fn after_launch(_coordinator: &AppCoordinator) {}

pub fn flush_settings(wait_at_most: Duration) {
    PREFS.with(|prefs| {
        if let Some(prefs) = prefs.borrow().as_ref()
            && !prefs.flush_within(wait_at_most)
        {
            log::warn!("[updater] the update settings weren't all saved before quitting");
        }
    });
}

pub fn channel_switched(channel: UpdateChannel) {
    drop_offer_from_another_channel(channel);
}

pub fn short_version() -> Option<String> {
    Some(crate::cli::current_app_version())
}

pub fn build_channel() -> UpdateChannel {
    super::channel_of_version(&crate::cli::current_app_version())
}

pub fn info_string(key: &str) -> Option<String> {
    let feed = feed().filter(|_| data_dir().is_some())?;
    match key {
        "SUFeedURL" => Some(feed.appcast_url().to_owned()),
        "SUPublicEDKey" => Some(
            base64::engine::general_purpose::STANDARD
                .encode(ardia_update_core::LINUX_UPDATE_PUBLIC_KEY),
        ),
        _ => None,
    }
}

pub fn info_string_peek(key: &str) -> Option<String> {
    info_string(key)
}

pub fn default_string(key: &str) -> Option<String> {
    with_prefs(|prefs| prefs.string(key)).flatten()
}

pub fn set_default_string(key: &str, value: &str) {
    with_prefs(|prefs| prefs.set(key, Value::from(value)));
}

pub fn default_bool(key: &str) -> bool {
    with_prefs(|prefs| prefs.flag(key))
        .flatten()
        .unwrap_or(false)
}

pub fn set_default_bool(key: &str, on: bool) {
    with_prefs(|prefs| prefs.set(key, Value::from(on)));
}

pub fn set_default_integer(key: &str, value: i64) {
    with_prefs(|prefs| prefs.set(key, Value::from(value)));
}

pub fn show_not_set_up() {}

pub fn retry_after(after: Duration) {
    later(after, super::retry_switch);
}

pub fn later(after: Duration, job: impl FnOnce() + Send + 'static) {
    later_on(&attached_coordinator(), after, job);
}

fn later_on(
    coordinator: &Weak<AppCoordinator>,
    after: Duration,
    job: impl FnOnce() + Send + 'static,
) {
    match coordinator.upgrade() {
        Some(coordinator) => {
            coordinator.later_under("updater", crate::counted::token(), after, move |_| job());
        }
        None => log::debug!("[updater] no app to run an update step on"),
    }
}

pub fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() as i64)
}

pub fn read_feed(
    build: String,
    channel: UpdateChannel,
    generation: u64,
    _feed: String,
    _allowed: Vec<String>,
) {
    super::staged_checked(build, channel, generation, Ok(None))
}

fn drop_offer() {
    FOUND.with(|found| *found.borrow_mut() = None);
    set_pending(None);
}

fn drop_offer_from_another_channel(current: UpdateChannel) {
    let other = FOUND.with(|found| {
        found
            .borrow()
            .as_ref()
            .is_some_and(|found| found.channel != current)
    });
    if other {
        drop_offer();
    }
}

fn keep_offer(channel: UpdateChannel, install: Install, offer: updates::Offer, downloaded: bool) {
    let shown = display_version(&offer.version);
    FOUND.with(|found| {
        *found.borrow_mut() = Some(Found {
            channel,
            install,
            offer,
        })
    });
    set_pending(Some(PendingUpdate {
        version: shown.clone(),
        downloaded,
    }));
    note_later(SwitchEvent::Found(shown));
}

fn show(notice: UpdateNotice) {
    let Some(coordinator) = attached_coordinator().upgrade() else {
        return;
    };
    if coordinator.config().background {
        return log::info!("[updater] {}: {}", notice.title, notice.message);
    }
    coordinator.effect(ShellEffect::UpdateNotice(notice, crate::counted::carried()));
}

fn show_offer(install: &Install, offer: &updates::Offer) {
    show(kind::offer(
        &install.kind,
        install.manager,
        install.repositories,
        &display_version(&crate::cli::current_app_version()),
        &offer.version,
        &display_version(&offer.version),
    ));
}

fn deliver(
    backend: &Backend,
    channel: UpdateChannel,
    install: Install,
    session: Session,
    install_after: bool,
) {
    let current = current_channel();
    drop_offer_from_another_channel(current);
    if channel != current {
        log::info!(
            "[updater] dropped a {} check's result after the switch to {}",
            super::channel_name(channel),
            super::channel_name(current)
        );
        note_later(SwitchEvent::Finished { failed: false });
        return settle_now();
    }
    match session {
        Session::UpToDate { newer_than_latest } => {
            drop_offer();
            note_later(SwitchEvent::NotFound { newer_than_latest });
            note_later(SwitchEvent::Finished { failed: false });
        }
        Session::Found(offer) => {
            keep_offer(channel, install.clone(), offer.clone(), false);
            note_later(SwitchEvent::Finished { failed: false });
            if install_after {
                show_offer(&install, &offer);
            }
        }
        Session::Ready(ready) => {
            ardia_telemetry::counts::count("linux_update_downloads");
            keep_offer(channel, install, ready.offer.clone(), true);
            note_later(SwitchEvent::Finished { failed: false });
            if install_after {
                install_ready(backend, ready, channel);
            }
        }
        Session::Failed(failure) => {
            ardia_telemetry::counts::count(if failure.downloading() {
                "linux_update_download_failures"
            } else {
                "linux_update_check_failures"
            });
            log::warn!(
                "[updater] the Linux update check failed: {}",
                failure.describe()
            );
            note_later(SwitchEvent::Finished { failed: true });
        }
    }
    settle_now();
}

fn install_ready(backend: &Backend, ready: Ready, channel: UpdateChannel) {
    if INSTALLING.with(|installing| installing.replace(true)) {
        return;
    }
    let coordinator = attached_coordinator();
    let after = backend.clone();
    let shown = ready.clone();
    let started = backend.install_ready(ready, move |installed| {
        later_on(&coordinator, Duration::ZERO, move || {
            finish_install(&after, shown, channel, installed)
        });
    });
    if !started {
        INSTALLING.with(|installing| installing.set(false));
    }
}

fn finish_install(backend: &Backend, ready: Ready, channel: UpdateChannel, installed: Installed) {
    INSTALLING.with(|installing| installing.set(false));
    match installed {
        Installed::Done => {
            ardia_telemetry::counts::count("linux_update_installs");
            backend.forget_ready();
            drop_offer();
            let Some(coordinator) = attached_coordinator().upgrade() else {
                return;
            };
            *RELAUNCH.lock() = backend
                .relaunch_program(ready.kind)
                .map(|program| Relaunch {
                    program,
                    data_dir: with_attached(|attached| {
                        attached
                            .scratch
                            .then(|| attached.data_dir.clone())
                            .flatten()
                    })
                    .flatten(),
                    background: with_attached(|attached| attached.background).unwrap_or(false),
                });
            log::info!(
                "[updater] Ardia {} is installed; relaunching into it",
                ready.offer.version
            );
            coordinator.request_quit_to_relaunch();
        }
        Installed::Failed(reason) => {
            ardia_telemetry::counts::count(if reason == "polkit" {
                "linux_update_install_password_failures"
            } else {
                "linux_update_install_failures"
            });
            log::warn!(
                "[updater] Ardia {} didn't install: {reason}",
                ready.offer.version
            );
            if updates::discards_download(&installed) {
                backend.forget_ready();
                if channel == current_channel() {
                    set_pending(Some(PendingUpdate {
                        version: display_version(&ready.offer.version),
                        downloaded: false,
                    }));
                }
            }
            show(kind::install_failed(
                &ready.offer.version,
                &display_version(&ready.offer.version),
                reason,
            ));
        }
    }
}

pub fn relaunch_into_update(app: &AppCoordinator) -> bool {
    if !app.quit_relaunches() {
        return false;
    }
    let Some(relaunch) = RELAUNCH.lock().take() else {
        return false;
    };
    let started = std::io::pipe().and_then(|(lifeline, keep)| {
        let program = relaunch.program.display().to_string();
        let mut waiter = crate::gpu_access::waiter(lifeline, &program, &[]);
        if let Some(dir) = &relaunch.data_dir {
            waiter.env(crate::cli::DATA_DIR_ENV, dir);
        }
        if relaunch.background {
            waiter.env(crate::cli::BACKGROUND_ENV, "1");
        }
        crate::spawn::spawn(&mut waiter)?;
        std::mem::forget(keep);
        Ok(())
    });
    match started {
        Ok(()) => ardia_telemetry::counts::count("linux_update_relaunches"),
        Err(problem) => log::warn!("[updater] couldn't relaunch into the update: {problem}"),
    }
    true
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
        match choice {
            0 => match open_page(&release_page) {
                Ok(()) => ardia_telemetry::counts::count("linux_update_release_page_opens"),
                Err(problem) => log::warn!("[updater] the release page didn't open: {problem}"),
            },
            _ => ardia_telemetry::counts::count("linux_update_notices_dismissed"),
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

pub struct Sparkle {
    backend: Backend,
}

impl Sparkle {
    pub fn available() -> bool {
        data_dir().is_some()
    }

    pub fn start() -> Option<Sparkle> {
        let downloads = data_dir()?.join(updates::DOWNLOADS_FOLDER);
        let transport = crate::net::shared_when_first_used()?;
        let env = updates::helper_env(|name| std::env::var(name).ok());
        Some(Sparkle {
            backend: Backend::new(feed()?, lib_dir(), env, downloads, transport),
        })
    }

    pub fn automatic_checks(&self) -> bool {
        automatic(AUTOMATIC_CHECKS_KEY)
    }

    pub fn automatic_downloads(&self) -> bool {
        automatic(AUTOMATIC_DOWNLOADS_KEY)
    }

    pub fn set_automatic(&self, on: bool) {
        set_default_bool(AUTOMATIC_CHECKS_KEY, on);
        set_default_bool(AUTOMATIC_DOWNLOADS_KEY, on);
    }

    pub fn can_check(&self) -> bool {
        !self.backend.busy()
    }

    pub fn session_in_progress(&self) -> bool {
        self.backend.busy()
    }

    pub fn last_check_ms(&self) -> Option<f64> {
        default_string(LAST_CHECK_MS_KEY).and_then(|ms| ms.parse().ok())
    }

    pub fn check(&self) {
        drop_offer_from_another_channel(current_channel());
        note_later(SwitchEvent::Switched(current_channel()));
        note_later(SwitchEvent::Started);
        self.begin(true, false);
    }

    pub fn check_in_background(&self) {
        self.begin(self.automatic_downloads(), false);
    }

    pub fn feed_url(&self) -> Option<String> {
        Some(self.backend.feed_url())
    }

    pub fn install(&self) -> bool {
        let channel = current_channel();
        drop_offer_from_another_channel(channel);
        if let Some(ready) = self.backend.ready(channel) {
            install_ready(&self.backend, ready, channel);
            return true;
        }
        let managed = FOUND.with(|found| {
            found
                .borrow()
                .as_ref()
                .filter(|found| found.channel == channel && found.offer.package.is_none())
                .map(|found| (found.install.clone(), found.offer.clone()))
        });
        match managed {
            Some((install, offer)) => show_offer(&install, &offer),
            None => self.begin(true, true),
        }
        true
    }

    fn begin(&self, fetch_package: bool, install_after: bool) {
        let backend = self.backend.clone();
        let coordinator = attached_coordinator();
        let channel = current_channel();
        let started = self.backend.begin(
            channel,
            crate::cli::current_app_version(),
            fetch_package,
            move |install, session| {
                later_on(&coordinator, Duration::ZERO, move || {
                    set_default_integer(LAST_CHECK_MS_KEY, now_secs().saturating_mul(1000));
                    deliver(&backend, channel, install, session, install_after);
                });
            },
        );
        if started {
            ardia_telemetry::counts::count("linux_update_checks");
        } else if self.backend.busy() {
            log::info!("[updater] a Linux update check is already running");
        } else {
            note_later(SwitchEvent::Finished { failed: true });
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::*;
    use crate::linux_update_kind::{InstallKind, PackageManager, RpmRepositories};

    fn notice(manager: Option<PackageManager>) -> UpdateNotice {
        UpdateNotice {
            title: "Ardia 0.2.99 is available".to_owned(),
            message: "You have Ardia 0.2.51.".to_owned(),
            release_page: kind::release_page("0.2.99"),
            manager,
        }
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
                notice(Some(PackageManager::Rpm)),
                carried.clone(),
                |_| Ok(()),
                |_, _| Err(anyhow::anyhow!("no display"))
            ));
            for _ in 0..2 {
                let opened = opened.clone();
                assert!(present_with(
                    notice(Some(PackageManager::Rpm)),
                    carried.clone(),
                    move |url| {
                        opened.borrow_mut().push(url.to_owned());
                        Ok(())
                    },
                    |alert, answer| {
                        assert_eq!((alert.buttons.len(), alert.cancel), (2, 1));
                        answers.push(answer);
                        Ok(())
                    },
                ));
            }
        });
        answers[0](0);
        answers[1](1);
        assert_eq!(*opened.borrow(), [kind::release_page("0.2.99")]);
        let counts = ardia_telemetry::counts::take(consent.as_ref());
        let field = |name: &str| {
            counts
                .get(name)
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0)
        };
        assert_eq!(field("linux_update_offers_rpm"), 2, "{counts:?}");
        assert_eq!(field("linux_update_release_page_opens"), 1, "{counts:?}");
        assert_eq!(field("linux_update_notices_dismissed"), 1, "{counts:?}");
    }

    #[test]
    fn an_offer_from_the_channel_left_is_dropped_on_a_switch() {
        set_pending(None);
        keep_offer(
            UpdateChannel::Nightly,
            Install {
                kind: InstallKind::Managed,
                manager: PackageManager::Rpm,
                repositories: RpmRepositories::NONE,
            },
            updates::Offer {
                version: "0.2.99-nightly.1".to_owned(),
                manifest: Vec::new(),
                signature: Vec::new(),
                package: None,
            },
            false,
        );
        assert!(super::super::pending_update().is_some());
        channel_switched(UpdateChannel::Nightly);
        assert!(super::super::pending_update().is_some());
        channel_switched(UpdateChannel::Stable);
        assert_eq!(super::super::pending_update(), None);
        assert!(FOUND.with(|found| found.borrow().is_none()));
    }
}
