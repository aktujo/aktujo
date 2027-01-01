// SPDX-License-Identifier: MIT
//! Who may do what in a space (`docs/rfc/0009-streams.md`, section 6): roles are data of the space stream, given to
//! persons; every device checks every event against the rights its author's person had when it was written – the same
//! on every device, whatever order events arrive in. What the relay enforces itself – writing, members, purging – is
//! kernoid's permissions of each device, given when it joins (`docs/rfc/0012-on-kernoid.md`).
//!
//! "When it was written" is the event's timestamp in the order of the hybrid logical clocks (`kernoid_core::log`): roles,
//! settings and rules apply from their own timestamp on. A record of the relay's order (`at`, RFC 0009, section 1) is
//! kernoid's to add – OPEN.

use std::collections::{BTreeMap, BTreeSet};

use aktujo_core::{
    ADMIN, GUEST, LockRule, Owner, Owners, Right, Role, SPACE_KINDS, SpaceEvent, SpaceSettings, USER, builtin_roles,
};
use kernoid_core::log::{DeviceId, Event, Hlc, Log};
use kernoid_crypt::stream::{Permission, PersonId, Roster, StreamId};

/// The member of an event that names the person it was written for (`docs/rfc/0011-servers-and-accounts.md`, section 5).
pub(crate) const FOR: &str = "for";

/// Who wrote an event, and when: the person of the device that wrote it, or the one it was written for by a server.
#[derive(Debug, Clone)]
pub(crate) struct Author {
    /// The time of the event.
    pub(crate) at: Hlc,
    /// The person whose event it is – or why it is nobody's: then it is refused.
    pub(crate) person: Result<PersonId, String>,
}

impl Author {
    /// Whether it is this person.
    pub(crate) fn is(&self, person: &PersonId) -> bool {
        self.person.as_ref() == Ok(person)
    }
}

/// A device as it came into the space.
#[derive(Debug, Clone)]
struct Known {
    person: PersonId,
    /// What kernoid let it do when it joined – not what it may do now: that changes with a role given later, and what
    /// was written before must keep its rights.
    permissions: BTreeSet<Permission>,
    /// Whether it is marked as a server's. It says so itself; what it may write for others needs [`Right::Act`].
    server: bool,
}

/// A change of the space stream that rights depend on, at its time.
#[derive(Debug, Clone)]
enum Change {
    Role(Role),
    RoleRemoved(String),
    Given(PersonId, String),
    Settings(SpaceSettings),
}

/// Rights, roles, settings and rules of a space as its space stream says, with their history.
#[derive(Debug, Clone, Default)]
pub(crate) struct Access {
    /// Each device that ever was in the space.
    devices: BTreeMap<DeviceId, Known>,
    /// Each person who ever was in the space.
    persons: BTreeSet<PersonId>,
    /// The person who founded the space: an admin until given another role.
    founder: Option<PersonId>,
    /// Changes in the order of their time.
    changes: Vec<(Hlc, Change)>,
    /// The lock rules now.
    pub(crate) lock_rules: BTreeMap<String, LockRule>,
    /// The groups listed in the space now, with their names.
    pub(crate) listed: BTreeMap<StreamId, String>,
    /// Where each person's name is.
    pub(crate) name_streams: BTreeMap<PersonId, StreamId>,
    /// Persons who were in the space and are no longer: their documents are handed on with `members`.
    pub(crate) removed: BTreeSet<PersonId>,
    /// Streams purged, with who purged them and when.
    pub(crate) purged: BTreeMap<StreamId, (Option<PersonId>, Hlc)>,
    /// Events of the space stream that were not allowed, with why.
    pub(crate) refused: Vec<(kernoid_core::log::EventHash, String)>,
}

/// The role of someone who was given none, as what the relay lets their devices do suggests.
pub(crate) fn suggested(permissions: &BTreeSet<Permission>) -> &'static str {
    if permissions.contains(&Permission::Members) {
        ADMIN
    } else if permissions.contains(&Permission::Write) {
        USER
    } else {
        GUEST
    }
}

impl Access {
    /// The access of a space from its roster and its space stream, each event checked as it comes.
    pub(crate) fn fold(roster: &Roster, space_log: &Log) -> Access {
        let mut access = Access::default();
        for device in roster.records().iter().flat_map(|record| &record.add_devices) {
            let known =
                Known { person: device.person.clone(), permissions: device.permissions.clone(), server: device.server };
            access.devices.insert(device.device.clone(), known);
        }
        let present: BTreeSet<PersonId> = roster.persons().map(|p| p.id.clone()).collect();
        access.persons = roster.records().iter().flat_map(|r| &r.add_persons).map(|p| p.id.clone()).collect();
        access.removed = access.persons.difference(&present).cloned().collect();
        access.founder = roster
            .records()
            .first()
            .and_then(|first| first.add_persons.first().map(|p| p.id.clone()))
            .or_else(|| roster.persons().next().map(|p| p.id.clone()));
        for (hash, event) in space_log.ordered() {
            if !SPACE_KINDS.contains(&event.kind.as_str()) {
                continue;
            }
            let Ok(payload) = event.payload::<SpaceEvent>() else { continue };
            let author = access.author(event);
            if let Err(reason) = access.check_space(&author, &payload) {
                access.refused.push((hash, reason));
                continue;
            }
            let at = event.time.clone();
            match payload {
                SpaceEvent::SpaceNamed { .. } => {}
                SpaceEvent::SpaceSettings { settings } => access.changes.push((at, Change::Settings(settings))),
                SpaceEvent::RoleDefined { role } => access.changes.push((at, Change::Role(role))),
                SpaceEvent::RoleRemoved { role } => access.changes.push((at, Change::RoleRemoved(role))),
                SpaceEvent::RoleGiven { person, role } => access.changes.push((at, Change::Given(person, role))),
                SpaceEvent::LockRuleDefined { rule } => {
                    access.lock_rules.insert(rule.id.clone(), rule);
                }
                SpaceEvent::LockRuleRemoved { rule } => {
                    access.lock_rules.remove(&rule);
                }
                SpaceEvent::GroupListed { group, name } => {
                    access.listed.insert(group, name);
                }
                SpaceEvent::GroupUnlisted { group } => {
                    access.listed.remove(&group);
                }
                SpaceEvent::PersonNameKept { person, stream } => {
                    access.name_streams.insert(person, stream);
                }
                SpaceEvent::Purged { stream, .. } => {
                    access.purged.entry(stream).or_insert((author.person.ok(), at));
                }
            }
        }
        access
    }

    /// Whether the author of an event of the space stream was allowed to write it then.
    pub(crate) fn check_space(&self, author: &Author, payload: &SpaceEvent) -> Result<(), String> {
        let needs = match payload {
            SpaceEvent::SpaceNamed { .. } | SpaceEvent::Purged { .. } => Right::Write,
            SpaceEvent::SpaceSettings { .. }
            | SpaceEvent::RoleDefined { .. }
            | SpaceEvent::RoleRemoved { .. }
            | SpaceEvent::RoleGiven { .. } => Right::Roles,
            SpaceEvent::LockRuleDefined { .. } | SpaceEvent::LockRuleRemoved { .. } => Right::Lock,
            SpaceEvent::GroupListed { .. } | SpaceEvent::GroupUnlisted { .. } => Right::Groups,
            SpaceEvent::PersonNameKept { person, .. } => {
                if author.is(person) {
                    return Ok(());
                }
                Right::Members
            }
        };
        self.may_at(author, needs)?;
        // Whoever writes for others can be anyone: only who has that – or the founder – gives it, changes it or takes it.
        let at = Some(&author.at);
        let roles = self.roles_at(at);
        let acts = |role: &str| roles.get(role).is_some_and(|role| role.rights.contains(&Right::Act));
        let about_acting = match payload {
            SpaceEvent::RoleDefined { role } => role.rights.contains(&Right::Act) || acts(&role.id),
            SpaceEvent::RoleRemoved { role } => acts(role),
            SpaceEvent::RoleGiven { person, role } => acts(role) || acts(&self.role_of(person, at)),
            _ => false,
        };
        if about_acting && !self.founder.as_ref().is_some_and(|founder| author.is(founder)) {
            self.may_at(author, Right::Act)?;
        }
        Ok(())
    }

    /// Whose device it is, if that is known – not of a server's: it writes for others.
    pub(crate) fn person_of(&self, device: &DeviceId) -> Option<&PersonId> {
        self.devices.get(device).filter(|known| !known.server).map(|known| &known.person)
    }

    /// Whose an event is: the person of the device that wrote it – or, if it names another with [`FOR`], that person,
    /// provided the device is a server's and its person could act for others then. An event that names somebody without
    /// that is nobody's: it does not count as the device's own either.
    pub(crate) fn author(&self, event: &Event) -> Author {
        let at = event.time.clone();
        let person = match (self.devices.get(&at.device), event.members.get(FOR)) {
            (None, _) => Err(format!("{} is no device of the space", at.device)),
            (Some(known), None) => Ok(known.person.clone()),
            (Some(known), Some(_)) if !known.server => {
                Err(format!("{} wrote for another person, but is no server's device", at.device))
            }
            (Some(known), Some(_)) if !self.rights_of(&known.person, Some(&at)).contains(&Right::Act) => {
                Err(format!("{} could not write for others then", known.person))
            }
            (Some(_), Some(named)) => named
                .as_str()
                .and_then(|named| named.parse().ok())
                .filter(|named| self.persons.contains(named))
                .ok_or_else(|| format!("{} wrote for someone who never was in the space", at.device)),
        };
        Author { at, person }
    }

    /// When the roles or settings changed last.
    pub(crate) fn last_change(&self) -> Option<&Hlc> {
        self.changes.last().map(|(at, _)| at)
    }

    /// The roles of the space at `at`: those aktujo comes with, as the space changed them.
    pub(crate) fn roles_at(&self, at: Option<&Hlc>) -> BTreeMap<String, Role> {
        let mut roles: BTreeMap<String, Role> = builtin_roles().into_iter().map(|r| (r.id.clone(), r)).collect();
        for (time, change) in &self.changes {
            if at.is_some_and(|at| time > at) {
                break;
            }
            match change {
                Change::Role(role) => {
                    roles.insert(role.id.clone(), role.clone());
                }
                Change::RoleRemoved(role) => {
                    roles.remove(role);
                }
                Change::Given(..) | Change::Settings(_) => {}
            }
        }
        roles
    }

    /// The roles of the space now.
    pub(crate) fn roles(&self) -> BTreeMap<String, Role> {
        self.roles_at(None)
    }

    /// The settings of the space at `at`.
    pub(crate) fn settings_at(&self, at: Option<&Hlc>) -> SpaceSettings {
        let mut settings = SpaceSettings::default();
        for (time, change) in &self.changes {
            if at.is_some_and(|at| time > at) {
                break;
            }
            if let Change::Settings(new) = change {
                settings = new.clone();
            }
        }
        settings
    }

    /// The settings of the space now.
    pub(crate) fn settings(&self) -> SpaceSettings {
        self.settings_at(None)
    }

    /// The role a person had at `at`: the last given to it – if it was still defined –, else the founder's admin, else
    /// what the permissions of its devices suggest: `admin` if one may manage the members, `user` if one may write,
    /// `guest` otherwise.
    pub(crate) fn role_of(&self, person: &PersonId, at: Option<&Hlc>) -> String {
        let roles = self.roles_at(at);
        let mut given = None;
        for (time, change) in &self.changes {
            if at.is_some_and(|at| time > at) {
                break;
            }
            if let Change::Given(to, role) = change
                && to == person
            {
                given = Some(role.clone());
            }
        }
        if let Some(role) = given.filter(|role| roles.contains_key(role)) {
            return role;
        }
        if self.founder.as_ref() == Some(person) {
            return ADMIN.into();
        }
        let permissions: BTreeSet<Permission> = self
            .devices
            .values()
            .filter(|known| known.person == *person)
            .flat_map(|known| known.permissions.iter().copied())
            .collect();
        suggested(&permissions).into()
    }

    /// The rights of a person at `at`.
    pub(crate) fn rights_of(&self, person: &PersonId, at: Option<&Hlc>) -> BTreeSet<Right> {
        let role = self.role_of(person, at);
        self.roles_at(at).get(&role).map(|role| role.rights.clone()).unwrap_or_default()
    }

    /// Whether the author of an event had `right` when it was written.
    pub(crate) fn may_at(&self, author: &Author, right: Right) -> Result<(), String> {
        let person = author.person.as_ref().map_err(Clone::clone)?;
        if self.rights_of(person, Some(&author.at)).contains(&right) {
            Ok(())
        } else {
            Err(format!("{person} could not {right:?} then"))
        }
    }

    /// Whether an owner was one the author of an event could give a new document: the space – unless private
    /// documents of a person are all there is –, or its own person, unless the space fixes that everything is its.
    pub(crate) fn may_own(&self, author: &Author, owner: &Owner) -> Result<(), String> {
        match owner {
            Owner::Space => Ok(()),
            Owner::Person(person) => {
                if self.settings_at(Some(&author.at)).owners == Owners::Space {
                    return Err("the space owns every document added to it".into());
                }
                if !author.is(person) {
                    return Err("a document added belongs to the space or to its adder".into());
                }
                Ok(())
            }
        }
    }
}
