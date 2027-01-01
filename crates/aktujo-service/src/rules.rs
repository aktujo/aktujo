// SPDX-License-Identifier: MIT
//! What an administration allows guest links (kernoid's KPR 0027): the rules in force in a space, as whoever serves the
//! space reads them, for a link that is made and for one that is opened. The calculation is kernoid's; here a link is
//! put into its terms, with days for aktujo's ends.

use std::collections::BTreeMap;

use kernoid_core::{
    media::{MediaType, Shown},
    policy::{
        Effective, Level,
        kernoid::{HIDE, declaration, names},
        links::{Closed, Link as Terms, LinkPolicy, Open},
    },
};

use crate::{AppError, LinkView, SpaceId, day_of};

const DAY: i64 = 24 * 60 * 60;

/// The rules for guest links in force in a space.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpaceRules {
    /// The space they are of; none: nobody administers, in any space.
    space: Option<SpaceId>,
    links: LinkPolicy,
    /// What becomes of files that can carry programs, by kernoid's word.
    active_content: Option<String>,
    /// The level that set what holds, by the name of the policy.
    origins: BTreeMap<&'static str, Level>,
}

/// Whether a file may be given through a link by the rules, beside what the link and whoever runs the server say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Given {
    /// It may be saved.
    pub saved: bool,
    /// It may be shown as it is.
    pub shown: bool,
}

/// What a link says and why the rules do not let it be made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RefusedLink {
    /// Why.
    pub closed: Closed,
    /// The level that set the rule.
    pub origin: Option<Level>,
}

impl RefusedLink {
    /// The name of the policy.
    pub fn policy(&self) -> Option<&'static str> {
        self.closed.policy()
    }
}

impl std::fmt::Display for RefusedLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the rules here do not allow this link: {}", self.closed)
    }
}

impl SpaceRules {
    /// Where nobody administers – a person's own program, a server with accounts elsewhere: links do what they say.
    pub fn none() -> Self {
        let links = LinkPolicy::from_effective(|name| own(name).resolve(&[]));
        SpaceRules { space: None, links, active_content: None, origins: BTreeMap::new() }
    }

    /// The rules of a space, from what is in force there for each of kernoid's policies, by name.
    pub fn of(space: SpaceId, effective: impl Fn(&str) -> Effective) -> Self {
        let links = [
            names::LINKS_ALLOWED,
            names::LINKS_EXPIRY_REQUIRED,
            names::LINKS_MAX_DAYS,
            names::LINKS_PASSWORD_REQUIRED,
            names::LINKS_DOWNLOAD,
        ];
        SpaceRules {
            space: Some(space),
            active_content: Some(effective(names::FILES_ACTIVE_CONTENT).value.word().to_owned()),
            origins: links.into_iter().filter_map(|name| Some((name, effective(name).origin?))).collect(),
            links: LinkPolicy::from_effective(effective),
        }
    }

    /// What links may do.
    pub fn links(&self) -> &LinkPolicy {
        &self.links
    }

    /// Whether these are the rules of `space`.
    pub(crate) fn hold_in(&self, space: &SpaceId) -> bool {
        self.space.as_ref().is_none_or(|of| of == space)
    }

    /// What `link` lets a guest do at `now_ms`; or why it is closed.
    pub fn open(&self, link: &LinkView, now_ms: u64) -> Result<Open, Closed> {
        let terms = Terms {
            created: seconds(link.at.wall_ms),
            expires: link.link.expires.as_deref().map(end_of),
            password: link.link.password.is_some(),
            read: true,
            download: link.link.download,
            add: false,
        };
        self.links.open(&terms, seconds(now_ms))
    }

    /// The last day of a new link, if it may be made at `now_ms`: the one it names, or the last the rules allow if they
    /// set one.
    pub(crate) fn admit(
        &self,
        expires: Option<&str>,
        password: bool,
        download: bool,
        now_ms: u64,
    ) -> Result<Option<String>, AppError> {
        let created = seconds(now_ms);
        let latest = self.links.max_days.map(|days| created.saturating_add(i64::from(days) * DAY));
        // Ends are days: the last one the rules allow is allowed, though they end the link within it.
        let end = |day: &str| latest.filter(|latest| day_at(*latest) == day).unwrap_or_else(|| end_of(day));
        let link = Terms { created, expires: expires.map(end), password, read: true, download, add: false };
        match self.links.admit(link) {
            Ok(admitted) => Ok(expires.map(str::to_owned).or_else(|| admitted.expires.map(day_at))),
            Err(closed) => {
                let origin = closed.policy().and_then(|policy| self.origins.get(policy)).copied();
                Err(AppError::LinkRefused(RefusedLink { closed, origin }))
            }
        }
    }

    /// What the rules let become of a file of `media_type`.
    pub fn given(&self, media_type: &str) -> Given {
        let Some(active_content) = &self.active_content else { return Given { saved: true, shown: true } };
        let shown = MediaType::read(media_type).shown();
        let hidden = shown == Shown::Active && active_content == HIDE;
        // What can carry programs is shown in a cleaned copy only, which is not made here: then it is not shown.
        Given { saved: self.links.download && !hidden, shown: shown == Shown::AsIs }
    }
}

fn own(name: &str) -> &'static kernoid_core::policy::Declaration {
    declaration(name).expect("one of kernoid's own policies")
}

fn seconds(ms: u64) -> i64 {
    i64::try_from(ms / 1000).unwrap_or(i64::MAX)
}

fn day_at(seconds: i64) -> String {
    day_of(u64::try_from(seconds).unwrap_or(0).saturating_mul(1000))
}

/// When a link ends that can be opened until and with `day` (UTC). One that names no day has ended.
fn end_of(day: &str) -> i64 {
    match aktujo_core::days_of(day) {
        Some(days) => (days + 1) * DAY,
        // The last days there are have no time of their own any more.
        None if aktujo_core::is_day(day) => i64::MAX,
        None => 0,
    }
}

/// Rules for tests: what each level set, by the name of the policy.
#[cfg(any(test, feature = "testing"))]
impl SpaceRules {
    /// The rules of `space` where these were set.
    ///
    /// # Panics
    ///
    /// For a name or a value kernoid does not know.
    pub fn set(space: &SpaceId, set: &[(&str, Level, serde_json::Value)]) -> Self {
        SpaceRules::of(space.clone(), |name| {
            let declaration = own(name);
            let of = set.iter().filter(|(of, ..)| *of == name);
            let settings: Vec<_> =
                of.map(|(_, level, value)| (*level, declaration.kind.read(value).expect("a value of it"))).collect();
            declaration.resolve(&settings)
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::{DocumentId, GuestError, LinkTerms, NewFile, Pass, Target, Workspace};

    const DAY_MS: u64 = 24 * 60 * 60 * 1000;

    fn document(w: &mut Workspace, space: &SpaceId) -> DocumentId {
        let file = NewFile { name: "Lease.pdf", media_type: "application/pdf", bytes: b"%PDF lease" };
        w.add_document(space, file).unwrap().document
    }

    #[test]
    fn a_rule_closes_links_that_are_there_and_its_end_opens_them() {
        let mut w = Workspace::in_memory("laptop").unwrap();
        let (space, other) = (w.found_space("Home").unwrap(), w.found_space("Work").unwrap());
        let target = Target::Document(document(&mut w, &space));
        let free = LinkTerms { download: true, ..LinkTerms::default() };
        let plain = w.make_link(&space, &target, free, &SpaceRules::none()).unwrap().link;
        let locked = LinkTerms { password: Some("sesame"), ..free };
        let locked = w.make_link(&space, &target, locked, &SpaceRules::none()).unwrap().link;
        assert_eq!(w.guest_space(&plain.id, &plain.secret), Some(space.clone()));

        let set = |policy: &str, value| SpaceRules::set(&space, &[(policy, Level::Tenant, value)]);
        let open = |link: &aktujo_core::Link, pass, rules: &SpaceRules| w.guest(&link.id, &link.secret, pass, rules);
        let sesame = Pass::Password("sesame");
        assert!(open(&plain, Pass::None, &set("links.allowed", json!(true))).unwrap().download);

        // A closed link is no link: no password is asked for, right or wrong.
        for rules in [set("links.allowed", json!(false)), set("links.expiry_required", json!(true))] {
            for (link, pass) in [(&plain, Pass::None), (&locked, sesame), (&locked, Pass::None)] {
                assert!(matches!(open(link, pass, &rules), Err(GuestError::Gone)), "{rules:?}");
            }
        }
        let password = set("links.password_required", json!(true));
        assert!(matches!(open(&plain, Pass::None, &password), Err(GuestError::Gone)));
        assert!(open(&locked, sesame, &password).is_ok());

        let looking = set("links.download", json!(false));
        assert!(!open(&plain, Pass::None, &looking).unwrap().download);
        assert!(!w.guest_original(&plain.id, &plain.secret, Pass::None, 0, 0, &looking).unwrap().1);
        assert!(open(&plain, Pass::None, &SpaceRules::none()).unwrap().download, "nothing of the link changed");

        // The rules of another space say nothing about it, whatever they are.
        let elsewhere = SpaceRules::set(&other, &[]);
        assert!(matches!(open(&plain, Pass::None, &elsewhere), Err(GuestError::Gone)));
        assert!(w.make_link(&space, &target, free, &elsewhere).is_err());
    }

    #[test]
    fn a_link_ends_with_its_day_or_when_the_rules_say() {
        let mut w = Workspace::in_memory("laptop").unwrap();
        let space = w.found_space("Home").unwrap();
        let target = Target::Document(document(&mut w, &space));
        let none = SpaceRules::none();
        let until = |day| LinkTerms { expires: Some(day), ..LinkTerms::default() };
        let link = w.make_link(&space, &target, until("2999-12-30"), &none).unwrap();
        let midnight = u64::try_from(end_of("2999-12-30")).unwrap() * 1000;
        assert_eq!(day_of(midnight), "2999-12-31");
        assert!(none.open(&link, midnight - 1).is_ok());
        assert_eq!(none.open(&link, midnight), Err(Closed::Ended));
        // The last day there is has none after it; what is no day has passed.
        let last = w.make_link(&space, &target, until("9999-12-31"), &none).unwrap();
        assert!(none.open(&last, midnight).is_ok());
        let mut odd = last.clone();
        odd.link.expires = Some("soon".into());
        assert_eq!(none.open(&odd, link.at.wall_ms), Err(Closed::Ended));

        let week = SpaceRules::set(&space, &[("links.max_days", Level::Place, json!(7))]);
        let after = |link: &LinkView, days: u64| link.at.wall_ms / 1000 * 1000 + days * DAY_MS;
        assert!(week.open(&link, after(&link, 7) - 1000).is_ok());
        assert_eq!(week.open(&link, after(&link, 7)), Err(Closed::TooLong(7)));

        // The day of the latest end may be chosen, and is the day of a link that names none.
        let now = crate::now_ms();
        let latest = day_of(now + 7 * DAY_MS);
        assert_eq!(week.admit(Some(&latest), false, false, now).unwrap(), Some(latest.clone()));
        assert_eq!(week.admit(None, false, false, now).unwrap(), Some(latest));
        let later = day_of(now + 8 * DAY_MS);
        let refused = week.admit(Some(&later), false, false, now).unwrap_err();
        let AppError::LinkRefused(refused) = refused else { panic!("{refused}") };
        assert_eq!((refused.policy(), refused.origin), (Some("links.max_days"), Some(Level::Place)));
        let made = w.make_link(&space, &target, LinkTerms::default(), &week).unwrap();
        assert!(made.link.expires.is_some());
    }

    #[test]
    fn what_the_rules_do_not_allow_is_not_made_and_leaves_nothing() {
        let mut w = Workspace::in_memory("laptop").unwrap();
        let space = w.found_space("Home").unwrap();
        let target = Target::Document(document(&mut w, &space));
        let originals = |w: &Workspace| w.view(&space).unwrap().originals.len();
        let before = originals(&w);
        let whole = LinkTerms { exactly_this: true, download: true, expires: Some("2999-12-31"), password: Some("x") };
        for (policy, value, terms) in [
            ("links.allowed", json!(false), whole),
            ("links.expiry_required", json!(true), LinkTerms { expires: None, ..whole }),
            ("links.max_days", json!(30), whole),
            ("links.password_required", json!(true), LinkTerms { password: Some(""), ..whole }),
            ("links.download", json!(false), whole),
        ] {
            let rules = SpaceRules::set(&space, &[(policy, Level::Operator, value)]);
            match w.make_link(&space, &target, terms, &rules) {
                Err(AppError::LinkRefused(refused)) => {
                    assert_eq!((refused.policy(), refused.origin), (Some(policy), Some(Level::Operator)));
                }
                other => panic!("{policy}: {other:?}"),
            }
        }
        assert_eq!((originals(&w), w.links(&space, &target).unwrap().len()), (before, 0));
        w.make_link(&space, &target, whole, &SpaceRules::none()).unwrap();
        assert_eq!(originals(&w), before + 1, "a revision is kept with a link that is made");
    }

    #[test]
    fn a_link_is_known_by_its_identity_and_its_secret() {
        let mut w = Workspace::in_memory("laptop").unwrap();
        let spaces = [w.found_space("Home").unwrap(), w.found_space("Work").unwrap()];
        let links = spaces.clone().map(|space| {
            let target = Target::Document(document(&mut w, &space));
            w.make_link(&space, &target, LinkTerms::default(), &SpaceRules::none()).unwrap()
        });
        // Another device may give a link any identity: here both have the same.
        let mut twin = links[1].clone();
        twin.link.id = links[0].link.id.clone();
        for (space, link) in [(&spaces[0], &links[0]), (&spaces[1], &twin)] {
            w.views.get_mut(space).unwrap().links.insert(link.link.id.clone(), link.clone());
        }
        for (space, link) in [(&spaces[0], &links[0]), (&spaces[1], &twin)] {
            assert_eq!(w.guest_space(&link.link.id, &link.link.secret).as_ref(), Some(space));
            let rules = SpaceRules::set(space, &[]);
            assert!(w.guest(&link.link.id, &link.link.secret, Pass::None, &rules).is_ok());
        }
        assert_eq!(w.guest_space(&twin.link.id, "00"), None);
    }

    #[test]
    fn the_rules_bound_which_files_are_given() {
        let space: SpaceId = Workspace::in_memory("laptop").unwrap().found_space("Home").unwrap();
        let given = |rules: &SpaceRules, media_type| {
            let given = rules.given(media_type);
            (given.saved, given.shown)
        };
        let none = SpaceRules::none();
        assert_eq!(given(&none, "text/html"), (true, true));
        for word in ["show", "download", "hide"] {
            let rules = SpaceRules::set(&space, &[("files.active_content", Level::Tenant, json!(word))]);
            for active in ["text/html", "TEXT/HTML; charset=utf-8", "image/svg+xml", "application/xml"] {
                assert_eq!(given(&rules, active), (word != "hide", false), "{word} {active}");
            }
            assert_eq!(given(&rules, "text/plain"), (true, true));
            // Nobody can say what a browser makes of these.
            assert_eq!(given(&rules, "image/png, text/html"), (true, false));
        }
        let looking = SpaceRules::set(&space, &[("links.download", Level::Tenant, json!(false))]);
        assert_eq!(given(&looking, "text/plain"), (false, true));
    }
}
