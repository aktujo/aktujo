// SPDX-License-Identifier: MIT
//! What a guest sees through a link (`docs/rfc/0008-visibility.md`, section 8): a device of the space that serves
//! guest links – `aktujo serve --guests` – checks the link's secret, its expiry and its password, and shows the
//! revision it names or always the current one. The device can read the documents anyway; a copy sealed with a key of
//! the link, for a relay that serves guests without reading, is OPEN (kernoid's relay serves no guests).

use aktujo_core::Shows;
use aktujo_core::doc::{Original, Revision};
use kernoid_crypt::secret;
use kernoid_spaces::now_ms;

use crate::{AppError, Closed, LinkView, Open, SpaceId, SpaceRules, Target, Workspace, sharing};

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
    /// The link with this identity and this secret, in any space: it is known by both.
    fn link_known_by(&self, id: &str, given_secret: &str) -> Option<(&SpaceId, &LinkView)> {
        let is = |link: &&LinkView| secret::eq(link.link.secret.as_bytes(), given_secret.as_bytes());
        self.views.iter().find_map(|(space, view)| Some((space, view.links.get(id).filter(is)?)))
    }

    /// The space a guest link is in, for whoever serves it to read the [`SpaceRules`] in force there.
    pub fn guest_space(&self, id: &str, secret: &str) -> Option<SpaceId> {
        self.link_known_by(id, secret).map(|(space, _)| space.clone())
    }

    /// The link with this identity and secret, if it is open now by the rules and the password – or its proof – is
    /// right; with what it lets a guest do. A link the rules close is one that does not exist, before its password is
    /// asked for.
    fn guest_link(
        &self,
        id: &str,
        given_secret: &str,
        pass: Pass<'_>,
        rules: &SpaceRules,
    ) -> Result<(SpaceId, LinkView, Open), GuestError> {
        let Some((space, link)) = self.link_known_by(id, given_secret) else { return Err(GuestError::Gone) };
        // Those of another space say nothing about this link.
        if !rules.hold_in(space) {
            return Err(GuestError::Gone);
        }
        let open = rules.open(link, now_ms()).map_err(|closed| match (closed, &link.link.expires) {
            (Closed::Ended, Some(day)) => GuestError::Expired(day.clone()),
            _ => GuestError::Gone,
        })?;
        if let Some(hash) = &link.link.password {
            let right = match pass {
                Pass::None => false,
                Pass::Password(given) => sharing::password_matches(hash, given),
                Pass::Proof(given) => {
                    proof_of(link).is_some_and(|proof| secret::eq(proof.as_bytes(), given.as_bytes()))
                }
            };
            if !right {
                return Err(GuestError::Password);
            }
        }
        Ok((space.clone(), link.clone(), open))
    }

    /// What a guest link shows to a guest who gives its secret and, if it has one, its password – under the `rules` in
    /// force now in its space ([`Workspace::guest_space`]).
    pub fn guest(&self, id: &str, secret: &str, pass: Pass<'_>, rules: &SpaceRules) -> Result<GuestView, GuestError> {
        let (space, link, open) = self.guest_link(id, secret, pass, rules)?;
        let (title, revisions) = shown(self, &space, &link).map_err(|_| GuestError::Gone)?;
        let file = |o: &Original| GuestFile { name: o.name.clone(), media_type: o.media_type.clone(), size: o.size };
        Ok(GuestView {
            title,
            documents: revisions
                .iter()
                .map(|r| GuestDocument { title: r.title.clone(), files: r.versions.iter().map(file).collect() })
                .collect(),
            download: open.download,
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
        rules: &SpaceRules,
    ) -> Result<(GuestFile, Vec<u8>, bool), GuestError> {
        let (original, download) = self.guest_original(id, secret, pass, document, version, rules)?;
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
        rules: &SpaceRules,
    ) -> Result<(Original, bool), GuestError> {
        let (space, link, open) = self.guest_link(id, secret, pass, rules)?;
        let (_, revisions) = shown(self, &space, &link).map_err(|_| GuestError::Gone)?;
        let original = revisions.get(document).and_then(|r| r.versions.get(version)).ok_or(GuestError::Gone)?;
        Ok((original.clone(), open.download))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{LinkTerms, NewFile, Owner};

    #[test]
    fn a_guest_sees_a_revision_or_the_current_one_until_revoked() {
        let mut w = Workspace::in_memory("laptop").unwrap();
        let space = w.found_space("Home").unwrap();
        let bytes = b"%PDF certificate";
        let doc = w.add_document(&space, NewFile { name: "Cert.pdf", media_type: "application/pdf", bytes }).unwrap();
        let target = Target::Document(doc.document.clone());
        let fixed = w
            .make_link(
                &space,
                &target,
                LinkTerms { exactly_this: true, password: Some("sesame"), ..LinkTerms::default() },
                &SpaceRules::none(),
            )
            .unwrap();
        let live = w
            .make_link(
                &space,
                &target,
                LinkTerms { expires: Some("2999-12-31"), download: true, ..LinkTerms::default() },
                &SpaceRules::none(),
            )
            .unwrap();
        w.set_title(&space, &doc.document, "Certificate 2026").unwrap();

        assert!(matches!(
            w.guest(&fixed.link.id, &fixed.link.secret, Pass::None, &SpaceRules::none()),
            Err(GuestError::Password)
        ));
        let seen = w.guest(&fixed.link.id, &fixed.link.secret, Pass::Password("sesame"), &SpaceRules::none()).unwrap();
        assert_eq!((seen.title.as_str(), seen.download), ("Cert", false));
        let proof = seen.proof.unwrap();
        // Each is taken for what it is: a password given as a proof would be a way to guess that nobody counts.
        for wrong in [Pass::Password("Sesame"), Pass::Password(&proof), Pass::Proof("sesame")] {
            assert!(matches!(
                w.guest(&fixed.link.id, &fixed.link.secret, wrong, &SpaceRules::none()),
                Err(GuestError::Password)
            ));
        }
        let (file, got, download) =
            w.guest_file(&fixed.link.id, &fixed.link.secret, Pass::Proof(&proof), 0, 0, &SpaceRules::none()).unwrap();
        assert_eq!((file.name.as_str(), got.as_slice(), download), ("Cert.pdf", &bytes[..], false));

        assert_eq!(
            w.guest(&live.link.id, &live.link.secret, Pass::None, &SpaceRules::none()).unwrap().title,
            "Certificate 2026"
        );
        assert!(matches!(w.guest(&live.link.id, "00", Pass::None, &SpaceRules::none()), Err(GuestError::Gone)));
        assert_eq!(w.links(&space, &target).unwrap().len(), 2);
        w.revoke_link(&space, &live.link.id).unwrap();
        assert!(matches!(
            w.guest(&live.link.id, &live.link.secret, Pass::None, &SpaceRules::none()),
            Err(GuestError::Gone)
        ));

        let folder = w.make_folder(&space, "Shared", Owner::Space, None).unwrap();
        w.file(&space, &doc.document, &folder).unwrap();
        let link = w
            .make_link(
                &space,
                &Target::Folder(folder),
                LinkTerms { exactly_this: true, download: true, ..LinkTerms::default() },
                &SpaceRules::none(),
            )
            .unwrap();
        let seen = w.guest(&link.link.id, &link.link.secret, Pass::None, &SpaceRules::none()).unwrap();
        assert_eq!((seen.title.as_str(), seen.documents[0].title.as_str()), ("Shared", "Certificate 2026"));
    }
}
