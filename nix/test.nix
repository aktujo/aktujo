# SPDX-License-Identifier: AGPL-3.0-or-later
# A server as docs/server.md sets it up on NixOS, with its people at a kernoid: one machine for each, both behind TLS, and one
# with a browser. Someone signs in, puts in a text and a scan, which is read; the server restarts, is backed up, lost and
# brought back on a machine that has its key from a file; kernoid ends the session. `nix build .#checks.<system>.nixos`:
# on Linux with KVM, on a Mac with a Linux builder.
{ lib, ... }:

let
  shared = import ./test-lib.nix { inherit lib; };
  inherit (shared) certificates proxy;
in
{
  name = "aktujo";

  # Every machine trusts the authority and finds the others under their public names.
  defaults =
    { nodes, pkgs, ... }:
    {
      security.pki.certificateFiles = [ "${certificates pkgs}/ca.pem" ];
      networking.hosts = lib.genAttrs' [ "login" "docs" ] (
        name: lib.nameValuePair nodes.${name}.networking.primaryIPAddress [ "${name}.example.org" ]
      );
    };

  nodes.login = shared.login;

  nodes.docs =
    { pkgs, ... }:
    {
      imports = [ (proxy pkgs "docs.example.org" 8074) ];
      # The processes that read files share three quarters of it.
      virtualisation.memorySize = 4096;
      # The test driver lets the kernel panic when memory runs out. A real machine ends the process
      # instead, and that is what is looked at here.
      boot.kernel.sysctl."vm.panic_on_oom" = lib.mkForce 0;
      services.aktujo = {
        enable = true;
        publicUrl = "https://docs.example.org";
        oidc = {
          issuer = "https://login.example.org";
          clientSecretFile = "/run/secrets/aktujo-oidc";
          everyone = true;
        };
        # Only here: kernoid has a private address.
        settings.provider.allow_private = true;
        backup = {
          enable = true;
          keep = 2;
          elsewhere.repository = "rest:http://desk:8000/aktujo";
          elsewhere.passwordFile = "/run/secrets/restic";
          key.repository = "rest:http://desk:8000/key";
          key.passwordFile = "/run/secrets/restic-key";
        };
      };
      # To take the server's database from it.
      environment.systemPackages = [ pkgs.sqlite ];
      # Started once the application is registered, whose id is not known before.
      systemd.services.aktujo = {
        wantedBy = lib.mkForce [ ];
        serviceConfig.EnvironmentFile = "/run/client-id";
      };

      # The new machine after a loss; machines of tests cannot change to another configuration otherwise.
      system.switch.enable = true;
      specialisation.again.configuration.services.aktujo.keyFile = "/run/secrets/aktujo-key";
    };

  nodes.desk =
    { pkgs, ... }:
    {
      virtualisation.memorySize = 2048;
      # Where the backups are copied to.
      services.restic.server = {
        enable = true;
        appendOnly = true;
        listenAddress = "8000";
        extraFlags = [ "--no-auth" ];
      };
      networking.firewall.allowedTCPPorts = [ 8000 ];
      programs.firefox = {
        enable = true;
        policies.Certificates.Install = [ "${certificates pkgs}/ca.pem" ];
      };
      environment.etc."scan.png".source =
        pkgs.runCommand "scan.png" { nativeBuildInputs = [ pkgs.imagemagick ]; }
          ''
            magick -size 1240x600 xc:white -font ${pkgs.dejavu_fonts}/share/fonts/truetype/DejaVuSans.ttf \
              -pointsize 56 -annotate +100+250 'The lease of the lighthouse' $out
          '';
      environment.systemPackages = [
        (shared.signIn pkgs)
      ];
    };

  testScript = ''
    import json
    import re

    SECRET = "0123456789abcdef" * 4
    KEY = "/var/lib/aktujo-key/key"

    start_all()
    login.wait_for_unit("kernoid.service")
    login.wait_for_unit("caddy.service")
    docs.wait_for_unit("caddy.service")
    desk.wait_for_unit("multi-user.target")
    desk.wait_until_succeeds("curl -sSf https://login.example.org/.well-known/openid-configuration")


    ${shared.python}

    def give(path, text):
        """A file with a secret, for root alone."""
        docs.succeed(f"install -D -m 0400 /dev/null {path} && echo '{text}' > {path}")


    def api(path, more=""):
        return json.loads(desk.succeed(
            f"curl -sSf -b '{cookies}' -H 'kernoid-csrf: 1' {more} 'https://docs.example.org/aktujo/api/v1{path}'"
        ))


    def add(name, kind, data):
        return api(f"{space}/documents?name={name}", f"-H 'Content-Type: {kind}' --data-binary {data}")["document"]


    def content_of(document):
        path = f"{space}/documents/{document}/versions/1/file"
        return desk.succeed(f"curl -sSf -b '{cookies}' https://docs.example.org/aktujo/api/v1{path}")


    def big_there():
        path = f"{space}/documents/{big}/versions/1/file"
        desk.succeed(f"curl -sSf -o back.bin -b '{cookies}' https://docs.example.org/aktujo/api/v1{path} && cmp big.bin back.bin")


    def text_of(document):
        """What was read of a scan, once it was."""
        path = f"https://docs.example.org/aktujo/api/v1{space}/documents/{document}"
        desk.wait_until_succeeds(f"curl -sSf -b '{cookies}' {path} | grep -E '\"reading\": ?\"(done|failed)\"'")
        assert api(f"{space}/documents/{document}")["reading"] == "done", api(f"{space}/documents/{document}")
        return " ".join(page["text"] for page in api(f"{space}/documents/{document}/text"))


    with subtest("aktujo is registered at kernoid as docs/server.md says"):
        app, ada = registered(SECRET)
        give("/run/client-id", f"AKTUJO__PROVIDER__CLIENT_ID={app}")
        give("/run/secrets/aktujo-oidc", SECRET)
        give("/run/secrets/restic", "for the documents")
        give("/run/secrets/restic-key", "for the key")
        docs.succeed("systemctl start aktujo")
        docs.wait_for_open_port(8074)

    with subtest("nobody else on the machine reads its files, and the secret is not in the unit"):
        assert docs.succeed(f"stat -c '%U %a' /var/lib/aktujo /var/lib/aktujo-key {KEY}").split("\n")[:3] == [
            "aktujo 700", "aktujo 700", "aktujo 600"
        ]
        docs.fail(f"systemctl show aktujo | grep {SECRET}")
        docs.fail(f"grep -r {SECRET} $(systemctl show -P FragmentPath aktujo) /etc/systemd/system")

    with subtest("someone signs in, and what they put in is read"):
        cookies = desk.succeed("sign-in").strip()
        space = "/spaces/" + api("/spaces", "-H 'Content-Type: application/json' -d '{\"name\": \"Papers\"}'")["id"]
        note = add("note.txt", "text/plain", "'A note of Ada'")
        scan = add("scan.png", "image/png", "@/etc/scan.png")
        assert content_of(note) == "A note of Ada"
        assert "lighthouse" in text_of(scan)
        # Only what is larger than 64 KiB is a file beside the database.
        desk.succeed("head -c 1000000 /dev/urandom > big.bin")
        big = add("big.bin", "application/octet-stream", "@big.bin")

    with subtest("a process that takes all of the memory is ended, and not the server"):
        server = docs.succeed("systemctl show -P MainPID aktujo")
        docs.succeed("systemctl set-property --runtime aktujo MemoryMax=1G")
        # In the group of the service and the first to go, as the processes at files are.
        group = "/sys/fs/cgroup" + docs.succeed("systemctl show -P ControlGroup aktujo").strip()
        docs.fail(
            f"sh -c 'echo $$ > {group}/cgroup.procs && echo 1000 > /proc/self/oom_score_adj && exec tail /dev/zero'"
        )
        docs.succeed(f"grep -E '^oom_kill [1-9]' {group}/memory.events")
        assert docs.succeed("systemctl show -P MainPID aktujo") == server
        assert content_of(note) == "A note of Ada"

    with subtest("the session outlives a restart"):
        docs.succeed("systemctl restart aktujo")
        docs.wait_for_open_port(8074)
        assert content_of(note) == "A note of Ada"

    with subtest("a backup while the server runs: whole, without room for the originals, and elsewhere unreadable"):
        server = docs.succeed("systemctl show -P MainPID aktujo")
        for times in (1, 2, 3):
            docs.succeed("sleep 1; systemctl start aktujo-backup")
            for repository in ("aktujo", "key"):
                desk.wait_until_succeeds(f"test $(ls /var/lib/restic/{repository}/snapshots | wc -l) = {times}", timeout=60)
            for unit in ("restic-backups-aktujo", "restic-backups-aktujo-key"):
                docs.wait_until_succeeds(f"systemctl show -P ActiveState {unit} | grep -x inactive", timeout=60)
                docs.succeed(f"systemctl show -P Result {unit} | grep -x success")
        assert docs.succeed("systemctl show -P MainPID aktujo") == server
        assert docs.succeed("ls /var/backup/aktujo | wc -l").strip() == "2"
        assert docs.succeed("stat -c '%U %a' /var/backup/aktujo").strip() == "aktujo 700"
        docs.succeed("find /var/backup/aktujo/latest/originals -type f | grep .")
        docs.fail("find /var/backup/aktujo/latest/originals -type f -links 1 | grep .")
        key = docs.succeed(f"cat {KEY}").strip()
        desk.fail(f"grep -rE '{key}|aktujo.db' /var/lib/restic")
        docs.fail("restic-aktujo ls latest | grep key")

    with subtest("everything is lost, and comes back with the key from a file"):
        docs.succeed("systemctl stop aktujo && rm -r /var/lib/aktujo /var/lib/aktujo-key /var/backup/aktujo/*")
        docs.succeed("restic-aktujo restore latest --target /var/tmp/back")
        said = docs.fail("aktujo-restore --yes /var/tmp/back/var/backup/aktujo/latest 2>&1")
        assert "without the key" in said, said
        docs.succeed("restic-aktujo-key restore latest --target /")
        assert docs.succeed(f"cat {KEY}").strip() == key
        docs.succeed("aktujo-restore --yes /var/tmp/back/var/backup/aktujo/latest >&2 && rm -r /var/tmp/back")
        docs.wait_for_open_port(8074)
        assert content_of(note) == "A note of Ada"
        assert "lighthouse" in text_of(scan)
        big_there()
        docs.succeed(f"mv {KEY} /run/secrets/aktujo-key && rm -r /var/lib/aktujo-key")
        docs.succeed("/run/booted-system/specialisation/again/bin/switch-to-configuration test")
        docs.wait_for_open_port(8074)
        docs.fail(f"test -e {KEY}")
        assert content_of(note) == "A note of Ada"
        assert "lighthouse" in text_of(scan)
        big_there()

    with subtest("kernoid ends the session, and aktujo's ends with it"):
        kernoid(f"account password {ada}", "another horse battery staple")
        desk.wait_until_succeeds(
            f"test $(curl -sS -o /dev/null -w '%{{http_code}}' -b '{cookies}' https://docs.example.org/aktujo/api/v1/spaces) = 401"
        )

    with subtest("a server that lost its database is started again, and waits for it"):
        before = docs.succeed("systemctl show -P NRestarts aktujo").strip()
        docs.succeed(
            "sqlite3 /var/lib/aktujo/aktujo.db '.timeout 10000' "
            "\"UPDATE aktujo_process SET holder = '00000000-0000-4000-8000-000000000000'\" >&2"
        )
        docs.wait_until_succeeds(f"test $(systemctl show -P NRestarts aktujo) -gt {before}", timeout=120)
        docs.wait_for_open_port(8074)
        assert docs.succeed("systemctl show -P ActiveState aktujo").strip() == "active"

    with subtest("nothing failed on the way"):
        for machine in (login, docs):
            failed = machine.succeed("systemctl --failed --plain --no-legend").strip()
            assert not failed, failed
  '';
}
