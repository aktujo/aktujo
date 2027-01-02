---
title: A server for many people
nav_order: 3
---

# A server for many people

`aktujo serve --config server.toml` runs an archive that many people reach from their browsers: they sign in, each sees
what they may see, and several organisations can share one server without seeing each other. The design is
[RFC 0011](rfc/0011-servers-and-accounts.md). Without `--config`, `aktujo serve` stays what it is: the archive of one
person, on their own computer, without accounts.

**The server reads everything.** In a browser there are no keys; the server holds them, shows each person what they may
see, and writes what they do in their name. Whoever runs the server can read its spaces. Use it where that is right – an
office, a school, a club with a machine of its own – and the apps with a [relay](install.md#a-relay) where it is not.

It is in `aktujo` since version 0.7, not in `aktujo-minimal`.

## Where the accounts are

| | `[kernoid]` | `[provider]` |
|---|---|---|
| Accounts | the server's own, managed in its web app at `/app/` | elsewhere, at an OpenID provider – a [kernoid](https://kernoid.org) or another |
| Signing in | password, passkeys, second factors, single sign-on | whatever the provider has |
| The server needs | PostgreSQL | a folder |
| Adding someone to a space | by the address of their account | by their address, once they have signed in here |
| Deleting an account | erases the person in every space | tells aktujo nothing: remove the person from the spaces by hand |

The file has the section of one of them.

## With accounts of its own

```toml
# The address people use. It cannot be changed later: the spaces carry it. A host name, no IP address.
public_url = "https://docs.example.org"
# The key of the server, made at the first start. With it and the database, everything can be read.
key_file = "/var/lib/aktujo-key/key"

[kernoid.http]
listen = "0.0.0.0:443"
[kernoid.http.tls]
certificate = "/etc/aktujo/fullchain.pem"
key = "/etc/aktujo/key.pem"

[kernoid.database]
url = "postgres://aktujo:…@127.0.0.1/aktujo"            # what the server works as
migrate_url = "postgres://aktujo_owner:…@127.0.0.1/aktujo" # the owner of the tables, used at the start

[kernoid.blob]
kind = "folder"                                          # or "s3"
path = "/var/lib/aktujo/originals"

[kernoid.encryption]
main_key = "…"                                           # 32 bytes in hex: openssl rand -hex 32
```

What is below `[kernoid]` is kernoid's own [configuration](https://kernoid.dev/configuration/): certificates by ACME
(not tried with aktujo yet, OPEN), S3 (tried with Garage), sending mail for invitations and new passwords. Each value can come from the environment instead –
`KERNOID__DATABASE__URL`, `KERNOID__ENCRYPTION__MAIN_KEY` –, which keeps secrets out of the file. Mailboxes, calendars
and the file store of kernoid are off. Tested with PostgreSQL 18. The server opens two pools of `max_connections` each.

Then make the first organisation, and start:

```sh
aktujo set-up --config server.toml --organisation "Our office" --administrator ada@example.org --name Ada
aktujo serve --config server.toml
```

`set-up` prints how the administrator gets in for the first time. Further accounts and organisations are made in kernoid's
web app, at `/app/`.

**Never delete the service account `aktujo`** of an organisation: its spaces belong to it, and go with it.

## With accounts elsewhere

```toml
public_url = "https://docs.example.org"
key_file = "/var/lib/aktujo-key/key"
data = "/var/lib/aktujo"        # a file of SQLite, and the originals beside it

[http]
listen = "127.0.0.1:8074"
trusted_proxies = ["127.0.0.1/32"]   # the proxy with TLS in front; or [http.tls] with certificate and key

[provider]
issuer = "https://id.example.org"
client_id = "aktujo"
client_secret = "…"             # or AKTUJO__PROVIDER__CLIENT_SECRET
role = "archivist"              # the role that lets people in
# everyone = true               # instead of a role: whoever can sign in at the provider
```

At the provider, register a web application with the address `https://docs.example.org/auth/callback` to come back to, and
`https://docs.example.org/auth/backchannel-logout` for its logouts. There is nothing to set up: whoever signs in may found
a space.

- **`role` or `everyone`** has to be said. With `everyone = true` at a provider that is open to the world, the world may
  use your server.
- `roles_claim` names the claim with the roles at a provider that is no kernoid – one at the top of the token, not
  inside another. Keycloak puts its realm roles into `realm_access`: give its client a mapper "User Realm Role" with the
  claim name `roles`, added to the ID token, and set `roles_claim = "roles"`. `scopes` names what is asked for;
  `allow_private = true` allows a provider at a private address or without TLS.
- A tenant of a kernoid is an organisation here. A provider without tenants has one organisation, with everyone in it.
- A role that is given or taken away counts from the next login on; a session lasts eight hours at most. To take effect at
  once, end the person's session at the provider.
- An address counts only if the provider says that it has checked it (`email_verified`). Without one, a person is added by
  the identity the provider gives them.

## In a container

The image `ghcr.io/aktujo/aktujo` has the server with its web app and the OCR models, for x86-64 and ARM64, since 0.9.0.
[`deploy/`](https://github.com/aktujo/aktujo/tree/main/deploy) runs it with Docker Compose, with accounts of its own and
its PostgreSQL. Put its four files into a folder, then:

```sh
cp env.example .env       # and fill it in: the address, the passwords, the main key
docker compose run --rm aktujo set-up --config /etc/aktujo/server.toml \
  --organisation "Our office" --administrator ada@example.org --name Ada
docker compose up -d
```

The server listens on `127.0.0.1:8074` and speaks plain HTTP: a proxy with TLS on the same machine belongs in front of it
([below](#tls-and-proxies)); the compose file has it trusted already. The server runs as a user without rights (65532) on a
file system it can only read, and writes to two volumes: `originals` and `key`. The memory it gets is `AKTUJO_MEMORY`,
4 GiB unless `.env` says more ([Files that harm](#files-that-harm)). Everything else goes into `server.toml`.

A backup, as [below](#backups) – the key apart from the rest, and `.env` with the main key as safe as the key:

```sh
docker compose exec -T postgres pg_dump -U postgres -Fc aktujo > aktujo.dump
docker compose cp aktujo:/var/lib/aktujo/originals ./originals
docker compose cp aktujo:/var/lib/aktujo-key/key ./aktujo.key
```

The way back, in a folder with the same files and `.env`, and without volumes (`docker compose down --volumes` deletes those
that are there):

```sh
docker compose up -d --wait postgres
docker compose exec -T postgres pg_restore -U postgres -d aktujo < aktujo.dump
docker compose create aktujo
docker compose cp ./originals aktujo:/var/lib/aktujo/
docker compose cp ./aktujo.key aktujo:/var/lib/aktujo-key/key
docker run --rm --volumes-from "$(docker compose ps -aq aktujo)" postgres:18.6-alpine3.24 \
  chown -R 65532:65532 /var/lib/aktujo /var/lib/aktujo-key
docker compose up -d
```

A server with `[kernoid]` that ran without a container moves the same way, with its address and its main key in `.env`; add
`--no-owner --no-privileges --role aktujo_owner` to `pg_restore`.

**With accounts elsewhere** there is no PostgreSQL, and the image is enough. In `server.toml`, as
[above](#with-accounts-elsewhere), `[http]` has `listen = "0.0.0.0:8074"` and the network the proxy comes from, that of
Docker: `trusted_proxies = ["172.17.0.0/16"]` unless yours is another.

```sh
docker run --detach --name aktujo --restart unless-stopped --publish 127.0.0.1:8074:8074 \
  --read-only --cap-drop ALL --security-opt no-new-privileges --memory 4g --memory-swap 4g --stop-timeout 90 \
  --volume ./server.toml:/etc/aktujo/server.toml:ro \
  --volume aktujo:/var/lib/aktujo --volume aktujo-key:/var/lib/aktujo-key \
  ghcr.io/aktujo/aktujo:0.12.0
```

A folder of the machine in place of a volume – with `[provider]` that of a server that ran without a container, too – has to
belong to the user of the image: `chown -R 65532:65532 <folder>`. `X.Y.Z` is a release, `X.Y` the newest of its line. The licences are
in `/usr/share/doc`, those of the program in `/usr/share/doc/aktujo`; `docker run --rm ghcr.io/aktujo/aktujo:0.12.0 licenses`
prints them.

## On NixOS

The flake has the program, for x86-64 and ARM64, and a module for a server [with accounts elsewhere](#with-accounts-elsewhere):

```nix
{
  inputs.aktujo.url = "github:aktujo/aktujo";
  # in the machine's modules:
  imports = [ inputs.aktujo.nixosModules.default ];
  services.aktujo = {
    enable = true;
    publicUrl = "https://docs.example.org";
    oidc = {
      issuer = "https://id.example.org";
      clientId = "…";                                  # a kernoid gives the application one of its own
      clientSecretFile = "/run/secrets/aktujo-oidc";   # may belong to root alone
      role = "archivist";                              # or everyone = true
    };
  };
  services.caddy = {
    enable = true;
    virtualHosts."docs.example.org".extraConfig = "reverse_proxy 127.0.0.1:8074";
  };
  networking.firewall.allowedTCPPorts = [ 80 443 ];
}
```

The application is registered at the provider as [above](#with-accounts-elsewhere). On a machine with kernoid's module, that is:

```sh
kernoid-admin project add <TENANT> --name aktujo
kernoid-admin app add <PROJECT> --name aktujo --redirect-uri https://docs.example.org/auth/callback   # prints id and secret
kernoid-admin app set-options <APP> --backchannel-logout-uri https://docs.example.org/auth/backchannel-logout
```

- **Secrets come from files**, never from `settings`: what is in there is written into the Nix store, which everyone on the
  machine can read. systemd hands the server its secret, so that the file need not be the server's.
- **The key** is made at the first start, in `/var/lib/aktujo-key/key`. Where you keep secrets elsewhere, name a file with
  `keyFile` instead.
- `settings` takes everything else of `server.toml`, such as `settings.provider.roles_claim`. The data is in `dataDir`,
  `/var/lib/aktujo` unless you say otherwise; the options are in `nix/module.nix`.
- **Memory:** `systemd.services.aktujo.serviceConfig.MemoryMax = "4G"` holds the server to a part of the machine's
  ([Files that harm](#files-that-harm)).

**Backups** the module makes too: every night the database and the originals, while the server runs, and then a copy
encrypted with [restic](https://restic.net) on another machine:

```nix
services.aktujo.backup = {
  enable = true;
  elsewhere.repository = "rest:https://backup.example.org/aktujo";
  elsewhere.passwordFile = "/run/secrets/restic";
  elsewhere.environmentFile = "/run/secrets/restic.env";        # RESTIC_REST_USERNAME, RESTIC_REST_PASSWORD
  key.repository = "rest:https://elsewhere.example.net/key";    # the key, somewhere else
  key.passwordFile = "/run/secrets/restic-key";
};
```

- On this machine the seven newest are in `/var/backup/aktujo` (`keep`, `to`), the last one in `latest`. On the same file system
  the originals take no room twice. `systemctl start aktujo-backup` makes one now.
- Elsewhere everything stays unless `elsewhere.forget` says otherwise. Better let the other machine delete old copies, and this one only
  add (restic's REST server with `--append-only`).
- **The key never goes with the rest:** `key` takes it to a repository of its own with a password of its own; the module refuses the same
  one twice. Without `key`, copy `/var/lib/aktujo-key/key` once by hand, to where the backups are not. Keep both passwords in a third
  place, too.
- Units in `onFailure` are started when one fails. Without any, only `systemctl --failed` and the journal say so.

The way back, on this machine or a new one with the same configuration:

```sh
restic-aktujo-key restore latest --target /           # a new machine: the key
restic-aktujo restore latest --target /var/tmp/back
aktujo-restore /var/tmp/back/var/backup/aktujo/latest # asks first
rm -r /var/tmp/back
```

The server then starts, which takes up to two minutes: it waits for the one the backup was made of. The database from before stays as
`before-aktujo.db` beside the new one. **A document purged since the backup is there again;** purge it once more.

The test in virtual machines – a kernoid, the server and a browser: signing in, a scan that is read, a backup, a loss and
the way back – is `nix build .#checks.<system>.nixos`, on Linux with KVM or on a Mac with a Linux builder.

**OPEN:** the tests in CI; accounts of the server's own (`[kernoid]`),
which the module does not have.

### On uflosc

[uflosc](https://uflosc.org) runs virtual machines on hardware of one's own. The flake makes a whole one with aktujo: NixOS, the server,
its nightly backup, and SSH for the keys the plan of the cloud names. In a flake of your own:

```nix
{
  inputs.aktujo.url = "github:aktujo/aktujo";
  outputs = { aktujo, ... }: {
    nixosConfigurations.docs = aktujo.lib.machine "x86_64-linux" [
      {
        services.aktujo = {
          publicUrl = "https://docs.example.org";
          oidc = {
            issuer = "https://id.example.org";
            clientId = "…";
            clientSecretFile = "/var/lib/secrets/oidc";
            role = "archivist";
          };
          backup.elsewhere = { … };   # as above
          backup.key = { … };
        };
      }
    ];
  };
}
```

1. **The image** is `nixosConfigurations.docs.config.system.build.uflosc-image`. Name it in the hypervisor's configuration,
   `uflosc.hypervisor.images."aktujo.nixos.server" = …`, and update the hypervisor.
2. **The machine**: plan one in a network, with the image as its recipe, your SSH key, 4 GiB of memory ([at least
   2](#files-that-harm)), a disk with room for the documents and for updates, and the web address `docs.example.org` at port 8074. TLS is
   uflosc's. If the provider or the machine for the backups has a private address, set what the network reaches outside to everything
   (`"outside": "all"`).
3. **The secrets** come to the machine, never into the image: whoever can read the hypervisor's files could read it. Put that of the
   application into its file in `/var/lib/secrets`, then `systemctl restart aktujo`. Until then the server does not start.
4. **Who asks**: aktujo believes what the hosts of the cloud say about that (`10.201.0.0/16`, where no machine can send from). If the
   hypervisor itself takes the requests from the internet, they come from its address in the machine's network: add that to
   `settings.http.trusted_proxies`, such as `10.10.0.1/32`.

**Updates happen in the machine.** A new image is for new machines only; one that is there keeps its disk. From the computer with
the flake, over the hypervisor if the machine cannot be reached directly:

```sh
ssh -J root@<hypervisor> root@<machine> systemctl start aktujo-backup
NIX_SSHOPTS="-J root@<hypervisor>" nixos-rebuild switch --flake .#docs --target-host root@<machine>
```

`nixos-rebuild switch --rollback` with the same options is the way back for the system, not for the data: restore the backup from before
the update.

**A machine from a new image**, after a loss or to start over: turn the old one off, take the web address from it and plan the new one with
it. Put the files with the secrets there and follow [the way back](#on-nixos).

## TLS and proxies

The server does not start where passwords would travel in the open: it wants TLS of its own, a proxy it is told to trust,
or an address that only its own machine reaches. A proxy has to send `X-Forwarded-For`, `X-Forwarded-Host` and
`X-Forwarded-Proto` – or `Forwarded`, with `forwarded_headers = "forwarded"` – and overwrite what a client sent of them.
It must let bodies of 256 MiB through.

To try it out on one machine: `public_url = "http://docs.localhost:8074"`, and with `[kernoid]` also
`public_scheme = "http"` in `[kernoid.http]`.

## Guest links

For people without an account: the links are made at a document or a folder and lead to
`/aktujo/links/<organisation>/g/…` on the same address. Ten wrong passwords from one address, or a hundred for one link,
within an hour close it to further tries – for a quarter of an hour at first, then for longer. A link that does not allow
downloading shows PDFs and pictures (PNG, JPEG, WebP, GIF). What becomes of every other file there is for whoever runs the
server to say, for all organisations, depending on how far they trust those who add documents. It is a line of its
settings, above the first section, or `AKTUJO__GUEST_FILES` in the environment, and counts after a restart:

```toml
guest_files = "refuse"   # or "download", or "show"
```

- **`refuse`** – the file is named, not given. So it is without the line and with an unknown value, which the log tells.
- **`download`** – the file is downloaded. For these files that lifts what the link says: whoever has a link to view can
  save them.
- **`show`** – the browser shows the file as it is, without running scripts in it. An HTML or SVG file can make the guest's
  browser connect to other servers, which then learn the guest's network address and the time, and it can look like a page
  the guest knows. The risk is the guest's, and the file may come from somebody else. The page of the link says so.

`aktujo serve --guests` has the same as `--guest-files`. Links that allow downloading are not concerned: there every file is
downloaded.

### Rules for guest links

With accounts of its own (`[kernoid]`), the server follows kernoid's rules for links. Whoever runs the server sets them for
every organisation, an administrator for theirs or for a single space; each can only be stricter than the one above. They
hold for the links there are, from the next request on, and when a rule is taken back the links are as before:

| Rule | What it does to guest links |
|---|---|
| `links.allowed` | `false`: none is made, and those there are do not open |
| `links.expiry_required` | a link needs a last day; one without does not open, unless `links.max_days` ends it |
| `links.max_days` | a link ends so many days after it was made; one made without a last day gets that day |
| `links.password_required` | a link needs a password; one without does not open |
| `links.download` | `false`: no link lets a guest save files; PDFs and pictures are still shown |
| `files.active_content` | HTML, SVG and other XML are never shown, as they can run scripts; with `hide` they are not given at all |

Of these rules and `guest_files` the stricter one holds. A guest is not told of a rule: a link it closes is one that does
not exist. The members see which link is closed, and why, at a document and in the list of all links of the space, where it
is shared. While the rules cannot be read, no guest link opens.

They are set in kernoid's administration (*Security › Rules*) or over its API: `PUT /v1/tenant/policies/links.max_days` with
`{"value": 30}`. Those of a single space are set only over the API, with `?place=space:<space>`, and with the program
`kernoid` (`kernoid policies`), which is not part of aktujo. With accounts elsewhere (`[provider]`) there are no such rules.

## Files that harm

Each file is read and drawn in a process of its own, with limits for memory and time; a file that takes more is one that
could not be read, and the server goes on. Reading may take five minutes a page and half an hour in all, drawing a page
one minute. A document that could not be read is not tried again by itself; whoever may write in the space can ask for it
(“Read again”), for example after an update or with more memory. What is not read within 20 seconds is put behind the other files and read beside them, one at a time in the
whole server, so that it holds up nobody else; the organisations take turns. To draw, one organisation has at most half
of the places. A page that was not finished is refused for ten minutes without trying again.

**Give the server 4 GiB of memory, at least 2 GiB** – PostgreSQL not counted. The processes share three quarters of the
memory of the machine, or of the container or systemd service (`MemoryMax=`) on Linux with control groups of version 2;
the last quarter is the server's. As many read and as many draw at once as there is 1 GiB for each, at most half the
number of processor cores and at most four; one more reads what takes long. Each may take up to 2 GiB:

| Memory | Processor cores | Processes at once | Memory for each |
|---|---|---|---|
| 2 GiB | any | 1 reads, 1 draws, 1 reads what takes long | 512 MiB |
| 4 GiB | any | the same | 1 GiB |
| 8 GiB | 4 or more | 2, 2 and 1 | 1.2 GiB |
| 24 GiB | 8 or more | 4, 4 and 1 | 2 GiB |

A scan of sheets of one size takes the same however many pages it has: measured on Linux with 2 GiB for the server, A4 at
300 dpi, up to 50 pages in a file of 74 MB, each process held 400 MiB at most. **Stacks of many different sizes of paper,
A3 among them, need 4 GiB**: with 2 GiB such a stack – 28 pages, 44 MB – was read in some tries, and refused for want of
memory in others. Files of more than 100 MB are not measured (OPEN); give the server 4 GiB for them. Reading takes its time:
3 to 3.5 seconds a page in the virtual machine this was measured in (ARM64), some 2.5 seconds on a Mac.

A server that is stopped while it reads a document reads it from the beginning after the next start. However it ends, by
`SIGKILL` or with the terminal it runs in, too, its processes at files end with it.

So all of them together do not use up a container, which matters where it would be ended as a whole: Kubernetes does
that by default with control groups of version 2. With less than 2 GiB each still gets 512 MiB, since a single page
needs most of it; the server then says at its start that there is too little, and a file made for it can end the container. That
is also so if other programs share the container's memory. A large sheet needs more: A0 at 600 dpi some 600 MB, so 4 GiB
for the server.

**Control groups of version 1 are not recognised:** there aktujo does not see the limit of the container, says nothing
about it at the start, and shares out the memory of the whole machine, so that files made for it can end the container.
Run it on a system with version 2, where `stat -fc %T /sys/fs/cgroup` says `cgroup2fs`. Where that does not go, give the
container 24 GiB, or as much memory as the machine has if that is less.

Where organisations share a server and do not trust each other, give it 8 GiB and four cores. With 2 or 4 GiB there is
one place to read and one to draw: while one organisation adds files that take without end, another waits up to 20
seconds more for a document to be read, and about a minute for a page. From 8 GiB on it noticed next to nothing.

The program starts itself again for each file (`/proc/self/exe`), and needs nothing else for it: no shell, no folder to
write to, no rights. [The image](#in-a-container) has what it needs. One of your own needs the certificates of the
authorities (`ca-certificates`) as well for whatever the server reaches over HTTPS – a provider, S3, catalogs of
templates –; without them it starts, and that fails. Tested on Linux (ARM64) in a container with nothing but the program and
its libraries, as a user without rights, on a file system that can only be read, with 2, 4 and 8 GiB and
`memory.oom.group`; not on Kubernetes itself (OPEN).

## Backups

Together: the database – with `[provider]` the whole folder `data`, while the server is stopped – and the originals. And
**the key file, apart from both**: without it, a backup cannot be read by anyone, the server included; with it, by
everyone. With `[kernoid]`, keep `main_key` as safe. On NixOS [the module](#on-nixos) does all of it. One organisation alone cannot be backed up yet (OPEN).

## Updating

[The changelog](https://github.com/aktujo/aktujo/blob/main/CHANGELOG.md) says what each version needs. Always:

1. Back up, as above. The tables are updated at the first start of the new version; the way back is the backup.
2. Stop the old server, then start the new one – never both on one database.

**From 0.11 to 0.12** nothing is to be set. If a device of a space ever had a wrong clock, something can seem to be missing
afterwards until its time has come: the web app says how much, until when and whose device it was. With `[kernoid]`, files that can
run scripts are no longer shown to guests, and [the rules for guest links](#rules-for-guest-links) hold for the old ones too.

**From 0.8 to 0.9**, with `[kernoid]`, end once the logins that programs on people's devices hold, kernoid's own apps
included: up to 0.8 a program on the device could get such a login without the person's word, and the update leaves
those that are there. The browser's sessions stay. It takes the command line of
[kernoid](https://kernoid.dev/cli/) 0.14, and its configuration: what is below `[kernoid]`, one level up, with the schema
of the tables:

```sh
kernoid --config kernoid.toml instance list
kernoid --config kernoid.toml app end-logins <INSTANCE> --on-device --dry-run   # counts only
kernoid --config kernoid.toml app end-logins <INSTANCE> --on-device
```

```toml
# kernoid.toml, from the example above; on the same machine, or wherever the database is reached
[database]
url = "postgres://aktujo:…@127.0.0.1/aktujo"
migrate_url = "postgres://aktujo_owner:…@127.0.0.1/aktujo"
schema = "aktujo"
[blob]
kind = "folder"
path = "/var/lib/aktujo/originals"
[encryption]
main_key = "…"
```

## What it does not do yet

- **One server process** for a database: a second one waits a little over a minute for the first to end, then refuses to
  start. On Kubernetes that is a Deployment with `replicas: 1` and `strategy: {type: Recreate}` – the default,
  `RollingUpdate`, starts the new pod while the old one still has the database, and waits for one that cannot start. Give
  the old one time to end: it answers what was asked for up to 30 seconds and finishes its work in the background, so
  `terminationGracePeriodSeconds: 90` rather than the default of 30. A server that ends by itself gives the database free
  at once; after one that was killed the next waits up to a minute. A server that was replaced without noticing – its
  machine slept – writes nothing more: the database refuses it, and it stops.
- **Watched folders, invitations, joining a space, other sources of templates** belong to a device and are not there.
- **Apps** reach a server's spaces later; until then they are used in the browser.
- **Many who write at once** wait for each other: an organisation does one thing at a time. A change to a document or a
  folder takes as long in a large space as in a small one: in `aktujo-service` alone, everything in memory, on a busy Mac with ten
  cores, some 6 ms for a title and 25 ms for a tiny file, with 50 documents in a space as with 2,000. A change of roles,
  settings, kinds or persons goes through all of the space again: 110 ms with 2,000 documents. Through the HTTP API with
  PostgreSQL on the same Mac, one person alone, a new title takes some 25 ms and a tiny file 80 to 100 ms, with 100
  documents in a space as with 5,000. Scans, OCR and tens of thousands of documents are not measured (OPEN).
- **Once a minute** a server asks its relay what is new. Everybody else goes on meanwhile, but for moments: 0.1 s with
  5,000 documents if nothing is new, up to 1.3 s after some 200 were added in that minute. For then kernoid's engine
  reads again what it has of the space's own stream, which names each document (OPEN, a wish to kernoid).
- **Many changes at once** (`POST …/changes`) are checked together and the space is folded once, but every one is still
  an event signed and brought to the relay on its own, while nobody else gets at the organisation: 60 documents took
  0.3 to 0.7 s in most rounds, against 0.35 to 1 s one by one (1,000 documents in the space, everything in memory, a
  relay over HTTP on the same busy Mac; single rounds took up to 1.4 s). Hence at most 200 in a request. Bringing many
  events in one request is a wish to kernoid.
- **Object storage that hangs or is away** holds up only who needs a file from it; everything else goes on, and what was
  read from a document is found again once it is back. Two things still wait for it with everyone else (OPEN): locking a
  document with some hundred versions, and a link to exactly the present state of a folder with some hundred documents –
  their snapshots are larger than the 64 KiB that stay in the database. Each request that waits keeps a thread of the
  server.
- **Jumping in a large file** (`Range`) reads only the parts the bytes are in, but a part opens only as a whole and is 16 MiB:
  a jump in a file of 100 MiB took some 50 ms, all of it 300 ms (in memory, a relay over HTTP on the same Mac). What is
  asked for is read before the answer begins, also when a player asks for everything up to the end.
- **After a crash** the server waits up to a minute before it starts: the lease of the one before has to run out.
- **When the database does not answer for 40 seconds**, or another process took it, the server ends by itself, with an error
  (exit status 1); told to stop, it ends with 0. Whatever runs it has to start it again: the NixOS module and the containers
  above do, a unit of your own needs `Restart=on-failure`.
- A space founded right before a crash may be left without anyone in it (OPEN).
