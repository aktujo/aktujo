# SPDX-License-Identifier: AGPL-3.0-or-later
# aktujo as a virtual machine on a hypervisor of uflosc: planned over uflosc's API, reached at a web address with HTTPS, with
# its people at a kernoid elsewhere. It keeps everything over an update in place and a restart of the host, and is replaced
# by a machine from a new image and the copies of its backup. Needs KVM inside KVM: on Linux only.
{ uflosc, machine }:
{ pkgs, lib, ... }:

let
  shared = import ./test-lib.nix { inherit lib; };
  certificates = shared.certificates pkgs;

  # The authority of the hypervisor's web addresses, instead of Let's Encrypt.
  authority = pkgs.runCommand "authority" { nativeBuildInputs = [ pkgs.openssl ]; } ''
    mkdir $out
    openssl ecparam -name prime256v1 -genkey -noout -out $out/root.key
    openssl req -x509 -new -key $out/root.key -days 36500 -subj "/CN=For this test only" -out $out/root.crt
  '';

  # The machine as docs/server.md describes it, before an update and after it.
  machines =
    nodes:
    let
      settings = {
        services.aktujo = {
          publicUrl = "https://docs.example.org";
          oidc = {
            issuer = "https://login.example.org";
            clientSecretFile = "/var/lib/secrets/oidc";
            everyone = true;
          };
          settings = {
            provider.allow_private = true;
            # Here one machine is hypervisor and gateway: requests come from its address in the network.
            http.trusted_proxies = [ "10.10.0.1/32" ];
          };
          backup = {
            elsewhere.repository = "rest:http://desk:8000/aktujo";
            elsewhere.passwordFile = "/var/lib/secrets/restic";
            key.repository = "rest:http://desk:8000/key";
            key.passwordFile = "/var/lib/secrets/restic-key";
          };
        };
        # Here the application's id is known only when the test runs.
        systemd.services.aktujo.serviceConfig.EnvironmentFile = "/var/lib/secrets/client-id";
        # What the internet does elsewhere.
        security.pki.certificateFiles = [ "${certificates}/ca.pem" ];
        networking.hosts = {
          ${nodes.login.networking.primaryIPAddress} = [ "login.example.org" ];
          ${nodes.desk.networking.primaryIPAddress} = [ "desk" ];
        };
      };
    in
    {
      before = (machine [ settings ]).config.system.build;
      after =
        (machine [
          settings
          { environment.etc.updated.text = "yes"; }
        ]).config.system.build;
    };
in
{
  name = "aktujo-uflosc";

  defaults =
    { nodes, ... }:
    {
      security.pki.certificateFiles = [
        "${certificates}/ca.pem"
        "${authority}/root.crt"
      ];
      networking.hosts = {
        ${nodes.login.networking.primaryIPAddress} = [ "login.example.org" ];
        ${nodes.host.networking.primaryIPAddress} = [ "docs.example.org" ];
      };
    };

  nodes.login = shared.login;

  nodes.host =
    { nodes, ... }:
    {
      imports = [
        "${uflosc}/nix/hypervisor.nix"
        "${uflosc}/nix/link.nix"
      ];
      networking.useNetworkd = true;
      virtualisation = {
        cores = 4;
        memorySize = 7168;
        diskSize = 32768;
        qemu.options = [ "-cpu host" ];
      };
      environment.systemPackages = [ pkgs.jq ];
      uflosc.hypervisor = {
        enable = true;
        source = uflosc;
        images."aktujo.nixos.server" = (machines nodes).before.uflosc-image;
        images."aktujo.nixos.new" = (machines nodes).after.uflosc-image;
      };
      # There is no internet, so the certificates are of an authority the desk trusts.
      uflosc.ways.authority = "internal";
      systemd.services.uflosc-ways.serviceConfig.ExecStartPre = "+${pkgs.writeShellScript "authority" ''
        to=/var/lib/uflosc-ways/pki/authorities/local
        [ -e $to/root.crt ] && exit
        mkdir -p $to
        cp ${authority}/root.crt $to/root.crt
        cp ${authority}/root.key $to/root.key
        chown -R --reference=/var/lib/uflosc-ways/. /var/lib/uflosc-ways/pki
        chmod -R u=rwX,go= /var/lib/uflosc-ways/pki
      ''}";
      # The update is built elsewhere and copied.
      system.extraDependencies = [ (machines nodes).after.toplevel ];
    };

  # A person with a browser; also where the backups are copied to.
  nodes.desk =
    { pkgs, ... }:
    {
      virtualisation.memorySize = 2048;
      programs.firefox = {
        enable = true;
        policies.Certificates.Install = [
          "${certificates}/ca.pem"
          "${authority}/root.crt"
        ];
      };
      services.restic.server = {
        enable = true;
        appendOnly = true;
        listenAddress = "8000";
        extraFlags = [ "--no-auth" ];
      };
      networking.firewall.allowedTCPPorts = [ 8000 ];
      environment.systemPackages = [ (shared.signIn pkgs) ];
    };

  testScript =
    { nodes, ... }:
    ''
      import json
      import re
      import shlex

      API = "http://127.0.0.1:18110/api/v1"
      HOST = "${nodes.host.networking.primaryIPAddress}"
      ARCH = "${pkgs.stdenv.hostPlatform.parsed.cpu.name}"
      NEW = "${(machines nodes).after.toplevel}"
      SITE = "https://docs.example.org"
      SECRET = "0123456789abcdef" * 4
      SSH = "-i /root/key -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR -o ConnectTimeout=5"

      ${shared.python}

      class Machine:
          """A machine of uflosc, used from its host."""

          def __init__(self, name, recipe):
              self.plan = {
                  "name": name, "system": "nixos", "arch": ARCH, "cpus": 2, "memory_mib": 4096, "disk_gib": 10,
                  "host": here["id"], "recipe": recipe, "networks": [network["id"]], "ssh_keys": [key],
                  "ways": [{"name": "docs.example.org", "port": 8074, "host": here["id"]}],
              }
              vm = api("POST", "/vms", self.plan)
              self.id, self.address = vm["id"], vm["interfaces"][0]["address"]
              self.begun = float(host.succeed("date +%s.%N"))
              self.power(True)
              try:
                  host.wait_until_succeeds(self.command("systemctl is-active sshd"), timeout=180)
              except Exception as error:
                  raise Exception(f"{name} was not there within 180 s, before aktujo had its turn: {self.parts()}") from error
              print(f"{name} is there: {self.parts()}")

          def parts(self):
              """How long each part of its start took, by what its console said on the host: which one is slow is not to be guessed."""
              # Up to uflosc 0.3 the console is under the name of uflosc's own program, later under one of its own.
              names = "--identifier uflosc-host --identifier uflosc-console"
              said = host.execute(f"journalctl --all --output short-unix {names} --since @{self.begun:.0f}")[1]
              lines = re.findall(r"^(\d+\.\d+) (.*)$", re.sub(r"\x1b\[[0-9;]*m", "", said), re.M)
              since, parts = self.begun, []
              for part, end in (
                  ("until the host started it", "BdsDxe: starting"),
                  ("its first system", "Starting Repartition Root Disk"),
                  ("partitioning its disk", "Finished Repartition Root Disk"),
                  ("its own system up to SSH", "Started SSH Daemon"),
              ):
                  at = next((float(at) for at, line in lines if end in line), None)
                  if at is None:
                      now = float(host.succeed("date +%s.%N"))
                      return ", ".join([*parts, f"{part} not done after {now - since:.0f} s"])
                  parts.append(f"{part} {at - since:.0f} s")
                  since = at
              return ", ".join(parts)

          def power(self, on):
              api("PUT", f"/vms/{self.id}/power", {"on": on})

          def command(self, command):
              return f"ssh -n {SSH} root@{self.address} {shlex.quote(command)}"

          def succeed(self, command):
              return host.succeed(self.command(command))

          def secrets(self):
              for name, text in {
                  "oidc": SECRET, "client-id": f"AKTUJO__PROVIDER__CLIENT_ID={app}",
                  "restic": "for the documents", "restic-key": "for the key",
              }.items():
                  self.succeed(f"install -m 0400 /dev/null /var/lib/secrets/{name} && echo '{text}' > /var/lib/secrets/{name}")

          def backed_up(self, times):
              self.succeed("systemctl start aktujo-backup")
              for repository in ("aktujo", "key"):
                  desk.wait_until_succeeds(f"test $(ls /var/lib/restic/{repository}/snapshots | wc -l) = {times}", timeout=120)
              for unit in ("restic-backups-aktujo", "restic-backups-aktujo-key"):
                  host.wait_until_succeeds(self.command(f"systemctl show -P ActiveState {unit} | grep -x inactive"), timeout=120)


      def api(method, path, body=None):
          data = f"-d {shlex.quote(json.dumps(body))}" if body is not None else ""
          status, said = host.execute(
              f"curl -sS --fail-with-body -X {method} -H 'kernoid-csrf: 1' -H 'content-type: application/json' {data} {API}{path}"
          )
          assert status == 0, f"{method} {path}: {said}"
          return json.loads(said) if said else None


      def ready(seconds=180):
          try:
              desk.wait_until_succeeds(f"curl -sSf -o /dev/null {SITE}/", timeout=seconds)
          except Exception as error:
              aktujo = host.execute(vm.command("systemctl show -P ActiveState -P ActiveEnterTimestamp aktujo; date; journalctl -n 5 -u aktujo"))[1]
              raise Exception(f"no answer of aktujo within {seconds} s. Its machine: {vm.parts()}. aktujo there: {aktujo}") from error


      def docs(path, more=""):
          return desk.succeed(f"curl -sSf -b '{cookies}' -H 'kernoid-csrf: 1' {more} '{SITE}/aktujo/api/v1{path}'")


      def everything_there():
          docs(f"{space}/documents/{document}/versions/1/file", "-o back.bin")
          desk.succeed("cmp big.bin back.bin")


      start_all()
      host.wait_for_unit("multi-user.target")
      desk.wait_until_succeeds("curl -sSf https://login.example.org/.well-known/openid-configuration")
      host.wait_until_succeeds(f"curl -s {API}/cloud | jq -e '.host_agents[0].facts.recipes | length == 2'", timeout=60)
      app, ada = registered(SECRET)

      with subtest("the machine is planned with a web address, made and started"):
          host.succeed("ssh-keygen -q -t ed25519 -N \"\" -f /root/key")
          key = host.succeed("cat /root/key.pub").strip()
          here = api("GET", "/cloud")["hosts"][0]
          api("PUT", f"/hosts/{here['id']}", {
              "name": here["name"], "system": "linux", "arch": ARCH, "driver": "hypervisor", "endpoint": f"{HOST}:51820",
          })
          # The others here have private addresses, which "internet" would keep it from.
          network = api("POST", "/networks", {"name": "inside", "outside": "all"})
          assert network["cidr"] == "10.10.0.0/24", network
          vm = Machine("docs", "aktujo.nixos.server")

      with subtest("without the application's secret there is no server; with it there is"):
          assert vm.succeed("systemctl is-active aktujo || true").strip() != "active"
          vm.secrets()
          vm.succeed("systemctl restart aktujo")
          ready()

      with subtest("someone signs in with kernoid and puts in a large file, over the web address"):
          cookies = desk.succeed("sign-in").strip()
          space = "/spaces/" + json.loads(docs("/spaces", "-H 'Content-Type: application/json' -d '{\"name\": \"Papers\"}'"))["id"]
          desk.succeed("head -c 30000000 /dev/urandom > big.bin")
          document = json.loads(docs(
              f"{space}/documents?name=big.bin", "-H 'Content-Type: application/octet-stream' --data-binary @big.bin"
          ))["document"]
          everything_there()

      with subtest("from outside nothing but the web address leads to it"):
          desk.fail(f"curl -s -m 5 http://{vm.address}:8074/")
          desk.fail(f"curl -s -m 5 http://{HOST}:8074/")

      with subtest("an update, in place"):
          vm.backed_up(1)
          host.succeed(f"NIX_SSHOPTS='{SSH}' nix-copy-closure --to root@{vm.address} {NEW}")
          vm.succeed(f"nix-env -p /nix/var/nix/profiles/system --set {NEW} && {NEW}/bin/switch-to-configuration switch")
          vm.succeed("test -e /etc/updated")
          ready()
          everything_there()

      with subtest("after a restart of the host it runs again, updated, with everything"):
          host.shutdown()
          host.start()
          vm.begun = float(host.succeed("sed -n 's/^btime //p' /proc/stat"))
          ready(300)
          print(f"docs is there again: {vm.parts()}")
          vm.succeed("test -e /etc/updated")
          everything_there()
          assert not vm.succeed("systemctl --failed --plain --no-legend").strip()
          print(vm.succeed("free -m; df -h / /boot; systemctl show -P MemoryPeak aktujo"))

      with subtest("a machine from a new image takes over, with the copies of the backup"):
          vm.backed_up(2)
          vm.power(False)
          host.wait_until_fails("systemctl is-active 'uflosc-vm@*'", timeout=150)
          api("PUT", f"/vms/{vm.id}", vm.plan | {"ways": []})
          vm = Machine("docs2", "aktujo.nixos.new")
          vm.secrets()
          vm.succeed("restic-aktujo-key restore latest --target / && restic-aktujo restore latest --target /var/tmp/back")
          vm.succeed("aktujo-restore --yes /var/tmp/back/var/backup/aktujo/latest && rm -r /var/tmp/back")
          ready()
          everything_there()
          docs(f"{space}/documents?name=more.txt", "-H 'Content-Type: text/plain' --data-binary more")
          assert not vm.succeed("systemctl --failed --plain --no-legend").strip()
    '';
}
