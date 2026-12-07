use ardia_ui::host::UpdateChannel;

pub const HOUR: i64 = 3600;
pub const NIGHTLY_EVERY: i64 = HOUR;
pub const STABLE_EVERY: i64 = 6 * HOUR;
pub const AFTER_UPDATE_EVERY: i64 = HOUR;
pub const AFTER_UPDATE_WINDOW: i64 = 72 * HOUR;
pub const BACKOFF_DOUBLINGS: u32 = 2;
pub const LONGEST_WAIT: i64 = 24 * HOUR;
pub const RECHECK_AT_MOST: i64 = 15 * 60;
pub const SPARKLE_FALLBACK_EVERY: i64 = 24 * HOUR;
pub const CLOCK_SLACK: i64 = 60;
pub const FEED_LIMIT: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cadence {
    Normal,
    AfterUpdate,
}

impl Cadence {
    pub fn count_field(self, channel: UpdateChannel) -> &'static str {
        match (channel, self) {
            (UpdateChannel::Nightly, _) => "update_checks_scheduled_nightly",
            (UpdateChannel::Stable, Cadence::Normal) => "update_checks_scheduled_stable",
            (UpdateChannel::Stable, Cadence::AfterUpdate) => {
                "update_checks_scheduled_stable_after_update"
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Schedule {
    pub channel: UpdateChannel,
    pub installed_at: Option<i64>,
    pub now: i64,
    pub last_check: Option<i64>,
    pub failures: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plan {
    pub cadence: Cadence,
    pub every: i64,
    pub next_check: i64,
}

impl Plan {
    pub fn due(&self, now: i64) -> bool {
        self.next_check <= now
    }

    pub fn wait_from(&self, now: i64) -> i64 {
        self.next_check
            .saturating_sub(now)
            .clamp(0, RECHECK_AT_MOST)
    }
}

pub fn cadence(channel: UpdateChannel, installed_at: Option<i64>, now: i64) -> (Cadence, i64) {
    match channel {
        UpdateChannel::Nightly => (Cadence::Normal, NIGHTLY_EVERY),
        UpdateChannel::Stable => match installed_at.map(|at| now.saturating_sub(at)) {
            Some(age) if (0..AFTER_UPDATE_WINDOW).contains(&age) => {
                (Cadence::AfterUpdate, AFTER_UPDATE_EVERY)
            }
            _ => (Cadence::Normal, STABLE_EVERY),
        },
    }
}

pub fn backed_off(every: i64, failures: u32) -> i64 {
    (every << failures.min(BACKOFF_DOUBLINGS)).min(LONGEST_WAIT.max(every))
}

pub fn latest_past_check(ours: Option<i64>, sparkle: Option<i64>, now: i64) -> Option<i64> {
    let past = |at: &i64| *at <= now.saturating_add(CLOCK_SLACK);
    ours.filter(past).max(sparkle.filter(past))
}

pub fn plan(schedule: Schedule) -> Plan {
    let (cadence, every) = cadence(schedule.channel, schedule.installed_at, schedule.now);
    let wait = backed_off(every, schedule.failures);
    let next_check = match schedule.last_check {
        Some(last) if last <= schedule.now.saturating_add(CLOCK_SLACK) => {
            last.min(schedule.now).saturating_add(wait)
        }
        _ => schedule.now,
    };
    Plan {
        cadence,
        every,
        next_check,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallStamp {
    pub version: String,
    pub at: i64,
}

pub fn install_stamp(
    stored: Option<InstallStamp>,
    version: &str,
    now: i64,
) -> (InstallStamp, bool) {
    match stored {
        Some(stamp) if stamp.version == version => (stamp, false),
        _ => (
            InstallStamp {
                version: version.to_owned(),
                at: now,
            },
            true,
        ),
    }
}

pub fn parse_stamp(text: &str) -> Option<InstallStamp> {
    let (at, version) = text.split_once(' ')?;
    let at = at.parse().ok()?;
    (!version.is_empty()).then(|| InstallStamp {
        version: version.to_owned(),
        at,
    })
}

pub fn format_stamp(stamp: &InstallStamp) -> String {
    format!("{} {}", stamp.at, stamp.version)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchCheck {
    AfterUpdate,
    Overdue,
    Wait,
}

impl LaunchCheck {
    pub fn count_field(self) -> Option<&'static str> {
        match self {
            LaunchCheck::AfterUpdate => Some("update_checks_after_update"),
            LaunchCheck::Overdue => Some("update_checks_overdue_at_launch"),
            LaunchCheck::Wait => None,
        }
    }
}

pub fn launch_check(just_installed: bool, plan: Plan, now: i64) -> LaunchCheck {
    if just_installed {
        LaunchCheck::AfterUpdate
    } else if plan.due(now) {
        LaunchCheck::Overdue
    } else {
        LaunchCheck::Wait
    }
}

pub fn build_parts(build: &str) -> Vec<Result<u64, &str>> {
    build
        .split(['.', '-'])
        .filter(|part| !part.is_empty())
        .map(|part| part.parse::<u64>().map_err(|_| part))
        .collect()
}

pub fn newer_build(candidate: &str, than: &str) -> bool {
    let (a, b) = (build_parts(candidate.trim()), build_parts(than.trim()));
    for i in 0..a.len().max(b.len()) {
        let order = match (a.get(i), b.get(i)) {
            (Some(Ok(x)), Some(Ok(y))) => x.cmp(y),
            (Some(Err(x)), Some(Err(y))) => x.cmp(y),
            (Some(Ok(_)), Some(Err(_))) => std::cmp::Ordering::Greater,
            (Some(Err(_)), Some(Ok(_))) => std::cmp::Ordering::Less,
            (Some(Ok(x)), None) => (*x).cmp(&0),
            (None, Some(Ok(y))) => 0.cmp(y),
            (Some(Err(_)), None) => std::cmp::Ordering::Less,
            (None, Some(Err(_))) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        };
        if order != std::cmp::Ordering::Equal {
            return order == std::cmp::Ordering::Greater;
        }
    }
    false
}

pub fn numeric_build(build: &str) -> bool {
    let parts = build_parts(build.trim());
    !parts.is_empty() && parts.iter().all(Result::is_ok) && !build.contains('-')
}

fn tag<'a>(item: &'a str, name: &str) -> Option<&'a str> {
    let open = format!("<{name}>");
    let start = item.find(&open)? + open.len();
    let end = item[start..].find(&format!("</{name}>"))? + start;
    Some(item[start..end].trim()).filter(|value| !value.is_empty())
}

fn attribute<'a>(item: &'a str, name: &str) -> Option<&'a str> {
    let key = format!("{name}=\"");
    let start = item.find(&key)? + key.len();
    let end = item[start..].find('"')? + start;
    Some(item[start..end].trim()).filter(|value| !value.is_empty())
}

fn without_sections(xml: &str, open: &str, close: &str) -> String {
    let mut out = String::with_capacity(xml.len());
    let mut rest = xml;
    while let Some(at) = rest.find(open) {
        out.push_str(&rest[..at]);
        match rest[at + open.len()..].find(close) {
            Some(end) => rest = &rest[at + open.len() + end + close.len()..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

fn items(xml: &str) -> Vec<&str> {
    let mut found = Vec::new();
    let mut rest = xml;
    while let Some(at) = rest.find("<item") {
        let after = &rest[at + "<item".len()..];
        if !after.starts_with(['>', ' ', '\t', '\n', '\r']) {
            rest = after;
            continue;
        }
        let Some(open_end) = after.find('>') else {
            break;
        };
        let body = &after[open_end + 1..];
        let Some(close) = body.find("</item>") else {
            break;
        };
        found.push(&body[..close]);
        rest = &body[close + "</item>".len()..];
    }
    found
}

pub fn runs_on(item: &str, os: &str) -> bool {
    let at_least =
        tag(item, "sparkle:minimumSystemVersion").is_none_or(|minimum| !newer_build(minimum, os));
    let at_most =
        tag(item, "sparkle:maximumSystemVersion").is_none_or(|maximum| !newer_build(os, maximum));
    at_least && at_most
}

pub const DROP_HOLD: i64 = 24 * HOUR;

pub fn drop_still_holds(dropped_at: i64, now: i64) -> bool {
    (0..DROP_HOLD).contains(&now.saturating_sub(dropped_at))
}

pub fn looks_like_feed(xml: &str) -> bool {
    xml.len() <= FEED_LIMIT && (xml.contains("<rss") || xml.contains("<channel"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotAFeed;

pub fn feed_read(
    xml: &str,
    allowed: &[&str],
    os: &str,
    current: &str,
) -> Result<Option<String>, NotAFeed> {
    if !looks_like_feed(xml) {
        return Err(NotAFeed);
    }
    Ok(latest_eligible(xml, allowed, os, Some(current)))
}

pub fn deferred_by_updater(item: &str, current: Option<&str>) -> bool {
    let informational = item.contains("<sparkle:informationalUpdate");
    let needs_newer_base = current.is_some_and(|current| {
        tag(item, "sparkle:minimumAutoupdateVersion")
            .is_some_and(|minimum| newer_build(minimum, current))
    });
    informational || needs_newer_base
}

pub fn phased(item: &str) -> bool {
    item.contains("sparkle:phasedRolloutInterval")
}

pub fn feed_latest(xml: &str, allowed: &[&str], os: &str) -> Option<String> {
    latest_eligible(xml, allowed, os, None)
}

pub fn feed_complete(xml: &str) -> bool {
    looks_like_feed(xml)
        && without_sections(&without_sections(xml, "<!--", "-->"), "<![CDATA[", "]]>")
            .trim_end()
            .ends_with("</rss>")
}

pub fn feed_versions(xml: &str, allowed: &[&str]) -> Vec<String> {
    if !looks_like_feed(xml) {
        return Vec::new();
    }
    let plain = without_sections(&without_sections(xml, "<!--", "-->"), "<![CDATA[", "]]>");
    items(&plain)
        .into_iter()
        .filter(|item| {
            tag(item, "sparkle:channel").is_none_or(|channel| allowed.contains(&channel))
        })
        .filter_map(|item| {
            let head = item.split("<sparkle:deltas>").next().unwrap_or(item);
            tag(head, "sparkle:shortVersionString")
                .or_else(|| attribute(head, "sparkle:shortVersionString"))
                .map(str::to_owned)
        })
        .collect()
}

fn latest_eligible(xml: &str, allowed: &[&str], os: &str, current: Option<&str>) -> Option<String> {
    if xml.len() > FEED_LIMIT {
        return None;
    }
    let plain = without_sections(&without_sections(xml, "<!--", "-->"), "<![CDATA[", "]]>");
    let newest = items(&plain)
        .into_iter()
        .filter(|item| {
            tag(item, "sparkle:channel").is_none_or(|channel| allowed.contains(&channel))
        })
        .filter(|item| runs_on(item, os))
        .filter_map(|item| {
            let head = item.split("<sparkle:deltas>").next().unwrap_or(item);
            let build =
                tag(head, "sparkle:version").or_else(|| attribute(head, "sparkle:version"))?;
            numeric_build(build).then_some((build, item))
        })
        .fold(
            None,
            |best: Option<(&str, &str)>, (build, item)| match best {
                Some(best) if !newer_build(build, best.0) => Some(best),
                _ => Some((build, item)),
            },
        )?;
    let (build, item) = newest;
    (!phased(item) && !deferred_by_updater(item, current)).then(|| build.to_owned())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StagedVerdict {
    Fresh,
    Unknown,
    Stale { latest: String },
}

pub fn staged_verdict(
    staged: &str,
    latest: Option<&str>,
    dropped_once_for: Option<&str>,
) -> StagedVerdict {
    match latest {
        _ if !numeric_build(staged) => StagedVerdict::Unknown,
        None => StagedVerdict::Unknown,
        Some(latest) if newer_build(latest, staged) && dropped_once_for != Some(latest) => {
            StagedVerdict::Stale {
                latest: latest.to_owned(),
            }
        }
        Some(_) => StagedVerdict::Fresh,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: i64 = 1_800_000_000;

    fn schedule(channel: UpdateChannel) -> Schedule {
        Schedule {
            channel,
            installed_at: Some(T0 - 30 * 24 * HOUR),
            now: T0,
            last_check: Some(T0),
            failures: 0,
        }
    }

    #[test]
    fn nightly_checks_every_hour_whenever_it_was_installed() {
        for installed in [None, Some(T0), Some(T0 - 100 * 24 * HOUR)] {
            let plan = plan(Schedule {
                installed_at: installed,
                ..schedule(UpdateChannel::Nightly)
            });
            assert_eq!(plan.every, HOUR);
            assert_eq!(plan.cadence, Cadence::Normal);
            assert_eq!(plan.next_check, T0 + HOUR);
        }
    }

    #[test]
    fn stable_checks_four_times_a_day() {
        let plan = plan(schedule(UpdateChannel::Stable));
        assert_eq!(plan.every, 6 * HOUR);
        assert_eq!(plan.cadence, Cadence::Normal);
        assert_eq!(plan.next_check, T0 + 6 * HOUR);
        assert_eq!(24 * HOUR / plan.every, 4);
    }

    #[test]
    fn stable_checks_hourly_for_the_72_hours_after_an_update() {
        for age in [0, HOUR, 71 * HOUR, 72 * HOUR - 1] {
            let plan = plan(Schedule {
                installed_at: Some(T0 - age),
                ..schedule(UpdateChannel::Stable)
            });
            assert_eq!(plan.cadence, Cadence::AfterUpdate, "age {age}");
            assert_eq!(plan.next_check, T0 + HOUR);
        }
        for age in [72 * HOUR, 73 * HOUR] {
            let plan = plan(Schedule {
                installed_at: Some(T0 - age),
                ..schedule(UpdateChannel::Stable)
            });
            assert_eq!(plan.cadence, Cadence::Normal, "age {age}");
            assert_eq!(plan.next_check, T0 + 6 * HOUR);
        }
    }

    #[test]
    fn an_unknown_or_future_install_time_keeps_the_normal_cadence() {
        for installed in [None, Some(T0 + HOUR)] {
            let plan = plan(Schedule {
                installed_at: installed,
                ..schedule(UpdateChannel::Stable)
            });
            assert_eq!(plan.cadence, Cadence::Normal);
            assert_eq!(plan.every, STABLE_EVERY);
        }
    }

    #[test]
    fn a_first_check_is_due_at_once_and_later_ones_wait_from_the_last() {
        let first = plan(Schedule {
            last_check: None,
            ..schedule(UpdateChannel::Stable)
        });
        assert!(first.due(T0));
        let relaunched = plan(Schedule {
            now: T0 + 10 * 60,
            last_check: Some(T0),
            ..schedule(UpdateChannel::Nightly)
        });
        assert!(
            !relaunched.due(T0 + 10 * 60),
            "a relaunch doesn't check again early"
        );
        assert_eq!(relaunched.next_check, T0 + HOUR);
        let overdue = plan(Schedule {
            now: T0 + 5 * HOUR,
            last_check: Some(T0),
            ..schedule(UpdateChannel::Nightly)
        });
        assert!(overdue.due(T0 + 5 * HOUR));
    }

    #[test]
    fn a_last_check_a_little_ahead_of_the_clock_still_waits_from_now() {
        let plan = plan(Schedule {
            last_check: Some(T0 + 30),
            ..schedule(UpdateChannel::Nightly)
        });
        assert_eq!(plan.next_check, T0 + HOUR);
    }

    #[test]
    fn failed_checks_back_off_by_doubling_up_to_a_day() {
        let waits: Vec<i64> = (0..5)
            .map(|failures| {
                plan(Schedule {
                    failures,
                    ..schedule(UpdateChannel::Nightly)
                })
                .next_check
                    - T0
            })
            .collect();
        assert_eq!(waits, [HOUR, 2 * HOUR, 4 * HOUR, 4 * HOUR, 4 * HOUR]);
        let stable = plan(Schedule {
            failures: 9,
            ..schedule(UpdateChannel::Stable)
        });
        assert_eq!(stable.next_check - T0, LONGEST_WAIT);
        assert_eq!(backed_off(STABLE_EVERY, u32::MAX), LONGEST_WAIT);
    }

    #[test]
    fn the_timer_wakes_at_least_every_quarter_hour_to_survive_sleep() {
        let plan = plan(schedule(UpdateChannel::Stable));
        assert_eq!(plan.wait_from(T0), RECHECK_AT_MOST);
        assert_eq!(plan.wait_from(T0 + 6 * HOUR - 60), 60);
        assert_eq!(plan.wait_from(T0 + 7 * HOUR), 0);
    }

    #[test]
    fn the_install_time_is_kept_until_the_version_changes() {
        let (first, store) = install_stamp(None, "0.2.50", T0);
        assert!(store);
        assert_eq!(first.at, T0);
        let (again, store) = install_stamp(Some(first.clone()), "0.2.50", T0 + 5 * HOUR);
        assert!(!store, "a relaunch keeps the install time");
        assert_eq!(again.at, T0);
        let (updated, store) = install_stamp(Some(first), "0.2.51", T0 + 9 * HOUR);
        assert!(store);
        assert_eq!(updated.at, T0 + 9 * HOUR);
    }

    #[test]
    fn install_stamps_round_trip_and_bad_ones_read_as_none() {
        let stamp = InstallStamp {
            version: "0.2.50-nightly.1".into(),
            at: T0,
        };
        assert_eq!(parse_stamp(&format_stamp(&stamp)), Some(stamp));
        for bad in ["", "x 0.2.50", "1800000000", "1800000000 "] {
            assert_eq!(parse_stamp(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn each_channel_and_cadence_counts_under_its_own_field() {
        assert_eq!(
            Cadence::Normal.count_field(UpdateChannel::Nightly),
            "update_checks_scheduled_nightly"
        );
        assert_eq!(
            Cadence::Normal.count_field(UpdateChannel::Stable),
            "update_checks_scheduled_stable"
        );
        assert_eq!(
            Cadence::AfterUpdate.count_field(UpdateChannel::Stable),
            "update_checks_scheduled_stable_after_update"
        );
    }

    #[test]
    fn the_first_launch_of_a_new_version_checks_at_once_whatever_the_last_check() {
        let (_, just_installed) = install_stamp(
            Some(InstallStamp {
                version: "0.2.50".into(),
                at: T0 - 9 * HOUR,
            }),
            "0.2.51",
            T0,
        );
        let recent = plan(Schedule {
            installed_at: Some(T0),
            last_check: Some(T0 - 60),
            ..schedule(UpdateChannel::Stable)
        });
        assert!(!recent.due(T0));
        assert_eq!(
            launch_check(just_installed, recent, T0),
            LaunchCheck::AfterUpdate
        );
        assert_eq!(
            recent.cadence,
            Cadence::AfterUpdate,
            "the 72 hour window starts now"
        );
        assert_eq!(
            LaunchCheck::AfterUpdate.count_field(),
            Some("update_checks_after_update")
        );
    }

    #[test]
    fn a_launch_after_a_long_sleep_or_quit_checks_at_once_and_a_recent_one_waits() {
        let overdue = plan(Schedule {
            last_check: Some(T0 - 7 * HOUR),
            ..schedule(UpdateChannel::Stable)
        });
        assert_eq!(launch_check(false, overdue, T0), LaunchCheck::Overdue);
        let recent = plan(Schedule {
            last_check: Some(T0 - 20 * 60),
            ..schedule(UpdateChannel::Nightly)
        });
        assert_eq!(launch_check(false, recent, T0), LaunchCheck::Wait);
        assert_eq!(LaunchCheck::Wait.count_field(), None);
        assert_eq!(
            LaunchCheck::Overdue.count_field(),
            Some("update_checks_overdue_at_launch")
        );
    }

    #[test]
    fn builds_compare_by_number_not_by_text() {
        assert!(newer_build("143", "142"));
        assert!(newer_build("1000", "999"));
        assert!(!newer_build("142", "142"));
        assert!(!newer_build("141", "142"));
        assert!(newer_build("0.2.51", "0.2.50"));
        assert!(newer_build("0.2.50.1", "0.2.50"));
        assert!(!newer_build("0.2.50", "0.2.50.0"));
        assert!(newer_build("0.2.50", "0.2.50-beta"));
    }

    const FEED: &str = r#"<rss><channel>
        <item><title>0.2.50-nightly.2</title><sparkle:channel>nightly</sparkle:channel>
            <sparkle:version>143</sparkle:version>
            <sparkle:deltas><enclosure sparkle:version="143" sparkle:deltaFrom="999"/></sparkle:deltas></item>
        <item><title>0.2.50-nightly.1</title><sparkle:channel>nightly</sparkle:channel>
            <sparkle:version>142</sparkle:version></item>
        <item><title>0.2.49</title><sparkle:version>140</sparkle:version></item>
        <item><title>beta</title><sparkle:channel>beta</sparkle:channel><sparkle:version>150</sparkle:version></item>
        <item><title>old form</title><enclosure url="x" sparkle:version="139"/></item>
    </channel></rss>"#;

    #[test]
    fn the_feed_latest_follows_the_channels_this_copy_may_take() {
        assert_eq!(
            feed_latest(FEED, &["nightly"], "26.1").as_deref(),
            Some("143")
        );
        assert_eq!(feed_latest(FEED, &[], "26.1").as_deref(), Some("140"));
        assert_eq!(feed_latest("<rss></rss>", &["nightly"], "26.1"), None);
        assert_eq!(
            feed_latest("<item><title>x</title></item>", &[], "26.1"),
            None
        );
        assert_eq!(
            feed_latest(
                r#"<item><enclosure sparkle:version="139"/></item>"#,
                &[],
                "26.1"
            )
            .as_deref(),
            Some("139")
        );
    }

    #[test]
    fn the_feed_lists_the_versions_each_channel_may_take() {
        let feed = r#"<rss><channel>
            <item><sparkle:channel>nightly</sparkle:channel><sparkle:version>151</sparkle:version>
                <sparkle:shortVersionString>0.2.51-nightly.4</sparkle:shortVersionString></item>
            <item><sparkle:version>147</sparkle:version>
                <sparkle:shortVersionString>0.2.50</sparkle:shortVersionString></item>
            <item><enclosure url="x" sparkle:version="146" sparkle:shortVersionString="0.2.49"/></item>
            <item><sparkle:channel>beta</sparkle:channel>
                <sparkle:shortVersionString>0.3.0-beta.1</sparkle:shortVersionString></item>
            <!-- <item><sparkle:shortVersionString>9.9.9</sparkle:shortVersionString></item> -->
            <item><sparkle:version>140</sparkle:version></item>
        </channel></rss>"#;
        assert_eq!(
            feed_versions(feed, &["nightly"]),
            ["0.2.51-nightly.4", "0.2.50", "0.2.49"]
        );
        assert_eq!(feed_versions(feed, &[]), ["0.2.50", "0.2.49"]);
        assert!(feed_versions("not a feed", &["nightly"]).is_empty());
    }

    #[test]
    fn feed_items_this_mac_cant_take_or_that_only_look_like_items_are_ignored() {
        let feed = r#"<rss>
            <!-- <item><sparkle:version>999</sparkle:version></item> -->
            <item><description><![CDATA[<item><sparkle:version>998</sparkle:version></item>]]></description>
                <sparkle:version>150</sparkle:version></item>
            <item xml:lang="en"><sparkle:version>151</sparkle:version>
                <sparkle:minimumSystemVersion>27.0</sparkle:minimumSystemVersion></item>
            <item><sparkle:version>149</sparkle:version>
                <sparkle:maximumSystemVersion>13.9</sparkle:maximumSystemVersion></item>
            <items><sparkle:version>997</sparkle:version></items>
            <item><sparkle:version>152-2</sparkle:version></item>
            <item><sparkle:version>abc</sparkle:version></item>
        </rss>"#;
        assert_eq!(feed_latest(feed, &[], "26.1").as_deref(), Some("150"));
        assert_eq!(feed_latest(feed, &[], "27.0.1").as_deref(), Some("151"));
        assert_eq!(
            feed_latest(
                r#"<item xml:lang="en"><sparkle:version>7</sparkle:version></item>"#,
                &[],
                "26"
            )
            .as_deref(),
            Some("7")
        );
        assert_eq!(
            feed_latest("<item><sparkle:version>8</sparkle:version>", &[], "26"),
            None
        );
        assert_eq!(feed_latest("<!-- <item>", &[], "26"), None);
        let huge = "x".repeat(FEED_LIMIT + 1);
        assert_eq!(feed_latest(&huge, &[], "26"), None);
        assert!(numeric_build("142") && numeric_build("0.2.50"));
        assert!(!numeric_build("150-2") && !numeric_build("") && !numeric_build("1a"));
        assert_eq!(
            staged_verdict("150-1", Some("151"), None),
            StagedVerdict::Unknown
        );
    }

    #[test]
    fn a_future_stamp_from_either_side_is_dropped_before_taking_the_later_one() {
        assert_eq!(
            latest_past_check(Some(T0 - 10), Some(T0 + 9 * HOUR), T0),
            Some(T0 - 10)
        );
        assert_eq!(
            latest_past_check(Some(T0 + 9 * HOUR), Some(T0 - 20), T0),
            Some(T0 - 20)
        );
        assert_eq!(
            latest_past_check(Some(T0 + 9 * HOUR), Some(T0 + HOUR), T0),
            None
        );
        assert_eq!(
            latest_past_check(Some(T0 - 10), Some(T0 - 5), T0),
            Some(T0 - 5)
        );
        assert_eq!(latest_past_check(None, None, T0), None);
    }

    #[test]
    fn only_builds_the_updater_would_download_unattended_can_make_a_download_stale() {
        let feed = r#"<rss><channel>
            <item><sparkle:version>150</sparkle:version></item>
            <item><sparkle:version>151</sparkle:version><sparkle:phasedRolloutInterval>86400</sparkle:phasedRolloutInterval></item>
            <item><sparkle:version>152</sparkle:version><sparkle:informationalUpdate></sparkle:informationalUpdate></item>
            <item><sparkle:version>153</sparkle:version><sparkle:minimumAutoupdateVersion>149</sparkle:minimumAutoupdateVersion></item>
        </channel></rss>"#;
        assert_eq!(
            feed_read(feed, &[], "26.1", "149"),
            Ok(Some("153".into())),
            "the newest is installable unattended"
        );
        assert_eq!(
            feed_read(feed, &[], "26.1", "148"),
            Ok(None),
            "the updater picks 153 and defers it for a newer base, so nothing replaces the download"
        );
        let informational_newest = r#"<rss>
            <item><sparkle:version>151</sparkle:version></item>
            <item><sparkle:version>152</sparkle:version><sparkle:informationalUpdate></sparkle:informationalUpdate></item>
        </rss>"#;
        assert_eq!(
            feed_read(informational_newest, &[], "26.1", "149"),
            Ok(None),
            "the updater picks the informational 152 and downloads nothing, so 150 is kept"
        );
        let phased_newest = r#"<rss>
            <item><sparkle:version>151</sparkle:version></item>
            <item><sparkle:version>152</sparkle:version><sparkle:phasedRolloutInterval>86400</sparkle:phasedRolloutInterval></item>
        </rss>"#;
        assert_eq!(feed_read(phased_newest, &[], "26.1", "149"), Ok(None));
        assert_eq!(
            feed_read("<html>busy</html>", &[], "26.1", "149"),
            Err(NotAFeed)
        );
        assert_eq!(
            feed_read("<rss><channel></channel></rss>", &[], "26.1", "149"),
            Ok(None)
        );
    }

    #[test]
    fn a_drop_holds_for_a_day_then_the_newer_release_is_tried_again() {
        assert!(drop_still_holds(T0, T0));
        assert!(drop_still_holds(T0, T0 + DROP_HOLD - 1));
        assert!(!drop_still_holds(T0, T0 + DROP_HOLD));
        assert!(
            !drop_still_holds(T0, T0 - 1),
            "a clock moved back doesn't keep it"
        );
        assert!(!drop_still_holds(i64::MIN, i64::MAX));
    }

    #[test]
    fn bad_stored_times_never_stall_or_overflow_the_schedule() {
        let far = plan(Schedule {
            last_check: Some(T0 + 30 * 24 * HOUR),
            ..schedule(UpdateChannel::Nightly)
        });
        assert!(far.due(T0), "a last check in the future counts as no check");
        let _ = plan(Schedule {
            installed_at: Some(i64::MIN),
            last_check: Some(i64::MIN),
            now: i64::MAX,
            ..schedule(UpdateChannel::Stable)
        });
        let _ = plan(Schedule {
            installed_at: Some(i64::MAX),
            last_check: Some(i64::MAX - 10),
            now: i64::MAX,
            failures: u32::MAX,
            ..schedule(UpdateChannel::Stable)
        });
    }

    #[test]
    fn a_stale_download_is_replaced_once_and_a_fresh_one_is_kept() {
        assert_eq!(
            staged_verdict("142", Some("143"), None),
            StagedVerdict::Stale {
                latest: "143".into()
            }
        );
        assert_eq!(
            staged_verdict("143", Some("143"), None),
            StagedVerdict::Fresh
        );
        assert_eq!(
            staged_verdict("144", Some("143"), None),
            StagedVerdict::Fresh
        );
        assert_eq!(staged_verdict("142", None, None), StagedVerdict::Unknown);
        assert_eq!(
            staged_verdict("142", Some("143"), Some("143")),
            StagedVerdict::Fresh,
            "if the updater brings the same old build back for that release, it isn't dropped again"
        );
        assert_eq!(
            staged_verdict("142", Some("144"), Some("143")),
            StagedVerdict::Stale {
                latest: "144".into()
            }
        );
    }
}
