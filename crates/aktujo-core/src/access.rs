// SPDX-License-Identifier: MIT
//! Who may do what, whom a document belongs to and whom it is shown to (`docs/rfc/0007-erasure-and-locks.md`,
//! `0008-visibility.md`, `0009-streams.md`): rights and roles, owners, audiences, the settings of a space and of a
//! folder, lock and retention rules. Data of a space, without I/O; the workspace checks every event against them.

use std::{collections::BTreeSet, fmt, str::FromStr};

use kernoid_base::ParseError;
use kernoid_crypt::stream::{PersonId, StreamId};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

/// A single permission (`docs/rfc/0009-streams.md`, section 6). Programs make roles of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Right {
    /// Read what is shown to one.
    Read,
    /// Add documents, make revisions, folders of one's own.
    Write,
    /// Invite and remove devices and persons; give a document of the space to a person.
    Members,
    /// Define roles and give them.
    Roles,
    /// Make, name, fill and remove groups.
    Groups,
    /// Change the audience of what belongs to the space; revoke any guest link.
    Share,
    /// Make guest links.
    Link,
    /// Lock a document; write locks for lock rules.
    Lock,
    /// Lift a lock.
    Unlock,
    /// Purge what belongs to the space.
    Purge,
}

impl Right {
    /// Every right, in order.
    pub const ALL: [Right; 10] = [
        Right::Read,
        Right::Write,
        Right::Members,
        Right::Roles,
        Right::Groups,
        Right::Share,
        Right::Link,
        Right::Lock,
        Right::Unlock,
        Right::Purge,
    ];
}

/// The identity of a role: 1–40 characters of `a-z`, `0-9` and `-`.
pub fn role_id(text: &str) -> Result<String, AccessError> {
    let text = text.trim();
    if (1..=40).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        Ok(text.to_owned())
    } else {
        Err(AccessError::RoleId(text.to_owned()))
    }
}

/// A role: a name for a set of rights, given to persons.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Role {
    /// Its identity.
    pub id: String,
    /// Its name for people.
    pub name: String,
    /// What it allows.
    pub rights: BTreeSet<Right>,
}

/// The role every right comes with.
pub const ADMIN: &str = "admin";
/// The role that reads, writes and makes guest links.
pub const USER: &str = "user";
/// The role that reads.
pub const GUEST: &str = "guest";

/// The three roles aktujo comes with (`docs/rfc/0009-streams.md`, section 6); a space changes them like any other.
pub fn builtin_roles() -> Vec<Role> {
    vec![
        Role { id: ADMIN.into(), name: "Admin".into(), rights: Right::ALL.into_iter().collect() },
        Role { id: USER.into(), name: "User".into(), rights: [Right::Read, Right::Write, Right::Link].into() },
        Role { id: GUEST.into(), name: "Guest".into(), rights: [Right::Read].into() },
    ]
}

/// Whom something belongs to: the space, or a person (`docs/rfc/0007-erasure-and-locks.md`, Owners). Written as
/// `space` or the person's identity.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum Owner {
    /// The space: it stays when a person leaves.
    #[default]
    Space,
    /// A person.
    Person(PersonId),
}

impl Owner {
    /// The person, if a person owns it.
    pub fn person(&self) -> Option<&PersonId> {
        match self {
            Owner::Space => None,
            Owner::Person(person) => Some(person),
        }
    }
}

impl fmt::Display for Owner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Owner::Space => f.write_str("space"),
            Owner::Person(person) => write!(f, "{person}"),
        }
    }
}

impl FromStr for Owner {
    type Err = ParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "space" => Ok(Owner::Space),
            person => person.parse().map(Owner::Person).map_err(|_| ParseError::new("owner", s)),
        }
    }
}

impl Serialize for Owner {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Owner {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?.parse().map_err(de::Error::custom)
    }
}

/// Whom a grant shows something to.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "to", rename_all = "snake_case")]
pub enum To {
    /// Every person of the space, now and later.
    Space,
    /// One person, with all its devices.
    Person {
        /// The person.
        person: PersonId,
    },
    /// Every person in a group, now and later – the group by its stream.
    Group {
        /// The group.
        group: StreamId,
    },
}

/// One grant of an audience, perhaps until a day (`docs/rfc/0008-visibility.md`, section 1).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Grant {
    /// Whom.
    #[serde(flatten)]
    pub to: To,
    /// The last day it holds, `YYYY-MM-DD`; none: for good. End to end, a grant that ended gets no new keys.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
}

impl Grant {
    /// A grant for good.
    pub fn to(to: To) -> Self {
        Grant { to, until: None }
    }

    /// Whether it holds on `today` (`YYYY-MM-DD`).
    pub fn holds(&self, today: &str) -> bool {
        self.until.as_deref().is_none_or(|until| today <= until)
    }
}

/// Whom a document or a folder is shown to besides its owner: grants. Empty is private – only the owner sees it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Audience {
    /// The grants.
    pub grants: BTreeSet<Grant>,
}

impl Audience {
    /// Shown to the whole space.
    pub fn space() -> Self {
        Audience { grants: [Grant::to(To::Space)].into() }
    }

    /// Shown to nobody but the owner.
    pub fn private() -> Self {
        Audience::default()
    }

    /// Whether only its owner sees it.
    pub fn is_private(&self) -> bool {
        self.grants.is_empty()
    }

    /// Whether it is shown to the whole space on `today`.
    pub fn shows_space(&self, today: &str) -> bool {
        self.grants.iter().any(|g| g.to == To::Space && g.holds(today))
    }

    /// The grants that hold on `today`.
    pub fn holding<'a>(&'a self, today: &'a str) -> impl Iterator<Item = &'a To> + 'a {
        self.grants.iter().filter(move |g| g.holds(today)).map(|g| &g.to)
    }

    /// Whether every day of a grant is a day.
    pub fn check(&self) -> Result<(), AccessError> {
        for grant in &self.grants {
            if let Some(until) = &grant.until
                && !is_day(until)
            {
                return Err(AccessError::Day(until.clone()));
            }
        }
        Ok(())
    }
}

/// Whether `text` is a day `YYYY-MM-DD` that exists.
pub fn is_day(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return false;
    }
    let number = |range: std::ops::Range<usize>| text[range].parse::<u32>().ok();
    let (Some(year), Some(month), Some(day)) = (number(0..4), number(5..7), number(8..10)) else {
        return false;
    };
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    (1..=days).contains(&day)
}

/// The day of a time in milliseconds since 1970, `YYYY-MM-DD` (UTC).
pub fn day_of(unix_ms: u64) -> String {
    let days = (unix_ms / 86_400_000) as i64;
    // Howard Hinnant's days_from_civil, backwards.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

/// The days from 1970-01-01 to a day `YYYY-MM-DD`; none for one that is not a day.
pub fn days_of(day: &str) -> Option<i64> {
    if !is_day(day) {
        return None;
    }
    let year: i64 = day[0..4].parse().ok()?;
    let month: i64 = day[5..7].parse().ok()?;
    let d: i64 = day[8..10].parse().ok()?;
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

/// Whose a new document is when the space lets its adder choose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Offer {
    /// The adder's, offered first.
    #[default]
    Adder,
    /// The space's, offered first.
    Space,
}

/// Whom documents added to a space belong to (`docs/rfc/0007-erasure-and-locks.md`, Owners).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "owners", rename_all = "snake_case")]
pub enum Owners {
    /// Each document as its adder chooses, `offer` first.
    Chosen {
        /// What is offered first.
        offer: Offer,
    },
    /// Every document added belongs to the space; nobody is asked.
    Space,
}

impl Default for Owners {
    fn default() -> Self {
        Owners::Chosen { offer: Offer::Adder }
    }
}

/// The settings of a space – data of its space stream; the latest written holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpaceSettings {
    /// Whom new documents belong to.
    #[serde(flatten)]
    pub owners: Owners,
    /// Whether a document may be private.
    pub private_documents: bool,
    /// Whom new documents are shown to unless their adder chooses otherwise.
    pub audience: Audience,
    /// Whether a lock lets a document get new revisions unless it says otherwise.
    pub new_revisions: bool,
}

impl Default for SpaceSettings {
    /// A new space: owners chosen, the adder offered first; private documents allowed; new documents shown to the
    /// space; locks let documents get new revisions.
    fn default() -> Self {
        SpaceSettings {
            owners: Owners::default(),
            private_documents: true,
            audience: Audience::space(),
            new_revisions: true,
        }
    }
}

/// From when a rule counts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "from", rename_all = "snake_case")]
pub enum Since {
    /// From when the document was added.
    Added,
    /// From the confirmed date in a field.
    Field {
        /// The field's key.
        key: String,
    },
}

/// Which documents a rule is about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "scope", rename_all = "snake_case")]
pub enum Scope {
    /// Every document.
    All,
    /// The documents of a kind.
    Kind {
        /// The kind.
        kind: String,
    },
    /// The documents in a folder, or in a folder below it.
    Folder {
        /// The folder.
        folder: StreamId,
    },
}

/// A lock rule (`docs/rfc/0007-erasure-and-locks.md`, Locks by time): a promise to lock, not a lock – a device with the
/// right to lock writes the lock once a document is due.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockRule {
    /// Its identity.
    pub id: String,
    /// Which documents.
    #[serde(flatten)]
    pub scope: Scope,
    /// After how many days.
    pub days: u32,
    /// From when.
    #[serde(flatten)]
    pub from: Since,
    /// Why – shown with the lock.
    pub reason: String,
    /// Whether the document may get new revisions while locked.
    pub new_revisions: bool,
}

/// A retention rule of a folder (`docs/rfc/0008-visibility.md`, section 3): after how long a document in it goes into
/// the bin, to be offered for purging. It never purges, and leaves locked documents alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetentionRule {
    /// After how many days.
    pub days: u32,
    /// From when.
    #[serde(flatten)]
    pub from: Since,
    /// Why.
    pub reason: String,
}

/// The settings of a folder, passed on live to what it holds.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FolderSettings {
    /// Whom it is shown to besides its owner – and so all it holds.
    pub audience: Audience,
    /// A kind suggested for a document filed here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_kind: Option<String>,
    /// Whose a document added into it is: `space`, or `adder`; none: as the space says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_owner: Option<Offer>,
    /// After how long its documents go into the bin.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub retention: Vec<RetentionRule>,
}

/// Why rights, roles, audiences or rules are not valid.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AccessError {
    /// Not an identity of a role.
    #[error("{0:?} is not an identity of a role: 1–40 characters of a-z, 0-9 and -")]
    RoleId(String),
    /// Not a day.
    #[error("not a day: {0:?}")]
    Day(String),
    /// A name with nothing in it.
    #[error("the name is empty")]
    EmptyName,
    /// A name longer than 100 characters.
    #[error("the name is longer than 100 characters")]
    LongName,
    /// A rule after no days.
    #[error("a rule needs one day at least")]
    NoDays,
}

/// A name of a role, a group, a folder or a person: trimmed, one space between words, 1–100 characters.
pub fn name(text: &str) -> Result<String, AccessError> {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match text.chars().count() {
        0 => Err(AccessError::EmptyName),
        n if n > 100 => Err(AccessError::LongName),
        _ => Ok(text),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owners_read_as_written() {
        let person = PersonId::generate();
        assert_eq!(serde_json::to_value(Owner::Space).unwrap(), "space");
        let json = serde_json::to_value(Owner::Person(person.clone())).unwrap();
        assert_eq!(json, person.to_string());
        assert_eq!(serde_json::from_value::<Owner>(json).unwrap(), Owner::Person(person));
        assert!("nobody".parse::<Owner>().is_err());
    }

    #[test]
    fn audiences_read_as_written_and_end() {
        let person = PersonId::generate();
        let audience = Audience {
            grants: [
                Grant::to(To::Space),
                Grant { to: To::Person { person: person.clone() }, until: Some("2027-01-31".into()) },
            ]
            .into(),
        };
        let json = serde_json::to_value(&audience).unwrap();
        assert_eq!(json["grants"][0], serde_json::json!({"to": "space"}));
        assert_eq!(serde_json::from_value::<Audience>(json).unwrap(), audience);
        assert_eq!(audience.holding("2027-01-31").count(), 2);
        assert_eq!(audience.holding("2027-02-01").count(), 1);
        assert!(Audience::private().is_private());
        let bad = Audience { grants: [Grant { to: To::Space, until: Some("2027-02-30".into()) }].into() };
        assert!(bad.check().is_err());
    }

    #[test]
    fn days_count_both_ways() {
        assert_eq!(day_of(0), "1970-01-01");
        assert_eq!(day_of(1_767_225_600_000), "2026-01-01");
        assert_eq!(days_of("2026-01-01"), Some(20_454));
        for day in ["2024-02-29", "1999-12-31", "2026-12-19"] {
            assert_eq!(day_of(days_of(day).unwrap() as u64 * 86_400_000), day);
        }
        assert_eq!(days_of("2026-13-01"), None);
    }

    #[test]
    fn the_roles_aktujo_comes_with() {
        let roles = builtin_roles();
        assert_eq!(roles[0].rights.len(), Right::ALL.len());
        assert!(roles[1].rights.contains(&Right::Link) && !roles[1].rights.contains(&Right::Purge));
        assert_eq!(roles[2].rights, [Right::Read].into());
        assert!(role_id("Admin").is_err() && role_id("library-2").is_ok());
    }

    #[test]
    fn settings_of_a_new_space() {
        let settings = SpaceSettings::default();
        let json = serde_json::to_value(&settings).unwrap();
        assert_eq!(json["owners"], "chosen");
        assert_eq!(json["offer"], "adder");
        assert_eq!(serde_json::from_value::<SpaceSettings>(json).unwrap(), settings);
        let rule = LockRule {
            id: "tax".into(),
            scope: Scope::Kind { kind: "receipt".into() },
            days: 30,
            from: Since::Field { key: "date".into() },
            reason: "Tax".into(),
            new_revisions: false,
        };
        let json = serde_json::to_value(&rule).unwrap();
        assert_eq!((json["scope"].as_str(), json["from"].as_str()), (Some("kind"), Some("field")));
        assert_eq!(serde_json::from_value::<LockRule>(json).unwrap(), rule);
    }
}
