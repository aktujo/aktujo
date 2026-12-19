// SPDX-License-Identifier: MIT
//! Who may do what in a space (`docs/rfc/0009-streams.md`, section 6): roles are data of the space stream, given to
//! persons; every device checks every event against the rights its author's person had when it was written – the same
//! on every device, whatever order events arrive in. What the relay enforces itself – writing, members, purging – is
//! kernoid's permissions of each device, given when it joins (`docs/rfc/0012-on-kernoid.md`).
//!
//! "When it was written" is the event's timestamp in the order of the hybrid logical clocks (`kernoid_log`): roles,
//! settings and rules apply from their own timestamp on. A record of the relay's order (`at`, RFC 0009, section 1) is
//! kernoid's to add – OPEN.

use std::collections::{BTreeMap, BTreeSet};

use aktujo_core::{
    ADMIN, GUEST, LockRule, Owner, Owners, Right, Role, SPACE_KINDS, SpaceEvent, SpaceSettings, USER, builtin_roles,
};
use kernoid_crypt::stream::{Permission, PersonId, Roster, StreamId};
use kernoid_log::{DeviceId, Event, Hlc, Log};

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
    /// The person of each device that ever was in the space, and what kernoid lets it do.
    devices: BTreeMap<DeviceId, (PersonId, BTreeSet<Permission>)>,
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
    pub(crate) refused: Vec<(kernoid_log::EventHash, String)>,
}

impl Access {
    /// The access of a space from its roster and its space stream, each event checked as it comes.
    pub(crate) fn fold(roster: &Roster, space_log: &Log) -> Access {
        let mut access = Access::default();
        for device in roster.records().iter().flat_map(|record| &record.add_devices) {
            access.devices.insert(device.device.clone(), (device.person.clone(), device.permissions.clone()));
        }
        // A device's permissions are those it has now, if it is still there.
        for device in roster.devices() {
            access.devices.insert(device.device.clone(), (device.person.clone(), device.permissions.clone()));
        }
        let present: BTreeSet<PersonId> = roster.persons().map(|p| p.id.clone()).collect();
        access.removed = roster
            .records()
            .iter()
            .flat_map(|record| &record.add_persons)
            .map(|p| p.id.clone())
            .filter(|p| !present.contains(p))
            .collect();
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
            if let Err(reason) = access.check_space(event, &payload) {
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
                SpaceEvent::Purged { stream } => {
                    let by = access.person_of(&event.time.device);
                    access.purged.entry(stream).or_insert((by, at));
                }
            }
        }
        access
    }

    /// Whether the author of an event of the space stream was allowed to write it then.
    fn check_space(&self, event: &Event, payload: &SpaceEvent) -> Result<(), String> {
        let needs = match payload {
            SpaceEvent::SpaceNamed { .. } | SpaceEvent::Purged { .. } => Right::Write,
            SpaceEvent::SpaceSettings { .. }
            | SpaceEvent::RoleDefined { .. }
            | SpaceEvent::RoleRemoved { .. }
            | SpaceEvent::RoleGiven { .. } => Right::Roles,
            SpaceEvent::LockRuleDefined { .. } | SpaceEvent::LockRuleRemoved { .. } => Right::Lock,
            SpaceEvent::GroupListed { .. } | SpaceEvent::GroupUnlisted { .. } => Right::Groups,
            SpaceEvent::PersonNameKept { person, .. } => {
                if self.person_of(&event.time.device).as_ref() == Some(person) {
                    return Ok(());
                }
                Right::Members
            }
        };
        self.may_at(&event.time, needs)
    }

    /// The person of a device that writes events under `device`.
    pub(crate) fn person_of(&self, device: &DeviceId) -> Option<PersonId> {
        self.devices.get(device).map(|(person, _)| person.clone())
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
            .filter(|(of, _)| of == person)
            .flat_map(|(_, permissions)| permissions.iter().copied())
            .collect();
        if permissions.contains(&Permission::Members) {
            ADMIN.into()
        } else if permissions.contains(&Permission::Write) {
            USER.into()
        } else {
            GUEST.into()
        }
    }

    /// The rights of a person at `at`.
    pub(crate) fn rights_of(&self, person: &PersonId, at: Option<&Hlc>) -> BTreeSet<Right> {
        let role = self.role_of(person, at);
        self.roles_at(at).get(&role).map(|role| role.rights.clone()).unwrap_or_default()
    }

    /// Whether the author of an event written at `at` had `right` then.
    pub(crate) fn may_at(&self, at: &Hlc, right: Right) -> Result<(), String> {
        let Some(person) = self.person_of(&at.device) else {
            return Err(format!("{} is no device of the space", at.device));
        };
        if self.rights_of(&person, Some(at)).contains(&right) {
            Ok(())
        } else {
            Err(format!("{person} could not {right:?} then"))
        }
    }

    /// Whether an owner was one the author of an event at `at` could give a new document: the space – unless private
    /// documents of a person are all there is –, or its own person, unless the space fixes that everything is its.
    pub(crate) fn may_own(&self, at: &Hlc, owner: &Owner) -> Result<(), String> {
        match owner {
            Owner::Space => Ok(()),
            Owner::Person(person) => {
                if self.settings_at(Some(at)).owners == Owners::Space {
                    return Err("the space owns every document added to it".into());
                }
                if self.person_of(&at.device).as_ref() != Some(person) {
                    return Err("a document added belongs to the space or to its adder".into());
                }
                Ok(())
            }
        }
    }
}
