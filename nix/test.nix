# SPDX-License-Identifier: AGPL-3.0-or-later
# A server as docs/server.md sets it up on NixOS, with its people at a kernoid: one machine for each, both behind TLS, and one
# with a browser. Someone signs in, puts in a text and a scan, which is read; the server restarts, is backed up, lost and
# brought back on a machine that has its key from a file; kernoid ends the session. `nix build .#checks.<system>.nixos`:
# on Linux with KVM, on a Mac with a Linux builder.
{ lib, ... }:

let
  # The certificates of a private authority, which all machines trust.
  certificates =
    pkgs:
    pkgs.runCommand "certificates" { nativeBuildInputs = [ pkgs.minica ]; } ''
      mkdir $out && cd $out
      for name in login docs; do
        minica --ca-cert ca.pem --ca-key ca.key --domains $name.example.org
      done
      chmod -R a+rX .
    '';

  proxy = pkgs: name: port: {
    services.caddy = {
      enable = true;
      virtualHosts."https://${name}".extraConfig = ''
        tls ${certificates pkgs}/${name}/cert.pem ${certificates pkgs}/${name}/key.pem
        reverse_proxy 127.0.0.1:${toString port}
      '';
    };
    networking.firewall.allowedTCPPorts = [ 443 ];
  };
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

  nodes.login =
    { pkgs, ... }:
    {
      imports = [ (proxy pkgs "login.example.org" 8080) ];
      virtualisation.memorySize = 2048;
      # For this test only.
      environment.etc."kernoid/secrets.env" = {
        mode = "0400";
        text = "KERNOID__ENCRYPTION__MAIN_KEY=000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f\n";
      };
      services.kernoid = {
        enable = true;
        environmentFiles = [ "/etc/kernoid/secrets.env" ];
        bootstrap = {
          host = "login.example.org";
          domain = "example.org";
          administrator = "ada@example.org";
        };
        settings = {
          blob.kind = "folder";
          # The machines' addresses are private ones, which kernoid does not reach otherwise.
          outbound.allow_private_networks = true;
        };
      };
    };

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
      };
      # Started once the application is registered, whose id is not known before.
      systemd.services.aktujo = {
        wantedBy = lib.mkForce [ ];
        serviceConfig.EnvironmentFile = "/run/client-id";
      };

      # As in docs/server.md.
      services.restic.backups.aktujo = {
        repository = "/var/backup/aktujo";
        passwordFile = "/run/secrets/restic";
        initialize = true;
        paths = [ "/var/lib/aktujo" ];
        backupPrepareCommand = "systemctl stop aktujo";
        backupCleanupCommand = "systemctl start aktujo";
        timerConfig = null;
      };

      # The new machine after a loss; machines of tests cannot change to another configuration otherwise.
      system.switch.enable = true;
      specialisation.again.configuration.services.aktujo.keyFile = "/run/secrets/aktujo-key";
    };

  nodes.desk =
    { pkgs, ... }:
    {
      virtualisation.memorySize = 2048;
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
        # Signs in as Ada and prints the cookies.
        (pkgs.writers.writePython3Bin "sign-in"
          {
            libraries = [ pkgs.python3Packages.selenium ];
            flakeIgnore = [ "E501" ];
          }
          ''
            import sys
            from selenium import webdriver
            from selenium.common.exceptions import StaleElementReferenceException
            from selenium.webdriver.common.by import By
            from selenium.webdriver.firefox.options import Options
            from selenium.webdriver.firefox.service import Service
            from selenium.webdriver.support.ui import WebDriverWait

            options = Options()
            options.add_argument("--headless")
            options.binary_location = "/run/current-system/sw/bin/firefox"
            browser = webdriver.Firefox(options=options, service=Service("${lib.getExe pkgs.geckodriver}"))


            def until(what, condition):
                print(what, file=sys.stderr)
                WebDriverWait(browser, 60, ignored_exceptions=[StaleElementReferenceException]).until(lambda _: condition(), what)


            def use(css, action):
                """Waits for an element and clicks or fills it."""
                def used():
                    found = [e for e in browser.find_elements(By.CSS_SELECTOR, css) if e.is_displayed() and e.is_enabled()]
                    if found:
                        action(found[0])
                    return bool(found)
                until(css, used)


            try:
                # The web app sends whoever is not signed in to kernoid.
                browser.get("https://docs.example.org/")
                use("input[name=address]", lambda e: e.send_keys("ada@example.org"))
                assert browser.current_url.startswith("https://login.example.org/"), browser.current_url
                use("button[type=submit]", lambda e: e.click())
                use("input[name=password]", lambda e: e.send_keys("correct horse battery staple"))
                use("button[type=submit]", lambda e: e.click())
                until("back at aktujo", lambda: browser.current_url.startswith("https://docs.example.org/"))
                print("; ".join(f"{c['name']}={c['value']}" for c in browser.get_cookies()))
            except Exception:
                print(browser.current_url, browser.find_element(By.TAG_NAME, "body").text, file=sys.stderr)
                raise
            finally:
                browser.quit()
          ''
        )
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


    def kernoid(command, given=""):
        return login.succeed(f"printf %s '{given}' | kernoid-admin {command}")


    def id_in(text):
        found = re.search(r"[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}", text)
        assert found, text
        return found.group()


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


    def text_of(document):
        """What was read of a scan, once it was."""
        path = f"https://docs.example.org/aktujo/api/v1{space}/documents/{document}"
        desk.wait_until_succeeds(f"curl -sSf -b '{cookies}' {path} | grep -E '\"reading\": ?\"(done|failed)\"'")
        assert api(f"{space}/documents/{document}")["reading"] == "done", api(f"{space}/documents/{document}")
        return " ".join(page["text"] for page in api(f"{space}/documents/{document}/text"))


    with subtest("aktujo is registered at kernoid as docs/server.md says"):
        login.wait_until_succeeds("test -s /var/lib/kernoid/bootstrap")
        tenant = id_in(kernoid(f"tenant list {id_in(kernoid('instance list'))}"))
        ada = id_in(next(l for l in kernoid(f"account list {tenant}").splitlines() if "ada@example.org" in l))
        kernoid(f"account password {ada}", "correct horse battery staple")
        project = id_in(kernoid(f"project add {tenant} --name aktujo"))
        app = id_in(kernoid(
            f"app add {project} --name aktujo --secret-stdin --redirect-uri https://docs.example.org/auth/callback", SECRET
        ))
        kernoid(f"app set-options {app} --backchannel-logout-uri https://docs.example.org/auth/backchannel-logout")
        give("/run/client-id", f"AKTUJO__PROVIDER__CLIENT_ID={app}")
        give("/run/secrets/aktujo-oidc", SECRET)
        give("/run/secrets/restic", "for this test only")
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

    with subtest("a backup, and the server runs again after it"):
        docs.succeed("systemctl start restic-backups-aktujo.service")
        docs.wait_for_open_port(8074)
        key = docs.succeed(f"cat {KEY}").strip()

    with subtest("everything is lost, and comes back with the key from a file"):
        docs.succeed("systemctl stop aktujo && rm -r /var/lib/aktujo /var/lib/aktujo-key")
        give("/run/secrets/aktujo-key", key)
        docs.succeed("/run/booted-system/specialisation/again/bin/switch-to-configuration test")
        docs.succeed("systemctl stop aktujo && restic-aktujo restore latest --target /")
        docs.succeed("systemctl start aktujo")
        docs.wait_for_open_port(8074)
        docs.fail(f"test -e {KEY}")
        assert content_of(note) == "A note of Ada"
        assert "lighthouse" in text_of(scan)

    with subtest("kernoid ends the session, and aktujo's ends with it"):
        kernoid(f"account password {ada}", "another horse battery staple")
        desk.wait_until_succeeds(
            f"test $(curl -sS -o /dev/null -w '%{{http_code}}' -b '{cookies}' https://docs.example.org/aktujo/api/v1/spaces) = 401"
        )

    with subtest("nothing failed on the way"):
        for machine in (login, docs):
            failed = machine.succeed("systemctl --failed --plain --no-legend").strip()
            assert not failed, failed
  '';
}
