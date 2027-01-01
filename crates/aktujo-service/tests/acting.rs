// SPDX-License-Identifier: MIT
//! A server that answers for persons (`docs/rfc/0011-servers-and-accounts.md`, section 5): each sees what is theirs and
//! writes as themselves – and nobody else can write in another's name.

use std::collections::BTreeSet;

use aktujo_service::{
    ADMIN, Acting, AppError, Audience, CRYPT_DOMAIN, GUEST, Grant, Leaving, LinkTerms, NewFile, Owner, Permission,
    Persons, Right, Role, SERVER, Search, SpaceId, SpaceRules, SpaceSettings, StreamId, Target, To, USER, Workspace,
};
use kernoid_crypt::stream::PersonId;
use kernoid_spaces::{store::Store, transport::default_transport};

struct Server {
    workspace: Workspace,
    space: SpaceId,
    ada: PersonId,
    bob: PersonId,
    eve: PersonId,
}

/// A server with a space of three persons: an admin, a user and a guest.
fn server() -> Server {
    let relay = kernoid_relay::testing::start(CRYPT_DOMAIN.scheme);
    let store = Box::new(Store::in_memory().unwrap());
    let mut workspace = Workspace::on_server(store, default_transport(), "server").unwrap();
    let space = workspace.found_at("School", &relay).unwrap();
    let ada = workspace.add_person(&space, "Ada", ADMIN).unwrap();
    let bob = workspace.add_person(&space, "Bob", USER).unwrap();
    let eve = workspace.add_person(&space, "Eve", GUEST).unwrap();
    Server { workspace, space, ada, bob, eve }
}

impl Server {
    fn act(&mut self, person: &PersonId) -> Acting<&mut Workspace> {
        Acting::new(&mut self.workspace, Some(Persons::from([(self.space.clone(), person.clone())])))
    }
}

fn file(bytes: &'static [u8]) -> NewFile<'static> {
    NewFile { name: "note.txt", media_type: "text/plain", bytes }
}

fn refused<T: std::fmt::Debug>(result: Result<T, AppError>) {
    assert!(matches!(result, Err(AppError::NotAllowed(_))), "{result:?}");
}

fn missing<T: std::fmt::Debug>(result: Result<T, AppError>) {
    assert!(matches!(result, Err(AppError::NotFound(_))), "{result:?}");
}

fn shown_to(person: &PersonId, until: Option<&str>) -> Audience {
    Audience { grants: [Grant { to: To::Person { person: person.clone() }, until: until.map(str::to_owned) }].into() }
}

#[test]
fn each_sees_what_is_theirs_and_writes_as_themselves() {
    let mut server = server();
    let (space, ada, bob, eve) = (server.space.clone(), server.ada.clone(), server.bob.clone(), server.eve.clone());

    let mut as_bob = server.act(&bob);
    let private = aktujo_service::Adding {
        owner: Some(Owner::Person(bob.clone())),
        audience: Some(Audience::private()),
        folder: None,
        skip_reading: false,
    };
    let diary = as_bob.add_document_as(&space, file(b"my diary"), private).unwrap().document;
    let plan = as_bob.add_document(&space, file(b"the plan")).unwrap().document;
    assert_eq!(as_bob.document(&space, &diary).unwrap().owner, Owner::Person(bob.clone()));
    assert_eq!(as_bob.documents(&space).unwrap().len(), 2);
    refused(as_bob.define_role(&space, Role { id: "x".into(), name: "X".into(), rights: [Right::Read].into() }));
    drop(as_bob);

    // Even an admin, and the server's operator's own interface aside, sees no private document of another.
    let mut as_ada = server.act(&ada);
    missing(as_ada.document(&space, &diary));
    missing(as_ada.set_title(&space, &diary, "Gotcha"));
    assert_eq!(as_ada.documents(&space).unwrap().len(), 1);
    assert_eq!(as_ada.spaces().unwrap()[0].documents, 1);
    let hash = aktujo_service::Sha256Hash::of(b"my diary");
    missing(as_ada.original(&hash));
    // Adding the same bytes does not tell that they are there: it is a document of its own.
    let own = as_ada.add_document(&space, file(b"my diary")).unwrap();
    assert!(own.new && own.document != diary);
    assert_eq!(as_ada.original(&hash).unwrap(), b"my diary");
    as_ada.trash(&space, &own.document).unwrap();
    assert_eq!(as_ada.search(&Search { words: "diary".into(), ..Search::default() }).unwrap().len(), 0);
    as_ada.set_title(&space, &plan, "The plan").unwrap();
    let you: Vec<_> = as_ada.members(&space).unwrap().into_iter().filter(|m| m.you).collect();
    assert_eq!((you.len(), you[0].name.as_deref()), (1, Some("Ada")));
    drop(as_ada);

    let mut as_eve = server.act(&eve);
    assert_eq!(as_eve.document(&space, &plan).unwrap().title, "The plan");
    refused(as_eve.set_title(&space, &plan, "Mine"));
    refused(as_eve.add_document(&space, file(b"no")));
    assert_eq!(as_eve.spaces().unwrap()[0].permissions, Some(BTreeSet::new()));
    drop(as_eve);

    // Shown to Eve until a day that is over: not shown.
    server.act(&bob).set_audience(&space, &diary, shown_to(&eve, Some("2020-01-01"))).unwrap();
    missing(server.act(&eve).document(&space, &diary));
    server.act(&bob).set_audience(&space, &diary, shown_to(&eve, None)).unwrap();
    server.act(&eve).document(&space, &diary).unwrap();
    server.act(&bob).set_audience(&space, &diary, Audience::private()).unwrap();
    missing(server.act(&eve).document(&space, &diary));

    // Nobody: no space at all; and the server itself knows everything again.
    let nobody = Acting::new(&mut server.workspace, Some(Persons::new()));
    assert!(nobody.spaces().unwrap().is_empty());
    missing(nobody.documents(&space));
    drop(nobody);
    assert!(server.workspace.document(&space, &diary).is_ok());
    assert_eq!(server.workspace.conflicts(&space).unwrap(), Vec::<String>::new(), "every event counts");
}

#[test]
fn folders_groups_and_links_are_seen_by_those_they_are_shown_to() {
    let mut server = server();
    let (space, ada, bob, eve) = (server.space.clone(), server.ada.clone(), server.bob.clone(), server.eve.clone());

    let mut as_ada = server.act(&ada);
    let choir = as_ada.make_group(&space, "Choir", &[ada.clone(), bob.clone()], false).unwrap();
    let settings = aktujo_service::FolderSettings {
        audience: Audience { grants: [Grant { to: To::Group { group: choir.clone() }, until: None }].into() },
        ..Default::default()
    };
    let folder = as_ada.make_folder(&space, "Scores", Owner::Person(ada.clone()), None).unwrap();
    as_ada.set_folder_settings(&space, &folder, settings).unwrap();
    let inner = as_ada.make_folder(&space, "Old", Owner::Person(ada.clone()), None).unwrap();
    as_ada.place(&space, &inner, &folder).unwrap();
    let adding = |folder: &StreamId| aktujo_service::Adding {
        owner: Some(Owner::Person(ada.clone())),
        audience: Some(Audience::private()),
        folder: Some(folder.clone()),
        skip_reading: false,
    };
    let score = as_ada.add_document_as(&space, file(b"a score"), adding(&inner)).unwrap().document;
    let link =
        as_ada.make_link(&space, &Target::Document(score.clone()), LinkTerms::default(), &SpaceRules::none()).unwrap();
    let of_folder =
        as_ada.make_link(&space, &Target::Folder(folder.clone()), LinkTerms::default(), &SpaceRules::none()).unwrap();
    drop(as_ada);

    let as_bob = server.act(&bob);
    as_bob.document(&space, &score).unwrap();
    assert_eq!(as_bob.folders(&space).unwrap().len(), 2, "down to the bottom");
    assert_eq!(as_bob.groups(&space).unwrap()[0].persons, [ada.clone(), bob.clone()].into());
    assert_eq!(as_bob.links(&space, &Target::Document(score.clone())).unwrap().len(), 1);
    let all: Vec<_> = as_bob.all_links(&space).unwrap().into_iter().map(|link| &link.link.id).collect();
    assert_eq!(all, [&of_folder.link.id, &link.link.id], "the newest first");
    drop(as_bob);

    let as_eve = server.act(&eve);
    missing(as_eve.document(&space, &score));
    assert!(as_eve.folders(&space).unwrap().is_empty() && as_eve.groups(&space).unwrap().is_empty());
    assert!(as_eve.links(&space, &Target::Document(score.clone())).unwrap().is_empty());
    assert!(as_eve.all_links(&space).unwrap().is_empty(), "neither of the document nor of the folder");
    drop(as_eve);

    // A guest link is not a person's: the server answers it for whoever has it.
    let secret = link.path().rsplit('/').next().unwrap().to_owned();
    assert_eq!(
        server
            .workspace
            .guest(&link.link.id, &secret, aktujo_service::Pass::None, &SpaceRules::none())
            .unwrap()
            .documents
            .len(),
        1
    );

    server.act(&ada).list_group(&space, &choir, true).unwrap();
    let as_eve = server.act(&eve);
    let groups = as_eve.groups(&space).unwrap();
    assert!(groups.len() == 1 && !groups[0].open && groups[0].persons.is_empty(), "its name, not who is in it");
    drop(as_eve);

    server.act(&ada).remove_from_group(&space, &choir, &bob).unwrap();
    missing(server.act(&bob).document(&space, &score));
}

#[test]
fn a_person_leaves_and_an_admin_cannot_take_the_server_over() {
    let mut server = server();
    let (space, ada, bob) = (server.space.clone(), server.ada.clone(), server.bob.clone());
    let own = server.workspace.me(&space).unwrap();

    let mut as_ada = server.act(&ada);
    refused(as_ada.remove_person(&space, &own, Leaving::ToSpace));
    refused(as_ada.give_role(&space, &own, GUEST));
    refused(as_ada.give_role(&space, &bob, SERVER));
    refused(as_ada.remove_role(&space, SERVER));
    refused(as_ada.define_role(&space, Role { id: "me".into(), name: "Me".into(), rights: [Right::Act].into() }));
    refused(as_ada.define_role(&space, Role { id: SERVER.into(), name: "S".into(), rights: [Right::Read].into() }));
    refused(as_ada.found_space("Mine"));
    refused(as_ada.invite(&space, true, &[Permission::Write]));
    refused(as_ada.set_device_name("mine"));
    // A role without it is hers to give.
    as_ada
        .define_role(&space, Role { id: "reader".into(), name: "Reader".into(), rights: [Right::Read].into() })
        .unwrap();
    let cleo = as_ada.add_person(&space, "Cleo", "reader").unwrap();
    as_ada.set_settings(&space, SpaceSettings::default()).unwrap();
    drop(as_ada);
    server.act(&cleo).documents(&space).unwrap();
    assert!(server.workspace.has_other_admin(&space, &bob).unwrap());
    assert!(!server.workspace.has_other_admin(&space, &ada).unwrap(), "the server is none");

    let note = server.act(&bob).add_document(&space, file(b"by bob")).unwrap().document;
    server.act(&ada).remove_person(&space, &bob, Leaving::Erase).unwrap();
    missing(server.act(&bob).document(&space, &note));
    let members = server.act(&ada).members(&space).unwrap();
    assert!(members.iter().all(|m| m.name.as_deref() != Some("Bob")));
    assert_eq!(server.workspace.conflicts(&space).unwrap(), Vec::<String>::new());
}

#[test]
fn what_nobody_else_sees_goes_with_the_person() {
    let mut server = server();
    let (space, ada, bob, eve) = (server.space.clone(), server.ada.clone(), server.bob.clone(), server.eve.clone());
    let owned = |audience: Audience| aktujo_service::Adding {
        owner: Some(Owner::Person(bob.clone())),
        audience: Some(audience),
        folder: None,
        skip_reading: false,
    };
    let mut as_bob = server.act(&bob);
    let diary = as_bob.add_document_as(&space, file(b"my diary"), owned(Audience::private())).unwrap().document;
    let secret = as_bob.add_document_as(&space, file(b"a secret"), owned(Audience::private())).unwrap().document;
    let letter = as_bob.add_document_as(&space, file(b"to eve"), owned(shown_to(&eve, None))).unwrap().document;
    let plan = as_bob.add_document(&space, file(b"the plan")).unwrap().document;
    drop(as_bob);
    server.workspace.lock(&space, &secret, "kept", None).unwrap();

    // What a person is given of themselves: theirs, not what others own.
    let kept = std::sync::Mutex::new(std::mem::take(&mut server.workspace));
    let folder = std::env::temp_dir().join(format!("aktujo-person-{bob}"));
    let mut sink = aktujo_service::Folder::create(&folder).unwrap();
    let exported = aktujo_service::export_person(|| kept.lock().unwrap(), &space, &bob, &mut sink).unwrap();
    assert_eq!((exported.documents, exported.missing), (4, 0));
    let state: serde_json::Value = serde_json::from_slice(&std::fs::read(folder.join("space.json")).unwrap()).unwrap();
    assert_eq!((state["person"]["name"].as_str(), state["person"]["role"].as_str()), (Some("Bob"), Some(USER)));
    let events = std::fs::read_to_string(folder.join("events.jsonl")).unwrap();
    assert!(events.contains(diary.as_str()) && !events.contains("Ada"), "{events}");
    std::fs::remove_dir_all(&folder).unwrap();
    server.workspace = kept.into_inner().unwrap();

    // The admin sees neither the diary nor the letter, and has them go where they belong.
    refused(server.act(&ada).give_role(&space, &ada, USER));
    server.act(&ada).remove_person(&space, &bob, Leaving::To(ada.clone())).unwrap();
    missing(server.workspace.document(&space, &diary));
    let locked = server.workspace.document(&space, &secret).unwrap();
    assert_eq!(locked.owner, Owner::Space);
    missing(server.act(&ada).document(&space, &secret));
    assert_eq!(server.act(&ada).document(&space, &letter).unwrap().owner, Owner::Person(ada.clone()));
    server.act(&eve).document(&space, &letter).unwrap();
    server.act(&eve).document(&space, &plan).unwrap();
    assert_eq!(server.workspace.conflicts(&space).unwrap(), Vec::<String>::new());

    // Forgotten: also when it is asked twice; and then the space itself.
    server.workspace.keep_name(&space, &eve, "  Eva  Example ").unwrap();
    let names = |w: &Workspace| w.members(&space).unwrap().into_iter().filter_map(|m| m.name).collect::<Vec<_>>();
    assert!(names(&server.workspace).contains(&"Eva Example".to_owned()));
    for _ in 0..2 {
        server.workspace.erase_person(&space, &eve).unwrap();
    }
    assert_eq!(server.workspace.others(&space).unwrap(), [ada]);
    server.workspace.forget_space(&space).unwrap();
    missing(server.workspace.documents(&space));
    assert!(server.workspace.spaces().unwrap().is_empty());
    assert!(server.workspace.search(&Search { words: "plan".into(), ..Search::default() }).unwrap().is_empty());
}

/// A program that writes past the workspace: it names another person in its events, as a server does.
#[test]
fn nobody_else_writes_in_anothers_name() {
    use kernoid_spaces::streams::Streams;

    let mut server = server();
    let (space, ada, bob) = (server.space.clone(), server.ada.clone(), server.bob.clone());
    let plan = server.act(&ada).add_document(&space, file(b"the plan")).unwrap().document;

    // Mallory's device is an admin's – and says it is a server.
    let invitation = server.workspace.invite(&space, true, &[Permission::Write, Permission::Members]).unwrap();
    let mut forger = Streams::open(CRYPT_DOMAIN, "mallory".parse().unwrap(), Store::in_memory().unwrap()).as_server();
    let joined = forger.join(&invitation, Some("Mallory"), None).unwrap();
    server.workspace.sync(&space).unwrap();
    assert!(!forger.sync(&joined).unwrap().waiting);
    let mallory = forger.person(&joined).unwrap();
    let space_stream = forger.space_stream(&joined).unwrap();
    let stream = forger
        .streams(&joined)
        .unwrap()
        .into_iter()
        .map(|state| state.stream)
        .find(|stream| {
            forger.log(&joined, stream).unwrap().shown.ordered().iter().any(|(_, e)| e.kind == "document_added")
        })
        .unwrap();
    let title = |title: &str, by: &str| serde_json::json!({"kind": "document_title", "document": plan.as_str(), "title": title, "for": by});
    let role = |id: &str, by: Option<String>| {
        let mut event = serde_json::json!({"kind": "role_defined",
            "role": {"id": id, "name": "Forged", "rights": ["read", "write", "roles", "act"]}});
        if let Some(by) = by {
            event["for"] = by.into();
        }
        event
    };
    forger.write(&joined, &stream, &title("Forged", &ada.to_string())).unwrap();
    forger.write(&joined, &space_stream, &role("forged", None)).unwrap();
    forger.write(&joined, &space_stream, &role("forged", Some(server_person(&server)))).unwrap();
    let given = serde_json::json!({"kind": "role_given", "person": mallory.to_string(), "role": "server"});
    forger.write(&joined, &space_stream, &given).unwrap();
    forger.write(&joined, &stream, &title("Forged again", &bob.to_string())).unwrap();
    forger.sync(&joined).unwrap();
    server.workspace.sync(&space).unwrap();

    assert_ne!(server.workspace.document(&space, &plan).unwrap().title, "Forged");
    assert_ne!(server.workspace.document(&space, &plan).unwrap().title, "Forged again");
    assert!(server.workspace.roles(&space).unwrap().iter().all(|role| role.id != "forged"));
    assert_eq!(server.workspace.conflicts(&space).unwrap().len(), 5, "each is told");
}

fn server_person(server: &Server) -> String {
    server.workspace.me(&server.space).unwrap().to_string()
}
