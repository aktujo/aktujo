// SPDX-License-Identifier: MIT
//! The domain of aktujo: its types and rules, without I/O – what a title and the name of a space may be, who may do
//! what ([`access`]), documents and their kinds as events ([`doc`]), and the events that are not about documents: of the
//! space stream, of folders, groups, persons' names and guest links.

use kernoid_core::Sha256Hash;
use kernoid_crypt::{
    Domain,
    stream::{PersonId, StreamId},
};
use serde::{Deserialize, Serialize};

pub mod access;
pub mod doc;

pub use access::{
    ADMIN, AccessError, Audience, FolderSettings, GUEST, Grant, LockRule, Offer, Owner, Owners, RetentionRule, Right,
    Role, SERVER, Scope, Since, SpaceSettings, To, USER, builtin_roles, day_of, days_of, is_day, role_id, server_role,
};

/// aktujo's labels of key derivation, wrapping and signed requests (`docs/rfc/0012-on-kernoid.md`): keys of aktujo open
/// nothing of kernoid's or another program's. The only place aktujo names them.
pub const CRYPT_DOMAIN: Domain = Domain { label: "aktujo/crypt", scheme: "aktujo" };

/// The longest title, in characters.
pub const TITLE_MAX: usize = 200;
/// The longest name of a space, in characters.
pub const SPACE_NAME_MAX: usize = 100;

/// Why something is not valid.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DomainError {
    /// A title with nothing in it.
    #[error("the title is empty")]
    EmptyTitle,
    /// A title longer than [`TITLE_MAX`].
    #[error("the title is longer than {TITLE_MAX} characters")]
    LongTitle,
    /// A name of a space with nothing in it.
    #[error("the name of the space is empty")]
    EmptySpaceName,
    /// A name of a space longer than [`SPACE_NAME_MAX`].
    #[error("the name of the space is longer than {SPACE_NAME_MAX} characters")]
    LongSpaceName,
    /// A name of a device with nothing in it.
    #[error("the name of the device is empty")]
    EmptyDeviceName,
    /// A name of a device longer than [`SPACE_NAME_MAX`].
    #[error("the name of the device is longer than {SPACE_NAME_MAX} characters")]
    LongDeviceName,
}

/// Text trimmed, its runs of white space one space, and checked for length.
fn checked(text: &str, max: usize, empty: DomainError, long: DomainError) -> Result<String, DomainError> {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match text.chars().count() {
        0 => Err(empty),
        n if n > max => Err(long),
        _ => Ok(text),
    }
}

/// A title as it is kept: trimmed, one space between words, and checked.
pub fn title(text: &str) -> Result<String, DomainError> {
    checked(text, TITLE_MAX, DomainError::EmptyTitle, DomainError::LongTitle)
}

/// The name of a space as it is kept: trimmed, one space between words, and checked.
pub fn space_name(text: &str) -> Result<String, DomainError> {
    checked(text, SPACE_NAME_MAX, DomainError::EmptySpaceName, DomainError::LongSpaceName)
}

/// The name people read for a device – shown to the other members of a space: checked like the name of a space.
pub fn device_name(text: &str) -> Result<String, DomainError> {
    checked(text, SPACE_NAME_MAX, DomainError::EmptyDeviceName, DomainError::LongDeviceName)
}

/// An identity for a kind from its name: its letters and digits in lower case, joined by `-`, at most 60
/// characters; `kind` if it has none.
pub fn kind_id(name: &str) -> String {
    let mut id = String::new();
    for c in name.trim().to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            id.push(c);
        } else if let Some(plain) = plain_letter(c) {
            id.push_str(plain);
        } else if !id.is_empty() && !id.ends_with('-') {
            id.push('-');
        }
    }
    let id: String = id.chars().take(60).collect();
    match id.trim_end_matches('-') {
        "" => "kind".into(),
        id => id.to_owned(),
    }
}

/// Common letters with marks in plain ASCII.
fn plain_letter(c: char) -> Option<&'static str> {
    Some(match c {
        'ä' | 'á' | 'à' | 'â' | 'å' | 'ã' => "a",
        'ö' | 'ó' | 'ò' | 'ô' | 'ø' | 'õ' => "o",
        'ü' | 'ú' | 'ù' | 'û' => "u",
        'é' | 'è' | 'ê' | 'ë' => "e",
        'í' | 'ì' | 'î' | 'ï' => "i",
        'ß' => "ss",
        'ç' => "c",
        'ñ' => "n",
        _ => return None,
    })
}

/// The title a file brings: its name without the folder and the extension.
pub fn title_of_file(name: &str) -> String {
    let name = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let stem = match name.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem,
        _ => name,
    };
    title(stem).or_else(|_| title(name)).unwrap_or_else(|_| "Document".to_owned())
}

/// What happens to a space itself – the payload of an event in its space stream, beside the events about kinds.
/// Every device checks each against the rights its author's person had when it was written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SpaceEvent {
    /// The space got a name; the latest in the agreed order holds.
    SpaceNamed {
        /// The name.
        name: String,
    },
    /// The settings of the space, all of them; the latest holds. Needs `roles`.
    SpaceSettings {
        /// The settings.
        settings: SpaceSettings,
    },
    /// A role defined, or defined anew – also one aktujo comes with. Needs `roles`.
    RoleDefined {
        /// The role.
        role: Role,
    },
    /// A role removed; persons who had it get the role `user` – or `guest` if their devices may not write. Needs
    /// `roles`.
    RoleRemoved {
        /// The role's identity.
        role: String,
    },
    /// A role given to a person. Needs `roles`; the founder's person is an admin until given another.
    RoleGiven {
        /// The person.
        person: PersonId,
        /// The role's identity.
        role: String,
    },
    /// A lock rule defined, or defined anew. Needs `lock`.
    LockRuleDefined {
        /// The rule.
        rule: LockRule,
    },
    /// A lock rule removed; the locks it wrote stay. Needs `lock`.
    LockRuleRemoved {
        /// The rule's identity.
        rule: String,
    },
    /// A group listed in the space with its name: every member sees that it is there and what it is called; who is in
    /// it, only its persons see. A group not listed is hidden. Needs `groups`.
    GroupListed {
        /// The group's stream.
        group: StreamId,
        /// Its name.
        name: String,
    },
    /// A group no longer listed – hidden, or removed. Needs `groups`.
    GroupUnlisted {
        /// The group's stream.
        group: StreamId,
    },
    /// Where a person's name is: a stream of its own, so that the name can be erased by purging it. Written by a
    /// device of the person, or with `members`.
    PersonNameKept {
        /// The person.
        person: PersonId,
        /// The stream that holds the name.
        stream: StreamId,
    },
    /// A stream purged – a document, a folder, a person's name: what stays of it is that it was, by whom and when.
    Purged {
        /// The stream.
        stream: StreamId,
        /// What was not shown yet of it, if somebody confirmed that it is purged all the same.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        despite: Option<Despite>,
    },
}

/// Changes dated too far ahead, which were lost with what was purged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Despite {
    /// How many.
    pub changes: usize,
    /// The time of the last, in milliseconds since 1970.
    pub until: u64,
}

/// The kinds of event of [`SpaceEvent`].
pub const SPACE_KINDS: [&str; 11] = [
    "space_named",
    "space_settings",
    "role_defined",
    "role_removed",
    "role_given",
    "lock_rule_defined",
    "lock_rule_removed",
    "group_listed",
    "group_unlisted",
    "person_name_kept",
    "purged",
];

/// What happens to a folder – the payload of an event in the folder's own stream (`docs/rfc/0008-visibility.md`,
/// section 3). A folder is known by its stream; documents and folders in it are linked below it, so that whoever opens
/// the folder opens them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FolderEvent {
    /// The folder was made – the first event of its stream.
    FolderMade {
        /// Whom it belongs to.
        owner: Owner,
    },
    /// It got a name; the latest holds.
    FolderNamed {
        /// The name.
        name: String,
    },
    /// Its settings, all of them; the latest holds.
    FolderSettings {
        /// The settings.
        settings: FolderSettings,
    },
    /// A document filed into it.
    DocumentFiled {
        /// The document's stream.
        document: StreamId,
    },
    /// A document taken out of it.
    DocumentUnfiled {
        /// The document's stream.
        document: StreamId,
    },
    /// A folder placed into it.
    FolderPlaced {
        /// The folder placed – its stream.
        folder: StreamId,
    },
    /// A folder taken out of it.
    FolderUnplaced {
        /// The folder – its stream.
        folder: StreamId,
    },
    /// The folder removed: what it held stays, only no longer in it.
    FolderRemoved,
}

/// The kinds of event of [`FolderEvent`].
pub const FOLDER_KINDS: [&str; 8] = [
    "folder_made",
    "folder_named",
    "folder_settings",
    "document_filed",
    "document_unfiled",
    "folder_placed",
    "folder_unplaced",
    "folder_removed",
];

/// What happens to a group besides its persons (kernoid's audience event): its name, in its own stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GroupEvent {
    /// The group got a name; the latest holds.
    GroupNamed {
        /// The name.
        name: String,
    },
    /// The group removed: nothing is shown to it any more.
    GroupRemoved,
}

/// The kinds of event of [`GroupEvent`].
pub const GROUP_KINDS: [&str; 2] = ["group_named", "group_removed"];

/// A person's name, in a stream of its own ([`SpaceEvent::PersonNameKept`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PersonEvent {
    /// The name people call the person by; the latest holds.
    PersonNamed {
        /// The person.
        person: PersonId,
        /// The name.
        name: String,
    },
}

/// The kinds of event of [`PersonEvent`].
pub const PERSON_KINDS: [&str; 1] = ["person_named"];

/// What a guest link shows (`docs/rfc/0008-visibility.md`, section 8).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "shows", rename_all = "snake_case")]
pub enum Shows {
    /// Always the current revision – of the document, or of every document in the folder.
    Current,
    /// One revision, exactly: of a document, its snapshot; of a folder, a snapshot of what it held then.
    Revision {
        /// The hash of the snapshot.
        revision: Sha256Hash,
    },
}

/// A guest link: shows a document or a folder to someone who is not a person of the space.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Link {
    /// Its identity – part of its address.
    pub id: String,
    /// The secret of its address, hexadecimal: whoever sees the document sees it, nobody else.
    pub secret: String,
    /// What it shows.
    #[serde(flatten)]
    pub shows: Shows,
    /// The last day it can be opened, `YYYY-MM-DD`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires: Option<String>,
    /// The password, as an Argon2id hash in the PHC format; none: no password.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    /// Whether the guest may download the files, not only view them.
    pub download: bool,
}

/// A guest link made or revoked – in the stream of the document or folder it shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LinkEvent {
    /// A link made. Needs `link`, or the owner.
    LinkMade {
        /// The link.
        link: Link,
    },
    /// A link revoked. Its maker, the owner, or `share`.
    LinkRevoked {
        /// Its identity.
        link: String,
    },
}

/// The kinds of event of [`LinkEvent`].
pub const LINK_KINDS: [&str; 2] = ["link_made", "link_revoked"];

/// Where the bytes of an original are: the event that follows keeping one in a document's stream
/// (`docs/rfc/0012-on-kernoid.md`, section 2). kernoid seals an original with the stream's key and keeps it in parts;
/// documents name an original by the SHA-256 of its bytes, and this event says which parts hold them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OriginalEvent {
    /// An original was kept in the stream.
    OriginalKept {
        /// The SHA-256 of its bytes – what documents name it by.
        hash: Sha256Hash,
        /// The parts kernoid keeps it in, sealed, in order.
        parts: Vec<Sha256Hash>,
    },
}

/// The kinds of [`OriginalEvent`]s.
pub const ORIGINAL_KINDS: [&str; 1] = ["original_kept"];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_get_identities_from_their_names() {
        assert_eq!(kind_id("Research paper"), "research-paper");
        assert_eq!(kind_id("  Zeugnis / Bescheinigung "), "zeugnis-bescheinigung");
        assert_eq!(kind_id("Grüße & Straße"), "grusse-strasse");
        assert_eq!(kind_id("楽譜"), "kind");
        assert_eq!(kind_id(&"a".repeat(100)).len(), 60);
    }

    #[test]
    fn titles_are_trimmed_and_checked() {
        assert_eq!(title("  milk "), Ok("milk".to_owned()));
        assert_eq!(title(" tax \n 2026 "), Ok("tax 2026".to_owned()));
        assert_eq!(title(" \t"), Err(DomainError::EmptyTitle));
        assert_eq!(title(&"x".repeat(TITLE_MAX + 1)), Err(DomainError::LongTitle));
    }

    #[test]
    fn names_are_checked() {
        assert_eq!(space_name(&"y".repeat(SPACE_NAME_MAX + 1)), Err(DomainError::LongSpaceName));
    }

    #[test]
    fn a_file_brings_its_title() {
        assert_eq!(title_of_file("scans/Lease 2026.pdf"), "Lease 2026");
        assert_eq!(title_of_file("C:\\Scans\\notice.tiff"), "notice");
        assert_eq!(title_of_file(".profile"), ".profile");
        assert_eq!(title_of_file("   .pdf"), ".pdf");
        assert_eq!(title_of_file(""), "Document");
    }

    #[test]
    fn a_space_event_reads_as_written() {
        let event = SpaceEvent::SpaceNamed { name: "Home".into() };
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json, serde_json::json!({"kind": "space_named", "name": "Home"}));
        assert_eq!(json["kind"], SPACE_KINDS[0]);
        let given = SpaceEvent::RoleGiven { person: PersonId::generate(), role: ADMIN.into() };
        let json = serde_json::to_value(&given).unwrap();
        assert_eq!(json["kind"], "role_given");
        assert_eq!(serde_json::from_value::<SpaceEvent>(json).unwrap(), given);
    }

    #[test]
    fn folder_and_link_events_read_as_written() {
        let filed = FolderEvent::DocumentFiled { document: StreamId::generate() };
        let json = serde_json::to_value(&filed).unwrap();
        assert!(FOLDER_KINDS.contains(&json["kind"].as_str().unwrap()));
        assert_eq!(serde_json::from_value::<FolderEvent>(json).unwrap(), filed);
        let made = FolderEvent::FolderMade { owner: Owner::Space };
        assert_eq!(serde_json::to_value(&made).unwrap(), serde_json::json!({"kind": "folder_made", "owner": "space"}));
        let link = LinkEvent::LinkMade {
            link: Link {
                id: "l1".into(),
                secret: "00".into(),
                shows: Shows::Current,
                expires: None,
                password: None,
                download: false,
            },
        };
        let json = serde_json::to_value(&link).unwrap();
        assert_eq!((json["kind"].as_str(), json["link"]["shows"].as_str()), (Some("link_made"), Some("current")));
        assert_eq!(serde_json::from_value::<LinkEvent>(json).unwrap(), link);
    }

    #[test]
    fn an_original_event_reads_as_written() {
        let hash = Sha256Hash::of(b"bytes");
        let event = OriginalEvent::OriginalKept { hash, parts: vec![Sha256Hash::of(b"sealed")] };
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["kind"], ORIGINAL_KINDS[0]);
        assert_eq!(serde_json::from_value::<OriginalEvent>(json).unwrap(), event);
    }
}
