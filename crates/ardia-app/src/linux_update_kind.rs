use std::cmp::Ordering;

use ardia_ui::host::UpdateChannel;

pub const MARKER_NAME: &str = "package-manager";
pub const DNF_REPOSITORY_FILE: &str = "/etc/yum.repos.d/ardia.repo";
pub const ZYPPER_REPOSITORY_FILE: &str = "/etc/zypp/repos.d/ardia.repo";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RpmRepositories {
    pub dnf: bool,
    pub zypper: bool,
}

impl RpmRepositories {
    pub const NONE: RpmRepositories = RpmRepositories {
        dnf: false,
        zypper: false,
    };
    pub const BOTH: RpmRepositories = RpmRepositories {
        dnf: true,
        zypper: true,
    };
}
pub const HELPER_NAME: &str = "ardia-update";
pub const MAX_MARKER_BYTES: usize = 64;
pub const MAX_KIND_LINE: usize = 64;
pub const MAX_RELEASES_BYTES: usize = 4 * 1024 * 1024;
pub const RELEASES_URL: &str =
    "https://api.github.com/repos/ardia-browser/ardia/releases?per_page=100";
pub const RELEASES_PAGE: &str = "https://github.com/ardia-browser/ardia/releases";
pub const TEST_FEED_PREFIX: &str = "http://127.0.0.1:";
pub const OPEN_RELEASE_PAGE: &str = "Open Release Page";
pub const LATER: &str = "Later";
pub const OK: &str = "OK";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackageManager {
    Pacman,
    Rpm,
    Flatpak,
    Flathub,
    Package,
}

impl PackageManager {
    pub fn offer_field(self) -> &'static str {
        match self {
            PackageManager::Pacman => "update_offers_managed_pacman",
            PackageManager::Rpm => "update_offers_managed_rpm",
            PackageManager::Flatpak => "update_offers_managed_flatpak",
            PackageManager::Flathub => "update_offers_managed_flathub",
            PackageManager::Package => "update_offers_managed_package",
        }
    }

    fn steps(self, release: &Release, repositories: RpmRepositories) -> &'static str {
        match self {
            PackageManager::Pacman => {
                "This Arch package was built from its source package, and ardia-bin isn't on the AUR yet: download the new ardia-bin source package from its release page and build it with makepkg -si."
            }
            PackageManager::Rpm if release.prerelease => {
                "Ardia's rpm repository carries stable releases only: install this nightly's .rpm from its release page."
            }
            PackageManager::Rpm if repositories == RpmRepositories::BOTH => {
                "This .rpm added Ardia's repository: update with sudo dnf upgrade ardia, or sudo zypper update ardia on openSUSE."
            }
            PackageManager::Rpm if repositories.dnf => {
                "This .rpm added Ardia's repository: update with sudo dnf upgrade ardia."
            }
            PackageManager::Rpm if repositories.zypper => {
                "This .rpm added Ardia's repository: update with sudo zypper update ardia."
            }
            PackageManager::Rpm => {
                "Ardia's repository isn't set up or is turned off on this system, so dnf and zypper can't update this .rpm: install the new .rpm from its release page."
            }
            PackageManager::Flatpak => {
                "This Flatpak was installed from a .flatpak file, which flatpak update can't update: install the new .flatpak from its release page."
            }
            PackageManager::Flathub if release.prerelease => {
                "Flathub carries stable releases only, so this nightly is on its release page; flatpak update brings the next stable."
            }
            PackageManager::Flathub => {
                "Flathub updates this Flatpak once it has published this release, which can be a little after the release page: run flatpak update, or update Ardia in your software centre."
            }
            PackageManager::Package => {
                "Another package manager installed Ardia, so update it there, or download the new version from its release page."
            }
        }
    }
}

pub fn read_marker(text: Option<&[u8]>) -> PackageManager {
    let Some(text) = text.filter(|text| text.len() <= MAX_MARKER_BYTES) else {
        return PackageManager::Package;
    };
    let Ok(text) = std::str::from_utf8(text) else {
        return PackageManager::Package;
    };
    match text.strip_suffix('\n').unwrap_or(text) {
        "pacman" => PackageManager::Pacman,
        "rpm" => PackageManager::Rpm,
        "flatpak" => PackageManager::Flatpak,
        "flathub" => PackageManager::Flathub,
        _ => PackageManager::Package,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallKind {
    Deb,
    Tarball,
    AppImage,
    Managed,
    Unsupported(String),
}

pub fn read_kind(output: &str) -> InstallKind {
    let line = output
        .lines()
        .rev()
        .find(|line| !line.is_empty())
        .unwrap_or("");
    if line.len() > MAX_KIND_LINE {
        return InstallKind::Unsupported("helperFailed".to_owned());
    }
    match line {
        "deb" => InstallKind::Deb,
        "tarball" => InstallKind::Tarball,
        "appimage" => InstallKind::AppImage,
        "managed" => InstallKind::Managed,
        _ => match line.strip_prefix("unsupported ") {
            Some(reason)
                if !reason.is_empty() && reason.bytes().all(|b| b.is_ascii_alphanumeric()) =>
            {
                InstallKind::Unsupported(reason.to_owned())
            }
            _ => InstallKind::Unsupported("helperFailed".to_owned()),
        },
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    pub url: String,
    pub prerelease: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Version {
    major: u64,
    minor: u64,
    patch: u64,
    nightly: Option<u64>,
}

fn number(text: &str) -> Option<u64> {
    (!text.is_empty() && text.len() <= 9 && text.bytes().all(|b| b.is_ascii_digit()))
        .then(|| text.parse().ok())
        .flatten()
}

fn parse_version(text: &str) -> Option<Version> {
    let (release, nightly) = match text.split_once("-nightly.") {
        Some((release, nightly)) => (release, Some(number(nightly)?)),
        None => (text, None),
    };
    let mut parts = release.split('.');
    let version = Version {
        major: number(parts.next()?)?,
        minor: number(parts.next()?)?,
        patch: number(parts.next()?)?,
        nightly,
    };
    parts.next().is_none().then_some(version)
}

pub fn is_app_version(text: &str) -> bool {
    parse_version(text).is_some()
}

pub fn compare_versions(a: &str, b: &str) -> Option<Ordering> {
    let (a, b) = (parse_version(a)?, parse_version(b)?);
    let release = (a.major, a.minor, a.patch).cmp(&(b.major, b.minor, b.patch));
    Some(release.then(match (a.nightly, b.nightly) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(a), Some(b)) => a.cmp(&b),
    }))
}

fn release_page(url: &str) -> bool {
    url.strip_prefix(RELEASES_PAGE)
        .and_then(|rest| rest.strip_prefix("/tag/"))
        .is_some_and(|tag| {
            !tag.is_empty()
                && tag
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
        })
}

fn linux_asset(name: &str) -> bool {
    ["-linux-x64.tar.xz", "-linux-x64.deb", "-linux-x64.AppImage"]
        .iter()
        .any(|suffix| name.ends_with(suffix))
}

pub fn parse_releases(body: &[u8]) -> Option<Vec<Release>> {
    let entries: Vec<serde_json::Value> = serde_json::from_slice(body).ok()?;
    Some(
        entries
            .iter()
            .filter(|entry| entry.get("draft").and_then(serde_json::Value::as_bool) != Some(true))
            .filter_map(|entry| {
                let tag = entry.get("tag_name")?.as_str()?;
                let version = tag.strip_prefix('v').unwrap_or(tag);
                let url = entry.get("html_url")?.as_str()?;
                let linux = entry
                    .get("assets")?
                    .as_array()?
                    .iter()
                    .filter_map(|asset| asset.get("name")?.as_str())
                    .any(linux_asset);
                (is_app_version(version) && release_page(url) && linux).then(|| Release {
                    version: version.to_owned(),
                    url: url.to_owned(),
                    prerelease: entry.get("prerelease").and_then(serde_json::Value::as_bool)
                        == Some(true)
                        || crate::updater::channel_of_version(version) == UpdateChannel::Nightly,
                })
            })
            .collect(),
    )
}

pub fn newest(releases: &[Release], channel: UpdateChannel) -> Option<&Release> {
    releases
        .iter()
        .filter(|release| channel == UpdateChannel::Nightly || !release.prerelease)
        .max_by(|a, b| compare_versions(&a.version, &b.version).unwrap_or(Ordering::Equal))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckOutcome {
    Found(Release),
    UpToDate,
    NewerThanLatest,
}

pub fn outcome(current: &str, releases: &[Release], channel: UpdateChannel) -> CheckOutcome {
    let Some(latest) = newest(releases, channel) else {
        return CheckOutcome::UpToDate;
    };
    match compare_versions(&latest.version, current) {
        Some(Ordering::Greater) => CheckOutcome::Found(latest.clone()),
        Some(Ordering::Less) => CheckOutcome::NewerThanLatest,
        _ => CheckOutcome::UpToDate,
    }
}

pub fn test_feed_releases_url(feed: &str) -> Option<String> {
    let port = feed.strip_prefix(TEST_FEED_PREFIX)?.strip_suffix('/')?;
    let valid = !port.is_empty()
        && port.len() <= 5
        && !port.starts_with('0')
        && port.bytes().all(|b| b.is_ascii_digit())
        && port.parse::<u32>().is_ok_and(|port| port <= 65535);
    valid.then(|| format!("{feed}releases.json"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateNotice {
    pub title: String,
    pub message: String,
    pub release_page: Option<String>,
    pub manager: Option<PackageManager>,
}

impl UpdateNotice {
    pub fn buttons(&self) -> &'static [&'static str] {
        if self.release_page.is_some() {
            &[OPEN_RELEASE_PAGE, LATER]
        } else {
            &[OK]
        }
    }

    pub fn alert(&self) -> ardia_ui::alert::AlertSpec {
        use ardia_ui::primitives::controls::ButtonKind;
        let buttons = self.buttons();
        ardia_ui::alert::AlertSpec {
            title: self.title.clone().into(),
            detail: self.message.clone().into(),
            buttons: buttons
                .iter()
                .enumerate()
                .map(|(index, label)| ardia_ui::alert::AlertButton {
                    label: (*label).into(),
                    kind: if index == 0 {
                        ButtonKind::Primary
                    } else {
                        ButtonKind::Plain
                    },
                })
                .collect(),
            default: 0,
            cancel: buttons.len() - 1,
        }
    }
}

pub fn repository_enabled(text: &str) -> bool {
    let mut in_ardia = false;
    let mut found = false;
    let mut enabled = true;
    for line in text.lines().map(str::trim) {
        if let Some(section) = line
            .strip_prefix('[')
            .and_then(|line| line.strip_suffix(']'))
        {
            in_ardia = section.trim() == "ardia";
            found |= in_ardia;
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if in_ardia && key.trim() == "enabled" {
            enabled = !matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "0" | "false" | "no" | "off"
            );
        }
    }
    found && enabled
}

pub fn offer(
    kind: &InstallKind,
    manager: PackageManager,
    repositories: RpmRepositories,
    shown_current: &str,
    release: &Release,
    shown_version: &str,
) -> UpdateNotice {
    let managed = *kind == InstallKind::Managed;
    let steps = if managed {
        manager.steps(release, repositories)
    } else {
        "This copy of Ardia can't install updates by itself yet: download the new package from its release page."
    };
    UpdateNotice {
        title: format!("Ardia {shown_version} is available"),
        message: format!("You have Ardia {shown_current}. {steps}"),
        release_page: Some(release.url.clone()),
        manager: managed.then_some(manager),
    }
}

pub fn up_to_date(
    shown_current: &str,
    channel: UpdateChannel,
    newer_than_latest: bool,
) -> UpdateNotice {
    let name = match channel {
        UpdateChannel::Stable => "Stable",
        UpdateChannel::Nightly => "Nightly",
    };
    let message = if newer_than_latest && channel == UpdateChannel::Stable {
        format!(
            "{shown_current} is newer than the latest Stable, so Ardia stays on it until a newer Stable ships."
        )
    } else {
        format!("Ardia {shown_current} is the newest version on {name}.")
    };
    UpdateNotice {
        title: "You're up to date".to_owned(),
        message,
        release_page: None,
        manager: None,
    }
}

pub fn check_failed() -> UpdateNotice {
    UpdateNotice {
        title: "Ardia couldn't check for updates".to_owned(),
        message: "The release list didn't load. Check your connection and try again, or see the releases page.".to_owned(),
        release_page: Some(RELEASES_PAGE.to_owned()),
        manager: None,
    }
}

pub fn not_set_up() -> UpdateNotice {
    UpdateNotice {
        title: crate::updater::NOT_SET_UP_TITLE.to_owned(),
        message: "This copy of Ardia doesn't have an update feed, so it can't check for new versions. Get newer versions from wherever you got this one.".to_owned(),
        release_page: None,
        manager: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(version: &str, prerelease: bool) -> Release {
        Release {
            version: version.to_owned(),
            url: format!("{RELEASES_PAGE}/tag/v{version}"),
            prerelease,
        }
    }

    const MANAGERS: [PackageManager; 5] = [
        PackageManager::Pacman,
        PackageManager::Rpm,
        PackageManager::Flatpak,
        PackageManager::Flathub,
        PackageManager::Package,
    ];

    struct Offered {
        notice: UpdateNotice,
        manager: Option<PackageManager>,
        repositories: RpmRepositories,
        prerelease: bool,
    }

    fn every_offer() -> Vec<Offered> {
        let kinds = [
            InstallKind::Managed,
            InstallKind::Deb,
            InstallKind::Tarball,
            InstallKind::AppImage,
            InstallKind::Unsupported("noHelper".into()),
        ];
        let mut offers = Vec::new();
        for found in [release("0.2.99", false), release("0.2.99-nightly.1", true)] {
            for kind in &kinds {
                for manager in MANAGERS {
                    for (dnf, zypper) in
                        [(false, false), (true, false), (false, true), (true, true)]
                    {
                        let repositories = RpmRepositories { dnf, zypper };
                        let notice = offer(kind, manager, repositories, "0.2.51", &found, "0.2.99");
                        offers.push(Offered {
                            manager: notice.manager,
                            notice,
                            repositories,
                            prerelease: found.prerelease,
                        });
                    }
                }
            }
        }
        for notice in [
            up_to_date("0.2.51", UpdateChannel::Stable, false),
            up_to_date("0.2.51 Nightly 2", UpdateChannel::Stable, true),
            check_failed(),
            not_set_up(),
        ] {
            offers.push(Offered {
                notice,
                manager: None,
                repositories: RpmRepositories::NONE,
                prerelease: false,
            });
        }
        offers
    }

    #[test]
    fn the_marker_names_only_the_managers_ardia_packages_for() {
        assert_eq!(read_marker(Some(b"pacman\n")), PackageManager::Pacman);
        assert_eq!(read_marker(Some(b"rpm\n")), PackageManager::Rpm);
        assert_eq!(read_marker(Some(b"flatpak")), PackageManager::Flatpak);
        assert_eq!(read_marker(Some(b"flathub\n")), PackageManager::Flathub);
        assert_eq!(read_marker(None), PackageManager::Package);
        for junk in [
            &b""[..],
            b"\n",
            b"dpkg\n",
            b"Pacman\n",
            b" rpm\n",
            b"rpm\n\n",
            b"flatpak\r\n",
            b"Flathub\n",
            b"export default \"pacman\";\n",
            b"\xff\xfe",
        ] {
            assert_eq!(read_marker(Some(junk)), PackageManager::Package, "{junk:?}");
        }
        let long = format!("pacman\n{}", " ".repeat(MAX_MARKER_BYTES));
        assert_eq!(read_marker(Some(long.as_bytes())), PackageManager::Package);
    }

    #[test]
    fn the_helper_line_reads_like_the_engine_reads_it() {
        assert_eq!(read_kind("managed\n"), InstallKind::Managed);
        assert_eq!(read_kind("noise\ndeb\n"), InstallKind::Deb);
        assert_eq!(read_kind("tarball"), InstallKind::Tarball);
        assert_eq!(read_kind("appimage\n"), InstallKind::AppImage);
        assert_eq!(
            read_kind("unsupported noHelper\n"),
            InstallKind::Unsupported("noHelper".into())
        );
        for junk in [
            "",
            "Managed",
            "managed ",
            "unsupported ",
            "unsupported no helper",
            "rpm",
        ] {
            assert_eq!(
                read_kind(junk),
                InstallKind::Unsupported("helperFailed".into()),
                "{junk:?}"
            );
        }
        assert_eq!(
            read_kind(&format!("unsupported {}", "a".repeat(MAX_KIND_LINE))),
            InstallKind::Unsupported("helperFailed".into())
        );
    }

    #[test]
    fn each_manager_gets_its_own_steps_and_release_page() {
        let stable = release("0.2.99", false);
        let nightly = release("0.2.99-nightly.1", true);
        let steps = |manager, repositories: bool, found: &Release| {
            offer(
                &InstallKind::Managed,
                manager,
                if repositories {
                    RpmRepositories::BOTH
                } else {
                    RpmRepositories::NONE
                },
                "0.2.51",
                found,
                "0.2.99",
            )
        };
        let pacman = steps(PackageManager::Pacman, true, &stable);
        assert!(pacman.message.contains("makepkg -si"));
        assert!(pacman.message.contains("ardia-bin isn't on the AUR yet"));
        let rpm = steps(PackageManager::Rpm, true, &stable);
        assert!(rpm.message.contains("sudo dnf upgrade ardia"));
        assert!(rpm.message.contains("sudo zypper update ardia"));
        let rpm_without_repository = steps(PackageManager::Rpm, false, &stable);
        assert!(
            rpm_without_repository
                .message
                .contains("repository isn't set up")
        );
        assert!(!rpm_without_repository.message.contains("sudo dnf"));
        let only = |repositories| {
            offer(
                &InstallKind::Managed,
                PackageManager::Rpm,
                repositories,
                "0.2.51",
                &stable,
                "0.2.99",
            )
            .message
        };
        let dnf_only = only(RpmRepositories {
            dnf: true,
            zypper: false,
        });
        assert!(dnf_only.contains("sudo dnf upgrade ardia"));
        assert!(!dnf_only.contains("zypper"));
        let zypper_only = only(RpmRepositories {
            dnf: false,
            zypper: true,
        });
        assert!(zypper_only.contains("sudo zypper update ardia"));
        assert!(!zypper_only.contains("dnf"));
        let rpm_nightly = steps(PackageManager::Rpm, true, &nightly);
        assert!(rpm_nightly.message.contains("stable releases only"));
        assert!(!rpm_nightly.message.contains("sudo dnf"));
        let flatpak = steps(PackageManager::Flatpak, true, &stable);
        assert!(flatpak.message.contains("new .flatpak"));
        let flathub = steps(PackageManager::Flathub, false, &stable);
        assert!(flathub.message.contains("run flatpak update"));
        let flathub_nightly = steps(PackageManager::Flathub, false, &nightly);
        assert!(flathub_nightly.message.contains("stable releases only"));
        let package = steps(PackageManager::Package, true, &stable);
        assert!(package.message.contains("update it there, or download"));
        for (notice, manager, found) in [
            (pacman, PackageManager::Pacman, &stable),
            (rpm, PackageManager::Rpm, &stable),
            (rpm_without_repository, PackageManager::Rpm, &stable),
            (rpm_nightly, PackageManager::Rpm, &nightly),
            (flatpak, PackageManager::Flatpak, &stable),
            (flathub, PackageManager::Flathub, &stable),
            (flathub_nightly, PackageManager::Flathub, &nightly),
            (package, PackageManager::Package, &stable),
        ] {
            assert_eq!(notice.title, "Ardia 0.2.99 is available");
            assert!(notice.message.starts_with("You have Ardia 0.2.51. "));
            assert_eq!(notice.release_page.as_deref(), Some(found.url.as_str()));
            assert_eq!(notice.manager, Some(manager));
            assert_eq!(notice.buttons(), &[OPEN_RELEASE_PAGE, LATER]);
        }
        let deb = offer(
            &InstallKind::Deb,
            PackageManager::Rpm,
            RpmRepositories::BOTH,
            "0.2.51",
            &stable,
            "0.2.99",
        );
        assert_eq!(deb.manager, None);
        assert!(deb.message.contains("can't install updates by itself yet"));
    }

    #[test]
    fn a_command_is_named_only_where_its_channel_exists() {
        for offered in every_offer() {
            let text = format!("{} {}", offered.notice.title, offered.notice.message);
            for never in ["yay", "paru", "-Syu", "makepkg -s ", "flatpak update dev"] {
                assert!(!text.contains(never), "{never:?} in {text:?}");
            }
            let rpm_stable = offered.manager == Some(PackageManager::Rpm) && !offered.prerelease;
            let dnf = rpm_stable && offered.repositories.dnf;
            let zypper = rpm_stable && offered.repositories.zypper;
            assert_eq!(text.contains("sudo dnf"), dnf, "{text:?}");
            assert_eq!(text.contains("sudo zypper"), zypper, "{text:?}");
            let flathub = offered.manager == Some(PackageManager::Flathub) && !offered.prerelease;
            assert_eq!(text.contains("run flatpak update"), flathub, "{text:?}");
        }
    }

    #[test]
    fn only_an_enabled_ardia_repository_gets_the_repository_steps() {
        let shipped = include_str!("../../../scripts/linux/rpm/ardia.repo");
        let zypper = include_str!("../../../scripts/linux/rpm/ardia-zypper.repo");
        assert!(repository_enabled(shipped));
        assert!(repository_enabled(zypper));
        for turned_off in ["enabled=0", "enabled = 0", "enabled=false", "enabled=No"] {
            let edited = shipped.replace("enabled=1", turned_off);
            assert!(!repository_enabled(&edited), "{turned_off}");
        }
        assert!(repository_enabled(
            "[ardia]\nbaseurl=https://ardia.dev/rpm/stable/\n"
        ));
        assert!(!repository_enabled(
            "[ardia]\nenabled=1\nenabled=0\n[other]\nenabled=1\n"
        ));
        assert!(repository_enabled(
            "[other]\nenabled=0\n[ardia]\nenabled=1\n"
        ));
        assert!(!repository_enabled("[other]\nenabled=1\n"));
        assert!(!repository_enabled(""));
    }

    #[test]
    fn a_notice_becomes_an_alert_with_later_as_its_cancel() {
        let found = release("0.2.99", false);
        let offered = offer(
            &InstallKind::Managed,
            PackageManager::Rpm,
            RpmRepositories::BOTH,
            "0.2.51",
            &found,
            "0.2.99",
        );
        let alert = offered.alert();
        assert_eq!(alert.title.as_ref(), offered.title);
        assert_eq!(alert.detail.as_ref(), offered.message);
        let labels: Vec<&str> = alert.buttons.iter().map(|b| b.label.as_ref()).collect();
        assert_eq!(labels, [OPEN_RELEASE_PAGE, LATER]);
        assert_eq!((alert.default, alert.cancel), (0, 1));
        let told = up_to_date("0.2.99", UpdateChannel::Stable, false).alert();
        let labels: Vec<&str> = told.buttons.iter().map(|b| b.label.as_ref()).collect();
        assert_eq!(labels, [OK]);
        assert_eq!((told.default, told.cancel), (0, 0));
    }

    #[test]
    fn offers_are_counted_per_manager() {
        assert_eq!(
            PackageManager::Pacman.offer_field(),
            "update_offers_managed_pacman"
        );
        assert_eq!(
            PackageManager::Rpm.offer_field(),
            "update_offers_managed_rpm"
        );
        assert_eq!(
            PackageManager::Flatpak.offer_field(),
            "update_offers_managed_flatpak"
        );
        assert_eq!(
            PackageManager::Flathub.offer_field(),
            "update_offers_managed_flathub"
        );
        assert_eq!(
            PackageManager::Package.offer_field(),
            "update_offers_managed_package"
        );
    }

    #[test]
    fn versions_order_like_the_release_tags() {
        let order = |a, b| compare_versions(a, b);
        assert_eq!(order("0.2.10", "0.2.9"), Some(Ordering::Greater));
        assert_eq!(order("0.2.51", "0.2.51-nightly.9"), Some(Ordering::Greater));
        assert_eq!(
            order("0.2.51-nightly.10", "0.2.51-nightly.9"),
            Some(Ordering::Greater)
        );
        assert_eq!(order("0.2.51", "0.2.51"), Some(Ordering::Equal));
        assert_eq!(order("0.2", "0.2.1"), None);
        assert_eq!(order("0.2.1.4", "0.2.1"), None);
        assert_eq!(order("0.2.1-beta.1", "0.2.1"), None);
        assert_eq!(
            crate::updater::channel_of_version("0.2.51-nightly.1"),
            UpdateChannel::Nightly
        );
        assert_eq!(
            crate::updater::channel_of_version("0.2.51"),
            UpdateChannel::Stable
        );
    }

    #[test]
    fn the_release_list_keeps_linux_releases_on_the_release_page() {
        let body = serde_json::json!([
            {"tag_name": "v0.2.52-nightly.1", "html_url": "https://github.com/ardia-browser/ardia/releases/tag/v0.2.52-nightly.1", "prerelease": true, "assets": [{"name": "Ardia-0.2.52-nightly.1-linux-x64.tar.xz"}]},
            {"tag_name": "v0.2.51", "html_url": "https://github.com/ardia-browser/ardia/releases/tag/v0.2.51", "prerelease": false, "assets": [{"name": "Ardia-0.2.51-linux-x64.deb"}]},
            {"tag_name": "v0.2.53", "html_url": "https://github.com/ardia-browser/ardia/releases/tag/v0.2.53", "draft": true, "assets": [{"name": "Ardia-0.2.53-linux-x64.deb"}]},
            {"tag_name": "v0.2.54", "html_url": "https://github.com/ardia-browser/ardia/releases/tag/v0.2.54", "assets": [{"name": "Ardia-0.2.54.dmg"}]},
            {"tag_name": "v0.2.55", "html_url": "https://evil.example/releases/tag/v0.2.55", "assets": [{"name": "Ardia-0.2.55-linux-x64.deb"}]},
            {"tag_name": "windows-alpha", "html_url": "https://github.com/ardia-browser/ardia/releases/tag/windows-alpha", "assets": [{"name": "Ardia-linux-x64.deb"}]}
        ]);
        let releases = parse_releases(body.to_string().as_bytes()).unwrap();
        assert_eq!(
            releases,
            vec![release("0.2.52-nightly.1", true), release("0.2.51", false)]
        );
        assert_eq!(parse_releases(b"{}"), None);
        assert_eq!(parse_releases(b"not json"), None);
        assert_eq!(
            outcome("0.2.50", &releases, UpdateChannel::Stable),
            CheckOutcome::Found(release("0.2.51", false))
        );
        assert_eq!(
            outcome("0.2.51", &releases, UpdateChannel::Nightly),
            CheckOutcome::Found(release("0.2.52-nightly.1", true))
        );
        assert_eq!(
            outcome("0.2.51", &releases, UpdateChannel::Stable),
            CheckOutcome::UpToDate
        );
        assert_eq!(
            outcome("0.2.52-nightly.1", &releases, UpdateChannel::Stable),
            CheckOutcome::NewerThanLatest
        );
        assert_eq!(
            outcome("0.2.51", &[], UpdateChannel::Stable),
            CheckOutcome::UpToDate
        );
    }

    #[test]
    fn only_a_local_test_feed_replaces_the_release_list() {
        assert_eq!(
            test_feed_releases_url("http://127.0.0.1:8765/").as_deref(),
            Some("http://127.0.0.1:8765/releases.json")
        );
        for refused in [
            "http://127.0.0.1:8765",
            "http://127.0.0.1:0765/",
            "http://127.0.0.1:70000/",
            "http://127.0.0.1:/",
            "https://evil.example/",
            "http://evil.example:8765/",
            "http://localhost:8765/",
            "http://127.0.0.1:80/x/",
        ] {
            assert_eq!(test_feed_releases_url(refused), None, "{refused}");
        }
    }
}
