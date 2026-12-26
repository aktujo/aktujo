// SPDX-License-Identifier: MIT
//! What a guest sees through a link (`docs/rfc/0008-visibility.md`, section 8): a device of the space that serves
//! guest links – `aktujo serve --guests` – checks the link's secret, its expiry and its password, and shows the
//! revision it names or always the current one. The device can read the documents anyway; a copy sealed with a key of
//! the link, for a relay that serves guests without reading, is OPEN (kernoid's relay serves no guests).

use aktujo_core::Shows;
use aktujo_core::doc::{Original, Revision};
use kernoid_crypt::secret;
use kernoid_spaces::now_ms;

use crate::{AppError, LinkView, SpaceId, Target, Workspace, sharing};

/// Why a guest sees nothing.
#[derive(Debug, thiserror::Error)]
pub enum GuestError {
    /// No such link, a wrong secret, or one revoked – the same answer for all three.
    #[error("this link does not exist or no longer works")]
    Gone,
    /// The link has expired.
    #[error("this link expired on {0}")]
    Expired(String),
    /// The link has a password, and none or a wrong one was given.
    #[error("this link needs its password")]
    Password,
    /// Reading what it shows failed.
    #[error(transparent)]
    App(#[from] AppError),
}

/// What a guest gives beside the secret of a link that has a password.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pass<'a> {
    /// Nothing.
    None,
    /// The password.
    Password(&'a str),
    /// What was answered to the password before ([`GuestView::proof`]).
    Proof(&'a str),
}

/// A file a guest sees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestFile {
    /// Its name.
    pub name: String,
    /// Its media type.
    pub media_type: String,
    /// Its size in bytes.
    pub size: u64,
}

/// A document a guest sees: its title and the files of its versions, the newest last.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestDocument {
    /// Its title.
    pub title: String,
    /// Its files.
    pub files: Vec<GuestFile>,
}

/// What a guest link shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestView {
    /// The name of the folder, or the title of the document.
    pub title: String,
    /// The documents.
    pub documents: Vec<GuestDocument>,
    /// Whether the guest may download the files.
    pub download: bool,
    /// A proof of the password to give with the files instead of it, if the link has one.
    pub proof: Option<String>,
}

/// What a link shows, as revisions.
fn shown(workspace: &Workspace, space: &SpaceId, link: &LinkView) -> Result<(String, Vec<Revision>), AppError> {
    let revision_of = |document: &aktujo_core::doc::Document| Revision {
        document: document.id.clone(),
        versions: document.versions.iter().map(|v| v.original.clone()).collect(),
        title: document.title.clone(),
        kind: document.kind.clone(),
        fields: Default::default(),
    };
    match (&link.target, &link.link.shows) {
        (Target::Document(document), Shows::Current) => {
            let doc = workspace.document(space, document)?;
            if doc.trashed {
                return Err(AppError::NotFound("in the bin".into()));
            }
            Ok((doc.title.clone(), vec![revision_of(doc)]))
        }
        (Target::Document(document), Shows::Revision { revision }) => {
            let revision = workspace.revision(space, document, revision)?;
            Ok((revision.title.clone(), vec![revision]))
        }
        (Target::Folder(folder), Shows::Current) => {
            let name = workspace.folder(space, folder)?.name.clone();
            let documents = workspace.documents_in(space, folder, false)?.into_iter().map(revision_of).collect();
            Ok((name, documents))
        }
        (Target::Folder(folder), Shows::Revision { revision }) => {
            let name = workspace.folder(space, folder)?.name.clone();
            let snapshot: serde_json::Value = serde_json::from_slice(&workspace.original(revision)?)
                .map_err(|_| AppError::NotFound("no such snapshot".into()))?;
            let mut documents = Vec::new();
            for held in snapshot["documents"].as_array().into_iter().flatten() {
                let (Some(document), Some(revision)) = (
                    held["document"].as_str().and_then(|d| d.parse().ok()),
                    held["revision"].as_str().and_then(|r| r.parse().ok()),
                ) else {
                    continue;
                };
                // A document purged since is gone from what the link shows.
                if let Ok(revision) = workspace.revision(space, &document, &revision) {
                    documents.push(revision);
                }
            }
            Ok((name, documents))
        }
    }
}

fn proof_of(link: &LinkView) -> Option<String> {
    let password = link.link.password.as_ref()?;
    Some(kernoid_codec::base64::hex::encode(secret::lookup_hash(format!("{}\n{password}", link.link.secret))))
}

impl Workspace {
    /// The link with this identity and secret in any space, if it holds today and the password – or its proof –
    /// is right.
    fn guest_link(&self, id: &str, given_secret: &str, pass: Pass<'_>) -> Result<(SpaceId, LinkView), GuestError> {
        let found = self.views.iter().find_map(|(space, view)| view.links.get(id).map(|l| (space.clone(), l.clone())));
        let Some((space, link)) = found else { return Err(GuestError::Gone) };
        if !secret::eq(link.link.secret.as_bytes(), given_secret.as_bytes()) {
            return Err(GuestError::Gone);
        }
        if let Some(expires) = &link.link.expires
            && aktujo_core::day_of(now_ms()) > *expires
        {
            return Err(GuestError::Expired(expires.clone()));
        }
        if let Some(hash) = &link.link.password {
            let right = match pass {
                Pass::None => false,
                Pass::Password(given) => sharing::password_matches(hash, given),
                Pass::Proof(given) => {
                    proof_of(&link).is_some_and(|proof| secret::eq(proof.as_bytes(), given.as_bytes()))
                }
            };
            if !right {
                return Err(GuestError::Password);
            }
        }
        Ok((space, link))
    }

    /// What a guest link shows to a guest who gives its secret and, if it has one, its password.
    pub fn guest(&self, id: &str, secret: &str, pass: Pass<'_>) -> Result<GuestView, GuestError> {
        let (space, link) = self.guest_link(id, secret, pass)?;
        let (title, revisions) = shown(self, &space, &link).map_err(|_| GuestError::Gone)?;
        let file = |o: &Original| GuestFile { name: o.name.clone(), media_type: o.media_type.clone(), size: o.size };
        Ok(GuestView {
            title,
            documents: revisions
                .iter()
                .map(|r| GuestDocument { title: r.title.clone(), files: r.versions.iter().map(file).collect() })
                .collect(),
            download: link.link.download,
            proof: proof_of(&link),
        })
    }

    /// A file a guest link shows: the `version`th file of its `document`th document, with its bytes.
    pub fn guest_file(
        &self,
        id: &str,
        secret: &str,
        pass: Pass<'_>,
        document: usize,
        version: usize,
    ) -> Result<(GuestFile, Vec<u8>, bool), GuestError> {
        let (original, download) = self.guest_original(id, secret, pass, document, version)?;
        let bytes = self.original(&original.hash)?;
        Ok((GuestFile { name: original.name, media_type: original.media_type, size: original.size }, bytes, download))
    }

    /// As [`Workspace::guest_file`], without the bytes: they are read with [`Workspace::original`] or
    /// [`Workspace::original_range`]. And whether the guest may download it.
    pub fn guest_original(
        &self,
        id: &str,
        secret: &str,
        pass: Pass<'_>,
        document: usize,
        version: usize,
    ) -> Result<(Original, bool), GuestError> {
        let (space, link) = self.guest_link(id, secret, pass)?;
        let (_, revisions) = shown(self, &space, &link).map_err(|_| GuestError::Gone)?;
        let original = revisions.get(document).and_then(|r| r.versions.get(version)).ok_or(GuestError::Gone)?;
        Ok((original.clone(), link.link.download))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{NewFile, Owner};

    #[test]
    fn a_guest_sees_a_revision_or_the_current_one_until_revoked() {
        let mut w = Workspace::in_memory("laptop").unwrap();
        let space = w.found_space("Home").unwrap();
        let bytes = b"%PDF certificate";
        let doc = w.add_document(&space, NewFile { name: "Cert.pdf", media_type: "application/pdf", bytes }).unwrap();
        let target = Target::Document(doc.document.clone());
        let fixed = w.make_link(&space, &target, true, None, Some("sesame"), false).unwrap();
        let live = w.make_link(&space, &target, false, Some("2999-12-31"), None, true).unwrap();
        w.set_title(&space, &doc.document, "Certificate 2026").unwrap();

        assert!(matches!(w.guest(&fixed.link.id, &fixed.link.secret, Pass::None), Err(GuestError::Password)));
        let seen = w.guest(&fixed.link.id, &fixed.link.secret, Pass::Password("sesame")).unwrap();
        assert_eq!((seen.title.as_str(), seen.download), ("Cert", false));
        let proof = seen.proof.unwrap();
        // Each is taken for what it is: a password given as a proof would be a way to guess that nobody counts.
        for wrong in [Pass::Password("Sesame"), Pass::Password(&proof), Pass::Proof("sesame")] {
            assert!(matches!(w.guest(&fixed.link.id, &fixed.link.secret, wrong), Err(GuestError::Password)));
        }
        let (file, got, download) =
            w.guest_file(&fixed.link.id, &fixed.link.secret, Pass::Proof(&proof), 0, 0).unwrap();
        assert_eq!((file.name.as_str(), got.as_slice(), download), ("Cert.pdf", &bytes[..], false));

        assert_eq!(w.guest(&live.link.id, &live.link.secret, Pass::None).unwrap().title, "Certificate 2026");
        assert!(matches!(w.guest(&live.link.id, "00", Pass::None), Err(GuestError::Gone)));
        assert_eq!(w.links(&space, &target).unwrap().len(), 2);
        w.revoke_link(&space, &live.link.id).unwrap();
        assert!(matches!(w.guest(&live.link.id, &live.link.secret, Pass::None), Err(GuestError::Gone)));

        let folder = w.make_folder(&space, "Shared", Owner::Space, None).unwrap();
        w.file(&space, &doc.document, &folder).unwrap();
        let link = w.make_link(&space, &Target::Folder(folder), true, None, None, true).unwrap();
        let seen = w.guest(&link.link.id, &link.link.secret, Pass::None).unwrap();
        assert_eq!((seen.title.as_str(), seen.documents[0].title.as_str()), ("Shared", "Certificate 2026"));
    }
}
